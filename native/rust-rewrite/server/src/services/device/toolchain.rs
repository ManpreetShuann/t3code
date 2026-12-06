//! apps/server/src/device/DeviceToolchain.ts: the two npm packages device
//! support needs, where they are installed, which versions are present, and
//! the staged install that publishes one atomically.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::run::{Options, Runner};

pub const DEVICE_HUB_PACKAGE: &str = "expo-device-hub";
pub const AGENT_DEVICE_PACKAGE: &str = "agent-device";

/// apps/server/src/device/deviceToolVersions.json, pinned the same way.
const PINNED: &str = include_str!("device-tool-versions.json");

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

pub fn pinned_version(package: &str) -> &'static str {
    static VERSIONS: std::sync::OnceLock<serde_json::Map<String, Value>> =
        std::sync::OnceLock::new();
    let versions = VERSIONS.get_or_init(|| {
        serde_json::from_str(PINNED).expect("the pinned tool versions are valid JSON")
    });
    // The pins are compiled in, so a missing one is a build mistake.
    match versions.get(package).and_then(Value::as_str) {
        Some(version) => Box::leak(version.to_owned().into_boxed_str()),
        None => panic!("no pinned version for {package}"),
    }
}

pub fn device_hub_version() -> &'static str {
    pinned_version(DEVICE_HUB_PACKAGE)
}

pub fn agent_device_version() -> &'static str {
    pinned_version(AGENT_DEVICE_PACKAGE)
}

/// The entry file within a package, relative to its own directory.
fn entry_parts(package: &str) -> &'static [&'static str] {
    if package == DEVICE_HUB_PACKAGE {
        &["dist", "server", "cli.mjs"]
    } else {
        &["bin", "agent-device.mjs"]
    }
}

pub struct ToolPaths {
    pub install_dir: PathBuf,
    pub entry_path: PathBuf,
    pub sentinel_path: PathBuf,
}

pub fn tool_paths(base_dir: &Path, package: &str, version: &str) -> ToolPaths {
    let install_dir = base_dir.join("tools").join(package).join(version);
    let mut entry_path = install_dir.join("node_modules").join(package);
    for part in entry_parts(package) {
        entry_path = entry_path.join(part);
    }
    ToolPaths {
        sentinel_path: install_dir.join(".install-complete"),
        entry_path,
        install_dir,
    }
}

/// `agentDeviceStateDir`.
pub fn agent_device_state_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("device").join("agent-device")
}

/// npm exposes entry files before extraction completes, so the sentinel
/// naming the version is what proves a usable tree.
fn is_installed(paths: &ToolPaths, version: &str) -> bool {
    let sentinel = std::fs::read_to_string(&paths.sentinel_path).ok();
    paths.entry_path.exists() && sentinel.is_some_and(|recorded| recorded.trim() == version)
}

pub fn hub_installed(base_dir: &Path) -> bool {
    let version = device_hub_version();
    is_installed(&tool_paths(base_dir, DEVICE_HUB_PACKAGE, version), version)
}

pub fn agent_device_installed(base_dir: &Path) -> bool {
    let version = agent_device_version();
    is_installed(
        &tool_paths(base_dir, AGENT_DEVICE_PACKAGE, version),
        version,
    )
}

/// `installedAgentDeviceEntry`: the entry of the first installed version
/// among `versions`; never installs.
pub fn installed_agent_device_entry(base_dir: &Path, versions: &[&str]) -> Option<PathBuf> {
    versions.iter().find_map(|version| {
        let paths = tool_paths(base_dir, AGENT_DEVICE_PACKAGE, version);
        is_installed(&paths, version).then_some(paths.entry_path)
    })
}

/// A version directory npm could have written, as the original's filter tests.
fn is_version_directory(name: &str) -> bool {
    let (core, pre) = name
        .split_once('-')
        .map_or((name, None), |(core, pre)| (core, Some(pre)));
    let numeric = core.split('.').collect::<Vec<_>>();
    let shaped = numeric.len() == 3
        && numeric
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let pre_ok = pre.is_none_or(|pre| {
        !pre.is_empty()
            && pre
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    });
    shaped && pre_ok
}

/// `deviceToolVersions`: what each tool requires, what is installed, and what
/// is running. `None` when the directory could not be read at all, which the
/// summary reports as `tools` being absent.
pub fn versions(
    base_dir: &Path,
    running_hub: Option<&str>,
    running_agent: Option<&str>,
) -> Option<Value> {
    let inspect = |package: &str, running: Option<&str>| {
        let directory = base_dir.join("tools").join(package);
        let mut installed: Vec<String> = match std::fs::read_dir(&directory) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| is_version_directory(name))
                .filter(|version| is_installed(&tool_paths(base_dir, package, version), version))
                .collect(),
            // A missing directory is no tools, not a failure.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return None,
        };
        installed.sort();
        Some(json!({
            "requiredVersion": pinned_version(package),
            "installedVersions": installed,
            "runningVersion": running,
        }))
    };
    Some(json!({
        "hub": inspect(DEVICE_HUB_PACKAGE, running_hub)?,
        "agent": inspect(AGENT_DEVICE_PACKAGE, running_agent)?,
    }))
}

