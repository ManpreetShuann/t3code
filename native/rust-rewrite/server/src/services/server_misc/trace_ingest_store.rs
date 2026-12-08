//! Local scratch OTLP storage. The existing diagnostics reader consumes the live NDJSON file.
use std::{io, path::Path};

use serde_json::Value;

pub(crate) async fn append_trace_batch(state_dir: &Path, records: Vec<Value>) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // Take the lock before spawning to avoid blocking executor threads behind disk I/O.
        static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let guard = WRITER.lock().await;
        let root = state_dir.to_owned();
        tokio::task::spawn_blocking(move || {
            // Retain the guard even if the transport abandons the request.
            let _guard = guard;
            linux::append(&root, records)
        })
        .await
        .map_err(io::Error::other)?
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (state_dir, records);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Scratch trace ingestion requires Linux descriptor-confined storage.",
        ))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustix::{
        fd::AsFd,
        fs::{self, AtFlags, FileType, Mode, OFlags, ResolveFlags, Stat},
        io::Errno,
    };
    use std::{
        fs::File,
        io::{Read as _, Write},
    };

    const LOG_DIR: &str = "logs";
    const TRACE_FILE: &str = "server.trace.ndjson";
    const MAX_RECORDS: usize = 4_096;
    const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
    // Same live file limit as the pinned server; this scratch lane refuses overflow
    // rather than renaming or deleting existing rotated diagnostics.
    const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const CHILD_RESOLUTION: ResolveFlags = ResolveFlags::BENEATH
        .union(ResolveFlags::NO_SYMLINKS)
        .union(ResolveFlags::NO_MAGICLINKS)
        .union(ResolveFlags::NO_XDEV);

    fn unavailable() -> io::Error {
        io::Error::other("Scratch trace storage is unavailable.")
    }

    fn too_large() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Scratch trace storage limit exceeded.",
        )
    }

    struct Batch(Vec<u8>);

    impl Write for Batch {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_BATCH_BYTES - self.0.len() {
                return Err(too_large());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn owned(info: &Stat, kind: FileType) -> bool {
        FileType::from_raw_mode(info.st_mode) == kind
            && info.st_uid == rustix::process::geteuid().as_raw()
            && info.st_mode & 0o022 == 0
    }

    fn check_file(info: Stat) -> io::Result<Stat> {
        if !owned(&info, FileType::RegularFile) || info.st_nlink != 1 {
            return Err(unavailable());
        }
        if usize::try_from(info.st_size).map_or(true, |len| len > MAX_FILE_BYTES) {
            return Err(too_large());
        }
        Ok(info)
    }

    fn named_file(dir: impl AsFd) -> io::Result<Option<Stat>> {
        match fs::statat(dir, TRACE_FILE, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(info) => check_file(info).map(Some),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn unchanged(before: &Stat, after: &Stat) -> bool {
        before.st_dev == after.st_dev
            && before.st_ino == after.st_ino
            && before.st_size == after.st_size
            && before.st_mtime == after.st_mtime
            && before.st_mtime_nsec == after.st_mtime_nsec
            && before.st_ctime == after.st_ctime
            && before.st_ctime_nsec == after.st_ctime_nsec
    }

    pub(super) fn append(root: &Path, records: Vec<Value>) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        if records.len() > MAX_RECORDS {
            return Err(too_large());
        }
        let mut batch = Batch(Vec::new());
        for value in records {
            if !value.is_object() {
                return Err(unavailable());
            }
            serde_json::to_writer(&mut batch, &value).map_err(io::Error::from)?;
            batch.write_all(b"\n")?;
        }

        if !root.is_absolute() || root.parent().is_none() {
            return Err(unavailable());
        }
        let root = fs::openat2(
            fs::CWD,
            root,
            DIRECTORY,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )?;
        if !owned(&fs::fstat(&root)?, FileType::Directory) {
            return Err(unavailable());
        }
        let logs = match fs::openat2(&root, LOG_DIR, DIRECTORY, Mode::empty(), CHILD_RESOLUTION) {
            Ok(descriptor) => descriptor,
            Err(Errno::NOENT) => {
                match fs::mkdirat(&root, LOG_DIR, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                fs::openat2(&root, LOG_DIR, DIRECTORY, Mode::empty(), CHILD_RESOLUTION)?
            }
            Err(error) => return Err(error.into()),
        };
        if !owned(&fs::fstat(&logs)?, FileType::Directory) {
            return Err(unavailable());
        }
        // Persist the logs directory entry even if it was created by an earlier failed attempt.
        fs::fsync(&root)?;

        // Reject special files by metadata before opening; NONBLOCK and repeated fstat also
        // protect the descriptor if the name changes between stat and open.
        let prior = named_file(&logs)?;
        let mut baseline = Vec::new();
        if let Some(ref before) = prior {
            let fd = fs::openat2(
                &logs,
                TRACE_FILE,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
                CHILD_RESOLUTION,
            )?;
            if !unchanged(before, &check_file(fs::fstat(&fd)?)?) {
                return Err(unavailable());
            }
            let remaining = MAX_FILE_BYTES - batch.0.len();
            if usize::try_from(before.st_size).map_or(true, |len| len > remaining) {
                return Err(too_large());
            }
            let source = File::from(fd);
            (&source)
                .take(remaining as u64 + 1)
                .read_to_end(&mut baseline)?;
            if baseline.len() > remaining {
                return Err(too_large());
            }
            if !unchanged(before, &check_file(fs::fstat(&source)?)?)
                || usize::try_from(before.st_size).ok() != Some(baseline.len())
                || baseline.last().is_some_and(|byte| *byte != b'\n')
            {
                return Err(unavailable());
            }
        }

        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| unavailable())?;
        let temp = format!(".server-trace-ingest-{}", hex::encode(nonce));
        let fd = fs::openat2(
            &logs,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
            CHILD_RESOLUTION,
        )?;
        let result = (|| {
            let mut file = File::from(fd);
            file.write_all(&baseline)?;
            file.write_all(&batch.0)?;
            file.sync_all()?;
            match (prior, named_file(&logs)?) {
                (None, None) => {}
                (Some(before), Some(after)) if unchanged(&before, &after) => {}
                _ => return Err(unavailable()),
            }
            // Publish the whole batch with one atomic replacement so diagnostic readers
            // never see partial batches. Same-process writes are serialized above.
            fs::renameat(&logs, temp.as_str(), &logs, TRACE_FILE)?;
            fs::fsync(&logs)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&logs, temp.as_str(), AtFlags::empty());
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::services::server_misc::trace;
        use serde_json::json;
        use std::os::unix::fs::symlink;

        fn record(name: &str) -> Value {
            json!({
                "name": name, "traceId": "test-trace", "spanId": "test-span",
                "startTimeUnixNano": "1000000", "endTimeUnixNano": "2000000",
                "durationMs": 1
            })
        }

        #[tokio::test]
        async fn appends_complete_concurrent_batches_readable_by_diagnostics() {
            let root = tempfile::tempdir().unwrap();
            let (one, two) = tokio::join!(
                append_trace_batch(root.path(), vec![record("first"), record("first")]),
                append_trace_batch(root.path(), vec![record("second"), record("second")]),
            );
            one.unwrap();
            two.unwrap();
            let report = trace::read(root.path());
            assert_eq!(report["recordCount"], 4);
            assert_eq!(report["parseErrorCount"], 0);
            let raw = std::fs::read_to_string(trace::trace_file_path(root.path())).unwrap();
            let records: Vec<Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(records[0]["name"], records[1]["name"]);
            assert_eq!(records[2]["name"], records[3]["name"]);
            assert_ne!(records[0]["name"], records[2]["name"]);
        }

        #[test]
        fn refuses_links_and_overflow_without_touching_existing_files() {
            let root = tempfile::tempdir().unwrap();
            let other = tempfile::tempdir().unwrap();
            let target = other.path().join(TRACE_FILE);
            std::fs::write(&target, "outside\n").unwrap();
            let logs = root.path().join(LOG_DIR);
            symlink(other.path(), &logs).unwrap();
            assert!(append(root.path(), vec![record("outside")]).is_err());
            std::fs::remove_file(&logs).unwrap();
            std::fs::create_dir(&logs).unwrap();
            let trace = logs.join(TRACE_FILE);
            symlink(&target, &trace).unwrap();
            assert!(append(root.path(), vec![record("outside")]).is_err());
            std::fs::remove_file(&trace).unwrap();
            std::fs::hard_link(&target, &trace).unwrap();
            assert!(append(root.path(), vec![record("outside")]).is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "outside\n");
            std::fs::remove_file(&trace).unwrap();
            let full = File::create(&trace).unwrap();
            full.set_len(MAX_FILE_BYTES as u64).unwrap();
            assert!(append(root.path(), vec![record("overflow")]).is_err());
            assert_eq!(full.metadata().unwrap().len(), MAX_FILE_BYTES as u64);
        }
    }
}
