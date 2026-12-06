//! Runs the git CLI for the vcs family the way the pinned `GitVcsDriverCore`
//! `execute` does: argv only (never a shell), a deadline, bounded output, and
//! the original `GitCommandError` with its fixed failure reasons. Stderr is
//! classified but never copied into an error, since it can echo credentials.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Semaphore;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_OUTPUT: usize = 1_000_000;
/// The original runs at most eight Git processes at once.
static PROCESSES: Semaphore = Semaphore::const_new(8);
/// Inherited repository selectors, such as a hook's `GIT_DIR`, would redirect Git away from cwd.
const REPOSITORY_SELECTORS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// The original `GitCommandError`. Boxed, so every `Result` that carries it stays small.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommandError(Box<GitCommandFields>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag", rename = "GitCommandError", rename_all = "camelCase")]
pub struct GitCommandFields {
    pub operation: String,
    pub command: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    pub detail: String,
}

impl std::ops::Deref for GitCommandError {
    type Target = GitCommandFields;

    fn deref(&self) -> &GitCommandFields {
        &self.0
    }
}

impl GitCommandError {
    /// An error raised before or around Git, with no process context.
    pub fn new(operation: &str, command: &str, cwd: &Path, detail: impl Into<String>) -> Self {
        Self(Box::new(GitCommandFields {
            operation: operation.to_owned(),
            command: command.to_owned(),
            cwd: display(cwd),
            argument_count: None,
            exit_code: None,
            stdout_length: None,
            stderr_length: None,
            output_length: None,
            reason: None,
            detail: detail.into(),
        }))
    }

    /// An error for a finished process; the reason comes from Git's own diagnostics only.
    pub fn exited(operation: &str, cwd: &Path, argc: usize, out: &Output, detail: &str) -> Self {
        let mut error = Self::new(operation, "git", cwd, detail);
        error.0.argument_count = Some(argc);
        error.0.exit_code = out.code;
        error.0.stdout_length = Some(out.stdout.len());
        error.0.stderr_length = Some(out.stderr.len());
        error.0.reason = classify_failure(&out.stderr);
        error
    }

    pub fn with_argument_count(mut self, count: usize) -> Self {
        self.0.argument_count = Some(count);
        self
    }

    pub fn with_exit_code(mut self, code: Option<i32>) -> Self {
        self.0.exit_code = code;
        self
    }

    pub fn with_output_length(mut self, length: usize) -> Self {
        self.0.output_length = Some(length);
        self
    }

    pub fn without_reason(mut self) -> Self {
        self.0.reason = None;
        self
    }
}

impl From<GitCommandError> for Value {
    fn from(error: GitCommandError) -> Self {
        serde_json::to_value(&*error.0).expect("plain struct serializes")
    }
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFailure {
    Spawn,
    Timeout(Duration),
    Wait,
    OutputLimit { max: usize, observed: usize },
}

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub truncated: bool,
    pub stderr_truncated: bool,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Stdout with Git's single trailing newline removed and ASCII whitespace trimmed.
    pub fn trimmed(&self) -> String {
        trim_ascii(&self.text()).to_owned()
    }
}

pub fn trim_ascii(text: &str) -> &str {
    text.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c))
}

pub struct Git {
    operation: String,
    cwd: PathBuf,
    args: Vec<OsString>,
    timeout: Option<Duration>,
    max_output: usize,
    truncate: bool,
    env: Vec<(&'static str, OsString)>,
    stdin: Option<Vec<u8>>,
    fallback: Option<String>,
}

pub fn git<I, A>(operation: &str, cwd: &Path, args: I) -> Git
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    Git {
        operation: operation.to_owned(),
        cwd: cwd.to_path_buf(),
        args: args.into_iter().map(Into::into).collect(),
        timeout: Some(DEFAULT_TIMEOUT),
        max_output: DEFAULT_MAX_OUTPUT,
        truncate: false,
        env: Vec::new(),
        stdin: None,
        fallback: None,
    }
}

