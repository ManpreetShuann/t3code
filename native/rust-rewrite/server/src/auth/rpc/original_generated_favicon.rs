//! Original missing-favicon result for one trusted disposable, empty workspace.
//! This deliberately cannot sign a claim for any actual file.

use std::path::Path;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rustix::{
    fs::{self, Dir, Mode, OFlags, ResolveFlags},
    process::geteuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;

const BUCKET_MS: i64 = 30 * 60 * 1000;
const MAX_WIRE_BYTES: usize = 8192;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

pub(in crate::auth) struct GeneratedFaviconKey([u8; 32]);

impl GeneratedFaviconKey {
    /// Generate once for the explicit fixture; share via Arc across its phases.
    pub(in crate::auth) fn fresh() -> std::io::Result<Self> {
        let mut key = [0; 32];
        getrandom::fill(&mut key)
            .map_err(|_| std::io::Error::other("generated favicon randomness unavailable"))?;
        Ok(Self(key))
    }
}

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "assets.createUrl")]
    CreateUrl,
}

#[derive(Deserialize)]
#[serde(tag = "_tag", deny_unknown_fields)]
enum Resource {
    #[serde(rename = "project-favicon")]
    ProjectFavicon { cwd: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    resource: Resource,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedFaviconRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: Payload,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MissingClaims<'a> {
    version: u8,
    kind: &'static str,
    workspace_root: &'a str,
    relative_path: Option<&'static str>,
    expires_at: i64,
}

impl GeneratedFaviconRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_WIRE_BYTES {
            return None;
        }
        let request: Self = serde_json::from_str(raw).ok()?;
        let id = request.id();
        let valid_id = id
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            || id.as_i64().is_some_and(|n| n.unsigned_abs() <= MAX_SAFE_ID);
        let Resource::ProjectFavicon { cwd } = &request.payload.resource;
        (valid_id && generated_root(cwd).is_some()).then_some(request)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    /// Caller supplies the exact owner-proved workspace and fixture-only key,
    /// never values selected by the request, after live-session/ID admission.
    pub(in crate::auth) fn missing_exit(
        &self,
        verified_workspace: &str,
        key: &GeneratedFaviconKey,
    ) -> Option<Value> {
        let now_ms = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        self.missing_exit_at(verified_workspace, key, now_ms.try_into().ok()?)
    }

    fn missing_exit_at(
        &self,
        verified_workspace: &str,
        key: &GeneratedFaviconKey,
        now_ms: i64,
    ) -> Option<Value> {
        let Resource::ProjectFavicon { cwd } = &self.payload.resource;
        if now_ms <= 0 || cwd != verified_workspace || !empty_owned_fixture(verified_workspace) {
            return None;
        }
        let expires_at = (now_ms.div_euclid(BUCKET_MS))
            .checked_add(2)?
            .checked_mul(BUCKET_MS)?;
        let claims = MissingClaims {
            version: 1,
            kind: "project-favicon",
            workspace_root: verified_workspace,
            relative_path: None,
            expires_at,
        };
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).ok()?);
        let mut mac = Hmac::<Sha256>::new_from_slice(&key.0).ok()?;
        mac.update(encoded.as_bytes());
        let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Some(super::success(
            self.id(),
            json!({
                "relativeUrl": format!("/api/assets/{encoded}.{signature}/project-favicon-missing"),
                "expiresAt": expires_at,
            }),
        ))
    }
}

fn generated_root(cwd: &str) -> Option<&Path> {
    if cwd.len() > 1024 || cwd.trim() != cwd || cwd.chars().any(char::is_control) {
        return None;
    }
    let absolute = cwd.strip_prefix('/')?;
    // Accept only normal, explicitly canonical lexical components.
    if absolute
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return None;
    }
    let path = Path::new(cwd);
    let root = path.parent()?;
    let leaf = root
        .file_name()?
        .to_str()?
        .strip_prefix("t3-dormant-shell-")?;
    (!leaf.is_empty() && path.file_name()?.to_str()? == "workspace").then_some(root)
}

