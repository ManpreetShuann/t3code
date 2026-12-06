//! The reported browser-profile catalog and `preview.clearProfile`, from the
//! original `apps/server/src/preview/ServerBrowser.ts` and
//! `ServerBrowserContexts.ts`.
//!
//! Clients report their own profiles when they connect, so the catalog is the
//! union of the connected clients' reports with the newest report's default.
//! The last catalog is kept at `<state_dir>/server-browser/reported-profiles.json`
//! so an agent or a scheduled task can still open a named profile after a
//! restart, when no client is connected.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

use super::input::ReportProfilesInput;

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const INCOGNITO_PROFILE_ID: &str = "incognito";
/// Where the catalog is kept, relative to the state directory.
pub const PROFILES_FILE: &str = "server-browser/reported-profiles.json";
/// `DEFAULT_BROWSER_RECORDING_FRAME_RATE`.
const DEFAULT_RECORDING_FRAME_RATE: f64 = 30.0;

fn built_in() -> Vec<Value> {
    vec![
        json!({"id": DEFAULT_PROFILE_ID, "name": "Default", "kind": "persistent"}),
        json!({"id": INCOGNITO_PROFILE_ID, "name": "Incognito", "kind": "incognito"}),
    ]
}

fn is_built_in(id: &str) -> bool {
    id == DEFAULT_PROFILE_ID || id == INCOGNITO_PROFILE_ID
}

fn profile_id(profile: &Value) -> &str {
    profile
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `resolveBrowserProfiles`: the built-ins first, then each reported profile
/// whose id is new. Only the built-in incognito partition is really ephemeral,
/// so a reported incognito profile is stored as persistent.
fn resolve_profiles(reported: &[Value]) -> Vec<Value> {
    let mut resolved = built_in();
    for profile in reported {
        let id = profile_id(profile);
        if resolved.iter().any(|seen| profile_id(seen) == id) {
            continue;
        }
        let mut profile = profile.clone();
        if profile.get("kind") != Some(&json!("persistent"))
            && let Some(fields) = profile.as_object_mut()
        {
            fields.insert("kind".into(), json!("persistent"));
        }
        resolved.push(profile);
    }
    resolved
}

/// The catalog as the original keeps it: resolved profiles and a default that
/// is one of them.
#[derive(Clone, PartialEq, Eq)]
pub struct Catalog {
    pub profiles: Vec<Value>,
    pub default_profile_id: String,
}

fn resolve(profiles: &[Value], default_profile_id: &str) -> Catalog {
    let profiles = resolve_profiles(profiles);
    let default_profile_id = profiles
        .iter()
        .find(|profile| profile_id(profile) == default_profile_id)
        .map_or_else(
            || DEFAULT_PROFILE_ID.to_owned(),
            |profile| profile_id(profile).to_owned(),
        );
    Catalog {
        profiles,
        default_profile_id,
    }
}

/// `PreviewClearProfileError`.
pub fn clear_profile_error(profile_id: &str, cause: &io::Error) -> Value {
    json!({
        "_tag": "PreviewClearProfileError",
        "profileId": profile_id,
        "cause": cause.to_string(),
    })
}

struct State {
    /// Each connection's last report, in the order the connections first
    /// reported, so the union keeps the original's iteration order.
    reports: Vec<(String, ReportedCatalog)>,
    catalog: Option<Catalog>,
    /// What was last written, so an unchanged report writes nothing.
    saved: String,
    recording_frame_rate: f64,
}

/// One client's report, kept so a later report from another client can be
/// merged with it.
struct ReportedCatalog {
    profiles: Vec<Value>,
    default_profile_id: String,
}

pub struct Profiles {
    state_dir: PathBuf,
    state: Mutex<State>,
}

impl Profiles {
    /// Reads the saved catalog; an unreadable or invalid file leaves the
    /// catalog empty, as the original's `orElseSucceed(() => null)` does.
    pub fn open(state_dir: &Path) -> Self {
        let saved = fs::read_to_string(state_dir.join(PROFILES_FILE)).unwrap_or_default();
        let catalog = decode_saved(&saved);
        Self {
            state_dir: state_dir.to_path_buf(),
            state: Mutex::new(State {
                reports: Vec::new(),
                catalog,
                saved,
                recording_frame_rate: DEFAULT_RECORDING_FRAME_RATE,
            }),
        }
    }

    fn profiles_path(&self) -> PathBuf {
        self.state_dir.join(PROFILES_FILE)
    }

    fn profile_directory(&self, profile_id: &str) -> PathBuf {
        self.state_dir
            .join("server-browser")
            .join("profiles")
            .join(encode_component(profile_id))
    }

    /// `preview.reportProfiles`. Saving is best effort, as in the original,
    /// which logs a failed write and keeps serving the in-memory catalog.
    pub fn report(&self, viewer: &str, input: ReportProfilesInput) {
        let contents = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(rate) = input.recording_frame_rate {
                state.recording_frame_rate = rate;
            }
            state.reports.retain(|(client, _)| client != viewer);
            state.reports.push((
                viewer.to_owned(),
                ReportedCatalog {
                    profiles: input.profiles,
                    default_profile_id: input.default_profile_id,
                },
            ));
            rebuild(&mut state);
            let Some(catalog) = state.catalog.clone() else {
                return;
            };
            let contents = encode_saved(&catalog);
            if contents == state.saved {
                return;
            }
            state.saved = contents.clone();
            contents
        };
        if write_atomically(&self.profiles_path(), &contents).is_err() {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.saved = String::new();
        }
    }

    /// Drops a connection's report and rebuilds the union, as the original
    /// does when a client's scope closes. What is on disk is left alone, so
    /// the order clients disconnect in cannot shrink the saved catalog.
    pub fn forget(&self, viewer: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.reports.retain(|(client, _)| client != viewer);
        rebuild(&mut state);
    }

    /// The catalog an agent or a scheduled task opens a profile from.
    pub fn catalog(&self) -> Catalog {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.catalog.clone().unwrap_or_else(|| Catalog {
            profiles: built_in(),
            default_profile_id: DEFAULT_PROFILE_ID.to_owned(),
        })
    }

    /// The frame rate agent recordings encode at; the last report outlives the
    /// client that sent it.
    pub fn recording_frame_rate(&self) -> f64 {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recording_frame_rate
    }

    /// `preview.clearProfile`: removes the profile's partition directory. The
    /// built-in incognito partition is never on disk, so clearing it is a
    /// no-op. Closing a live Chromium context first is the browser host's
    /// part, which this port does not run.
    pub fn clear(&self, profile_id: &str) -> Result<(), Value> {
        if profile_id == INCOGNITO_PROFILE_ID {
            return Ok(());
        }
        let directory = self.profile_directory(profile_id);
        match fs::remove_dir_all(&directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(clear_profile_error(profile_id, &error)),
        }
    }
}

