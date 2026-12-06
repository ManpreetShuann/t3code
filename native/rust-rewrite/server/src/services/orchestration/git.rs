//! The Git the checkpoint diffs run, as the pinned `GitVcsDriverCore`
//! `execute` runs it: argv only (never a shell), a deadline, bounded output,
//! and the environment the original sets. Stderr is read for a diagnostic but
//! never copied anywhere it could be shown, since it can echo credentials.
//!
//! This family answers synchronously, as its SQLite reads do, so these runs
//! are synchronous too and the module seam hands the whole call to a blocking
//! task. The vcs family has its own async runner, private to that module;
//! this one is the part the diffs need and nothing more, so the two families
//! stay independent.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `DEFAULT_TIMEOUT_MS` of the original `GitVcsDriverCore`.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// `DEFAULT_MAX_OUTPUT_BYTES` of the original.
const DEFAULT_MAX_OUTPUT: usize = 1_000_000;
/// How often a run is checked against its deadline.
const POLL: Duration = Duration::from_millis(5);
/// Inherited repository selectors, such as a hook's `GIT_DIR`, would redirect
/// Git away from cwd.
const REPOSITORY_SELECTORS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// What a finished Git process said.
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    /// More output arrived than the limit allowed, and the first bytes were
    /// kept (`outputMode: "truncate"`).
    pub truncated: bool,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Stdout with its trailing newlines removed, as `trimEnd` leaves it.
    pub fn trim_end(&self) -> &str {
        self.stdout.trim_end_matches(['\n', '\r'])
    }
}

/// How output past the limit is treated: the original's `outputMode`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// Past the limit the command fails.
    Error,
    /// Past the limit the first bytes are kept.
    Truncate,
}

/// Why a Git run produced no usable output. The message is a diagnostic for a
/// log, never a wire error: every caller folds it into the method's own typed
/// failure.
#[derive(Debug)]
pub struct Failed(pub String);

pub struct Git {
    cwd: PathBuf,
    args: Vec<OsString>,
    timeout: Option<Duration>,
    max_output: usize,
    limit: Limit,
}

pub fn git<I, A>(cwd: &Path, args: I) -> Git
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    Git {
        cwd: cwd.to_path_buf(),
        args: args.into_iter().map(Into::into).collect(),
        timeout: Some(DEFAULT_TIMEOUT),
        max_output: DEFAULT_MAX_OUTPUT,
        limit: Limit::Error,
    }
}

impl Git {
    pub fn max_output(mut self, bytes: usize, limit: Limit) -> Self {
        self.max_output = bytes;
        self.limit = limit;
        self
    }

    /// Runs Git and reports any exit status; only spawn, the deadline and the
    /// output limit are failures, as `allowNonZeroExit` does.
    pub fn run(&self) -> Result<Output, Failed> {
        let mut command = Command::new("git");
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in REPOSITORY_SELECTORS {
            command.env_remove(name);
        }
        command
            // A read must not take index.lock to save a refreshed index.
            .env("GIT_OPTIONAL_LOCKS", "0")
            // English diagnostics without overriding LC_CTYPE, which hooks inherit.
            .env("LANGUAGE", "C")
            // A server has no terminal; a credential prompt would wait out the deadline.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");
        let mut child = command
            .spawn()
            .map_err(|_| Failed("Failed to spawn Git process.".to_owned()))?;
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let max = self.max_output;
        // Both pipes are drained while the process runs, or a patch larger
        // than the pipe buffer would deadlock against it.
        let reader = std::thread::spawn(move || read_capped(stdout, max));
        let draining = std::thread::spawn(move || read_capped(stderr, max));
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        let status = loop {
            match child.try_wait() {
                Err(_) => {
                    return Err(Failed("Failed to read Git process exit code.".to_owned()));
                }
                Ok(Some(status)) => break status,
                Ok(None) => {}
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failed("Git command timed out.".to_owned()));
            }
            std::thread::sleep(POLL);
        };
        let (stdout, seen) = reader
            .join()
            .map_err(|_| Failed("Failed to read Git output.".to_owned()))?;
        let _ = draining.join();
        if seen > max && self.limit == Limit::Error {
            return Err(Failed(format!("Git output exceeded {max} bytes.")));
        }
        Ok(Output {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            truncated: seen > max,
        })
    }

    /// `run`, with a non-zero exit reported as a failure: the original
    /// `execute` without `allowNonZeroExit`.
    pub fn ok(&self) -> Result<Output, Failed> {
        let output = self.run()?;
        if output.success() {
            return Ok(output);
        }
        Err(Failed(format!(
            "Git exited with {}.",
            output.code.unwrap_or(-1)
        )))
    }
}

/// Reads at most `max` bytes and reports how many arrived, so a caller can
/// tell an exact fit from more output than it asked for.
fn read_capped<R: Read>(mut source: R, max: usize) -> (Vec<u8>, usize) {
    let mut kept: Vec<u8> = Vec::new();
    let mut seen = 0usize;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match source.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                seen += read;
                if kept.len() < max {
                    let room = max - kept.len();
                    kept.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
        }
    }
    (kept, seen)
}
