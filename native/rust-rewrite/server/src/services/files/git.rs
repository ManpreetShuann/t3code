//! Bounded `git` runs, as the original `VcsProcess.run` makes them.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub struct Output {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
}

pub struct Run<'a> {
    pub cwd: &'a Path,
    pub args: &'a [&'a str],
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    /// Git searches for a repository no higher than this folder.
    pub ceiling: Option<PathBuf>,
}

/// Runs git, or `None` when it cannot start, times out or is killed.
/// Output past the cap is cut, and marked.
pub async fn run(request: Run<'_>) -> Option<Output> {
    let mut command = Command::new("git");
    command
        .args(request.args)
        .current_dir(request.cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(if request.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(ceiling) = &request.ceiling {
        command.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    let mut child = command.spawn().ok()?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take()?;
    let input = request.stdin;
    let max = request.max_output_bytes;
    let work = async move {
        let feed = async move {
            if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                // Git may stop reading early; its answer still counts.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let read = async move {
            let mut buffer = Vec::new();
            // On the heap: a 64 KiB array would sit in every caller's future.
            let mut chunk = vec![0u8; 64 * 1024];
            let mut truncated = false;
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let room = max.saturating_sub(buffer.len());
                        buffer.extend_from_slice(&chunk[..read.min(room)]);
                        if read > room {
                            truncated = true;
                            break;
                        }
                    }
                }
            }
            (buffer, truncated)
        };
        let ((), (stdout, truncated)) = tokio::join!(feed, read);
        if truncated {
            // The original stops a run whose output passes the cap.
            let _ = child.start_kill();
        }
        let status = child.wait().await.ok()?;
        Some(Output {
            exit_code: status.code().unwrap_or(if truncated { 0 } else { -1 }),
            stdout,
            stdout_truncated: truncated,
        })
    };
    tokio::time::timeout(request.timeout, work)
        .await
        .ok()
        .flatten()
}

/// Splits NUL-framed output into its non-empty records.
pub fn nul_records(stdout: &[u8]) -> impl Iterator<Item = String> + '_ {
    stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| String::from_utf8_lossy(record).into_owned())
}
