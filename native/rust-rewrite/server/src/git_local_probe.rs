//! A real Git status read against a repository created from fixed, generated
//! files. No workspace path or executable can be supplied by a caller. This
//! does not establish a sandbox for running Git against arbitrary repositories.

use serde::Serialize;
use std::fmt;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct GeneratedGitStatus {
    pub branch: String,
    pub entries: Vec<GeneratedStatusEntry>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct GeneratedStatusEntry {
    pub path: String,
    pub kind: GeneratedEntryKind,
    pub index: Option<char>,
    pub worktree: Option<char>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GeneratedEntryKind {
    Tracked,
    Untracked,
    Renamed,
    Unmerged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GitProbeError {
    Unavailable,
    Fixture,
    OutputLimit,
    Timeout,
    CommandFailed,
    InvalidStatus,
}

impl fmt::Display for GitProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "The generated Git preview is unavailable on this host.",
            Self::Fixture => "Could not prepare the generated Git preview.",
            Self::OutputLimit => "Generated Git output exceeded its limit.",
            Self::Timeout => "The generated Git preview timed out.",
            Self::CommandFailed => "The Git command for the generated preview failed.",
            Self::InvalidStatus => "The generated Git output did not match the status format.",
        })
    }
}

impl std::error::Error for GitProbeError {}

