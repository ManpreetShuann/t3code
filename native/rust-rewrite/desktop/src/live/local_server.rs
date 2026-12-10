//! Spawn-local mode: the desktop starts its own `t3-native-server
//! --workspace-services` child, as the original desktop app hosts its server.
//!
//! The child gets a client-chosen state directory and a stable loopback port.
//! The port is stable on purpose: the bearer session is stored per origin, and
//! the server's own state directory keeps the session across restarts, so the
//! same port and state directory mean the next start reuses the pairing.
//! Every start also prints a fresh `pairingUrl`, which is what pairs the first
//! run and repairs a revoked one.
//!
//! The child is killed by the PID this process captured at spawn, never by
//! matching a name.

use std::{
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use crate::rpc::Endpoint;

const READY_TIMEOUT: Duration = Duration::from_secs(20);
const PAIRING_GRACE: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug)]
pub(crate) struct LocalServerSpec {
    pub(crate) binary: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) workspace_root: PathBuf,
    pub(crate) listen: SocketAddr,
}

pub(crate) struct LocalServer {
    child: Child,
    endpoint: Endpoint,
    pairing_code: Option<String>,
}

enum Line {
    Listening(SocketAddr),
    Pairing(String),
}

fn classify(line: &str) -> Option<Line> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix("Listening on http://") {
        let address = rest.split_whitespace().next()?;
        return address.parse().ok().map(Line::Listening);
    }
    let (_, code) = line.split_once("/pair#token=")?;
    let code = code.split_whitespace().next()?;
    (!code.is_empty()).then(|| Line::Pairing(code.to_owned()))
}

impl LocalServer {
    pub(crate) fn spawn(spec: &LocalServerSpec) -> Result<Self, String> {
        std::fs::create_dir_all(&spec.state_dir)
            .map_err(|error| format!("Could not create the server state directory: {error}"))?;
        std::fs::create_dir_all(&spec.workspace_root)
            .map_err(|error| format!("Could not create the workspace directory: {error}"))?;
        let mut child = Command::new(&spec.binary)
            .arg("--listen")
            .arg(spec.listen.to_string())
            .arg("--state-dir")
            .arg(&spec.state_dir)
            .arg("--workspace-services")
            .arg(&spec.workspace_root)
            .env_remove("T3_NATIVE_DESKTOP_BOOTSTRAP")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                format!(
                    "Could not start the server at {}: {error}",
                    spec.binary.display()
                )
            })?;
        let (lines, arrivals) = mpsc::channel();
        for stream in [
            child
                .stdout
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let lines = lines.clone();
            thread::spawn(move || {
                // Keep draining after startup so a chatty server never blocks on a full pipe.
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if let Some(parsed) = classify(&line) {
                        let _ = lines.send(parsed);
                    }
                }
            });
        }
        drop(lines);
        let mut server = Self {
            child,
            endpoint: Endpoint::from_address(spec.listen),
            pairing_code: None,
        };
        let mut listening = false;
        let mut wait = READY_TIMEOUT;
        loop {
            match arrivals.recv_timeout(wait) {
                Ok(Line::Listening(address)) => {
                    server.endpoint = Endpoint::from_address(address);
                    listening = true;
                    if server.pairing_code.is_some() {
                        break;
                    }
                    wait = PAIRING_GRACE;
                }
                Ok(Line::Pairing(code)) => {
                    server.pairing_code = Some(code);
                    if listening {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if !listening {
            return Err("The server did not report that it was listening.".into());
        }
        Ok(server)
    }

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The code from this start's `pairingUrl`, when the server printed one.
    pub(crate) fn pairing_code(&self) -> Option<&str> {
        self.pairing_code.as_deref()
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_lines_name_the_address_and_the_pairing_code() {
        assert!(matches!(
            classify("Listening on http://127.0.0.1:43831 (Rust preview, loopback only)"),
            Some(Line::Listening(address)) if address == "127.0.0.1:43831".parse().unwrap()
        ));
        assert!(matches!(
            classify("  pairingUrl: http://127.0.0.1:43831/pair#token=ABCD2345EFGH"),
            Some(Line::Pairing(code)) if code == "ABCD2345EFGH"
        ));
        assert!(classify("something else").is_none());
        assert!(classify("pairingUrl: http://x/pair#token=").is_none());
    }
}