impl Git {
    /// `None` runs without a deadline, as the original does for checkouts and pulls.
    pub fn timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_output(mut self, bytes: usize) -> Self {
        self.max_output = bytes;
        self
    }

    /// Keep the first `max_output` bytes instead of failing past them.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    pub fn env(mut self, key: &'static str, value: impl Into<OsString>) -> Self {
        self.env.push((key, value.into()));
        self
    }

    pub fn stdin(mut self, input: Vec<u8>) -> Self {
        self.stdin = Some(input);
        self
    }

    /// The detail a non-zero exit reports when its reason has no sentence of its own.
    pub fn fallback(mut self, detail: &str) -> Self {
        self.fallback = Some(detail.to_owned());
        self
    }

    pub fn argument_count(&self) -> usize {
        self.args.len()
    }

    fn error(&self, detail: impl Into<String>) -> GitCommandError {
        GitCommandError::new(&self.operation, "git", &self.cwd, detail)
            .with_argument_count(self.args.len())
    }

    /// Runs Git and returns any exit status; only spawn, timeout and output failures are errors.
    pub async fn run(self) -> Result<Output, GitCommandError> {
        self.run_ref().await
    }

    async fn run_ref(&self) -> Result<Output, GitCommandError> {
        self.run_raw().await.map_err(|failure| match failure {
            RunFailure::Spawn => self.error("Failed to spawn Git process."),
            RunFailure::Timeout(_) => self.error("Git command timed out."),
            RunFailure::Wait => self.error("Failed to read Git process exit code."),
            RunFailure::OutputLimit { max, observed } => self
                .error(format!(
                    "Git output exceeded {max} bytes and was truncated."
                ))
                .with_output_length(observed),
        })
    }

    /// `run` for callers that report another error union, such as `vcs.init`'s `VcsError`.
    pub async fn run_raw(&self) -> Result<Output, RunFailure> {
        let _permit = PROCESSES.acquire().await.expect("never closed");
        let mut command = Command::new("git");
        command
            .args(&self.args)
            .current_dir(&self.cwd)
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for name in REPOSITORY_SELECTORS {
            command.env_remove(name);
        }
        command
            // Concurrent status polls must not take index.lock to save refreshed indexes.
            .env("GIT_OPTIONAL_LOCKS", "0")
            // English diagnostics without overriding LC_CTYPE, which hooks inherit.
            .env("LANGUAGE", "C")
            // A server has no terminal; a credential prompt would wait until the deadline.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let mut child = command.spawn().map_err(|_| RunFailure::Spawn)?;
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let stdin = child.stdin.take();
        let input = self.stdin.clone();
        let max = self.max_output;
        let collect = async {
            let write = async {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                    // A child that exits early closes its stdin; its exit status reports why.
                    let _ = pipe.write_all(&bytes).await;
                }
            };
            let (out, err, ()) =
                tokio::join!(read_capped(stdout, max), read_capped(stderr, max), write);
            let status = child.wait().await;
            (out, err, status)
        };
        let ((stdout, stdout_seen), (stderr, stderr_seen), status) = match self.timeout {
            None => collect.await,
            // Dropping the child on timeout kills it (`kill_on_drop`).
            Some(limit) => tokio::time::timeout(limit, collect)
                .await
                .map_err(|_| RunFailure::Timeout(limit))?,
        };
        let status = status.map_err(|_| RunFailure::Wait)?;
        if stdout_seen > max && !self.truncate {
            return Err(RunFailure::OutputLimit {
                max,
                observed: stdout_seen,
            });
        }
        Ok(Output {
            code: status.code(),
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            truncated: stdout_seen > max,
            stderr_truncated: stderr_seen > max,
        })
    }

    /// Runs Git and maps a non-zero exit to the original classified `GitCommandError`.
    pub async fn ok(self) -> Result<Output, GitCommandError> {
        let output = self.run_ref().await?;
        if output.success() {
            return Ok(output);
        }
        let reason = classify_failure(&output.stderr);
        let detail = match (&self.fallback, reason.and_then(reason_detail)) {
            (_, Some(sentence)) => sentence.to_owned(),
            (Some(fallback), None) => fallback.clone(),
            (None, None) => "Git command exited with a non-zero status.".to_owned(),
        };
        Err(GitCommandError::exited(
            &self.operation,
            &self.cwd,
            self.args.len(),
            &output,
            &detail,
        ))
    }
}