/// Run built-in Git commands on an isolated, disposable application-generated
/// repository. Results never include its absolute path or process diagnostics.
pub async fn generated_status() -> Result<GeneratedGitStatus, GitProbeError> {
    #[cfg(target_os = "linux")]
    {
        linux::generated_status().await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(GitProbeError::Unavailable)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        fs,
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        process::Stdio,
        time::Duration,
    };

    use tokio::{io::AsyncReadExt as _, process::Command, time::timeout};

    use super::{GeneratedEntryKind, GeneratedGitStatus, GeneratedStatusEntry, GitProbeError};
    use crate::git_status::{EntryKind, parse_porcelain_v2};

    const GIT: &str = "/usr/bin/git";
    const MAX_OUTPUT: usize = 64 * 1024;
    const STEP_TIME: Duration = Duration::from_secs(2);
    const TOTAL_TIME: Duration = Duration::from_secs(5);
    const REAP_TIME: Duration = Duration::from_millis(250);
    const TRACKED: &str = "unstaged.txt";
    const STAGED: &str = "staged.txt";
    const UNTRACKED: &str = "untracked notes.txt";

    enum Operation {
        Init,
        AddBaseline,
        CommitBaseline,
        AddStaged,
        Status,
    }

    impl Operation {
        const fn args(&self) -> &[&str] {
            match self {
                Self::Init => &[
                    "init",
                    "--quiet",
                    "--template=",
                    "--initial-branch=main",
                    "--object-format=sha1",
                ],
                Self::AddBaseline => &["add", "--", TRACKED],
                Self::CommitBaseline => &[
                    "commit",
                    "--quiet",
                    "--no-verify",
                    "--no-gpg-sign",
                    "--message=Generated baseline",
                ],
                Self::AddStaged => &["add", "--", STAGED],
                Self::Status => &[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "-z",
                    "--ignore-submodules=all",
                    "--no-ahead-behind",
                    "--no-renames",
                    "--untracked-files=all",
                ],
            }
        }
    }

    struct Fixture {
        _root: tempfile::TempDir,
        repository: PathBuf,
        private: PathBuf,
    }

    impl Fixture {
        fn new() -> Result<Self, GitProbeError> {
            // No PATH lookup, aliases, user tooling, or macOS installation shims.
            let binary = fs::symlink_metadata(GIT).map_err(|_| GitProbeError::Unavailable)?;
            if !binary.is_file()
                || binary.permissions().mode() & 0o022 != 0
                || binary.permissions().mode() & 0o111 == 0
            {
                return Err(GitProbeError::Unavailable);
            }
            let root = tempfile::Builder::new()
                .prefix("t3-generated-git-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")
                .map_err(|_| GitProbeError::Fixture)?;
            let repository = root.path().join("repo");
            let private = root.path().join("private");
            fs::create_dir(&repository).map_err(|_| GitProbeError::Fixture)?;
            fs::create_dir(&private).map_err(|_| GitProbeError::Fixture)?;
            Ok(Self {
                _root: root,
                repository,
                private,
            })
        }

        fn command(&self, operation: Operation) -> Command {
            let mut command = Command::new(GIT);
            command
                .current_dir(&self.repository)
                .env_clear()
                .env("HOME", &self.private)
                .env("XDG_CONFIG_HOME", &self.private)
                .env("TMPDIR", &self.private)
                .env("LC_ALL", "C")
                .env("TZ", "UTC")
                .env("PATH", &self.private)
                .env("GIT_EXEC_PATH", &self.private)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ATTR_NOSYSTEM", "1")
                .env("GIT_LITERAL_PATHSPECS", "1")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_ALLOW_PROTOCOL", "")
                .env("GIT_PROTOCOL_FROM_USER", "0")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_DIR", self.repository.join(".git"))
                .env("GIT_WORK_TREE", &self.repository)
                .env("GIT_AUTHOR_NAME", "T3 generated fixture")
                .env("GIT_AUTHOR_EMAIL", "t3-fixture@example.invalid")
                .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
                .env("GIT_COMMITTER_NAME", "T3 generated fixture")
                .env("GIT_COMMITTER_EMAIL", "t3-fixture@example.invalid")
                .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
                .arg("--no-pager")
                // The empty generated directory is outside Git's worktree,
                // so it cannot contain a working-tree hook or helper.
                .arg("-c")
                .arg(hooks_path(&self.private))
                .args([
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "core.untrackedCache=false",
                    "-c",
                    "core.excludesFile=/dev/null",
                    "-c",
                    "core.attributesFile=/dev/null",
                    "-c",
                    "credential.helper=",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "maintenance.auto=false",
                    "-c",
                    "gc.auto=0",
                ])
                .args(operation.args())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            command
        }

        async fn git(&self, operation: Operation) -> Result<Vec<u8>, GitProbeError> {
            let mut child = self
                .command(operation)
                .spawn()
                .map_err(|_| GitProbeError::CommandFailed)?;
            let Some(stdout) = child.stdout.take() else {
                return Err(GitProbeError::CommandFailed);
            };
            let mut reader = stdout.take((MAX_OUTPUT + 1) as u64);
            let collected = timeout(STEP_TIME, async {
                let mut out = Vec::new();
                reader
                    .read_to_end(&mut out)
                    .await
                    .map_err(|_| GitProbeError::CommandFailed)?;
                if out.len() > MAX_OUTPUT {
                    return Err(GitProbeError::OutputLimit);
                }
                let status = child
                    .wait()
                    .await
                    .map_err(|_| GitProbeError::CommandFailed)?;
                if !status.success() {
                    return Err(GitProbeError::CommandFailed);
                }
                Ok(out)
            })
            .await
            .unwrap_or(Err(GitProbeError::Timeout));
            drop(reader);
            if collected.is_err() {
                // The exact built-ins do not spawn external helpers. Kill
                // and reap the direct child even on pipe or budget failures.
                let _ = timeout(REAP_TIME, child.kill()).await;
            }
            collected
        }

        async fn read_status(&self) -> Result<GeneratedGitStatus, GitProbeError> {
            self.git(Operation::Init).await?;
            fs::write(self.repository.join(TRACKED), b"baseline\n")
                .map_err(|_| GitProbeError::Fixture)?;
            self.git(Operation::AddBaseline).await?;
            self.git(Operation::CommitBaseline).await?;
            fs::write(self.repository.join(TRACKED), b"updated in worktree\n")
                .map_err(|_| GitProbeError::Fixture)?;
            fs::write(self.repository.join(STAGED), b"staged addition\n")
                .map_err(|_| GitProbeError::Fixture)?;
            self.git(Operation::AddStaged).await?;
            fs::write(self.repository.join(UNTRACKED), b"untracked content\n")
                .map_err(|_| GitProbeError::Fixture)?;
            let out = self.git(Operation::Status).await?;
            decode(&out)
        }
    }

    fn hooks_path(empty_dir: &Path) -> std::ffi::OsString {
        let mut option = std::ffi::OsString::from("core.hooksPath=");
        option.push(empty_dir);
        option
    }

    fn decode(raw: &[u8]) -> Result<GeneratedGitStatus, GitProbeError> {
        let status = parse_porcelain_v2(raw).map_err(|_| GitProbeError::InvalidStatus)?;
        let branch = status
            .ref_name
            .and_then(|value| std::str::from_utf8(value).ok())
            .filter(|value| !value.is_empty())
            .ok_or(GitProbeError::InvalidStatus)?
            .to_owned();
        let entries = status
            .entries
            .iter()
            .filter(|row| row.kind != EntryKind::Ignored)
            .map(|row| {
                let path = std::str::from_utf8(row.path)
                    .map_err(|_| GitProbeError::InvalidStatus)?
                    .to_owned();
                let kind = match row.kind {
                    EntryKind::Ordinary => GeneratedEntryKind::Tracked,
                    EntryKind::Untracked => GeneratedEntryKind::Untracked,
                    EntryKind::RenameOrCopy => GeneratedEntryKind::Renamed,
                    EntryKind::Unmerged => GeneratedEntryKind::Unmerged,
                    EntryKind::Ignored => return Err(GitProbeError::InvalidStatus),
                };
                Ok(GeneratedStatusEntry {
                    path,
                    kind,
                    index: row.index,
                    worktree: row.worktree,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GeneratedGitStatus { branch, entries })
    }

    pub(super) async fn generated_status() -> Result<GeneratedGitStatus, GitProbeError> {
        let fixture = Fixture::new()?;
        timeout(TOTAL_TIME, fixture.read_status())
            .await
            .unwrap_or(Err(GitProbeError::Timeout))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn generated_git_reports_actual_index_worktree_and_untracked_state() {
            if !Path::new(GIT).exists() {
                assert_eq!(generated_status().await, Err(GitProbeError::Unavailable));
                return;
            }
            let status = generated_status().await.unwrap();
            assert_eq!(status.branch, "main");
            assert_eq!(
                status.entries,
                [
                    GeneratedStatusEntry {
                        path: STAGED.into(),
                        kind: GeneratedEntryKind::Tracked,
                        index: Some('A'),
                        worktree: None,
                    },
                    GeneratedStatusEntry {
                        path: TRACKED.into(),
                        kind: GeneratedEntryKind::Tracked,
                        index: None,
                        worktree: Some('M'),
                    },
                    GeneratedStatusEntry {
                        path: UNTRACKED.into(),
                        kind: GeneratedEntryKind::Untracked,
                        index: None,
                        worktree: None,
                    },
                ]
            );
            let public = serde_json::to_string(&status).unwrap();
            assert!(!public.contains("t3-generated-git-"));
            assert!(!public.contains("/tmp/"));
        }

        #[test]
        fn generated_git_uses_absolute_executable_and_no_ambient_config() {
            if !Path::new(GIT).exists() {
                return;
            }
            let fixture = Fixture::new().unwrap();
            assert_eq!(
                fixture
                    ._root
                    .path()
                    .metadata()
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            let command = fixture.command(Operation::Status);
            let command = command.as_std();
            assert_eq!(command.get_program(), GIT);
            let args = command.get_args().collect::<Vec<_>>();
            assert!(args.contains(&std::ffi::OsStr::new("core.fsmonitor=false")));
            assert!(args.contains(&std::ffi::OsStr::new("protocol.allow=never")));
            assert_eq!(
                command.get_current_dir(),
                Some(fixture.repository.as_path())
            );
            let values = command
                .get_envs()
                .collect::<std::collections::HashMap<_, _>>();
            let value = |key: &str| values.get(std::ffi::OsStr::new(key)).copied().flatten();
            assert_eq!(value("HOME"), Some(fixture.private.as_os_str()));
            assert_eq!(value("GIT_EXEC_PATH"), Some(fixture.private.as_os_str()));
            assert_eq!(
                value("GIT_CONFIG_GLOBAL"),
                Some(std::ffi::OsStr::new("/dev/null"))
            );
            assert_eq!(value("GIT_ALLOW_PROTOCOL"), Some(std::ffi::OsStr::new("")));
            assert_eq!(value("SSH_AUTH_SOCK"), None);
        }
    }
}
