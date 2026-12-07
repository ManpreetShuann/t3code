//! Explicit saved unsent draft for a single synthetic preview thread.
//! Access is separate from Send and never prints draft bytes or revisions.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};
use crate::project_chat_data::MAX_MESSAGE_BYTES;

const SAVE_REQUEST_LIMIT: usize = 4096;
const CLEAR_REQUEST_LIMIT: usize = 128;
const MAX_REPLY_BYTES: u64 = 4096;
const DISABLED: &str = "Saved synthetic drafts are not enabled in this session.";
const INVALID_DRAFT_TEXT: &str =
    "Use 1–512 bytes of draft text without control characters other than a line break or tab.";
const INVALID_REPLY: &str = "The server returned invalid saved draft data.";
const UNCONFIRMED: &str = "Could not confirm the saved draft change. Reload before retrying.";

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ComposerDraft {
    pub text: String,
    pub revision: String,
}

impl fmt::Debug for ComposerDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ComposerDraft { .. }")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftValue {
    #[serde(deserialize_with = "Option::deserialize")]
    draft: Option<ComposerDraft>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SaveDraft<'a> {
    expected_revision: Option<&'a str>,
    text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClearDraft<'a> {
    expected_revision: &'a str,
}

fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn endpoint(thread_id: &str) -> PreviewResult<String> {
    if !valid_uuid(thread_id) {
        return Err("The native thread ID is invalid.");
    }
    Ok(format!(
        "/api/native-projects/threads/{thread_id}/composer-draft"
    ))
}

fn valid_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_MESSAGE_BYTES
        && !text.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\t'))
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}'
                        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn encode<Request: Serialize>(value: &Request, cap: usize) -> PreviewResult<Vec<u8>> {
    serde_json::to_vec(value)
        .ok()
        .filter(|bytes| bytes.len() <= cap)
        .ok_or("The saved draft request is invalid.")
}

impl DraftValue {
    fn checked(self) -> PreviewResult<Option<ComposerDraft>> {
        if self
            .draft
            .as_ref()
            .is_some_and(|draft| !valid_uuid(&draft.revision) || !valid_text(&draft.text))
        {
            return Err(INVALID_REPLY);
        }
        Ok(self.draft)
    }
}

fn decode(
    mut response: ureq::http::Response<ureq::Body>,
    error: &'static str,
) -> PreviewResult<Option<ComposerDraft>> {
    if response.status().as_u16() != 200 {
        return Err(error);
    }
    let body: DraftValue = response
        .body_mut()
        .with_config()
        .limit(MAX_REPLY_BYTES)
        .read_json()
        .map_err(|_| error)?;
    body.checked().map_err(|_| error)
}

fn http_error(error: ureq::Error, writing: bool) -> &'static str {
    match error {
        ureq::Error::StatusCode(401 | 403) => "This session cannot access saved drafts.",
        ureq::Error::StatusCode(404) => "Saved drafts are not available for this thread.",
        ureq::Error::StatusCode(409) if writing => {
            "This draft changed or the thread is archived or busy. Reload before editing."
        }
        ureq::Error::StatusCode(400 | 413) => "The server rejected the saved draft request.",
        _ if writing => UNCONFIRMED,
        _ => "Could not load the saved draft.",
    }
}

impl Session {
    fn composer_draft_origin(&self) -> PreviewResult<String> {
        if !self.can_chat_projects() {
            return Err(DISABLED);
        }
        self.project_origin()
    }

    /// Read the explicit draft, if any, without altering this or any chat turn.
    pub fn project_composer_draft(&self, thread_id: &str) -> PreviewResult<Option<ComposerDraft>> {
        let origin = self.composer_draft_origin()?;
        let path = endpoint(thread_id)?;
        let response = http_agent()
            .get(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| http_error(error, false))?;
        decode(response, INVALID_REPLY)
    }