/// Reads up to `max` bytes and drains the rest so the child never blocks on a full pipe.
async fn read_capped(mut stream: impl AsyncRead + Unpin, max: usize) -> (Vec<u8>, usize) {
    let mut kept = Vec::new();
    let mut seen = 0usize;
    // On the heap: an array here would make every Git future 16 KB larger per stream.
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = max.saturating_sub(kept.len()).min(read);
                kept.extend_from_slice(&chunk[..room]);
                seen = seen.saturating_add(read);
            }
        }
    }
    (kept, seen)
}

/// Reasons the user can act on get a sentence in place of the generic detail.
fn reason_detail(reason: &str) -> Option<&'static str> {
    match reason {
        "push_rejected_by_remote" => Some(
            "The remote rejected the push. Push this branch from a terminal to see the server's message.",
        ),
        "push_rejected_non_fast_forward" => Some(
            "The remote has commits this branch doesn't have. Pull or rebase, then push again.",
        ),
        "config_locked" => Some(
            "Another Git process kept the repository's config locked. Wait for it to finish, then retry.",
        ),
        _ => None,
    }
}

pub fn is_non_repository_stderr(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("not a git repository")
        || lower.contains("gitfile does not point to a valid repository")
}

pub fn is_unborn_head_stderr(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("bad revision 'head'")
        || (lower.contains("unknown revision") && lower.contains("path not in the working tree"))
}

/// `prefix`, then at least one character, then `suffix`, on one line.
fn line_has(line: &str, prefix: &str, suffix: &str) -> bool {
    line.find(prefix).is_some_and(|start| {
        let rest = &line[start + prefix.len()..];
        rest.char_indices()
            .skip(1)
            .any(|(at, _)| rest[at..].starts_with(suffix))
    })
}

fn bang_line(line: &str, marker: &str) -> bool {
    let rest = line.trim_start_matches([' ', '\t']);
    rest.strip_prefix('!').is_some_and(|after| {
        after.starts_with([' ', '\t']) && after.trim_start_matches([' ', '\t']).starts_with(marker)
    })
}

