//! Explicit read-only search of persisted synthetic thread text.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};
use crate::{project_chat_data::MAX_ORDINAL, project_data::validate_title};

const PATH: &str = "/api/native-projects/search-transcript";
const MAX_QUERY_BYTES: usize = 128;
const MAX_REQUEST_BYTES: usize = 1024;
const MAX_REPLY_BYTES: u64 = 64 * 1024;
const MAX_HITS: usize = 24;
const MAX_SNIPPET_SCALARS: usize = 192;
const MAX_SNIPPET_BYTES: usize = 768;
const DISABLED: &str = "Saved transcript search is not enabled in this session.";
const INVALID_QUERY: &str =
    "Use at least two characters and at most 128 bytes without unsupported control characters.";
const INVALID_REPLY: &str = "The server returned invalid transcript search results.";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptSearchRole {
    User,
    Assistant,
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranscriptSearchHit {
    pub thread_id: String,
    pub project_id: String,
    pub thread_title: String,
    pub project_title: String,
    pub command_id: String,
    pub ordinal: u64,
    pub role: TranscriptSearchRole,
    pub archived: bool,
    pub snippet: String,
}

impl fmt::Debug for TranscriptSearchHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TranscriptSearchHit { .. }")
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TranscriptSearchResults {
    pub hits: Vec<TranscriptSearchHit>,
    pub truncated: bool,
}

impl fmt::Debug for TranscriptSearchResults {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TranscriptSearchResults { .. }")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchRequest<'a> {
    query: &'a str,
    include_archived: bool,
}

fn valid_id(input: &str) -> bool {
    input.len() == 36
        && Uuid::try_parse(input).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == input
        })
}

fn safe_text(input: &str) -> bool {
    !input.chars().any(|ch| {
        (ch.is_control() && !matches!(ch, '\n' | '\t'))
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    })
}

fn search_body(query: &str, include_archived: bool) -> PreviewResult<Vec<u8>> {
    if query.len() > MAX_QUERY_BYTES || !safe_text(query) || query.trim().chars().count() < 2 {
        return Err(INVALID_QUERY);
    }
    // Send the literal as JSON, never a URL/log entry or a receiver-side
    // regex, glob, expression, or SQL argument assembled by this client.
    serde_json::to_vec(&SearchRequest {
        query,
        include_archived,
    })
    .ok()
    .filter(|body| body.len() <= MAX_REQUEST_BYTES)
    .ok_or(INVALID_QUERY)
}

fn exact_title(value: &str) -> bool {
    validate_title(value).is_ok_and(|trimmed| trimmed == value)
}

impl TranscriptSearchResults {
    fn checked(self, include_archived: bool) -> PreviewResult<Self> {
        if self.hits.len() > MAX_HITS || (self.truncated && self.hits.len() != MAX_HITS) {
            return Err(INVALID_REPLY);
        }
        let mut roles = HashSet::new();
        let mut command_by_turn = HashMap::new();
        let mut ordinal_by_command = HashMap::new();
        let mut threads = HashMap::new();
        let mut projects = HashMap::new();
        for hit in &self.hits {
            if (hit.archived && !include_archived)
                || !valid_id(&hit.thread_id)
                || !valid_id(&hit.project_id)
                || !valid_id(&hit.command_id)
                || !(1..=MAX_ORDINAL).contains(&hit.ordinal)
                || !exact_title(&hit.thread_title)
                || !exact_title(&hit.project_title)
                || hit.snippet.is_empty()
                || hit.snippet.len() > MAX_SNIPPET_BYTES
                || hit.snippet.chars().count() > MAX_SNIPPET_SCALARS
                || !safe_text(&hit.snippet)
            {
                return Err(INVALID_REPLY);
            }
            let thread = hit.thread_id.as_str();
            let command = hit.command_id.as_str();
            let project = hit.project_id.as_str();
            let thread_info = (project, hit.thread_title.as_str(), hit.archived);
            if !roles.insert((thread, hit.ordinal, hit.role))
                || command_by_turn
                    .insert((thread, hit.ordinal), command)
                    .is_some_and(|prior| prior != command)
                || ordinal_by_command
                    .insert((thread, command), hit.ordinal)
                    .is_some_and(|prior| prior != hit.ordinal)
                || threads
                    .insert(thread, thread_info)
                    .is_some_and(|prior| prior != thread_info)
                || projects
                    .insert(project, hit.project_title.as_str())
                    .is_some_and(|prior| prior != hit.project_title)
            {
                return Err(INVALID_REPLY);
            }
        }
        Ok(self)
    }
}

