//! Explicit trusted launch of the read-only event-backed project sidebar.

use std::{
    ffi::OsString,
    io::{self, Write},
    net::SocketAddr,
    time::{Duration, Instant},
};

const SIDEBAR: &str = "--private-event-shell-sidebar-stdin";
const CHECK: &str = "--private-event-shell-sidebar-check-stdin";
const DELTA_CHECK: &str = "--private-event-shell-sidebar-delta-check-stdin";
const DELTA_TITLE: &str = "Synthetic event-shell thread";
const DELTA_TIMEOUT: Duration = Duration::from_secs(8);
const MAX: usize = 512;
const INVALID: &str = "The private event-shell sidebar could not be opened.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Mode {
    Window,
    Headless,
    DeltaCheck,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Handoff<'a> {
    address: &'a str,
    project_id: &'a str,
    bootstrap: &'a str,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeltaHandoff<'a> {
    address: &'a str,
    project_id: &'a str,
    bootstrap: &'a str,
    expected_thread_id: &'a str,
    expected_thread_title: &'a str,
}

pub(super) fn selected(args: &[OsString]) -> Result<Option<Mode>, &'static str> {
    let flag = |value: &OsString| {
        if value == SIDEBAR {
            Some(Mode::Window)
        } else if value == CHECK {
            Some(Mode::Headless)
        } else if value == DELTA_CHECK {
            Some(Mode::DeltaCheck)
        } else {
            None
        }
    };
    match args {
        [value] => Ok(flag(value)),
        _ if args.iter().any(|value| flag(value).is_some()) => Err(INVALID),
        _ => Ok(None),
    }
}

fn parse(input: &[u8]) -> Result<(SocketAddr, Handoff<'_>), &'static str> {
    if input.len() > MAX {
        return Err(INVALID);
    }
    let record: Handoff<'_> = serde_json::from_slice(input).map_err(|_| INVALID)?;
    let address = validate_base(record.address, record.project_id, record.bootstrap)?;
    Ok((address, record))
}

fn parse_delta(input: &[u8]) -> Result<(SocketAddr, DeltaHandoff<'_>), &'static str> {
    if input.len() > MAX {
        return Err(INVALID);
    }
    let record: DeltaHandoff<'_> = serde_json::from_slice(input).map_err(|_| INVALID)?;
    let address = validate_base(record.address, record.project_id, record.bootstrap)?;
    if !canonical_uuid(record.expected_thread_id)
        || record.expected_thread_id == record.project_id
        || record.expected_thread_title != DELTA_TITLE
    {
        return Err(INVALID);
    }
    Ok((address, record))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && uuid::Uuid::parse_str(value).is_ok_and(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version() == Some(uuid::Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn validate_base(
    raw_address: &str,
    project: &str,
    bootstrap: &str,
) -> Result<SocketAddr, &'static str> {
    let address: SocketAddr = raw_address.parse().map_err(|_| INVALID)?;
    if address.ip() != std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        || address.port() == 0
        || address.to_string() != raw_address
        || !canonical_uuid(project)
        || bootstrap.len() != 64
        || !bootstrap
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(INVALID);
    }
    Ok(address)
}

pub(super) fn run(mode: Mode) -> Result<(), &'static str> {
    let mut input = [0; MAX + 1];
    if mode == Mode::DeltaCheck {
        let login: Result<_, &'static str> = (|| {
            let length = pipe_record(&mut input)?;
            let (address, record) = parse_delta(&input[..length])?;
            let session = crate::thread::EventShellViewerSession::login(address, record.bootstrap)
                .map_err(|_| INVALID)?;
            Ok((
                session,
                record.project_id.to_owned(),
                record.expected_thread_id.to_owned(),
            ))
        })();
        input.fill(0);
        let (session, project, expected_thread) = login?;
        return check_delta(session, &project, &expected_thread);
    }
    let login: Result<(crate::thread::EventShellViewerSession, String), &'static str> = (|| {
        let length = pipe_record(&mut input)?;
        let (address, record) = parse(&input[..length])?;
        let session = crate::thread::EventShellViewerSession::login(address, record.bootstrap)
            .map_err(|_| INVALID)?;
        Ok((session, record.project_id.to_owned()))
    })();
    input.fill(0);
    let (session, project) = login?;
    match mode {
        Mode::DeltaCheck => unreachable!("handled using the dedicated handoff"),
        Mode::Window => crate::event_shell_window::run(session, project),
        Mode::Headless => {
            let snapshot = session
                .event_shell_snapshot(&project)
                .map_err(|_| INVALID)?;
            let watch = session
                .watch_event_shell(&project, snapshot.clone())
                .map_err(|_| INVALID)?;
            if !matches!(
                watch.next_blocking(),
                crate::thread::EventShellUpdate::Synchronized(current) if current == snapshot
            ) {
                return Err(INVALID);
            }
            println!("Native event-shell sidebar read its authorized Rust snapshot.");
        }
    }
    Ok(())
}

