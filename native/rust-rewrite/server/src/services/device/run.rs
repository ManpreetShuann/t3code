//! `DeviceHostReady.run` of apps/server/src/device/DeviceHost.ts: a host
//! command and its captured output. The effect has no error channel there, so
//! every failure arrives as a code: 124 for a timeout and 127 for a command
//! that could not be spawned, which is what `LocalDeviceHost.run` maps.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// The default cap of the original's process runner.
const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// `LocalDeviceHost.run`'s default deadline.
const DEFAULT_TIMEOUT_MS: u64 = 20_000;

pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    /// The whole capture, which several of the original's checks search.
    pub fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// How a command reaches a host: in this process for the local host, or
/// wrapped in `ssh` for a configured SSH host.
#[derive(Clone)]
pub enum Transport {
    Local,
    /// The original runs every remote command through one `ssh` invocation.
    Ssh {
        ssh: OsString,
        pre_host_args: Vec<String>,
        target: String,
        port: Option<i64>,
    },
}

/// Everything a host needs to turn a command name into a process.
#[derive(Clone)]
pub struct Runner {
    transport: Transport,
    /// `ANDROID_HOME` and the SDK directories the original prepends to PATH.
    android_sdk_root: Option<PathBuf>,
    extra_env: Vec<(String, String)>,
    working_directory: Option<PathBuf>,
    /// For a remote host: the shell text every remote command is run after,
    /// which puts the host's tools on PATH and moves to the hub's own
    /// directory, so a relative executable resolves as it does for the hub.
    remote_prelude: Option<String>,
}

impl Runner {
    pub fn local() -> Self {
        Self {
            transport: Transport::Local,
            android_sdk_root: None,
            extra_env: Vec::new(),
            working_directory: None,
            remote_prelude: None,
        }
    }

    /// A host reached over `ssh`, which is `ssh.exe` on Windows.
    pub fn ssh(target: &str, port: Option<u16>, pre_host_args: Vec<&str>) -> Self {
        Self {
            transport: Transport::Ssh {
                ssh: OsString::from(if cfg!(target_os = "windows") {
                    "ssh.exe"
                } else {
                    "ssh"
                }),
                pre_host_args: pre_host_args.iter().map(|arg| (*arg).to_owned()).collect(),
                target: target.to_owned(),
                port: port.map(i64::from),
            },
            android_sdk_root: None,
            extra_env: Vec::new(),
            working_directory: None,
            remote_prelude: None,
        }
    }

    /// The shell text a remote command runs after. Ignored by a local runner,
    /// which inherits this server's own environment.
    pub fn with_remote_prelude(mut self, prelude: &str) -> Self {
        self.remote_prelude = Some(prelude.to_owned());
        self
    }

    pub fn with_android_sdk(mut self, root: Option<PathBuf>) -> Self {
        self.android_sdk_root = root;
        self
    }