fn ssh_refusal(line: &str) -> bool {
    let lower = line.to_lowercase();
    [
        "permission denied (publickey",
        "permission denied (password",
        "permission denied (keyboard-interactive",
        "permission denied, please try again",
        "host key verification failed",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn auth_refusal(line: &str) -> bool {
    if [
        "authentication failed",
        "could not read username",
        "could not read password",
    ]
    .iter()
    .any(|needle| line.contains(needle))
        || line.contains("permission denied, please try again")
    {
        return true;
    }
    line.match_indices("permission denied (")
        .any(|(at, needle)| {
            let rest = &line[at + needle.len()..];
            rest.find(')').is_some_and(|end| {
                end > 0
                    && rest[..end].split(',').all(|word| {
                        !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                    })
            })
        })
}

/// Port of `classifyGitFailure`: trusts only Git's diagnostic prefixes, since local hooks can
/// print indistinguishable text, and returns a fixed reason instead of any matched text.
pub fn classify_failure(stderr: &str) -> Option<&'static str> {
    let diagnostics: Vec<String> = stderr
        .lines()
        .filter(|line| {
            line.starts_with("fatal:")
                || line.starts_with("error:")
                || bang_line(line, "")
                || (!line.starts_with("remote:") && ssh_refusal(line))
        })
        .map(str::to_lowercase)
        .collect();
    if diagnostics.is_empty() {
        return None;
    }
    let joined = diagnostics.join("\n");
    if is_non_repository_stderr(&joined) {
        return Some("not_a_repository");
    }
    let any = |test: &dyn Fn(&str) -> bool| diagnostics.iter().any(|line| test(line));
    let not_a_commit = any(&|line| {
        line.starts_with("error: ")
            && (line.contains(", not a commit") || line.contains("expected commit type"))
    });
    let checks: [(&'static str, bool); 12] = [
        (
            "tag_would_be_clobbered",
            any(&|l| l.contains("would clobber existing tag")),
        ),
        (
            "branch_checked_out_in_worktree",
            any(&|l| {
                l.contains("is already used by worktree at")
                    || l.contains("is already checked out at")
            }),
        ),
        (
            "branch_already_exists",
            any(&|l| line_has(l, "a branch named ", " already exists")),
        ),
        (
            "ref_name_conflict",
            any(&|l| line_has(l, "'refs/", "' exists; cannot create 'refs/")),
        ),
        (
            "config_locked",
            any(&|l| line_has(l, "could not lock config file ", ": file exists")),
        ),
        ("authentication_failed", any(&auth_refusal)),
        (
            "host_key_unverified",
            any(&|l| l.contains("host key verification failed")),
        ),
        (
            "remote_unreachable",
            any(&|l| {
                l.contains("could not read from remote repository")
                    || l.contains("does not appear to be a git repository")
                    || line_has(l, "repository ", " not found")
            }),
        ),
        (
            "path_already_exists",
            any(&|l| {
                line_has(l, "fatal: '", "' already exists")
                    || line_has(l, "destination path ", " already exists")
            }),
        ),
        (
            "ref_not_found",
            !not_a_commit
                && any(&|l| {
                    l.strip_prefix("fatal: ").is_some_and(|rest| {
                        rest.starts_with("invalid reference: ")
                            || rest.starts_with("not a valid object name")
                            || rest.starts_with("needed a single revision")
                            || rest.starts_with("bad revision ")
                            || (rest.starts_with('\'')
                                && line_has(
                                    rest,
                                    "' is not a commit and a branch '",
                                    "' cannot be created from it",
                                ))
                    })
                }),
        ),
        (
            "push_rejected_by_remote",
            any(&|l| bang_line(l, "[remote rejected]")),
        ),
        (
            "push_rejected_non_fast_forward",
            diagnostics.iter().enumerate().any(|(at, line)| {
                bang_line(line, "[rejected]")
                    && (line.contains("(non-fast-forward)") || line.contains("(fetch first)"))
                    && diagnostics[at + 1..]
                        .iter()
                        .any(|later| later.starts_with("error: failed to push some refs"))
            }),
        ),
    ];
    checks
        .into_iter()
        .find_map(|(reason, matched)| matched.then_some(reason))
}

/// Checkout stderr lists the blocking paths, so only this fixed diagnosis replaces the detail.
pub fn checkout_failure_detail(stderr: &str) -> &'static str {
    if stderr.lines().any(|line| {
        line.starts_with(
            "error: Your local changes to the following files would be overwritten by checkout:",
        )
    }) {
        "Your local changes would be overwritten by switching branches. Commit, stash, or discard them, then switch again."
    } else {
        "git checkout failed"
    }
}

fn is_ref_lock_failure(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.trim().to_lowercase();
        line.starts_with("error: cannot lock ref")
            || line.starts_with("fatal: cannot lock ref")
            || (line.starts_with("fatal: unable to create '")
                || line.starts_with("fatal: unable to create \""))
                && line.contains(".lock")
            || (line.starts_with("error: fetching ref ")
                && (line.ends_with("failed: incorrect old value provided")
                    || line.ends_with("failed: reference already exists")))
    })
}