/// The union of the connected clients' reports; the newest report's default
/// wins. With no report left the last catalog stays usable.
fn rebuild(state: &mut State) {
    let mut union: Vec<Value> = Vec::new();
    let mut latest: Option<&str> = None;
    for (_, report) in &state.reports {
        for profile in &report.profiles {
            match union
                .iter()
                .position(|seen| profile_id(seen) == profile_id(profile))
            {
                Some(index) => union[index] = profile.clone(),
                None => union.push(profile.clone()),
            }
        }
        latest = Some(&report.default_profile_id);
    }
    if let Some(default_profile_id) = latest {
        state.catalog = Some(resolve(&union, default_profile_id));
    }
}

/// What the original writes: the catalog without its built-in profiles.
fn encode_saved(catalog: &Catalog) -> String {
    let profiles: Vec<&Value> = catalog
        .profiles
        .iter()
        .filter(|profile| !is_built_in(profile_id(profile)))
        .collect();
    json!({
        "profiles": profiles,
        "defaultProfileId": catalog.default_profile_id,
    })
    .to_string()
}

fn decode_saved(contents: &str) -> Option<Catalog> {
    let parsed: Value = serde_json::from_str(contents).ok()?;
    let fields = parsed.as_object()?;
    let profiles = fields.get("profiles")?.as_array()?;
    let default_profile_id = fields.get("defaultProfileId")?.as_str()?;
    if default_profile_id.trim().is_empty() {
        return None;
    }
    let mut decoded = Vec::new();
    for profile in profiles {
        let fields = profile.as_object()?;
        let id = fields.get("id")?.as_str()?.trim().to_owned();
        let name = fields.get("name")?.as_str()?.trim().to_owned();
        let kind = fields.get("kind")?.as_str()?;
        if id.is_empty() || name.is_empty() || !matches!(kind, "persistent" | "incognito") {
            return None;
        }
        decoded.push(json!({"id": id, "name": name, "kind": kind}));
    }
    Some(resolve(&decoded, default_profile_id.trim()))
}

