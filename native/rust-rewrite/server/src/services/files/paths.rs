//! Path resolution shared by every files method, and the one place that
//! decides which host paths this server may touch.

use std::{
    env, fs, io,
    path::{Component, MAIN_SEPARATOR, Path, PathBuf},
};

use super::super::ServiceContext;
use super::wire::EntriesFailure;

/// The host paths a request may reach: the workspace root (as named and as
/// resolved), minus the server's state folder. The original grants the whole
/// OS account to `filesystem:read`; widening `allows` restores that.
#[derive(Clone)]
pub struct Access {
    base: PathBuf,
    roots: Vec<PathBuf>,
    denied: Vec<PathBuf>,
    home: Option<PathBuf>,
}

impl Access {
    pub fn new(ctx: &ServiceContext) -> Self {
        let base = normalize(&absolute(&ctx.workspace_root));
        let mut roots = vec![base.clone()];
        if let Ok(real) = fs::canonicalize(&base) {
            roots.push(real);
        }
        // A filesystem root grants nothing, as with the original's known workspaces.
        roots.retain(|root| root.parent().is_some());
        let mut denied = vec![normalize(&absolute(&ctx.state_dir))];
        if let Ok(real) = fs::canonicalize(&ctx.state_dir) {
            denied.push(real);
        }
        Self {
            base,
            roots,
            denied,
            home: env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(PathBuf::from),
        }
    }

    /// Takes an absolute, normalized path; checks it as named, so callers also
    /// check the resolved path before reading through links.
    pub fn allows(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
            && !self.denied.iter().any(|denied| path.starts_with(denied))
    }

    /// `path.resolve(expandHomePath(value))`, with relative paths taken from the
    /// workspace root where the original uses the server's own cwd.
    pub fn resolve(&self, value: &str) -> PathBuf {
        normalize(&self.base.join(self.expand_home(value)))
    }

    pub fn expand_home(&self, value: &str) -> PathBuf {
        match (&self.home, value) {
            (Some(home), "~") => home.clone(),
            (Some(home), _) if value.starts_with("~/") || value.starts_with("~\\") => {
                home.join(&value[2..])
            }
            _ => PathBuf::from(value),
        }
    }

    /// `WorkspacePaths.normalizeWorkspaceRoot`, refusing roots this server does not serve.
    pub fn workspace_root(&self, cwd: &str) -> Result<PathBuf, EntriesFailure> {
        let normalized = self.resolve(cwd);
        let shown = display(&normalized);
        let not_found = || EntriesFailure::RootNotFound {
            normalized: shown.clone(),
        };
        if !self.allows(&normalized) {
            return Err(not_found());
        }
        match fs::metadata(&normalized) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(EntriesFailure::RootNotDirectory { normalized: shown }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(not_found()),
            Err(error) => {
                return Err(EntriesFailure::RootStatFailed {
                    normalized: shown,
                    cause: error.to_string(),
                });
            }
        }
        match fs::canonicalize(&normalized) {
            Ok(real) if self.allows(&real) => Ok(normalized),
            _ => Err(not_found()),
        }
    }
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().unwrap_or_default().join(path)
    }
}

/// Lexical `path.resolve`: drops `.`, folds `..`, keeps symlinks unresolved.
pub fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(name) => normalized.push(name),
        }
    }
    normalized
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `path.relative(root, path)` joined with `/`, for a path known to be inside `root`.
pub fn relative_slash(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    Some(relative.to_string_lossy().replace(MAIN_SEPARATOR, "/"))
}

/// `WorkspacePaths.resolveRelativePathWithinRoot`: `None` for absolute paths,
/// the root itself, or anything `..` takes outside.
pub fn resolve_within(root: &Path, relative_path: &str) -> Option<(PathBuf, String)> {
    if Path::new(relative_path).is_absolute() {
        return None;
    }
    let absolute = normalize(&root.join(relative_path));
    let relative = relative_slash(root, &absolute)?;
    (!relative.is_empty()).then_some((absolute, relative))
}

/// NTFS reaches `.git` through trailing dots and spaces, stream suffixes and `GIT~1`.
pub fn is_git_metadata_name(segment: &str) -> bool {
    let name = segment.split(':').next().unwrap_or_default();
    let name = name.trim_end_matches(['.', ' ']).to_uppercase();
    name == ".GIT" || name == "GIT~1"
}

pub fn is_not_found(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// `isNetworkPath`: two leading separators name a UNC or device path.
pub fn is_network_path(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('/' | '\\'), Some('/' | '\\'))
    )
}

pub fn is_windows_absolute_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with("\\\\")
        || (bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes.get(2), None | Some(b'/' | b'\\')))
}

pub fn is_explicit_relative_path(value: &str) -> bool {
    value == "."
        || value == ".."
        || ["./", "../", ".\\", "..\\"]
            .iter()
            .any(|prefix| value.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_within_rejects_the_root_and_escapes() {
        let root = Path::new("/ws/project");
        assert_eq!(
            resolve_within(root, "src/../lib/a.ts"),
            Some((PathBuf::from("/ws/project/lib/a.ts"), "lib/a.ts".into()))
        );
        for escape in [
            "../other/a.ts",
            ".",
            "src/..",
            "/ws/project/a.ts",
            "a/../../x",
        ] {
            assert_eq!(resolve_within(root, escape), None, "{escape}");
        }
        assert_eq!(
            resolve_within(root, "a/../../project/b.ts").map(|(_, relative)| relative),
            Some("b.ts".into())
        );
    }

    #[test]
    fn git_metadata_names_include_ntfs_aliases() {
        for name in [
            ".git",
            ".GIT",
            ".git.",
            ".git ",
            ".git:stream",
            "git~1",
            "GIT~1",
        ] {
            assert!(is_git_metadata_name(name), "{name}");
        }
        for name in [".github", "git", ".gitignore", ".git2"] {
            assert!(!is_git_metadata_name(name), "{name}");
        }
    }

    #[test]
    fn windows_and_relative_path_shapes() {
        assert!(is_windows_absolute_path("C:\\Users"));
        assert!(is_windows_absolute_path("c:"));
        assert!(is_windows_absolute_path("\\\\server\\share"));
        assert!(!is_windows_absolute_path("/home/user"));
        assert!(!is_windows_absolute_path("c:folder"));
        assert!(is_explicit_relative_path("../a"));
        assert!(!is_explicit_relative_path(".github"));
        assert!(is_network_path("//host/share"));
        assert!(!is_network_path("/host"));
    }
}