fn empty_owned_fixture(workspace: &str) -> bool {
    let Some(root) = generated_root(workspace) else {
        return false;
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let no_links = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    let Ok(root_fd) = fs::openat2(fs::CWD, root, flags, Mode::empty(), no_links) else {
        return false;
    };
    let uid = geteuid().as_raw();
    if !fs::fstat(&root_fd).is_ok_and(|stat| stat.st_uid == uid && stat.st_mode & 0o077 == 0) {
        return false;
    }
    let Ok(workspace_fd) = fs::openat2(
        &root_fd,
        "workspace",
        flags,
        Mode::empty(),
        no_links | ResolveFlags::BENEATH,
    ) else {
        return false;
    };
    if !fs::fstat(&workspace_fd).is_ok_and(|stat| stat.st_uid == uid && stat.st_mode & 0o022 == 0) {
        return false;
    }
    let Ok(mut entries) = Dir::new(workspace_fd) else {
        return false;
    };
    entries
        .all(|entry| entry.is_ok_and(|entry| matches!(entry.file_name().to_bytes(), b"." | b"..")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::Builder::new()
            .prefix("t3-dormant-shell-")
            .tempdir()
            .unwrap();
        std::fs::set_permissions(root.path(), PermissionsExt::from_mode(0o700)).unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        (root, workspace)
    }

    fn frame(cwd: &str) -> Value {
        json!({"_tag":"Request","id":"4","tag":"assets.createUrl","headers":[],
            "payload":{"resource":{"_tag":"project-favicon","cwd":cwd}}})
    }

    #[test]
    fn generated_favicon_signs_only_pinned_null_claim_for_proved_absence() {
        let (_root, workspace) = fixture();
        let workspace = workspace.to_str().unwrap();
        let request = GeneratedFaviconRequest::decode(&frame(workspace).to_string()).unwrap();
        let key = GeneratedFaviconKey::fresh().unwrap();
        let response = request
            .missing_exit_at(workspace, &key, BUCKET_MS + 100)
            .unwrap();
        let success = &response["exit"]["value"];
        assert_eq!(success.as_object().unwrap().len(), 2);
        let expected_expiry = BUCKET_MS * 3;
        assert_eq!(success["expiresAt"], expected_expiry);
        let token = success["relativeUrl"]
            .as_str()
            .unwrap()
            .strip_prefix("/api/assets/")
            .unwrap()
            .strip_suffix("/project-favicon-missing")
            .unwrap();
        let (payload, signature) = token.split_once('.').unwrap();
        let raw = URL_SAFE_NO_PAD.decode(payload).unwrap();
        let claims: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            claims,
            json!({"version":1,"kind":"project-favicon",
            "workspaceRoot":workspace,"relativePath":null,"expiresAt":expected_expiry})
        );
        let mut verify = Hmac::<Sha256>::new_from_slice(&key.0).unwrap();
        verify.update(payload.as_bytes());
        verify
            .verify_slice(&URL_SAFE_NO_PAD.decode(signature).unwrap())
            .unwrap();
        assert!(request.missing_exit(workspace, &key).is_some());
        assert!(request.missing_exit("/tmp", &key).is_none());
    }

    #[test]
    fn generated_favicon_refuses_nonempty_linked_and_altered_requests() {
        let (_root, workspace) = fixture();
        let path = workspace.to_str().unwrap();
        let key = GeneratedFaviconKey::fresh().unwrap();
        let mut altered = frame(path);
        altered["payload"]["resource"]["path"] = json!("favicon.png");
        assert!(GeneratedFaviconRequest::decode(&altered.to_string()).is_none());
        altered["payload"]["resource"] = json!({"_tag":"workspace-file","cwd":path});
        assert!(GeneratedFaviconRequest::decode(&altered.to_string()).is_none());
        let request = GeneratedFaviconRequest::decode(&frame(path).to_string()).unwrap();
        symlink("nonexistent", workspace.join("favicon.png")).unwrap();
        assert!(request.missing_exit(path, &key).is_none());
        std::fs::remove_dir_all(&workspace).unwrap();
        let target = tempfile::tempdir().unwrap();
        symlink(target.path(), &workspace).unwrap();
        assert!(request.missing_exit(path, &key).is_none());
    }
}