/// `encodeURIComponent`, so a profile id can never name a directory outside
/// the profiles folder. `.` and `..` are escaped as the original escapes them.
fn encode_component(id: &str) -> String {
    const UNRESERVED: &str = "-_.!~*'()";
    let mut encoded = String::new();
    for byte in id.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric() || UNRESERVED.contains(ch) {
            encoded.push(ch);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if id == "." || id == ".." {
        return encoded.replace('.', "%2E");
    }
    encoded
}

fn write_atomically(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, contents)?;
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(profiles: Vec<Value>, default_profile_id: &str) -> ReportProfilesInput {
        ReportProfilesInput {
            profiles,
            default_profile_id: default_profile_id.to_owned(),
            recording_frame_rate: None,
        }
    }

    #[test]
    fn the_built_ins_come_first_and_a_reported_incognito_becomes_persistent() {
        let catalog = resolve(
            &[json!({"id": "work", "name": "Work", "kind": "incognito"})],
            "work",
        );
        assert_eq!(catalog.profiles.len(), 3);
        assert_eq!(profile_id(&catalog.profiles[0]), DEFAULT_PROFILE_ID);
        assert_eq!(catalog.profiles[2]["kind"], json!("persistent"));
        assert_eq!(catalog.default_profile_id, "work");
    }

    #[test]
    fn an_unknown_default_falls_back_to_the_built_in_default() {
        let catalog = resolve(&[], "missing");
        assert_eq!(catalog.default_profile_id, DEFAULT_PROFILE_ID);
    }

    #[test]
    fn two_clients_report_a_union_with_the_newest_default() {
        let state = tempfile::tempdir().unwrap();
        let profiles = Profiles::open(state.path());
        profiles.report(
            "a",
            input(
                vec![json!({"id": "work", "name": "Work", "kind": "persistent"})],
                "work",
            ),
        );
        profiles.report(
            "b",
            input(
                vec![json!({"id": "home", "name": "Home", "kind": "persistent"})],
                "home",
            ),
        );
        let catalog = profiles.catalog();
        let ids: Vec<&str> = catalog.profiles.iter().map(profile_id).collect();
        assert_eq!(ids, ["default", "incognito", "work", "home"]);
        assert_eq!(catalog.default_profile_id, "home");
    }

    #[test]
    fn the_saved_catalog_outlives_every_client_and_leaves_out_the_built_ins() {
        let state = tempfile::tempdir().unwrap();
        {
            let profiles = Profiles::open(state.path());
            profiles.report(
                "a",
                input(
                    vec![json!({"id": "work", "name": "Work", "kind": "persistent"})],
                    "work",
                ),
            );
            profiles.forget("a");
            assert_eq!(profiles.catalog().default_profile_id, "work");
        }
        let saved = fs::read_to_string(state.path().join(PROFILES_FILE)).unwrap();
        assert!(!saved.contains("incognito"), "{saved}");
        let reopened = Profiles::open(state.path()).catalog();
        let ids: Vec<&str> = reopened.profiles.iter().map(profile_id).collect();
        assert_eq!(ids, ["default", "incognito", "work"]);
    }

    #[test]
    fn an_invalid_saved_catalog_is_ignored() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join(PROFILES_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{\"profiles\": \"nope\"}").unwrap();
        let profiles = Profiles::open(state.path());
        assert_eq!(profiles.catalog().profiles.len(), 2);
    }

    #[test]
    fn clearing_a_profile_removes_only_its_own_directory() {
        let state = tempfile::tempdir().unwrap();
        let profiles = Profiles::open(state.path());
        let work = profiles.profile_directory("work/../other");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("Cookies"), "x").unwrap();
        assert!(work.starts_with(state.path().join("server-browser").join("profiles")));
        profiles.clear("work/../other").unwrap();
        assert!(!work.exists());
        // A profile that was never opened is already clear.
        profiles.clear("never-opened").unwrap();
        profiles.clear(INCOGNITO_PROFILE_ID).unwrap();
    }
}