    pub fn with_env(mut self, name: &str, value: &str) -> Self {
        self.extra_env.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn with_working_directory(mut self, directory: Option<PathBuf>) -> Self {
        self.working_directory = directory;
        self
    }

    /// `deviceHostEnvironment`: with an SDK, `ANDROID_HOME` and its
    /// platform-tools and emulator directories ahead of the inherited PATH.
    pub(super) fn environment(&self) -> HashMap<String, String> {
        let mut env: HashMap<String, String> = HashMap::new();
        if let Some(root) = &self.android_sdk_root {
            env.insert(
                "ANDROID_HOME".to_owned(),
                root.to_string_lossy().into_owned(),
            );
            let inherited = std::env::var("PATH").unwrap_or_default();
            let path = [
                root.join("platform-tools").to_string_lossy().into_owned(),
                root.join("emulator").to_string_lossy().into_owned(),
                inherited,
            ]
            .join(":");
            env.insert("PATH".to_owned(), path);
        }
        for (name, value) in &self.extra_env {
            env.insert(name.clone(), value.clone());
        }
        env
    }

    /// `emulator` is taken from the SDK when one was found, as the original
    /// resolves it; every other command is left to PATH.
    fn resolve(&self, command: &str) -> OsString {
        if command == "emulator"
            && let Some(root) = &self.android_sdk_root
        {
            return root.join("emulator").join("emulator").into_os_string();
        }
        OsString::from(command)
    }

    pub async fn run(&self, command: &str, args: &[&str]) -> Output {
        self.run_with(command, args, &Options::default()).await
    }

    pub async fn run_with(&self, command: &str, args: &[&str], options: &Options) -> Output {
        match &self.transport {
            Transport::Local => {
                let program = self.resolve(command);
                self.spawn(program, args.iter().map(OsString::from).collect(), options)
                    .await
            }
            Transport::Ssh {
                ssh,
                pre_host_args,
                target,
                port,
            } => {
                // One remote shell word per argument, as `quoteRemoteArg` does.
                let remote = std::iter::once(command.to_owned())
                    .chain(args.iter().map(|arg| (*arg).to_owned()))
                    .map(|word| shell_quote(&word))
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut ssh_args: Vec<OsString> = base_ssh_args()
                    .into_iter()
                    .map(OsString::from)
                    .chain(pre_host_args.iter().map(OsString::from))
                    .collect();
                if let Some(port) = port {
                    ssh_args.push("-p".into());
                    ssh_args.push(port.to_string().into());
                }
                ssh_args.push(target.into());
                match &self.remote_prelude {
                    None => ssh_args.push(remote.into()),
                    // One remote shell, so the prelude's exports and its
                    // working directory apply to the command itself.
                    Some(prelude) => {
                        ssh_args.push("sh".into());
                        ssh_args.push("-c".into());
                        ssh_args.push(shell_quote(&format!("{prelude}exec {remote}")).into());
                    }
                }
                self.spawn(ssh.clone(), ssh_args, options).await
            }
        }
    }

    async fn spawn(&self, program: OsString, args: Vec<OsString>, options: &Options) -> Output {
        let mut command = Command::new(&program);
        command
            .args(&args)
            .stdin(if options.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(directory) = &self.working_directory {
            command.current_dir(directory);
        }
        for (name, value) in self.environment() {
            command.env(name, value);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            // The original's runner reports a spawn failure as its string.
            Err(error) => {
                return Output {
                    stdout: String::new(),
                    stderr: error.to_string(),
                    code: 127,
                };
            }
        };
        let mut stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let stdin = child.stdin.take();
        let input = options.stdin.clone();
        let max = options.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
        let collect = async {
            let write = async {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                    // A child that exits early closes its stdin; its status says why.
                    let _ = pipe.write_all(bytes.as_bytes()).await;
                    let _ = pipe.shutdown().await;
                }
            };
            let (out, err, ()) = tokio::join!(
                read_capped(&mut stdout, max),
                read_capped(&mut stderr, max),
                write
            );
            let status = child.wait().await;
            (out, err, status)
        };
        let deadline = Duration::from_millis(options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        let Ok((stdout, stderr, status)) = tokio::time::timeout(deadline, collect).await else {
            // `timeoutBehavior: "timedOutResult"` becomes code 124.
            return Output {
                stdout: String::new(),
                stderr: String::new(),
                code: 124,
            };
        };
        Output {
            stdout,
            stderr,
            code: status
                .ok()
                .and_then(|status| status.code())
                .map_or(127, i64::from),
        }
    }
}

#[derive(Default)]
pub struct Options {
    pub timeout_ms: Option<u64>,
    pub stdin: Option<String>,
    pub max_output_bytes: Option<usize>,
}

impl Options {
    pub fn timeout(ms: u64) -> Self {
        Self {
            timeout_ms: Some(ms),
            ..Self::default()
        }
    }

    pub fn stdin(input: &str) -> Self {
        Self {
            stdin: Some(input.to_owned()),
            ..Self::default()
        }
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(reader: &mut R, max: usize) -> String {
    let mut collected: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if collected.len() < max {
                    let room = max - collected.len();
                    collected.extend_from_slice(&chunk[..read.min(room)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&collected).into_owned()
}

/// `baseSshArgs` of packages/ssh/src/command.ts, with the batch mode
/// `runSshCommand` picks when nothing may prompt. Host key checking is left at
/// the user's own setting, so an unknown or changed key fails closed and is
/// reported rather than accepted.
pub fn base_ssh_args() -> Vec<String> {
    [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        // A host alias's RemoteCommand or RequestTTY must not hijack the
        // session, since T3 always supplies its own remote command.
        "-o",
        "RemoteCommand=none",
        "-o",
        "RequestTTY=no",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect()
}

/// A POSIX shell word, as `quoteRemoteArg` writes one.
pub fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Whether a command is on PATH, as `isCommandAvailable` checks.
pub fn command_available(command: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    path.split(':')
        .filter(|directory| !directory.is_empty())
        .any(|directory| is_executable(&Path::new(directory).join(command)))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_command_reports_code_127() {
        let output = Runner::local().run("t3-device-no-such-command", &[]).await;
        assert_eq!(output.code, 127);
        assert!(!output.stderr.is_empty());
    }

    #[tokio::test]
    async fn a_slow_command_reports_code_124() {
        let output = Runner::local()
            .run_with("sleep", &["5"], &Options::timeout(150))
            .await;
        assert_eq!(output.code, 124);
    }

    #[tokio::test]
    async fn stdin_reaches_the_command() {
        let output = Runner::local()
            .run_with("cat", &[], &Options::stdin("payload"))
            .await;
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, "payload");
    }

    #[test]
    fn shell_words_are_quoted_only_when_they_need_it() {
        assert_eq!(shell_quote("com.example.app"), "com.example.app");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn the_emulator_comes_from_the_sdk_when_one_was_found() {
        let runner = Runner::local().with_android_sdk(Some(PathBuf::from("/sdk")));
        assert_eq!(
            runner.resolve("emulator"),
            OsString::from("/sdk/emulator/emulator")
        );
        assert_eq!(runner.resolve("adb"), OsString::from("adb"));
        assert_eq!(
            Runner::local().resolve("emulator"),
            OsString::from("emulator")
        );
    }
}
