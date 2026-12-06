//! `makeIsWorktreeContainer`: whether a folder only holds a repository's metadata and worktrees.
//!
//! Adding one as a project would give the project a folder with no files of its own, so the
//! original refuses it. Anything this cannot establish answers false, as the original does.

use std::path::Path;
use std::time::Duration;

use super::git;
use super::paths::is_within_root;

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `parseGitfileTarget`: the path a `.git` file points at, or `None` for anything else.
pub fn parse_gitfile_target(contents: &str) -> Option<&str> {
    let target = contents
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\r', '\n']);
    (!target.is_empty()).then_some(target)
}

/// True only when `root` is below `parent` and not `parent` itself.
fn strictly_inside(parent: &Path, child: &Path) -> bool {
    child != parent && is_within_root(child, parent)
}

async fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = git::execute(cwd, args, PROBE_TIMEOUT).await.ok()?;
    output.ok().then_some(output.stdout)
}

pub async fn is_worktree_container(workspace_root: &Path) -> bool {
    // A `.git` directory is an ordinary checkout, so only a gitfile costs any Git process.
    let Ok(gitfile) = std::fs::read_to_string(workspace_root.join(".git")) else {
        return false;
    };
    let Some(target) = parse_gitfile_target(&gitfile) else {
        return false;
    };
    let Ok(root) = std::fs::canonicalize(workspace_root) else {
        return false;
    };
    let Ok(git_dir) = std::fs::canonicalize(super::paths::lexical(&workspace_root.join(target)))
    else {
        return false;
    };
    if !strictly_inside(&root, &git_dir) {
        return false;
    }
    // Initializing Git in a bare container clears core.bare, so it is refused while still bare.
    let Some(bare) = git_stdout(workspace_root, &["rev-parse", "--is-bare-repository"]).await
    else {
        return false;
    };
    if bare.trim() != "true" {
        if git_stdout(
            workspace_root,
            &["rev-parse", "--quiet", "--verify", "HEAD^{commit}"],
        )
        .await
        .is_none()
        {
            return false;
        }
        // A checkout whose tracked files are all deleted keeps its index.
        if git_dir.join("index").exists() {
            return false;
        }
    }
    // Pre-2.36 Git refuses `worktree list -z`; its line output is read as NUL records instead.
    let Some(listed) = git_stdout(workspace_root, &["worktree", "list", "--porcelain", "-z"])
        .await
        .or(
            git_stdout(workspace_root, &["worktree", "list", "--porcelain"])
                .await
                .map(|text| text.replace('\n', "\0")),
        )
    else {
        return false;
    };
    // The first entry is the main worktree, which Git reports as the metadata directory here.
    listed
        .split('\0')
        .filter(|field| !field.is_empty())
        .filter_map(|field| field.strip_prefix("worktree "))
        .skip(1)
        .any(|worktree| {
            std::fs::canonicalize(worktree).is_ok_and(|real| strictly_inside(&root, &real))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_gitdir_line_names_a_target() {
        assert_eq!(parse_gitfile_target("gitdir: .bare\n"), Some(".bare"));
        assert_eq!(parse_gitfile_target("gitdir: "), None);
        assert_eq!(parse_gitfile_target("ref: refs/heads/main"), None);
    }
}