/// Why an install did not finish, in the shape of
/// `DeviceToolchainInstallError`.
pub struct InstallError {
    pub tool: String,
    pub step: String,
    pub exit_code: Option<i64>,
    pub npm_missing: bool,
}

impl InstallError {
    fn new(tool: &str, step: &str) -> Self {
        Self {
            tool: tool.to_owned(),
            step: step.to_owned(),
            exit_code: None,
            npm_missing: false,
        }
    }

    pub fn message(&self) -> String {
        if self.npm_missing {
            return "Device support needs npm, which is not on the T3 server's PATH. Install npm (it comes with Node.js from nodejs.org), restart T3 Code, then retry."
                .to_owned();
        }
        let suffix = self
            .exit_code
            .map_or_else(String::new, |code| format!(" (exit code {code})"));
        format!(
            "Installing {} failed while {}{suffix}.",
            self.tool, self.step
        )
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "_tag": "DeviceToolchainInstallError",
            "tool": self.tool,
            "step": self.step,
            "message": self.message(),
        });
        if let Some(code) = self.exit_code {
            error["exitCode"] = json!(code);
        }
        if self.npm_missing {
            error["reason"] = json!("npm_not_found");
        }
        error
    }
}

/// `installTool`: a staged `npm install` renamed into place, so a half-written
/// tree is never published. Already-installed is a no-op, as the original's is.
pub async fn ensure(base_dir: &Path, package: &str) -> Result<ToolPaths, InstallError> {
    let version = pinned_version(package);
    let paths = tool_paths(base_dir, package, version);
    if is_installed(&paths, version) {
        return Ok(paths);
    }
    let parent = paths
        .install_dir
        .parent()
        .ok_or_else(|| InstallError::new(package, "preparing the install directory"))?
        .to_path_buf();
    if paths.install_dir.exists() {
        std::fs::remove_dir_all(&paths.install_dir)
            .map_err(|_| InstallError::new(package, "removing an incomplete install"))?;
    }
    std::fs::create_dir_all(&parent)
        .map_err(|_| InstallError::new(package, "preparing the install directory"))?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&parent)
        .map_err(|_| InstallError::new(package, "preparing the install directory"))?;
    let outcome = install_into(staging.path(), package, version).await;
    let staged_entry = {
        let mut entry = staging.path().join("node_modules").join(package);
        for part in entry_parts(package) {
            entry = entry.join(part);
        }
        entry
    };
    outcome?;
    if !staged_entry.exists() {
        return Err(InstallError::new(
            package,
            "verifying the installed entry point",
        ));
    }
    std::fs::write(
        staging.path().join(".install-complete"),
        format!("{version}\n"),
    )
    .map_err(|_| InstallError::new(package, "recording the completed install"))?;
    // The staging directory is renamed, so it must not be removed afterwards.
    let staged = staging.keep();
    if std::fs::rename(&staged, &paths.install_dir).is_err() {
        // Another server may have published the same version first.
        let published = is_installed(&paths, version);
        let _ = std::fs::remove_dir_all(&staged);
        if !published {
            return Err(InstallError::new(package, "publishing the install"));
        }
    }
    Ok(paths)
}

async fn install_into(staging: &Path, package: &str, version: &str) -> Result<(), InstallError> {
    let prefix = staging.to_string_lossy().into_owned();
    let spec = format!("{package}@{version}");
    let args = vec![
        "install",
        "--prefix",
        prefix.as_str(),
        "--no-fund",
        "--no-audit",
        spec.as_str(),
    ];
    let options = Options {
        timeout_ms: Some(INSTALL_TIMEOUT.as_millis() as u64),
        ..Options::default()
    };
    let runner = Runner::local();
    let mut result = runner.run_with("npm", &args, &options).await;
    // The original falls back to pnpm's npm when npm itself cannot be spawned.
    if result.code == 127 {
        let mut fallback = vec!["--package=npm@11", "dlx", "npm"];
        fallback.extend_from_slice(&args);
        result = runner.run_with("pnpm", &fallback, &options).await;
        if result.code == 127 {
            let mut error = InstallError::new(package, "running npm install");
            error.npm_missing = true;
            return Err(error);
        }
    }
    if result.code != 0 {
        let mut error = InstallError::new(package, "running npm install");
        // npm's stderr can carry registry credentials; only the code travels.
        error.exit_code = Some(result.code);
        return Err(error);
    }
    Ok(())
}

