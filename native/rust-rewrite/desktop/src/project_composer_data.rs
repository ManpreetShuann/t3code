//! The durable synthetic ACP defaults for a single native thread.

use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};
use crate::project_chat_data::{ProjectAcpMode, ProjectAcpModel, ProjectAcpProfile};

const MAX_REQUEST_BYTES: usize = 128;
const MAX_REPLY_BYTES: u64 = 128;
const DISABLED: &str = "Synthetic composer preferences are not enabled in this session.";
const INVALID: &str = "The server returned invalid synthetic composer preferences.";
const SAVE_UNCONFIRMED: &str =
    "Could not confirm saved composer preferences. Reload before retrying.";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerPreferences {
    pub profile: ProjectAcpProfile,
    pub model: ProjectAcpModel,
    #[serde(default, skip_serializing_if = "ProjectAcpMode::is_default")]
    pub mode: ProjectAcpMode,
}

fn endpoint(thread_id: &str) -> PreviewResult<String> {
    if thread_id.len() != 36
        || !Uuid::try_parse(thread_id).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == thread_id
        })
    {
        return Err("The native thread ID is invalid.");
    }
    Ok(format!(
        "/api/native-projects/threads/{thread_id}/composer-preferences"
    ))
}

fn http_error(error: ureq::Error, writing: bool) -> &'static str {
    match error {
        ureq::Error::StatusCode(401 | 403) => "This session cannot access composer preferences.",
        ureq::Error::StatusCode(404) => "Composer preferences are not available for this thread.",
        ureq::Error::StatusCode(409) if writing => {
            "This thread is archived or busy. Reload before changing composer preferences."
        }
        ureq::Error::StatusCode(400 | 413) => {
            "The server rejected the composer preference request."
        }
        _ if writing => SAVE_UNCONFIRMED,
        _ => "Could not load synthetic composer preferences.",
    }
}

impl Session {
    fn composer_preference_origin(&self) -> PreviewResult<String> {
        if !self.can_chat_projects() {
            return Err(DISABLED);
        }
        self.project_read_origin()
    }

    /// Read a thread's choices, including the server's explicit unset default.
    /// This does not select a live provider or change any saved turn.
    pub fn project_composer_preferences(
        &self,
        thread_id: &str,
    ) -> PreviewResult<ComposerPreferences> {
        let origin = self.composer_preference_origin()?;
        let path = endpoint(thread_id)?;
        let mut response = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| http_error(error, false))?;
        if response.status().as_u16() != 200 {
            return Err(INVALID);
        }
        response
            .body_mut()
            .with_config()
            .limit(MAX_REPLY_BYTES)
            .read_json()
            .map_err(|_| INVALID)
    }

    /// Persist one exact preference set only on an explicit chooser action.
    /// An uncertain write stays unconfirmed; this method never retries it.
    pub fn save_project_composer_preferences(
        &self,
        thread_id: &str,
        preferences: ComposerPreferences,
    ) -> PreviewResult<()> {
        if self.is_generated_project_composer() {
            return Err("Generated composer preferences are read-only.");
        }
        let origin = self.composer_preference_origin()?;
        let path = endpoint(thread_id)?;
        let body = serde_json::to_vec(&preferences)
            .ok()
            .filter(|body| body.len() <= MAX_REQUEST_BYTES)
            .ok_or("The composer preference request is invalid.")?;
        let response = http_agent()
            .put(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| http_error(error, true))?;
        if response.status().as_u16() != 204 {
            return Err(SAVE_UNCONFIRMED);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD: &str = "189fee3f-99d9-4a2b-a0b4-885a1037a429";

    fn session(metadata: bool, synthetic: bool) -> Session {
        Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: "unused".into(),
            writable: true,
            acp_drafts_writable: true,
            project_metadata_write: metadata,
            project_synthetic_chat: synthetic,
            project_generated_composer: false,
            project_acp_drafts: true,
        }
    }

    #[test]
    fn composer_preference_wire_keeps_both_exact_choices_even_for_defaults() {
        let default = json!({"profile":"current-new","model":"alternate"});
        assert_eq!(
            serde_json::to_value(ComposerPreferences::default()).unwrap(),
            default
        );
        for profile in ["current-new", "legacy-load", "current-resume"] {
            for model in ["alternate", "baseline"] {
                let wire = json!({"profile":profile,"model":model});
                let parsed: ComposerPreferences = serde_json::from_value(wire.clone()).unwrap();
                assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
            }
        }
        for bad in [
            r#"{}"#,
            r#"{"profile":"current-new"}"#,
            r#"{"model":"alternate"}"#,
            r#"{"profile":"Current-New","model":"alternate"}"#,
            r#"{"profile":"current-new","model":null}"#,
            r#"{"profile":"current-new","model":"fixture-custom"}"#,
            r#"{"profile":"current-new","model":"alternate","model":"baseline"}"#,
            r#"{"profile":"current-new","model":"alternate","command":"no"}"#,
        ] {
            assert!(serde_json::from_str::<ComposerPreferences>(bad).is_err());
        }
    }

    #[test]
    fn composer_preference_mode_is_additive_and_strict() {
        let wire = json!({"profile":"legacy-load","model":"alternate","mode":"standard"});
        let prefs: ComposerPreferences = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(prefs.mode, ProjectAcpMode::Standard);
        assert_eq!(serde_json::to_value(prefs).unwrap(), wire);
        assert!(
            serde_json::from_value::<ComposerPreferences>(json!({
                "profile":"legacy-load", "model":"alternate", "mode":null
            }))
            .is_err()
        );
    }

    #[test]
    fn composer_preference_gate_requires_both_scopes_and_exact_canonical_thread() {
        let defaults = ComposerPreferences::default();
        let without_chat = session(true, false);
        assert_eq!(
            without_chat.project_composer_preferences(THREAD),
            Err(DISABLED)
        );
        assert_eq!(
            without_chat.save_project_composer_preferences(THREAD, defaults),
            Err(DISABLED)
        );
        let without_metadata = session(false, true);
        assert!(
            without_metadata
                .project_composer_preferences(THREAD)
                .is_err()
        );
        assert!(
            without_metadata
                .save_project_composer_preferences(THREAD, defaults)
                .is_err()
        );

        let active = session(true, true);
        assert_eq!(
            endpoint(THREAD).unwrap(),
            format!("/api/native-projects/threads/{THREAD}/composer-preferences"),
        );
        for improper in [
            "thread".to_owned(),
            THREAD.to_uppercase(),
            format!("{THREAD}?profile=current-new"),
            format!("{THREAD}/other"),
            "189fee3f-99d9-5a2b-a0b4-885a1037a429".into(),
            "189fee3f-99d9-4a2b-10b4-885a1037a429".into(),
        ] {
            assert_eq!(
                active.project_composer_preferences(&improper),
                Err("The native thread ID is invalid."),
            );
            assert_eq!(
                active.save_project_composer_preferences(&improper, defaults),
                Err("The native thread ID is invalid."),
            );
        }
        let remote = Session {
            server: "192.0.2.1:42".parse().unwrap(),
            ..active
        };
        assert_eq!(
            remote.project_composer_preferences(THREAD),
            Err("Use a loopback native metadata server."),
        );
    }
}