    /// A write confirms only on exact literal echo with a valid observed
    /// revision. Never retry an uncertain mutation or infer a predecessor.
    pub fn save_project_composer_draft(
        &self,
        thread_id: &str,
        text: &str,
        expected_revision: Option<&str>,
    ) -> PreviewResult<ComposerDraft> {
        let origin = self.composer_draft_origin()?;
        let path = endpoint(thread_id)?;
        if expected_revision.is_some_and(|revision| !valid_uuid(revision)) {
            return Err("The draft revision is invalid.");
        }
        if !valid_text(text) {
            return Err(INVALID_DRAFT_TEXT);
        }
        let body = encode(
            &SaveDraft {
                expected_revision,
                text,
            },
            SAVE_REQUEST_LIMIT,
        )?;
        let response = http_agent()
            .put(format!("{origin}{path}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| http_error(error, true))?;
        decode(response, UNCONFIRMED)?
            .filter(|draft| draft.text == text)
            .ok_or(UNCONFIRMED)
    }

    /// Clear only the already-observed saved draft at this exact revision.
    pub fn clear_project_composer_draft(
        &self,
        thread_id: &str,
        expected_revision: &str,
    ) -> PreviewResult<()> {
        let origin = self.composer_draft_origin()?;
        let path = endpoint(thread_id)?;
        if !valid_uuid(expected_revision) {
            return Err("The draft revision is invalid.");
        }
        let body = encode(&ClearDraft { expected_revision }, CLEAR_REQUEST_LIMIT)?;
        let response = http_agent()
            .post(format!("{origin}{path}/clear"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| http_error(error, true))?;
        if response.status().as_u16() != 204 {
            return Err(UNCONFIRMED);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const THREAD: &str = "189fee3f-99d9-4a2b-a0b4-885a1037a429";
    const REVISION: &str = "3a70db81-4494-43ba-bfd1-af1682976262";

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
    fn draft_wire_requires_explicit_null_and_redacts_exact_literal_bytes() {
        let text = "  generated café\n\t ";
        let bytes = encode(
            &SaveDraft {
                expected_revision: None,
                text,
            },
            SAVE_REQUEST_LIMIT,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"expectedRevision":null,"text":text}),
        );
        let bytes = encode(
            &ClearDraft {
                expected_revision: REVISION,
            },
            CLEAR_REQUEST_LIMIT,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"expectedRevision":REVISION}),
        );

        let parse = |wire: Value| {
            serde_json::from_value::<DraftValue>(wire)
                .map_err(|_| INVALID_REPLY)
                .and_then(DraftValue::checked)
        };
        assert_eq!(parse(json!({"draft":null})).unwrap(), None);
        let returned = parse(json!({"draft":{"text":text,"revision":REVISION}}))
            .unwrap()
            .unwrap();
        assert_eq!(returned.text, text);
        assert_eq!(returned.revision, REVISION);
        assert_eq!(format!("{returned:?}"), "ComposerDraft { .. }");
        for malformed in [
            json!({}),
            json!({"draft":null,"unknown":false}),
            json!({"draft":{"text":text,"revision":"bad"}}),
            json!({"draft":{"text":"","revision":REVISION}}),
            json!({"draft":{"text":"a\r\nb","revision":REVISION}}),
            json!({"draft":{"text":text,"revision":REVISION,"threadId":THREAD}}),
        ] {
            assert!(parse(malformed).is_err());
        }
    }

    #[test]
    fn draft_bytes_are_bounded_without_normalizing_whitespace() {
        assert!(valid_text("\t \n"));
        assert!(valid_text(&"é".repeat(256)));
        assert!(!valid_text(&"é".repeat(257)));
        assert!(!valid_text(""));
        assert!(!valid_text("unsafe\u{2066}"));
        assert!(!valid_text("unsafe\0"));
    }

    #[test]
    fn draft_scopes_route_and_revision_must_pass_before_network_access() {
        let without_synthetic = session(true, false);
        assert_eq!(
            without_synthetic.project_composer_draft(THREAD),
            Err(DISABLED)
        );
        assert_eq!(
            without_synthetic.save_project_composer_draft(THREAD, "generated", None),
            Err(DISABLED),
        );
        assert_eq!(
            without_synthetic.clear_project_composer_draft(THREAD, REVISION),
            Err(DISABLED),
        );
        assert!(session(false, true).project_composer_draft(THREAD).is_err());
        let active = session(true, true);
        assert!(
            active
                .project_composer_draft(&THREAD.to_uppercase())
                .is_err()
        );
        assert!(
            active
                .project_composer_draft(&format!("{THREAD}/clear"))
                .is_err()
        );
        assert_eq!(
            active.save_project_composer_draft(THREAD, "generated", Some("bad")),
            Err("The draft revision is invalid."),
        );
        assert_eq!(
            active.clear_project_composer_draft(THREAD, &REVISION.to_uppercase()),
            Err("The draft revision is invalid."),
        );
        assert_eq!(
            active.save_project_composer_draft(THREAD, "", Some(REVISION)),
            Err(INVALID_DRAFT_TEXT),
        );
        let remote = Session {
            server: "192.0.2.1:42".parse().unwrap(),
            ..active
        };
        assert_eq!(
            remote.project_composer_draft(THREAD),
            Err("Use a loopback native metadata server."),
        );
    }
}
