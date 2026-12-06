//! `cloud.getRelayClientStatus` and `cloud.installRelayClient`, as
//! packages/shared/src/relayClient.ts serves them: the relay client is
//! cloudflared, resolved from `T3CODE_CLOUDFLARED_PATH`, then the managed copy
//! under `<baseDir>/tools/cloudflared`, then older managed copies, then `PATH`.
//! Every candidate is accepted only once `<executable> version` reports
//! `CLOUDFLARED_MIN_VERSION` or newer.
//!
//! The install reports the original's stages, short-circuits on an override or
//! a managed copy already at the pin, refuses an unsupported platform, and
//! downloads the pinned release over `curl`, as this crate has no HTTP client
//! of its own. Its checksum, the `tar` extraction of a `.tgz` asset, the
//! version check of what was downloaded and the atomic activation are the
//! original's.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{process::Command, sync::mpsc};

use super::{Dispatch, host};

pub const CLOUDFLARED_VERSION: &str = "2026.10.4";
const CLOUDFLARED_MIN_VERSION: &str = "2026.10.3";
const PATH_ENV_NAME: &str = "T3CODE_CLOUDFLARED_PATH";
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const INSTALL_VALIDATION_TIMEOUT: Duration = Duration::from_secs(120);
const DOWNLOAD_TIMEOUT_SECONDS: u64 = 600;

struct ReleaseAsset {
    url: &'static str,
    sha256: &'static str,
    /// `tgz` assets hold the executable inside the archive.
    tgz: bool,
}

/// `CLOUDFLARED_RELEASE_ASSETS`, keyed by Node's `platform-arch`.
fn release_asset(platform: &str, arch: &str) -> Option<ReleaseAsset> {
    let asset = match (platform, arch) {
        ("darwin", "arm64") => ReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-darwin-arm64.tgz",
            sha256: "68b6bc4080ac1330234db2a9002d07f98b000537a1bd531a687b660d4160fa7f",
            tgz: true,
        },
        ("darwin", "x64") => ReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-darwin-amd64.tgz",
            sha256: "f11fbef4207d715892331917dafd437f032cf4b7137ed64dea3008338c1c613d",
            tgz: true,
        },
        ("linux", "arm64") => ReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-linux-arm64",
            sha256: "2b7203b4fb0ba28a0c1e12f8855ce2c25f76d266a8d5edafac5540b6812acff6",
            tgz: false,
        },
        ("linux", "x64") => ReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-linux-amd64",
            sha256: "ae5e8add7884b0531d66bbca4570d1de491ff6da51e4ebe7eb160cdf241d9e42",
            tgz: false,
        },
        // Cloudflare publishes no Windows ARM64 build; Windows 11 on ARM runs x64 under emulation.
        ("win32", "x64" | "arm64") => ReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-windows-amd64.exe",
            sha256: "411b16d40c8d872243efeb52c550053d00af0a8a97fbb32e730fb8aba429eaa8",
            tgz: false,
        },
        _ => return None,
    };
    Some(asset)
}

pub enum Status {
    Available {
        executable_path: String,
        /// `override`, `managed` or `path`.
        source: &'static str,
        version: String,
    },
    Missing,
    Unsupported,
}

impl Status {
    pub fn to_wire(&self) -> Value {
        match self {
            Status::Available {
                executable_path,
                source,
                version,
            } => json!({
                "status": "available",
                "executablePath": executable_path,
                "source": source,
                "version": version,
            }),
            Status::Missing => json!({ "status": "missing", "version": CLOUDFLARED_VERSION }),
            Status::Unsupported => json!({
                "status": "unsupported",
                "platform": host::platform(),
                "arch": host::arch(),
                "version": CLOUDFLARED_VERSION,
            }),
        }
    }
}

