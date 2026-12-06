//! `projects.createNew`: claims a folder under `<state_dir>/projects`, scaffolds a repository
//! with a README and an icon, commits it, and registers the project. Ported from
//! `ManagedProjectFolders.createNamedProject`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::git;
use super::paths::display;
use super::store::{self, CreateInput};

const MAX_FOLDER_ATTEMPTS: u32 = 100;
const ICON_BACKGROUNDS: [&str; 15] = [
    "#dc2626", "#ea580c", "#d97706", "#16a34a", "#059669", "#0d9488", "#0891b2", "#0284c7",
    "#2563eb", "#4f46e5", "#7c3aed", "#9333ea", "#c026d3", "#db2777", "#e11d48",
];

/// `foldLatinDiacritics`: accented Latin letters become ASCII; other scripts pass through.
/// The original reaches this through NFKD; the precomposed Latin blocks are tabulated instead,
/// and any combining mark that is already separate is dropped as NFKD's output would be.
pub fn fold_latin_diacritics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\u{300}'..='\u{36f}' => {}
            'À'..='Å' => out.push('A'),
            'Æ' => out.push_str("AE"),
            'Ç' => out.push('C'),
            'È'..='Ë' => out.push('E'),
            'Ì'..='Ï' => out.push('I'),
            'Ð' | 'Ď' | 'Đ' => out.push('D'),
            'Ñ' => out.push('N'),
            'Ò'..='Ö' | 'Ø' => out.push('O'),
            'Ù'..='Ü' => out.push('U'),
            'Ý' => out.push('Y'),
            'Þ' => out.push_str("TH"),
            'ß' => out.push_str("ss"),
            'ẞ' => out.push_str("SS"),
            'à'..='å' => out.push('a'),
            'æ' => out.push_str("ae"),
            'ç' => out.push('c'),
            'è'..='ë' => out.push('e'),
            'ì'..='ï' => out.push('i'),
            'ð' | 'ď' | 'đ' => out.push('d'),
            'ñ' => out.push('n'),
            'ò'..='ö' | 'ø' => out.push('o'),
            'ù'..='ü' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'þ' => out.push_str("th"),
            'Ā' | 'Ă' | 'Ą' => out.push('A'),
            'ā' | 'ă' | 'ą' => out.push('a'),
            'Ć' | 'Ĉ' | 'Ċ' | 'Č' => out.push('C'),
            'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
            'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => out.push('E'),
            'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => out.push('G'),
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
            'Ĥ' | 'Ħ' => out.push('H'),
            'ĥ' | 'ħ' => out.push('h'),
            'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => out.push('I'),
            'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
            'Ĳ' => out.push_str("IJ"),
            'ĳ' => out.push_str("ij"),
            'Ĵ' => out.push('J'),
            'ĵ' => out.push('j'),
            'Ķ' => out.push('K'),
            'ķ' => out.push('k'),
            'ĸ' => out.push('q'),
            'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => out.push('L'),
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => out.push('l'),
            'Ń' | 'Ņ' | 'Ň' | 'Ŋ' => out.push('N'),
            'ń' | 'ņ' | 'ň' | 'ŉ' | 'ŋ' => out.push('n'),
            'Ō' | 'Ŏ' | 'Ő' => out.push('O'),
            'ō' | 'ŏ' | 'ő' => out.push('o'),
            'Œ' => out.push_str("OE"),
            'œ' => out.push_str("oe"),
            'Ŕ' | 'Ŗ' | 'Ř' => out.push('R'),
            'ŕ' | 'ŗ' | 'ř' => out.push('r'),
            'Ś' | 'Ŝ' | 'Ş' | 'Š' => out.push('S'),
            'ś' | 'ŝ' | 'ş' | 'š' | 'ſ' => out.push('s'),
            'Ţ' | 'Ť' | 'Ŧ' => out.push('T'),
            'ţ' | 'ť' | 'ŧ' => out.push('t'),
            'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => out.push('U'),
            'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'Ŵ' => out.push('W'),
            'ŵ' => out.push('w'),
            'Ŷ' | 'Ÿ' => out.push('Y'),
            'ŷ' => out.push('y'),
            'Ź' | 'Ż' | 'Ž' => out.push('Z'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            other => out.push(other),
        }
    }
    out
}

/// Windows refuses these as file names, with or without an extension.
fn is_windows_reserved(slug: &str) -> bool {
    matches!(slug, "con" | "prn" | "aux" | "nul")
        || (slug.len() == 4
            && (slug.starts_with("com") || slug.starts_with("lpt"))
            && matches!(slug.as_bytes()[3], b'1'..=b'9'))
}