impl Session {
    /// Searches only completed, committed preview turns. This POST is read
    /// only; the query is deliberately kept out of the browser URL.
    pub fn search_project_transcript(
        &self,
        query: &str,
        include_archived: bool,
    ) -> PreviewResult<TranscriptSearchResults> {
        if !self.can_chat_projects() {
            return Err(DISABLED);
        }
        let origin = self.project_origin()?;
        let body = search_body(query, include_archived)?;
        let mut response = http_agent()
            .post(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| match error {
                ureq::Error::StatusCode(401 | 403) => {
                    "This session cannot search committed transcripts."
                }
                ureq::Error::StatusCode(404) => "Saved transcript search is not available.",
                ureq::Error::StatusCode(400 | 413) => "The server rejected the transcript query.",
                _ => "Could not search saved transcripts.",
            })?;
        if response.status().as_u16() != 200 {
            return Err(INVALID_REPLY);
        }
        let results: TranscriptSearchResults = response
            .body_mut()
            .with_config()
            .limit(MAX_REPLY_BYTES)
            .read_json()
            .map_err(|_| INVALID_REPLY)?;
        results.checked(include_archived)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const PROJECT: &str = "3a70db81-4494-43ba-bfd1-af1682976261";
    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";
    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";
    const OTHER: &str = "3a70db81-4494-43ba-bfd1-af1682976264";

    fn hit() -> Value {
        json!({
            "threadId":THREAD, "projectId":PROJECT, "threadTitle":"Generated thread",
            "projectTitle":"Generated project", "commandId":COMMAND, "ordinal":1,
            "role":"user", "archived":false, "snippet":"Generated café\n\t literal",
        })
    }

    fn read(value: Value, include_archived: bool) -> PreviewResult<TranscriptSearchResults> {
        serde_json::from_value::<TranscriptSearchResults>(value)
            .map_err(|_| INVALID_REPLY)
            .and_then(|value| value.checked(include_archived))
    }

    #[test]
    fn transcript_query_is_literal_bounded_and_has_explicit_archived_filter() {
        let query = "  α\n\tβ%_?  ";
        let body = search_body(query, true).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"query":query,"includeArchived":true}),
        );
        assert!(search_body(&"🍎".repeat(32), false).is_ok());
        assert!(search_body(&"🍎".repeat(33), false).is_err());
        for invalid in ["", " \t ", " x ", "α", "a\rb", "a\0b", "a\u{2066}b"] {
            assert_eq!(search_body(invalid, false), Err(INVALID_QUERY));
        }
    }

    #[test]
    fn transcript_search_rejects_malformed_or_semantically_inconsistent_hits() {
        let mut assistant = hit();
        assistant["role"] = json!("assistant");
        let read_hits =
            |hits: Vec<Value>, archived| read(json!({"hits":hits,"truncated":false}), archived);
        let valid = read_hits(vec![hit(), assistant.clone()], false).unwrap();
        assert_eq!(valid.hits[1].role, TranscriptSearchRole::Assistant);
        assert_eq!(format!("{valid:?}"), "TranscriptSearchResults { .. }");
        assert_eq!(format!("{:?}", valid.hits[0]), "TranscriptSearchHit { .. }");

        assert!(read_hits(vec![hit(), hit()], false).is_err());
        assistant["commandId"] = json!(OTHER);
        assert!(read_hits(vec![hit(), assistant], false).is_err());
        let mut another_turn = hit();
        another_turn["ordinal"] = json!(2);
        assert!(read_hits(vec![hit(), another_turn], false).is_err());
        for (key, value) in [
            ("threadId", json!("../unsafe")),
            ("projectId", json!(PROJECT.to_uppercase())),
            ("ordinal", json!(65)),
            ("role", json!("system")),
            ("threadTitle", json!(" bad title ")),
            ("snippet", json!("é".repeat(193))),
            ("snippet", json!("unsafe\u{202e}")),
            ("path", json!("/unexpected")),
        ] {
            let mut row = hit();
            row[key] = value;
            assert!(read_hits(vec![row], true).is_err());
        }
        let mut archived = hit();
        archived["archived"] = json!(true);
        assert!(read_hits(vec![archived.clone()], false).is_err());
        assert!(read_hits(vec![archived], true).is_ok());
        assert!(read(json!({"hits":[],"truncated":true}), false).is_err());
        assert!(read(json!({"hits":vec![hit();25],"truncated":true}), false).is_err());
    }

    #[test]
    fn transcript_search_rejects_unscoped_or_remote_sessions_before_post() {
        let session = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: "unused".into(),
            writable: true,
            acp_drafts_writable: true,
            project_metadata_write: true,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: true,
        };
        assert_eq!(
            session.search_project_transcript("literal", false),
            Err(DISABLED)
        );
        let session = Session {
            project_metadata_write: false,
            project_synthetic_chat: true,
            project_generated_composer: false,
            ..session
        };
        assert!(session.search_project_transcript("literal", false).is_err());
        let session = Session {
            server: "192.0.2.1:42".parse().unwrap(),
            project_metadata_write: true,
            ..session
        };
        assert_eq!(
            session.search_project_transcript("literal", false),
            Err("Use a loopback native metadata server."),
        );
    }
}