fn executable_file_name() -> &'static str {
    if host::platform() == "win32" {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

fn managed_root(base_dir: &Path) -> PathBuf {
    base_dir.join("tools").join("cloudflared")
}

fn managed_path_for(base_dir: &Path, version: &str) -> PathBuf {
    managed_root(base_dir)
        .join(version)
        .join(format!("{}-{}", host::platform(), host::arch()))
        .join(executable_file_name())
}

/// `VERSION_PATTERN`: the first `YYYY.M.P` in the output.
fn parse_version(value: &str) -> Option<(u32, u32, u32)> {
    let bytes: Vec<char> = value.chars().collect();
    let is_word = |index: usize| {
        bytes
            .get(index)
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_digit() || (start > 0 && is_word(start - 1)) {
            start += 1;
            continue;
        }
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == '.') {
            end += 1;
        }
        let candidate: String = bytes[start..end].iter().collect();
        let parts: Vec<&str> = candidate.split('.').collect();
        if parts.len() >= 3
            && parts[0].len() == 4
            && (1..=2).contains(&parts[1].len())
            && !parts[2].is_empty()
            && !is_word(end)
        {
            let numbers: Option<Vec<u32>> =
                parts[..3].iter().map(|part| part.parse().ok()).collect();
            if let Some(numbers) = numbers {
                return Some((numbers[0], numbers[1], numbers[2]));
            }
        }
        start = end.max(start + 1);
    }
    None
}

/// `compareCloudflaredVersions`.
fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    parse_version(left)
        .unwrap_or((0, 0, 0))
        .cmp(&parse_version(right).unwrap_or((0, 0, 0)))
}

/// `parseCloudflaredVersionOutput`.
fn parse_version_output(output: &str) -> Option<String> {
    parse_version(output).map(|(year, month, patch)| format!("{year}.{month}.{patch}"))
}

