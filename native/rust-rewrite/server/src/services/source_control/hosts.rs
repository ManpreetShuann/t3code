//! What the server knows about a forge host before it asks the forge: the
//! settings a user saved, the feature flags the server started with, and the
//! app sign-in sessions this family keeps.
//!
//! `settings.json` belongs to the settings family, so it is only ever read
//! here. The original stores an app sign-in's session in those same settings
//! (`sourceControlHosts.github.signIns`); writing it from here would race the
//! settings family's own writer, so a session this family saves goes to
//! `<state>/source_control/github-sign-ins.json` instead and both are read.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub const GITHUB: &str = "github";
pub const PUBLIC_GITHUB_HOST: &str = "github.com";
/// `APP_SIGN_IN.appName` of the original's GitHub definition.
pub const APP_NAME: &str = "T3 Code for GitHub";
/// `APP_SIGN_IN.hosts`: the app signs in to github.com alone.
pub const APP_HOSTS: [&str; 1] = [PUBLIC_GITHUB_HOST];

/// One host's entry under `sourceControlHosts.<kind>.hosts`.
#[derive(Debug, Default, Clone)]
pub struct HostChoice {
    pub account: Option<String>,
    pub enabled: Option<bool>,
}

/// `readSourceControlHostSettings` for a host with the credential fields.
#[derive(Debug, Default)]
pub struct HostSettings {
    pub hosts: BTreeMap<String, HostChoice>,
    pub tokens: BTreeMap<String, String>,
    pub sign_ins: BTreeMap<String, String>,
}

impl HostSettings {
    pub fn choice(&self, host: &str) -> Option<&HostChoice> {
        self.hosts.get(&host.trim().to_ascii_lowercase())
    }

    pub fn enabled(&self, host: &str) -> bool {
        self.choice(host).and_then(|choice| choice.enabled) != Some(false)
    }

    pub fn token(&self, host: &str) -> Option<&str> {
        self.tokens
            .get(&host.trim().to_ascii_lowercase())
            .map(String::as_str)
            .filter(|token| !token.trim().is_empty())
    }

    pub fn sign_in(&self, host: &str) -> Option<&str> {
        self.sign_ins
            .get(&host.trim().to_ascii_lowercase())
            .map(String::as_str)
            .filter(|session| !session.trim().is_empty())
    }
}

fn settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join("settings.json")
}

/// Reads the saved settings leniently: an unreadable or invalid file means no
/// saved hosts, exactly as the original's `Effect.orElseSucceed` does.
fn saved(state_dir: &Path) -> Map<String, Value> {
    fs::read_to_string(settings_path(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn string_record(group: &Value, field: &str) -> BTreeMap<String, String> {
    group
        .get(field)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(host, value)| {
            value
                .as_str()
                .map(|text| (host.trim().to_ascii_lowercase(), text.to_owned()))
        })
        .collect()
}

pub fn host_settings(state_dir: &Path, kind: &str) -> HostSettings {
    let settings = saved(state_dir);
    let Some(group) = settings
        .get("sourceControlHosts")
        .and_then(|hosts| hosts.get(kind))
    else {
        return HostSettings::default();
    };
    let hosts = group
        .get("hosts")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(host, entry)| {
            (
                host.trim().to_ascii_lowercase(),
                HostChoice {
                    account: entry
                        .get("account")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|account| !account.is_empty())
                        .map(str::to_owned),
                    enabled: entry.get("enabled").and_then(Value::as_bool),
                },
            )
        })
        .collect();
    HostSettings {
        hosts,
        tokens: string_record(group, "tokens"),
        sign_ins: string_record(group, "signIns"),
    }
}

/// `T3CODE_FEATURE_FLAGS`, one comma-separated list where a bare name is `true`.
pub fn feature_flag(name: &str) -> Option<String> {
    let list = std::env::var("T3CODE_FEATURE_FLAGS").ok()?;
    for entry in list.split(',') {
        let (key, value) = match entry.find('=') {
            Some(at) => (entry[..at].trim(), entry[at + 1..].trim()),
            None => (entry.trim(), "true"),
        };
        if !key.is_empty() && key == name {
            return Some(value.to_owned());
        }
    }
    None
}

/// The app's public client ID; unset turns the app sign-in off.
pub fn github_app_client_id() -> Option<String> {
    feature_flag("github_app_client_id").filter(|id| !id.is_empty())
}

pub fn app_sign_in_enabled() -> bool {
    github_app_client_id().is_some()
}