/// `newProjectFolderName`.
pub fn new_project_folder_name(name: &str) -> String {
    let folded = fold_latin_diacritics(name).to_lowercase();
    let mut slug = String::new();
    let mut dash = false;
    for ch in folded.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            dash = false;
        } else if !dash {
            slug.push('-');
            dash = true;
        }
    }
    let slug = slug.trim_start_matches('-');
    // `slice(0, 64)` counts UTF-16 units, and every character here is ASCII.
    let slug = slug.get(..64).unwrap_or(slug).trim_end_matches('-');
    if slug.is_empty() {
        return "project".to_owned();
    }
    if is_windows_reserved(slug) {
        return format!("{slug}-project");
    }
    slug.to_owned()
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `namedProjectIconSvg`. `ProjectFaviconResolver` finds `assets/icon.svg` on every clone.
pub fn icon_svg(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let joined: String = words
        .iter()
        .take(2)
        .filter_map(|word| word.chars().next())
        .collect();
    let initials = if joined.is_empty() {
        name.trim()
            .chars()
            .next()
            .map_or_else(|| "?".to_owned(), |first| first.to_string())
    } else {
        joined.to_uppercase()
    };
    let mut hash: u32 = 0;
    for ch in name.chars() {
        hash = hash.wrapping_mul(31).wrapping_add(ch as u32);
    }
    let background = ICON_BACKGROUNDS[hash as usize % ICON_BACKGROUNDS.len()];
    let size = if initials.chars().count() > 1 { 26 } else { 32 };
    format!(
        concat!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\">\n",
            "  <rect width=\"64\" height=\"64\" rx=\"14\" fill=\"{background}\"/>\n",
            "  <text x=\"32\" y=\"32\" dy=\"0.35em\" text-anchor=\"middle\" font-family=\"ui-sans-serif, system-ui, -apple-system, sans-serif\" font-size=\"{size}\" font-weight=\"600\" fill=\"#ffffff\">{initials}</text>\n",
            "</svg>\n"
        ),
        background = background,
        size = size,
        initials = escape_xml(&initials),
    )
}

fn readme(name: &str) -> String {
    format!(
        "<img src=\"assets/icon.svg\" width=\"64\" height=\"64\" alt=\"\">\n\n# {name}\n\nCreated in [T3 Code](https://t3.codes).\n"
    )
}

/// `describeCommitFailure`: the first commit can fail for a reason the user must fix.
fn describe_commit_failure(stderr: &str) -> String {
    let lowered = stderr.to_lowercase();
    if lowered.contains("identity unknown")
        || lowered.contains("tell me who you are")
        || lowered.contains("no name was given")
        || lowered.contains("no email was given")
    {
        return "Git has no name or email on this machine. Set user.name and user.email, then commit."
            .to_owned();
    }
    stderr
        .split('\n')
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or("Git could not make the first commit.")
        .to_owned()
}

/// `claimNamedFolder`: a non-recursive mkdir claims a name atomically; racers move on.
fn claim_named_folder(root: &Path, name: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("Could not create {}: {error}", display(root)))?;
    let folder_name = new_project_folder_name(name);
    for attempt in 1..=MAX_FOLDER_ATTEMPTS {
        let folder = root.join(if attempt == 1 {
            folder_name.clone()
        } else {
            format!("{folder_name}-{attempt}")
        });
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "Failed to create the project folder: {}: {error}",
                    display(&folder)
                ));
            }
        }
    }
    Err(format!("Every folder name for \"{folder_name}\" is taken."))
}