/// `deviceToolInstallMessage` of packages/contracts/src/device.ts, which the
/// `installing` phase shows as its detail.
pub fn install_message(name: &str, tool: Option<&Value>) -> String {
    let Some(tool) = tool else {
        return format!("Installing {name}\u{2026}");
    };
    let required = tool
        .get("requiredVersion")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let installed: Vec<&str> = tool
        .get("installedVersions")
        .and_then(Value::as_array)
        .map(|versions| versions.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let running = tool.get("runningVersion").and_then(Value::as_str);
    let previous = running.or_else(|| {
        let mut sorted = installed.clone();
        sorted.sort_by(|left, right| numeric_compare(left, right));
        sorted.last().copied()
    });
    match previous {
        Some(previous) if !installed.contains(&required) => {
            format!("Updating {name} from {previous} to {required}\u{2026}")
        }
        _ => format!("Installing {name} {required}\u{2026}"),
    }
}

/// `localeCompare(…, { numeric: true })`: digit runs compare as numbers.
fn numeric_compare(left: &str, right: &str) -> std::cmp::Ordering {
    let chunks = |value: &str| {
        let mut parts: Vec<(bool, String)> = Vec::new();
        for character in value.chars() {
            let digit = character.is_ascii_digit();
            match parts.last_mut() {
                Some((last_digit, text)) if *last_digit == digit => text.push(character),
                _ => parts.push((digit, character.to_string())),
            }
        }
        parts
    };
    let (left, right) = (chunks(left), chunks(right));
    for (left, right) in left.iter().zip(right.iter()) {
        let ordering = match (left.0, right.0) {
            (true, true) => left
                .1
                .parse::<u128>()
                .unwrap_or(0)
                .cmp(&right.1.parse::<u128>().unwrap_or(0)),
            _ => left.1.cmp(&right.1),
        };
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_versions_match_the_originals_json() {
        assert_eq!(device_hub_version(), "0.26.1");
        assert_eq!(agent_device_version(), "0.21.41");
    }

    #[test]
    fn versions_report_nothing_installed_when_the_directory_is_missing() {
        let root = tempfile::tempdir().expect("a temp dir");
        let reported = versions(root.path(), None, None).expect("a report");
        assert_eq!(reported["hub"]["installedVersions"], json!([]));
        assert_eq!(reported["hub"]["requiredVersion"], json!("0.26.1"));
        assert_eq!(reported["agent"]["runningVersion"], json!(null));
    }

    #[test]
    fn only_a_complete_install_counts() {
        let root = tempfile::tempdir().expect("a temp dir");
        let version = device_hub_version();
        let paths = tool_paths(root.path(), DEVICE_HUB_PACKAGE, version);
        std::fs::create_dir_all(paths.entry_path.parent().unwrap()).unwrap();
        std::fs::write(&paths.entry_path, "").unwrap();
        // The entry alone does not prove the tree.
        assert!(!hub_installed(root.path()));
        std::fs::write(&paths.sentinel_path, format!("{version}\n")).unwrap();
        assert!(hub_installed(root.path()));
        let reported = versions(root.path(), Some(version), None).expect("a report");
        assert_eq!(reported["hub"]["installedVersions"], json!([version]));
        assert_eq!(reported["hub"]["runningVersion"], json!(version));
    }

    #[test]
    fn a_version_directory_is_recognised_like_the_originals_pattern() {
        assert!(is_version_directory("1.2.3"));
        assert!(is_version_directory("1.2.3-beta.1"));
        assert!(!is_version_directory("1.2"));
        assert!(!is_version_directory(".staging-abc"));
        assert!(!is_version_directory("1.2.3-"));
    }

    #[test]
    fn the_install_message_names_an_update_when_a_version_is_already_there() {
        let tool = json!({
            "requiredVersion": "0.26.1",
            "installedVersions": ["0.9.0", "0.10.0"],
            "runningVersion": null,
        });
        assert_eq!(
            install_message("device hub", Some(&tool)),
            "Updating device hub from 0.10.0 to 0.26.1\u{2026}"
        );
        assert_eq!(
            install_message("device hub", None),
            "Installing device hub\u{2026}"
        );
        let current = json!({
            "requiredVersion": "0.26.1",
            "installedVersions": ["0.26.1"],
            "runningVersion": null,
        });
        assert_eq!(
            install_message("device hub", Some(&current)),
            "Installing device hub 0.26.1\u{2026}"
        );
    }

    #[test]
    fn numbers_sort_numerically_not_as_text() {
        assert_eq!(numeric_compare("0.9.0", "0.10.0"), std::cmp::Ordering::Less);
    }

    #[test]
    fn a_missing_npm_is_reported_as_such() {
        let error = InstallError {
            tool: DEVICE_HUB_PACKAGE.to_owned(),
            step: "running npm install".to_owned(),
            exit_code: None,
            npm_missing: true,
        };
        assert!(error.message().contains("Device support needs npm"));
        assert_eq!(error.to_json()["reason"], json!("npm_not_found"));
    }
}