/// Fetch stderr can carry credentials; only these fixed diagnoses replace the generic detail.
pub fn fetch_failure_detail(stderr: &str) -> Option<&'static str> {
    let lines: Vec<String> = stderr
        .lines()
        .map(|line| line.trim().to_lowercase())
        .collect();
    let any = |test: &dyn Fn(&str) -> bool| lines.iter().any(|line| test(line));
    if any(&|l| {
        l.starts_with("fatal: authentication failed")
            || l.starts_with("fatal: could not read username")
            || l.starts_with("fatal: could not read password")
            || l.split_once(": permission denied (publickey")
                .is_some_and(|(host, _)| !host.contains(' '))
    }) {
        return Some(
            "Git could not authenticate with the remote. Check Git credentials or SSH access on the server, then retry.",
        );
    }
    if any(&|l| {
        let l = l
            .strip_prefix("fatal: ")
            .or_else(|| l.strip_prefix("ssh: "))
            .unwrap_or(l);
        l.starts_with("could not resolve host")
            || (l.starts_with("unable to access ")
                && (l.contains(": could not resolve host") || l.contains(": failed to connect")))
            || (l.starts_with("connect to host ")
                && (l.contains("connection timed out")
                    || l.contains("connection refused")
                    || l.contains("network is unreachable")))
    }) {
        return Some(
            "Git could not reach the remote. Check the server's network connection and remote host, then retry.",
        );
    }
    if any(&|l| {
        l == "remote: repository not found."
            || l == "remote: repository not found"
            || (l.starts_with("fatal: repository ") && l.ends_with(" not found"))
            || (l.starts_with("fatal: ") && l.ends_with(" does not appear to be a git repository"))
    }) {
        return Some(
            "Git could not access the remote repository. Check the remote URL and repository permissions on the server.",
        );
    }
    if is_ref_lock_failure(stderr) {
        return Some(
            "Git could not update a local reference. Another Git operation or a stale lock may be blocking the fetch; check the repository on the server, then retry.",
        );
    }
    if any(&|l| l.starts_with("fatal: bad object refs/")) {
        return Some(
            "Git found a broken local ref. Check the local repository on the server for a damaged or stray ref, then retry.",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_only_diagnostic_lines() {
        let cases = [
            (
                "fatal: not a git repository (or any of the parent directories): .git",
                Some("not_a_repository"),
            ),
            (
                "fatal: a branch named 'feature' already exists",
                Some("branch_already_exists"),
            ),
            (
                "fatal: 'feature' is already used by worktree at '/tmp/x'",
                Some("branch_checked_out_in_worktree"),
            ),
            ("fatal: invalid reference: nope", Some("ref_not_found")),
            (
                "error: cannot lock ref 'refs/heads/a/b': 'refs/heads/a' exists; cannot create 'refs/heads/a/b'",
                Some("ref_name_conflict"),
            ),
            (
                "fatal: '/tmp/wt' already exists",
                Some("path_already_exists"),
            ),
            (
                "fatal: Authentication failed for 'https://example.invalid/'",
                Some("authentication_failed"),
            ),
            (
                "git@host: Permission denied (publickey).",
                Some("authentication_failed"),
            ),
            (
                "fatal: Could not read from remote repository.",
                Some("remote_unreachable"),
            ),
            (
                " ! [remote rejected] main -> main (pre-receive hook declined)",
                Some("push_rejected_by_remote"),
            ),
            (
                " ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to 'x'",
                Some("push_rejected_non_fast_forward"),
            ),
            ("hook: a branch named x already exists", None),
            ("remote: fatal: not a git repository", None),
            ("", None),
        ];
        for (stderr, expected) in cases {
            assert_eq!(classify_failure(stderr), expected, "{stderr}");
        }
    }

    #[test]
    fn not_a_commit_is_not_a_missing_ref() {
        let stderr = "error: object 1234 is a tree, not a commit\nfatal: invalid reference: 1234";
        assert_eq!(classify_failure(stderr), None);
    }

    #[test]
    fn fetch_details_are_fixed_sentences() {
        assert!(
            fetch_failure_detail("fatal: Authentication failed for 'x'")
                .unwrap()
                .contains("authenticate")
        );
        assert!(
            fetch_failure_detail("fatal: 'origin' does not appear to be a git repository")
                .unwrap()
                .contains("access the remote repository")
        );
        assert_eq!(fetch_failure_detail("fatal: something else"), None);
    }
}