/// `scaffoldRepository`: `Ok(Some(detail))` when the files landed but the commit did not.
async fn scaffold(cwd: &Path, name: &str) -> Result<Option<String>, String> {
    let short = Duration::from_secs(10);
    let missing_git = "Git isn't installed on this machine. Install Git to create a project.";
    let branch = git::execute(cwd, &["config", "--get", "init.defaultBranch"], short)
        .await
        .ok()
        .filter(git::Output::ok)
        .map(|output| output.stdout.trim().to_owned())
        .filter(|branch| !branch.is_empty())
        .unwrap_or_else(|| "main".to_owned());
    let init = git::execute(cwd, &["init", &format!("--initial-branch={branch}")], short)
        .await
        .map_err(|_| missing_git.to_owned())?;
    if !init.ok() {
        return Err("Failed to create the project folder.".to_owned());
    }
    std::fs::write(cwd.join("README.md"), readme(name))
        .map_err(|_| "Failed to create the project folder.".to_owned())?;
    std::fs::create_dir(cwd.join("assets"))
        .map_err(|_| "Failed to create the project folder.".to_owned())?;
    std::fs::write(cwd.join("assets").join("icon.svg"), icon_svg(name))
        .map_err(|_| "Failed to create the project folder.".to_owned())?;
    // Force explicit filenames so global ignore rules cannot drop them, and keep
    // core.safecrlf=true from refusing the LF files under CRLF conversion.
    let added = git::execute(
        cwd,
        &[
            "-c",
            "core.safecrlf=false",
            "add",
            "--force",
            "--",
            "README.md",
            "assets/icon.svg",
        ],
        short,
    )
    .await
    .map_err(|_| "Failed to create the project folder.".to_owned())?;
    if !added.ok() {
        return Err("Failed to create the project folder.".to_owned());
    }
    match git::execute(
        cwd,
        &["commit", "--message", "Initial commit"],
        Duration::from_secs(30),
    )
    .await
    {
        Err(detail) => Ok(Some(detail)),
        Ok(output) if output.ok() => Ok(None),
        Ok(output) => Ok(Some(describe_commit_failure(&output.stderr))),
    }
}

/// Where named projects live: `<base_dir>/projects` in the original, `<state_dir>/projects` here.
pub fn named_projects_root(state_dir: &Path) -> PathBuf {
    state_dir.join("projects")
}

/// `createNamedProject`. The project and its files exist whether or not the commit succeeded.
pub async fn create_named_project(
    state_dir: &Path,
    base: &Path,
    name: &str,
) -> Result<Value, String> {
    let root = named_projects_root(state_dir);
    let workspace_root = claim_named_folder(&root, name)?;
    let remove = || {
        let _ = std::fs::remove_dir_all(&workspace_root);
    };
    let commit_error = match scaffold(&workspace_root, name).await {
        Ok(commit_error) => commit_error,
        Err(detail) => {
            remove();
            return Err(detail);
        }
    };
    let project_id = uuid::Uuid::new_v4().to_string();
    let created = store::create(
        state_dir,
        base,
        &CreateInput {
            command_id: format!("named-project:{project_id}"),
            project_id: project_id.clone(),
            title: name.to_owned(),
            workspace_root: display(&workspace_root),
            create_workspace_root_if_missing: false,
            default_model_selection: None,
            scripts: None,
            tracked_folders: None,
        },
    )
    .await;
    let row = match created {
        Ok(row) => row,
        Err(error) => {
            // Re-check ownership before deleting a rejected creation.
            if store::list(state_dir)
                .await
                .iter()
                .all(|row| row.workspace_root != display(&workspace_root))
            {
                remove();
            }
            let _ = error;
            return Err("Failed to create the project.".to_owned());
        }
    };
    let mut result = json!({
        "projectId": row.project_id,
        "workspaceRoot": row.workspace_root,
    });
    if let Some(detail) = commit_error {
        result["commitError"] = json!(detail);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_fold_accents_and_collapse_separators() {
        assert_eq!(new_project_folder_name("Café  Déjà vu"), "cafe-deja-vu");
        assert_eq!(new_project_folder_name("  ---hi!!!"), "hi");
        assert_eq!(new_project_folder_name("日本語"), "project");
        assert_eq!(new_project_folder_name("con"), "con-project");
        assert_eq!(new_project_folder_name("com9"), "com9-project");
        assert_eq!(new_project_folder_name("com10"), "com10");
        assert_eq!(new_project_folder_name(&"x".repeat(80)).len(), 64);
    }

    #[test]
    fn the_icon_carries_two_escaped_initials() {
        let svg = icon_svg("Alpha <Beta>");
        assert!(svg.contains(">AB<"), "{svg}");
        assert!(svg.contains("font-size=\"26\""), "{svg}");
        assert!(icon_svg("Solo").contains("font-size=\"32\""));
        assert!(icon_svg("&").contains(">&amp;<"));
    }

    #[test]
    fn the_same_name_always_picks_the_same_background() {
        assert_eq!(icon_svg("Repeat"), icon_svg("Repeat"));
    }

    #[test]
    fn commit_failures_name_the_missing_identity() {
        assert_eq!(
            describe_commit_failure("Author identity unknown\n*** Please tell me who you are."),
            "Git has no name or email on this machine. Set user.name and user.email, then commit."
        );
        assert_eq!(describe_commit_failure("one\ntwo\n"), "two");
        assert_eq!(
            describe_commit_failure("   "),
            "Git could not make the first commit."
        );
    }
}
