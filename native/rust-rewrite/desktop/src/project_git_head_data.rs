//! Strict display-only HEAD metadata from the opt-in linked project route.

use serde::{Deserialize, Deserializer};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};

const MAX_RESPONSE_BYTES: u64 = 512;
const MAX_BRANCH_BYTES: usize = 240;
const INVALID: &str = "The server returned invalid Git branch metadata.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitHeadReply {
    #[serde(deserialize_with = "required_nullable_branch")]
    branch: Option<String>,
}

fn required_nullable_branch<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

fn endpoint(project_id: &str) -> PreviewResult<String> {
    if project_id.len() != 36
        || !Uuid::try_parse(project_id).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == project_id
        })
    {
        return Err("The native Git project ID is invalid.");
    }
    Ok(format!(
        "/api/native-projects/projects/{project_id}/git-head"
    ))
}

fn valid_branch(branch: &str) -> bool {
    if branch.is_empty() || branch.len() > MAX_BRANCH_BYTES || branch.contains("..") {
        return false;
    }
    branch.split('/').all(|component| {
        let bytes = component.as_bytes();
        bytes.first().is_some_and(u8::is_ascii_alphanumeric)
            && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
            && !component.ends_with(".lock")
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'_' | b'-'))
    })
}

impl GitHeadReply {
    fn checked(self) -> PreviewResult<Option<String>> {
        if self
            .branch
            .as_deref()
            .is_some_and(|branch| !valid_branch(branch))
        {
            return Err(INVALID);
        }
        Ok(self.branch)
    }
}

impl Session {
    /// Read a display label only after the caller explicitly opens the
    /// separately enabled Git view. None represents detached, not disabled.
    pub fn project_git_head(&self, project_id: &str) -> PreviewResult<Option<String>> {
        let origin = self.project_origin()?;
        let path = endpoint(project_id)?;
        let mut response = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This session cannot access Git branch metadata."
                }
                ureq::Error::StatusCode(404) => "Git branch preview is disabled or not linked.",
                ureq::Error::StatusCode(503) => "Project Git branch metadata is unavailable.",
                _ => "Could not reach project Git branch metadata.",
            })?;
        if response.status().as_u16() != 200
            || !response
                .headers()
                .get("Content-Type")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(INVALID);
        }
        let value: GitHeadReply = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_json()
            .map_err(|_| INVALID)?;
        value.checked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const PROJECT: &str = "542c0a1c-aaba-4a45-8739-2d5a344ff567";

    fn response(value: Value) -> PreviewResult<Option<String>> {
        serde_json::from_value::<GitHeadReply>(value)
            .map_err(|_| INVALID)
            .and_then(GitHeadReply::checked)
    }

    #[test]
    fn git_head_strictly_decodes_detached_or_a_safe_exact_branch_label() {
        assert_eq!(response(json!({"branch":null})), Ok(None));
        let longest = "a".repeat(MAX_BRANCH_BYTES);
        for name in ["main", "feature/Rust-GPUI", "release/v1.2_A", &longest] {
            assert_eq!(response(json!({"branch":name})), Ok(Some(name.into())));
        }
        for name in [
            "",
            "/main",
            "main/",
            "feature//name",
            ".hidden",
            "-main",
            "main-",
            "dash_/name",
            "branch..name",
            "name.lock",
            "name.lock/sub",
            "branch with space",
            "branch@{one}",
            "branch\nnew",
            "branch\\sub",
            "é",
            &"a".repeat(MAX_BRANCH_BYTES + 1),
        ] {
            assert_eq!(response(json!({"branch":name})), Err(INVALID));
        }
        for malformed in [
            json!({}),
            json!({"branch":true}),
            json!({"branch":"main","oid":"will not expose"}),
            json!({"branch":null,"root":"will not expose"}),
        ] {
            assert_eq!(response(malformed), Err(INVALID));
        }
        assert!(
            serde_json::from_str::<GitHeadReply>(r#"{"branch":null,"branch":"main"}"#).is_err()
        );
    }

    #[test]
    fn git_head_requires_writable_metadata_loopback_and_canonical_project() {
        let disabled = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: "unused".into(),
            writable: true,
            acp_drafts_writable: true,
            project_metadata_write: false,
            project_synthetic_chat: true,
            project_generated_composer: false,
            project_acp_drafts: true,
        };
        assert_eq!(
            disabled.project_git_head(PROJECT),
            Err("Native project metadata is not enabled in this session."),
        );
        assert_eq!(
            endpoint(PROJECT),
            Ok(format!("/api/native-projects/projects/{PROJECT}/git-head")),
        );
        let local = Session {
            project_metadata_write: true,
            ..disabled
        };
        for invalid in [
            String::new(),
            PROJECT.to_uppercase(),
            format!("{PROJECT}?read=1"),
            format!("{PROJECT}/../root"),
            "542c0a1c-aaba-7a45-8739-2d5a344ff567".into(),
        ] {
            assert_eq!(
                local.project_git_head(&invalid),
                Err("The native Git project ID is invalid."),
            );
        }
        let remote = Session {
            server: "192.0.2.1:42".parse().unwrap(),
            ..local
        };
        assert_eq!(
            remote.project_git_head(PROJECT),
            Err("Use a loopback native metadata server."),
        );
    }
}