pub fn is_app_host(host: &str) -> bool {
    app_sign_in_enabled() && APP_HOSTS.contains(&host.trim().to_ascii_lowercase().as_str())
}

/// One saved device-flow session, as the original's `GitHubAppSession`.
#[derive(Debug, Clone)]
pub struct AppSession {
    pub access_token: String,
    pub access_token_expires_at: Option<i64>,
    pub refresh_token: Option<String>,
    pub refresh_token_expires_at: Option<i64>,
}

impl AppSession {
    pub fn to_json(&self) -> Value {
        json!({
            "accessToken": self.access_token,
            "accessTokenExpiresAt": self.access_token_expires_at,
            "refreshToken": self.refresh_token,
            "refreshTokenExpiresAt": self.refresh_token_expires_at,
        })
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let access_token = value.get("accessToken")?.as_str()?.to_owned();
        if access_token.is_empty() {
            return None;
        }
        Some(Self {
            access_token,
            access_token_expires_at: value.get("accessTokenExpiresAt").and_then(Value::as_i64),
            refresh_token: value
                .get("refreshToken")
                .and_then(Value::as_str)
                .map(str::to_owned),
            refresh_token_expires_at: value.get("refreshTokenExpiresAt").and_then(Value::as_i64),
        })
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::from_json(&serde_json::from_str::<Value>(text).ok()?)
    }
}

fn sessions_path(state_dir: &Path) -> PathBuf {
    state_dir
        .join("source_control")
        .join("github-sign-ins.json")
}

fn sessions(state_dir: &Path) -> Map<String, Value> {
    fs::read_to_string(sessions_path(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// The session for `host`: the one a user's settings carry, else this family's.
pub fn app_session(state_dir: &Path, host: &str) -> Option<AppSession> {
    let host = host.trim().to_ascii_lowercase();
    if let Some(session) = host_settings(state_dir, GITHUB)
        .sign_in(&host)
        .and_then(AppSession::parse)
    {
        return Some(session);
    }
    sessions(state_dir)
        .get(&host)
        .and_then(AppSession::from_json)
}

/// Whether a session is stored for `host` at all, which is what discovery reads.
pub fn has_app_session(state_dir: &Path, host: &str) -> bool {
    app_session(state_dir, host).is_some()
}

pub fn write_app_session(
    state_dir: &Path,
    host: &str,
    session: Option<&AppSession>,
) -> std::io::Result<()> {
    let host = host.trim().to_ascii_lowercase();
    let mut stored = sessions(state_dir);
    match session {
        None => {
            stored.remove(&host);
        }
        Some(session) => {
            stored.insert(host, session.to_json());
        }
    }
    let path = sessions_path(state_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_private(&path, &Value::Object(stored).to_string())
}

/// A credential never shares its mode with anything else on disk.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&temporary, path)
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0)
}

/// `GH_TOKEN`/`GITHUB_TOKEN`, in the original's order of precedence.
pub fn environment_token_variable() -> Option<&'static str> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .find(|name| std::env::var(name).is_ok_and(|token| !token.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_host_group_leniently() {
        let directory = tempfile::tempdir().expect("temp dir");
        fs::write(
            settings_path(directory.path()),
            json!({
                "sourceControlHosts": {
                    "github": {
                        "hosts": { "GitHub.com": { "account": " octocat ", "enabled": false } },
                        "tokens": { "github.com": "ghp_x" },
                        "signIns": { "github.com": "" },
                    }
                }
            })
            .to_string(),
        )
        .expect("write settings");
        let settings = host_settings(directory.path(), GITHUB);
        let choice = settings.choice("github.com").expect("host");
        assert_eq!(choice.account.as_deref(), Some("octocat"));
        assert!(!settings.enabled("GITHUB.COM"));
        assert_eq!(settings.token("github.com"), Some("ghp_x"));
        assert_eq!(settings.sign_in("github.com"), None);
    }

    #[test]
    fn keeps_a_session_this_family_wrote() {
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(!has_app_session(directory.path(), "github.com"));
        write_app_session(
            directory.path(),
            "GitHub.com",
            Some(&AppSession {
                access_token: "gho_x".into(),
                access_token_expires_at: Some(1_000),
                refresh_token: None,
                refresh_token_expires_at: None,
            }),
        )
        .expect("write session");
        let session = app_session(directory.path(), "github.com").expect("session");
        assert_eq!(session.access_token, "gho_x");
        write_app_session(directory.path(), "github.com", None).expect("clear session");
        assert!(!has_app_session(directory.path(), "github.com"));
    }
}
