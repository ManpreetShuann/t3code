//! One-shot ACP transport over an already-started direct child's pipes.
//!
//! This type never launches a command. The caller must establish process and
//! descendant isolation before starting the child, and must configure stdin
//! and stdout as pipes and stderr as null. A tolerated EOF or protocol Close
//! is not proof that the process (or its descendants) has exited.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{Child, ChildStdin, ChildStdout},
    runtime::Handle,
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

const REAP_DEADLINE: Duration = Duration::from_secs(2);

/// Redacted result of waiting for the direct child. No console data, path, PID,
/// exit code, or descendant list is returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectChildExit {
    ExitedSuccessfully,
    ExitedUnsuccessfully,
    TerminationRequested,
}

/// Owns the only ACP pipe pair of this child. Dropping the transport closes its
/// pipes and wakes a separate Tokio reaper, even if the I/O task was aborted.
/// The runtime must remain available for cleanup; this is not a sandbox or
/// a supervisor for descendants.
pub struct OwnedAcpStdio {
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    release: Option<oneshot::Sender<()>>,
    reaper: Option<JoinHandle<io::Result<DirectChildExit>>>,
}

impl OwnedAcpStdio {
    /// Transfers an already-started child to the transport. Call this from a
    /// running Tokio runtime with time enabled. The caller is responsible for
    /// configuring null stderr, which cannot be inferred from an absent pipe.
    pub fn from_child(mut child: Child) -> io::Result<Self> {
        let runtime = match Handle::try_current() {
            Ok(runtime) => runtime,
            Err(_) => {
                let _ = child.start_kill();
                return Err(io::Error::other(
                    "ACP process ownership requires a Tokio runtime.",
                ));
            }
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let has_stderr_pipe = child.stderr.take().is_some();
        let (release, released) = oneshot::channel();
        let reaper = runtime.spawn(reap(child, released));
        // Construct a guard even on error, so rejection still closes pipes
        // and promptly tells the reaper to dispose of the direct child.
        let transport = Self {
            stdin,
            stdout,
            release: Some(release),
            reaper: Some(reaper),
        };
        if transport.stdin.is_none() || transport.stdout.is_none() || has_stderr_pipe {
            return Err(io::Error::other(
                "ACP process requires piped stdin and stdout and no stderr pipe.",
            ));
        }
        Ok(transport)
    }

    /// Close the transport and wait for direct-child disposal. Callers that
    /// only drop the transport do not get a cleanup receipt. A timeout is an
    /// explicit failure to confirm reaping, not a successful cleanup.
    pub async fn close(mut self) -> io::Result<DirectChildExit> {
        self.release_transport();
        self.reaper
            .take()
            .ok_or_else(|| io::Error::other("ACP process cleanup was unavailable."))?
            .await
            .map_err(|_| io::Error::other("ACP process cleanup was unconfirmed."))?
    }

    fn release_transport(&mut self) {
        drop(self.stdin.take());
        drop(self.stdout.take());
        // Dropping the sender signals disposal, even when nobody awaits the
        // JoinHandle. Dropping that handle detaches rather than aborts it.
        drop(self.release.take());
    }
}

impl Drop for OwnedAcpStdio {
    fn drop(&mut self) {
        self.release_transport();
    }
}

impl AsyncRead for OwnedAcpStdio {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut().stdout.as_mut() {
            Some(stdout) => Pin::new(stdout).poll_read(cx, buf),
            None => Poll::Ready(Ok(())),
        }
    }
}

impl AsyncWrite for OwnedAcpStdio {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut().stdin.as_mut() {
            Some(stdin) => Pin::new(stdin).poll_write(cx, buf),
            None => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ACP input is closed.",
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut().stdin.as_mut() {
            Some(stdin) => Pin::new(stdin).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let Some(stdin) = this.stdin.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let result = Pin::new(stdin).poll_shutdown(cx);
        if result.is_ready() {
            // A writable half close gives ACP EOF on stdin, preserves
            // stdout, and is not by itself a request to kill the child.
            drop(this.stdin.take());
        }
        result
    }
}

async fn reap(mut child: Child, released: oneshot::Receiver<()>) -> io::Result<DirectChildExit> {
    tokio::select! {
        biased;
        result = child.wait() => result
            .map(|status| {
                if status.success() {
                    DirectChildExit::ExitedSuccessfully
                } else {
                    DirectChildExit::ExitedUnsuccessfully
                }
            })
            .map_err(|_| io::Error::other("Could not wait for the ACP process.")),
        _ = released => {
            // The child may have exited between the first wait poll and
            // this request, so always wait and never infer exit from kill.
            let _ = child.start_kill();
            timeout(REAP_DEADLINE, child.wait())
                .await
                .map_err(|_| io::Error::new(
                    io::ErrorKind::TimedOut, "ACP process reaping was unconfirmed."
                ))?
                .map(|_| DirectChildExit::TerminationRequested)
                .map_err(|_| io::Error::other("Could not reap the ACP process."))
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Stdio;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        process::Command,
    };

    use super::*;

    fn synthetic_child(script: &str) -> Child {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn input_shutdown_preserves_output_until_the_direct_child_exits() {
        timeout(Duration::from_secs(5), async {
            let mut transport = OwnedAcpStdio::from_child(synthetic_child(
                "IFS= read -r line || exit 1; printf '%s' \"$line\"; IFS= read -r ignored && exit 2; printf ' EOF'",
            ))
            .unwrap();
            transport.write_all(b"synthetic\n").await.unwrap();
            transport.shutdown().await.unwrap();
            let mut output = Vec::new();
            transport.read_to_end(&mut output).await.unwrap();
            assert_eq!(output, b"synthetic EOF");
            // The process can close stdout just before exit; either outcome
            // confirms that the direct child was waited on.
            assert!(matches!(
                transport.close().await.unwrap(),
                DirectChildExit::ExitedSuccessfully | DirectChildExit::TerminationRequested
            ));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_aborted_io_task_wakes_the_independent_direct_child_reaper() {
        timeout(Duration::from_secs(5), async {
            let mut transport = OwnedAcpStdio::from_child(synthetic_child(
                "printf R; while IFS= read -r unused; do :; done",
            ))
            .unwrap();
            let mut ready = [0];
            transport.read_exact(&mut ready).await.unwrap();
            assert_eq!(ready, *b"R");
            let reaper = transport.reaper.take().unwrap();
            let worker = tokio::spawn(async move {
                let _ = transport.read_exact(&mut [0]).await;
            });
            worker.abort();
            assert!(worker.await.unwrap_err().is_cancelled());
            assert!(matches!(
                reaper.await.unwrap().unwrap(),
                DirectChildExit::ExitedSuccessfully | DirectChildExit::TerminationRequested
            ));
        })
        .await
        .unwrap();
    }
}