/// `MANAGED_VERSION_PATTERN`: `^\d{4}\.\d{1,2}\.\d+$`.
fn is_managed_version(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    parts.len() == 3
        && parts[0].len() == 4
        && (1..=2).contains(&parts[1].len())
        && !parts[2].is_empty()
        && parts
            .iter()
            .all(|part| part.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata) -> bool {
    true
}

/// `runVersionProbe`: the version the executable reports, or none.
async fn run_version_probe(executable_path: &Path, timeout: Duration) -> Option<String> {
    let mut command = Command::new(executable_path);
    command
        .arg("version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let output = tokio::time::timeout(timeout, command.output()).await.ok()?;
    let output = output.ok()?;
    parse_version_output(&String::from_utf8_lossy(&output.stdout))
}

/// `probeVersion`: nothing for a path that is not an executable file.
async fn probe_version(executable_path: &Path) -> Option<String> {
    let metadata = fs::metadata(executable_path).ok()?;
    if !metadata.is_file() || !is_executable(&metadata) {
        return None;
    }
    run_version_probe(executable_path, VERSION_PROBE_TIMEOUT).await
}

/// `compatibleCandidate`: at or above the minimum, and at the expected version
/// when one is named.
async fn compatible_candidate(
    executable_path: &Path,
    source: &'static str,
    expected_version: Option<&str>,
) -> Option<Status> {
    let version = probe_version(executable_path).await?;
    if compare_versions(&version, CLOUDFLARED_MIN_VERSION) == std::cmp::Ordering::Less {
        return None;
    }
    if expected_version.is_some_and(|expected| expected != version) {
        return None;
    }
    Some(Status::Available {
        executable_path: executable_path.to_string_lossy().into_owned(),
        source,
        version,
    })
}

/// `olderManagedVersions`: managed folders below the pin, newest first. A newer
/// folder may belong to another server, so it is never used or pruned.
fn older_managed_versions(base_dir: &Path) -> Vec<String> {
    let mut versions: Vec<String> = fs::read_dir(managed_root(base_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let managed = is_managed_version(&name)
                && compare_versions(&name, CLOUDFLARED_VERSION) == std::cmp::Ordering::Less
                && entry.file_type().is_ok_and(|kind| kind.is_dir());
            managed.then_some(name)
        })
        .collect();
    versions.sort_by(|left, right| compare_versions(right, left));
    versions
}

fn executable_override() -> Option<String> {
    let value = std::env::var(PATH_ENV_NAME).ok()?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `resolvePathExecutable`: the first compatible `cloudflared` on `PATH`.
async fn resolve_path_executable() -> Option<Status> {
    let path_value = std::env::var("PATH").ok()?;
    if path_value.is_empty() {
        return None;
    }
    let separator = if host::platform() == "win32" {
        ';'
    } else {
        ':'
    };
    for directory in path_value.split(separator) {
        // POSIX shells search the working directory for an empty entry.
        let candidate = if directory.is_empty() {
            std::env::current_dir().ok()?.join(executable_file_name())
        } else {
            Path::new(directory).join(executable_file_name())
        };
        let Ok(metadata) = fs::metadata(&candidate) else {
            continue;
        };
        if !metadata.is_file() || !is_executable(&metadata) {
            continue;
        }
        if let Some(status) = compatible_candidate(&candidate, "path", None).await {
            return Some(status);
        }
    }
    None
}

/// `resolve`.
pub async fn status(base_dir: &Path) -> Status {
    if let Some(path) = executable_override() {
        return match compatible_candidate(Path::new(&path), "override", None).await {
            Some(status) => status,
            None => Status::Missing,
        };
    }
    if let Some(status) = compatible_candidate(
        &managed_path_for(base_dir, CLOUDFLARED_VERSION),
        "managed",
        None,
    )
    .await
    {
        return status;
    }
    for version in older_managed_versions(base_dir) {
        if let Some(status) =
            compatible_candidate(&managed_path_for(base_dir, &version), "managed", None).await
        {
            return status;
        }
    }
    if let Some(status) = resolve_path_executable().await {
        return status;
    }
    if release_asset(host::platform(), host::arch()).is_some() {
        Status::Missing
    } else {
        Status::Unsupported
    }
}

fn install_failed(reason: &str, message: &str) -> Value {
    json!({
        "_tag": "RelayClientInstallFailedError",
        "reason": reason,
        "message": message,
    })
}

fn progress(stage: &str) -> Value {
    json!({ "type": "progress", "stage": stage })
}

/// `installWithProgress`: the stages the original reports, then the installed
/// client. The seam's stream has no failure channel once it has begun, so the
/// install runs to its end before the reply is chosen: the stages it passed
/// through go out as the stream's first chunk, and a refusal is the method's
/// own typed error, as the original's stream fails with it.
pub async fn install(base_dir: &Path) -> Dispatch {
    let mut events = vec![progress("checking")];
    if let Some(path) = executable_override() {
        return match compatible_candidate(Path::new(&path), "override", None).await {
            Some(status) => complete(events, status),
            None => Dispatch::Failure(install_failed(
                "override_missing",
                &format!(
                    "{PATH_ENV_NAME} must point to cloudflared {CLOUDFLARED_MIN_VERSION} or newer."
                ),
            )),
        };
    }
    let managed = managed_path_for(base_dir, CLOUDFLARED_VERSION);
    if let Some(status) = compatible_candidate(&managed, "managed", Some(CLOUDFLARED_VERSION)).await
    {
        return complete(events, status);
    }
    let Some(asset) = release_asset(host::platform(), host::arch()) else {
        return Dispatch::Failure(install_failed(
            "unsupported_platform",
            &format!(
                "T3 Code does not provide a managed relay client binary for {}-{}.",
                host::platform(),
                host::arch()
            ),
        ));
    };
    let directory = managed.parent().unwrap_or(base_dir).to_path_buf();
    if fs::create_dir_all(&directory).is_err() {
        return Dispatch::Failure(install_failed(
            "write_failed",
            "Could not create the relay client tool directory.",
        ));
    }
    // The original takes a directory lock here so two servers never install at
    // once; a staged file with a unique name and an atomic rename is what makes
    // the activation itself safe either way.
    events.push(progress("waiting_for_lock"));
    let staging = match tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&directory)
    {
        Ok(staging) => staging,
        Err(_) => {
            return Dispatch::Failure(install_failed(
                "write_failed",
                "Could not acquire the relay client installation lock.",
            ));
        }
    };
    events.push(progress("downloading"));
    let archive_path = staging.path().join(if asset.tgz {
        "cloudflared.tgz"
    } else {
        executable_file_name()
    });
    if let Err(message) = download(asset.url, &archive_path).await {
        return Dispatch::Failure(install_failed("download_failed", &message));
    }
    events.push(progress("verifying"));
    let Ok(bytes) = fs::read(&archive_path) else {
        return Dispatch::Failure(install_failed(
            "download_failed",
            "Could not read the downloaded relay client binary.",
        ));
    };
    if checksum(&bytes) != asset.sha256 {
        return Dispatch::Failure(install_failed(
            "invalid_checksum",
            "Downloaded relay client checksum did not match the pinned release.",
        ));
    }
    events.push(progress("installing"));
    let executable_path = staging.path().join(executable_file_name());
    if asset.tgz && !extract(&archive_path, staging.path()).await {
        return Dispatch::Failure(install_failed(
            "write_failed",
            "Could not extract the relay client.",
        ));
    }
    #[cfg(unix)]
    if fs::set_permissions(
        &executable_path,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .is_err()
    {
        return Dispatch::Failure(install_failed(
            "write_failed",
            "Could not make the relay client executable.",
        ));
    }
    events.push(progress("validating"));
    // Verify the pin so mislabeled assets cannot cause repeated redownloads.
    let installed = run_version_probe(&executable_path, INSTALL_VALIDATION_TIMEOUT).await;
    if installed.as_deref() != Some(CLOUDFLARED_VERSION) {
        return Dispatch::Failure(install_failed(
            "validation_failed",
            &match installed {
                None => "The downloaded relay client binary did not run.".to_owned(),
                Some(version) => format!(
                    "The downloaded relay client reports version {version}, not {CLOUDFLARED_VERSION}."
                ),
            },
        ));
    }
    events.push(progress("activating"));
    let staged_path = directory.join(format!(
        "{}.{}.tmp",
        executable_file_name(),
        uuid::Uuid::new_v4()
    ));
    if fs::rename(&executable_path, &staged_path).is_err() {
        return Dispatch::Failure(install_failed(
            "write_failed",
            "Could not stage the relay client.",
        ));
    }
    if fs::rename(&staged_path, &managed).is_err() {
        let _ = fs::remove_file(&staged_path);
        return Dispatch::Failure(install_failed(
            "write_failed",
            "Could not activate the relay client.",
        ));
    }
    complete(
        events,
        Status::Available {
            executable_path: managed.to_string_lossy().into_owned(),
            source: "managed",
            version: CLOUDFLARED_VERSION.to_owned(),
        },
    )
}

fn complete(mut events: Vec<Value>, status: Status) -> Dispatch {
    events.push(json!({ "type": "complete", "status": status.to_wire() }));
    // The stream ends with the completion, so it has no later batches.
    let (_sender, updates) = mpsc::channel::<Vec<Value>>(1);
    Dispatch::Stream {
        initial: events,
        updates,
    }
}

fn checksum(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// The crate has no HTTP client, so the pinned release is fetched with `curl`,
/// which the original's own environment already requires elsewhere.
async fn download(url: &str, target: &Path) -> Result<(), String> {
    let mut command = Command::new("curl");
    command
        .arg("--silent")
        .arg("--show-error")
        .arg("--fail")
        .arg("--location")
        .arg("--max-time")
        .arg(DOWNLOAD_TIMEOUT_SECONDS.to_string())
        .arg("--output")
        .arg(target)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match command.status().await {
        Ok(status) if status.success() => Ok(()),
        _ => Err("Could not download the relay client.".to_owned()),
    }
}

async fn extract(archive: &Path, directory: &Path) -> bool {
    Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}
