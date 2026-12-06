//! The Git the workspace family needs: a bounded `execute` for short reads and writes, and a
//! long-running `clone` whose stderr lines are handed to a callback as Git redraws them.
//!
//! Like the original driver this never uses a shell, passes argv only, drops the inherited
//! repository selectors so a hook's `GIT_DIR` cannot redirect Git, and refuses every prompt.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

const MAX_OUTPUT: usize = 1_000_000;
/// Inherited repository selectors, such as a hook's `GIT_DIR`, would redirect Git away from cwd.
const REPOSITORY_SELECTORS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

fn base(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd);
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command.kill_on_drop(true);
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    // No prompt may ever block a server call, and messages must be parseable.
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_ASKPASS", "");
    command.env("SSH_ASKPASS", "");
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("GCM_INTERACTIVE", "never");
    command.env("LC_ALL", "C");
    command.env("LANGUAGE", "C");
    command
}

/// One Git process with a deadline and a cap on what is kept. A non-zero exit is an `Output`,
/// not an error: every caller here decides what an exit code means.
pub async fn execute(cwd: &Path, args: &[&str], timeout: Duration) -> Result<Output, String> {
    let mut child = base(cwd)
        .args(args)
        .spawn()
        .map_err(|error| format!("git could not be started: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.shutdown().await;
    }
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let collect = async {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let (first, second) = tokio::join!(
            read_capped(&mut out, &mut stdout),
            read_capped(&mut err, &mut stderr)
        );
        first.and(second)?;
        let status = child
            .wait()
            .await
            .map_err(|error| format!("git did not report an exit status: {error}"))?;
        Ok(Output {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    };
    match tokio::time::timeout(timeout, collect).await {
        Ok(result) => result,
        Err(_) => Err(format!("git timed out after {} ms.", timeout.as_millis())),
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    into: &mut Vec<u8>,
) -> Result<(), String> {
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader
            .read(&mut buffer)
            .await
            .map_err(|error| format!("git output could not be read: {error}"))?;
        if read == 0 {
            return Ok(());
        }
        if into.len() < MAX_OUTPUT {
            let room = MAX_OUTPUT - into.len();
            into.extend_from_slice(&buffer[..read.min(room)]);
        }
    }
}

/// One progress redraw from `git clone --progress`.
pub struct CloneLine(pub String);

/// `git clone --progress -- <url> <name>` in `parent`, with no deadline: the caller owns the
/// timeout and cancellation by dropping the returned future. Each bare-CR redraw and each
/// newline-terminated line is sent on `lines` separately, as the original's `onStderrLine` gets
/// them. Stdout is read and dropped so Git never blocks on a full pipe.
pub async fn clone(
    parent: &Path,
    url: &str,
    name: &str,
    lines: mpsc::UnboundedSender<CloneLine>,
) -> Result<Output, String> {
    let mut child = base(parent)
        .args(["clone", "--progress", "--", url, name])
        .spawn()
        .map_err(|error| format!("git could not be started: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.shutdown().await;
    }
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let mut stdout = Vec::new();
    let read_err = async {
        let mut buffer = [0u8; 4096];
        let mut pending = Vec::new();
        let mut kept = Vec::new();
        loop {
            let read = err
                .read(&mut buffer)
                .await
                .map_err(|error| format!("git output could not be read: {error}"))?;
            if read == 0 {
                if !pending.is_empty() {
                    send_line(&lines, &pending, &mut kept);
                }
                return Ok::<String, String>(String::from_utf8_lossy(&kept).into_owned());
            }
            for byte in &buffer[..read] {
                // Git separates a redraw with a bare CR and a finished line with LF.
                if *byte == b'\r' || *byte == b'\n' {
                    send_line(&lines, &pending, &mut kept);
                    pending.clear();
                } else {
                    pending.push(*byte);
                }
            }
        }
    };
    let (stderr, _) = tokio::join!(read_err, read_capped(&mut out, &mut stdout));
    let stderr = stderr?;
    let status = child
        .wait()
        .await
        .map_err(|error| format!("git did not report an exit status: {error}"))?;
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr,
    })
}

fn send_line(lines: &mpsc::UnboundedSender<CloneLine>, pending: &[u8], kept: &mut Vec<u8>) {
    if pending.is_empty() {
        return;
    }
    if kept.len() < MAX_OUTPUT {
        kept.extend_from_slice(pending);
        kept.push(b'\n');
    }
    let _ = lines.send(CloneLine(String::from_utf8_lossy(pending).into_owned()));
}
