//! Narrow optional t3.json absence response for the signed generated workspace.
//! The caller must supply a workspace obtained from the trusted fixture owner,
//! never from the request. This code does not read file contents.

use std::path::{Component, Path};

use rustix::{
    fs::{self, AtFlags, Mode, OFlags, ResolveFlags},
    io::Errno,
};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_FRAME_BYTES: usize = 8 * 1024;
const MAX_WORKSPACE_BYTES: usize = 4096;
const MAX_SAFE_REQUEST_ID: u64 = (1 << 53) - 1;
const CONFIG: &str = "t3.json";

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "projects.readFile")]
    Read,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OptionalConfig {
    cwd: String,
    relative_path: String,
    allow_missing: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedOptionalConfigRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: OptionalConfig,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl GeneratedOptionalConfigRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_FRAME_BYTES {
            return None;
        }
        let request: Self = serde_json::from_str(raw).ok()?;
        let id = &request.id;
        let valid_id = id.as_str().is_some_and(|text| {
            !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
        }) || id
            .as_i64()
            .is_some_and(|number| number.unsigned_abs() <= MAX_SAFE_REQUEST_ID);
        (valid_id
            && request.payload.relative_path == CONFIG
            && request.payload.allow_missing
            && valid_workspace(&request.payload.cwd))
        .then_some(request)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    pub(in crate::auth) fn missing_exit(&self, verified_workspace: &str) -> Option<Value> {
        if self.payload.cwd != verified_workspace || !config_is_absent(verified_workspace) {
            return None;
        }
        Some(super::success(
            self.id(),
            json!({
                "relativePath": CONFIG,
                "contents": "",
                "byteLength": 0,
                "truncated": false,
                "exists": false,
            }),
        ))
    }
}

fn valid_workspace(text: &str) -> bool {
    let path = Path::new(text);
    path.is_absolute()
        && path.parent().is_some()
        && text.len() <= MAX_WORKSPACE_BYTES
        && !text.chars().any(char::is_control)
        && path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
}

fn config_is_absent(verified_workspace: &str) -> bool {
    // Pin the fixture directory with a no-symlink walk. A missing directory,
    // denied lookup, or unsupported platform/kernel does not prove absence.
    let Ok(root) = fs::openat2(
        fs::CWD,
        verified_workspace,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    ) else {
        return false;
    };
    // CONFIG is one constant leaf. Do not follow it, even if its target is
    // missing. statat never opens a regular file, FIFO, or device for reads.
    matches!(
        fs::statat(&root, CONFIG, AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn frame(cwd: &str, path: &str, allow_missing: bool) -> Value {
        json!({
            "_tag": "Request",
            "id": "1",
            "tag": "projects.readFile",
            "payload": {
                "cwd": cwd,
                "relativePath": path,
                "allowMissing": allow_missing,
            },
            "headers": [],
        })
    }

    #[test]
    fn generated_optional_config_reports_only_authorized_absence() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().to_str().unwrap().to_owned();
        let request =
            GeneratedOptionalConfigRequest::decode(&frame(&cwd, CONFIG, true).to_string()).unwrap();

        assert_eq!(
            request.missing_exit(&cwd).unwrap()["exit"]["value"],
            json!({
                "relativePath":"t3.json","contents":"","byteLength":0,
                "truncated":false,"exists":false,
            })
        );
        let outside = tempfile::tempdir().unwrap();
        assert!(
            request
                .missing_exit(outside.path().to_str().unwrap())
                .is_none()
        );

        let config = temp.path().join(CONFIG);
        symlink("absent", &config).unwrap();
        assert!(request.missing_exit(&cwd).is_none());
        std::fs::remove_file(&config).unwrap();
        std::fs::write(&config, "never read this").unwrap();
        assert!(request.missing_exit(&cwd).is_none());
        std::fs::remove_file(config).unwrap();

        let linked_root = temp.path().join("linked");
        symlink(outside.path(), &linked_root).unwrap();
        let linked = linked_root.to_str().unwrap();
        let linked_request =
            GeneratedOptionalConfigRequest::decode(&frame(linked, CONFIG, true).to_string())
                .unwrap();
        assert!(linked_request.missing_exit(linked).is_none());
        drop(temp);
        assert!(request.missing_exit(&cwd).is_none());
    }

    #[test]
    fn generated_optional_config_request_rejects_other_paths_and_unscoped_shapes() {
        for path in ["", "AGENTS.md", "./t3.json", "../t3.json", "/t3.json"] {
            assert!(
                GeneratedOptionalConfigRequest::decode(&frame("/verified", path, true).to_string())
                    .is_none()
            );
        }
        assert!(
            GeneratedOptionalConfigRequest::decode(&frame("/verified", CONFIG, false).to_string())
                .is_none()
        );
        assert!(
            GeneratedOptionalConfigRequest::decode(&frame("relative", CONFIG, true).to_string())
                .is_none()
        );
        let mut invalid = frame("/verified", CONFIG, true);
        invalid["payload"]["other"] = json!(true);
        assert!(GeneratedOptionalConfigRequest::decode(&invalid.to_string()).is_none());
        let mut invalid_id = frame("/verified", CONFIG, true);
        invalid_id["id"] = json!(MAX_SAFE_REQUEST_ID + 1);
        assert!(GeneratedOptionalConfigRequest::decode(&invalid_id.to_string()).is_none());
    }
}