fn check_delta(
    session: crate::thread::EventShellViewerSession,
    project: &str,
    expected_thread: &str,
) -> Result<(), &'static str> {
    use crate::thread::EventShellUpdate;
    let initial = session.event_shell_snapshot(project).map_err(|_| INVALID)?;
    if !initial.threads.is_empty() {
        return Err(INVALID);
    }
    let deadline = Instant::now() + DELTA_TIMEOUT;
    let watch = session
        .watch_event_shell(project, initial.clone())
        .map_err(|_| INVALID)?;
    if !matches!(
        watch.next_before(deadline),
        EventShellUpdate::Synchronized(current) if current == initial
    ) {
        return Err(INVALID);
    }
    status_line("Native event-shell sidebar synchronized.")?;
    match watch.next_before(deadline) {
        EventShellUpdate::Changed(current)
            if matches_delta(&initial, &current, expected_thread) =>
        {
            let [selected] = current.threads.as_slice() else {
                return Err(INVALID);
            };
            // Use a fresh one-use ticket for the original unary projection
            // while the same read-only session still holds its live watch.
            session
                .event_shell_thread_projection(project, selected)
                .map_err(|_| INVALID)?;
            status_line("Native event-shell sidebar verified a committed Rust delta.")
        }
        _ => Err(INVALID),
    }
}

fn matches_delta(
    initial: &crate::thread::EventShellSnapshot,
    changed: &crate::thread::EventShellSnapshot,
    expected_thread: &str,
) -> bool {
    initial.threads.is_empty()
        && changed.project == initial.project
        && changed.sequence > initial.sequence
        && matches!(changed.threads.as_slice(), [row] if row.id == expected_thread && row.title == DELTA_TITLE)
}

fn status_line(message: &str) -> Result<(), &'static str> {
    let mut stream = io::stdout().lock();
    writeln!(stream, "{message}")
        .and_then(|()| stream.flush())
        .map_err(|_| INVALID)
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn pipe_record(input: &mut [u8; MAX + 1]) -> Result<usize, &'static str> {
    use std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        time::{Duration, Instant},
    };

    // Mirror the existing private handoff pipe checks, not a path supplied
    // by the boot record. Require EOF before sign-in.
    const STDIN: &str = "/proc/self/fd/0";
    const O_NONBLOCK: i32 = 0o4000;
    let deadline = Instant::now() + Duration::from_secs(2);
    let link = fs::read_link(STDIN).map_err(|_| INVALID)?;
    let inode = link
        .to_str()
        .and_then(|name| name.strip_prefix("pipe:["))
        .and_then(|name| name.strip_suffix(']'))
        .and_then(|digits| digits.parse::<u64>().ok())
        .ok_or(INVALID)?;
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(STDIN)
        .map_err(|_| INVALID)?;
    let meta = pipe.metadata().map_err(|_| INVALID)?;
    if !meta.file_type().is_fifo() || meta.ino() != inode {
        return Err(INVALID);
    }
    let mut length = 0;
    while Instant::now() < deadline {
        match pipe.read(&mut input[length..]) {
            Ok(0) => return Ok(length),
            Ok(size) if length + size <= MAX => length += size,
            Ok(_) => return Err(INVALID),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(INVALID),
        }
    }
    Err(INVALID)
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn pipe_record(_: &mut [u8; MAX + 1]) -> Result<usize, &'static str> {
    Err(INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn private_event_sidebar_requires_exact_argv_and_canonical_handoff() {
        assert_eq!(selected(&[SIDEBAR.into()]), Ok(Some(Mode::Window)));
        assert_eq!(selected(&[CHECK.into()]), Ok(Some(Mode::Headless)));
        assert_eq!(selected(&["--app".into()]), Ok(None));
        assert!(selected(&[SIDEBAR.into(), "--app".into()]).is_err());
        let good = json!({
            "address":"127.0.0.1:43123",
            "projectId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e",
            "bootstrap":"a".repeat(64)
        });
        assert!(parse(&serde_json::to_vec(&good).unwrap()).is_ok());
        for (name, value) in [
            ("address", json!("127.0.0.1:0")),
            ("address", json!("127.0.0.2:43123")),
            ("address", json!("https://outside.invalid")),
            ("projectId", json!("8AF174AF-8F7F-42FA-9FE7-FD369A565B1E")),
            ("bootstrap", json!("A".repeat(64))),
            ("open", json!("/never-open")),
        ] {
            let mut wrong = good.clone();
            wrong[name] = value;
            assert!(parse(&serde_json::to_vec(&wrong).unwrap()).is_err());
        }
    }

    #[test]
    fn delta_mode_requires_sole_flag_and_exact_separate_trust_record() {
        assert_eq!(selected(&[DELTA_CHECK.into()]), Ok(Some(Mode::DeltaCheck)));
        assert!(selected(&[DELTA_CHECK.into(), CHECK.into()]).is_err());
        let record = json!({
            "address":"127.0.0.1:43123",
            "projectId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e",
            "bootstrap":"a".repeat(64),
            "expectedThreadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1f",
            "expectedThreadTitle":DELTA_TITLE,
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        assert!(parse_delta(&bytes).is_ok());
        assert!(parse(&bytes).is_err());
        for (key, value) in [
            ("expectedThreadId", record["projectId"].clone()),
            (
                "expectedThreadId",
                json!("8AF174AF-8F7F-42FA-9FE7-FD369A565B1F"),
            ),
            ("expectedThreadTitle", json!("other nonempty title")),
            ("expectedThreadTitle", json!("")),
            ("extra", json!(false)),
        ] {
            let mut changed = record.clone();
            changed[key] = value;
            assert!(
                parse_delta(&serde_json::to_vec(&changed).unwrap()).is_err(),
                "{key}"
            );
        }
        for key in ["expectedThreadId", "expectedThreadTitle"] {
            let mut changed = record.clone();
            changed.as_object_mut().unwrap().remove(key);
            assert!(
                parse_delta(&serde_json::to_vec(&changed).unwrap()).is_err(),
                "{key}"
            );
        }
    }
}
