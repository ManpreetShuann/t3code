//! `AcpRegistryCatalog.uninstallManagedBinary` from the pinned
//! packages/provider-acp-registry/src/server/AcpRegistrySupport.ts. Managed
//! binaries live under `<baseDir>/tools/<agentId>/<version>/<platform>`.
//! `prepare` is not ported, so no prepared-binary reservation exists here.

use std::{fs, io, path::Path};

use serde_json::{Map, Value, json};

use super::{Dispatch, acp_error, settings_store};

pub fn uninstall(state_dir: &Path, agent_id: &str) -> Dispatch {
    let Ok(loaded) = settings_store::load(state_dir) else {
        return acp_error(
            "install_failed",
            "Could not read provider settings while checking managed ACP binary references."
                .to_owned(),
        );
    };
    if is_referenced(&loaded.settings, agent_id) {
        return removed(agent_id, false);
    }
    let base_dir = state_dir.parent().unwrap_or(state_dir);
    let agent_root = base_dir.join("tools").join(agent_id);
    match agent_root.try_exists() {
        Err(_) => acp_error(
            "install_failed",
            format!(
                "Could not inspect the managed binary cache for ACP Registry agent {agent_id}."
            ),
        ),
        Ok(false) => removed(agent_id, false),
        Ok(true) => match remove_platform_binaries(&agent_root) {
            Ok(any) => removed(agent_id, any),
            Err(_) => acp_error(
                "install_failed",
                format!("Could not remove managed binaries for ACP Registry agent {agent_id}."),
            ),
        },
    }
}

fn removed(agent_id: &str, removed: bool) -> Dispatch {
    Dispatch::Success(json!({ "agentId": agent_id, "removed": removed }))
}

/// A saved registry instance that names this agent keeps its binary.
fn is_referenced(settings: &Map<String, Value>, agent_id: &str) -> bool {
    let Some(instances) = settings.get("providerInstances").and_then(Value::as_object) else {
        return false;
    };
    instances.values().any(|instance| {
        if instance.get("driver").and_then(Value::as_str) != Some("acpRegistry") {
            return false;
        }
        let Some(config) = instance.get("config").and_then(Value::as_object) else {
            return false;
        };
        config.get("source").and_then(Value::as_str) != Some("local")
            && config
                .get("agentId")
                .and_then(Value::as_str)
                .is_some_and(|id| id.trim_matches(super::decode::is_js_space) == agent_id)
    })
}

/// `/^(darwin|linux|windows)-(aarch64|x86_64)(-musl)?$/u`.
fn is_platform_entry(name: &str) -> bool {
    let rest = ["darwin-", "linux-", "windows-"]
        .iter()
        .find_map(|os| name.strip_prefix(os));
    let rest = rest.and_then(|rest| {
        ["aarch64", "x86_64"]
            .iter()
            .find_map(|arch| rest.strip_prefix(arch))
    });
    matches!(rest, Some("" | "-musl"))
}

fn entries(directory: &Path) -> io::Result<Vec<String>> {
    fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// `fileSystem.remove(path, { recursive: true, force: true })`.
fn remove_forced(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

fn remove_platform_binaries(agent_root: &Path) -> io::Result<bool> {
    let mut removed = false;
    for version in entries(agent_root)? {
        let version_root = agent_root.join(version);
        for entry in entries(&version_root)? {
            if !is_platform_entry(&entry) {
                continue;
            }
            remove_forced(&version_root.join(entry))?;
            removed = true;
        }
        if entries(&version_root)?.is_empty() {
            fs::remove_dir_all(&version_root)?;
        }
    }
    if entries(agent_root)?.is_empty() {
        fs::remove_dir_all(agent_root)?;
    }
    Ok(removed)
}
