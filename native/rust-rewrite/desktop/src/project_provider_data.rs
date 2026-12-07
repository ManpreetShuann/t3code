//! Inert local provider drafts and bundled catalog metadata, not execution.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ACP_DRAFT_REPLY_LIMIT, ACP_DRAFT_REQUEST_LIMIT, AcpDraftSource, PreviewResult, SavedAcpDraft,
    SavedAcpDraftId, SavedAcpDrafts, Session, http_agent, trim_acp_display_name,
    valid_acp_display_name, valid_acp_draft_revision, valid_acp_instance_id,
    validate_saved_acp_drafts,
};

use crate::provider_ui::{self, RegistryAgent, RegistryResults};

pub(super) const SCOPE: &str = "native-projects:acp-drafts";
const PATH: &str = "/api/native-projects/acp-drafts";
const RENAME_PATH: &str = "/api/native-projects/acp-drafts/rename";
const COMMAND_PATH: &str = "/api/native-projects/acp-drafts/command";
const REMOVE_PATH: &str = "/api/native-projects/acp-drafts/remove";
const REGISTRY_PATH: &str = "/api/native-projects/acp-drafts/registry";
const AVAILABILITY_REPLY_LIMIT: usize = 512;
const INVALID_AVAILABILITY: &str = "The server returned an invalid ACP draft availability result.";
const AVAILABILITY_UNAVAILABLE: &str = "Could not check this ACP draft's availability.";
const INVALID_REGISTRY: &str = "The local server returned invalid bundled ACP catalog results.";
const DISABLED: &str = "Native ACP draft storage is not enabled in this session.";
const INVALID: &str = "Use a valid local ACP draft.";
const INVALID_LIST: &str = "The server returned an invalid native ACP draft list.";
const INVALID_SAVE: &str =
    "The server did not confirm this native ACP draft save. Refresh the list.";
const UNCERTAIN: &str =
    "Could not confirm the native ACP draft change. Refresh the list before retrying.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundledRegistry {
    agents: Vec<BundledAgent>,
}

// Deliberately stricter than the old wire-compatible registry envelope:
// the project catalog has only display metadata, not URLs or actions.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundledAgent {
    id: String,
    name: String,
    version: String,
    description: String,
}

impl BundledRegistry {
    fn checked(self) -> PreviewResult<Vec<RegistryAgent>> {
        provider_ui::checked_registry_agents(
            self.agents
                .into_iter()
                .map(|agent| RegistryAgent {
                    id: agent.id,
                    name: agent.name,
                    version: agent.version,
                    description: agent.description,
                })
                .collect(),
        )
        .map_err(|_| INVALID_REGISTRY)
    }
}

fn registry_query(query: &str) -> PreviewResult<&str> {
    if query.chars().any(char::is_control) {
        return Err("Registry search accepts up to 120 characters on one line.");
    }
    provider_ui::query(query)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    selection: Selection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accent_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance_id_override: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "source",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Selection {
    Local {
        command_path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command_args: Vec<String>,
    },
}

fn encode(request: &impl Serialize) -> PreviewResult<Vec<u8>> {
    serde_json::to_vec(request)
        .ok()
        .filter(|body| body.len() <= ACP_DRAFT_REQUEST_LIMIT)
        .ok_or("The native ACP draft request is not valid or exceeds 1 KiB.")
}

fn create_body(value: Value) -> PreviewResult<(Vec<u8>, Option<String>)> {
    let draft: Create = serde_json::from_value(value).map_err(|_| INVALID)?;
    let Selection::Local {
        command_path,
        command_args,
    } = &draft.selection;
    let one_line = |value: &str| value.len() <= 512 && !value.chars().any(char::is_control);
    if trim_acp_display_name(command_path).is_empty()
        || !one_line(command_path)
        || command_args.len() > crate::acp_draft::MAX_ARGUMENTS
        || command_args.iter().any(|value| !one_line(value))
        || draft
            .label
            .as_deref()
            .is_some_and(|label| !label.is_empty() && !valid_acp_display_name(label))
        || draft
            .accent_color
            .as_deref()
            .is_some_and(|color| crate::acp_draft::normalize_accent_color(color) != Ok(Some(color)))
        || draft
            .instance_id_override
            .as_deref()
            .is_some_and(|id| !valid_acp_instance_id(id))
    {
        return Err(INVALID);
    }
    Ok((encode(&draft)?, draft.instance_id_override))
}

fn validate_mutation(instance_id: &str, revision: &str) -> PreviewResult<()> {
    if !valid_acp_instance_id(instance_id) || !valid_acp_draft_revision(revision) {
        return Err("This native ACP draft ID or revision is invalid.");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectDraftAvailability {
    Disabled,
    Missing,
    Stale,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvailabilityReceipt {
    instance_id: String,
    revision: String,
    state: AvailabilityState,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AvailabilityState {
    Disabled,
    Missing,
    Stale,
}

fn decode_availability(
    status: u16,
    body: &[u8],
    instance_id: &str,
    revision: &str,
) -> PreviewResult<ProjectDraftAvailability> {
    if body.len() > AVAILABILITY_REPLY_LIMIT {
        return Err(INVALID_AVAILABILITY);
    }
    let AvailabilityReceipt {
        instance_id: read_id,
        revision: read_revision,
        state,
    } = serde_json::from_slice(body).map_err(|_| INVALID_AVAILABILITY)?;
    if read_id != instance_id || read_revision != revision {
        return Err(INVALID_AVAILABILITY);
    }
    match (status, state) {
        (200, AvailabilityState::Disabled) => Ok(ProjectDraftAvailability::Disabled),
        (404, AvailabilityState::Missing) => Ok(ProjectDraftAvailability::Missing),
        (409, AvailabilityState::Stale) => Ok(ProjectDraftAvailability::Stale),
        _ => Err(INVALID_AVAILABILITY),
    }
}

fn replace_command_body(
    instance_id: &str,
    expected_revision: &str,
    command_path: &str,
    command_args: &[String],
) -> PreviewResult<Vec<u8>> {
    validate_mutation(instance_id, expected_revision)?;
    let command = crate::acp_draft::validate_command(
        command_path,
        command_args.iter().map(String::as_str).collect(),
    )?;
    if command.executable != command_path || trim_acp_display_name(command_path) != command_path {
        return Err(INVALID);
    }
    encode(&json!({
        "instanceId": instance_id,
        "expectedRevision": expected_revision,
        "commandPath": command_path,
        "commandArgs": command_args,
    }))
}

fn validate_list(drafts: Vec<SavedAcpDraft>) -> PreviewResult<Vec<SavedAcpDraft>> {
    if drafts.iter().any(|row| row.source != AcpDraftSource::Local) {
        return Err(INVALID_LIST);
    }
    validate_saved_acp_drafts(drafts).map_err(|_| INVALID_LIST)
}

fn http_error(error: ureq::Error, read_only: bool) -> &'static str {
    match error {
        ureq::Error::StatusCode(400) => "The server rejected the native ACP draft request.",
        ureq::Error::StatusCode(401 | 403) => {
            "This session cannot access native ACP draft storage."
        }
        ureq::Error::StatusCode(404) => "This native ACP draft or draft storage is not available.",
        ureq::Error::StatusCode(409) => {
            "The draft changed, this ID exists, or storage is full. Refresh the list."
        }
        ureq::Error::StatusCode(413) => "The native ACP draft request is too large.",
        _ if read_only => "Could not load native ACP drafts.",
        _ => UNCERTAIN,
    }
}

impl Session {
    pub fn can_manage_project_drafts(&self) -> bool {
        self.can_edit_projects() && self.project_acp_drafts
    }

    fn project_draft_origin(&self) -> PreviewResult<String> {
        if !self.can_manage_project_drafts() {
            return Err(DISABLED);
        }
        self.project_origin()
    }

    /// Search or browse the bundled display-only ACP catalog over loopback.
    /// This never connects to a live registry or starts an agent.
    pub fn project_registry_search(&self, query: &str) -> PreviewResult<RegistryResults> {
        let origin = self.project_draft_origin()?;
        let query = registry_query(query)?;
        let mut response = match http_agent()
            .get(format!("{origin}{REGISTRY_PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .query("q", query)
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(404)) => return Ok(RegistryResults::Disabled),
            Err(ureq::Error::StatusCode(401 | 403)) => {
                return Err("This session cannot read the bundled ACP catalog.");
            }
            Err(ureq::Error::StatusCode(400)) => {
                return Err("The server rejected the bundled ACP catalog query.");
            }
            Err(_) => return Err("Could not read the bundled ACP catalog."),
        };
        if response.status().as_u16() != 200 {
            return Err(INVALID_REGISTRY);
        }
        let catalog: BundledRegistry = response
            .body_mut()
            .with_config()
            .limit(ACP_DRAFT_REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID_REGISTRY)?;
        catalog.checked().map(RegistryResults::Available)
    }

    pub fn project_drafts(&self) -> PreviewResult<Vec<SavedAcpDraft>> {
        let origin = self.project_draft_origin()?;
        let mut response = http_agent()
            .get(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| http_error(error, true))?;
        if response.status().as_u16() != 200 {
            return Err(INVALID_LIST);
        }
        let list: SavedAcpDrafts = response
            .body_mut()
            .with_config()
            .limit(ACP_DRAFT_REPLY_LIMIT)
            .read_json()
            .map_err(|_| INVALID_LIST)?;
        validate_list(list.drafts)
    }

    /// Read one exact saved, disabled draft revision. This is not a readiness
    /// probe, and the response cannot enable, inspect, or run a provider.
    pub(crate) fn project_draft_availability(
        &self,
        instance_id: &str,
        revision: &str,
    ) -> PreviewResult<ProjectDraftAvailability> {
        let origin = self.project_draft_origin()?;
        validate_mutation(instance_id, revision)?;
        let mut response = http_agent()
            .get(format!(
                "{origin}{PATH}/{instance_id}/{revision}/availability"
            ))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .config()
            .http_status_as_error(false)
            .build()
            .call()
            .map_err(|_| AVAILABILITY_UNAVAILABLE)?;
        let status = response.status().as_u16();
        if matches!(status, 401 | 403) {
            return Err("This session cannot check native ACP draft availability.");
        }
        if !matches!(status, 200 | 404 | 409) {
            return Err(AVAILABILITY_UNAVAILABLE);
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(AVAILABILITY_REPLY_LIMIT as u64)
            .read_to_vec()
            .map_err(|_| INVALID_AVAILABILITY)?;
        decode_availability(status, &body, instance_id, revision)
    }

    pub fn project_draft_create(&self, wire: Value) -> PreviewResult<String> {
        let origin = self.project_draft_origin()?;
        let (body, expected_id) = create_body(wire)?;
        let mut response = self.project_draft_post(&origin, PATH, &body)?;
        if response.status().as_u16() != 201 {
            return Err(INVALID_SAVE);
        }
        let receipt: SavedAcpDraftId = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| INVALID_SAVE)?;
        if receipt.enabled
            || !valid_acp_instance_id(&receipt.instance_id)
            || expected_id.is_some_and(|expected| expected != receipt.instance_id)
        {
            return Err(INVALID_SAVE);
        }
        Ok(receipt.instance_id)
    }

    pub fn project_draft_rename(
        &self,
        instance_id: &str,
        expected_revision: &str,
        display_name: Option<&str>,
    ) -> PreviewResult<()> {
        let origin = self.project_draft_origin()?;
        validate_mutation(instance_id, expected_revision)?;
        if display_name.is_some_and(|name| !valid_acp_display_name(name)) {
            return Err("Use a trimmed display name up to 256 bytes without control characters.");
        }
        let body = encode(&json!({
            "instanceId": instance_id,
            "expectedRevision": expected_revision,
            "displayName": display_name,
        }))?;
        self.project_draft_no_content(&origin, RENAME_PATH, &body)
    }

    pub(crate) fn validate_project_draft_replacement(
        instance_id: &str,
        expected_revision: &str,
        command_path: &str,
        command_args: &[String],
    ) -> PreviewResult<()> {
        replace_command_body(instance_id, expected_revision, command_path, command_args).map(|_| ())
    }

    pub fn project_acp_draft_replace_command(
        &self,
        instance_id: &str,
        expected_revision: &str,
        command_path: &str,
        command_args: &[String],
    ) -> PreviewResult<()> {
        let origin = self.project_draft_origin()?;
        let body =
            replace_command_body(instance_id, expected_revision, command_path, command_args)?;
        self.project_draft_no_content(&origin, COMMAND_PATH, &body)
    }

    pub fn project_draft_remove(
        &self,
        instance_id: &str,
        expected_revision: &str,
    ) -> PreviewResult<()> {
        let origin = self.project_draft_origin()?;
        validate_mutation(instance_id, expected_revision)?;
        let body = encode(&json!({
            "instanceId": instance_id,
            "expectedRevision": expected_revision,
        }))?;
        self.project_draft_no_content(&origin, REMOVE_PATH, &body)
    }

    fn project_draft_no_content(
        &self,
        origin: &str,
        path: &'static str,
        body: &[u8],
    ) -> PreviewResult<()> {
        let response = self.project_draft_post(origin, path, body)?;
        if response.status().as_u16() != 204 {
            return Err(UNCERTAIN);
        }
        Ok(())
    }

    fn project_draft_post(
        &self,
        origin: &str,
        path: &'static str,
        body: &[u8],
    ) -> PreviewResult<ureq::http::Response<ureq::Body>> {
        // A fresh loopback agent, no redirects, no app-level retry. Report only
        // static diagnostics; neither the draft command nor server errors echo.
        http_agent()
            .post(format!("{origin}{path}"))
            .header("Origin", origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|error| http_error(error, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REV: &str = "9ae53e94-8bf4-40d7-a63c-4d0038f3b187";

    #[test]
    fn project_provider_replacement_encodes_only_new_literal_command_and_revision() {
        let args = vec!["".to_owned(), " --flag ".to_owned(), " --flag ".to_owned()];
        let body = replace_command_body("local-acp", REV, "/not run/./fake", &args).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "instanceId":"local-acp",
                "expectedRevision":REV,
                "commandPath":"/not run/./fake",
                "commandArgs":["", " --flag ", " --flag "],
            })
        );
        assert!(replace_command_body("local-acp", REV, " path ", &args).is_err());
        assert!(replace_command_body("local-acp", "stale", "path", &args).is_err());
        assert!(replace_command_body("local-acp", REV, "path", &[]).is_ok());
        assert!(replace_command_body("local-acp", REV, "path", &vec!["x".repeat(512); 2]).is_err());
        assert!(replace_command_body("local-acp", REV, "path", &["literal\nline".into()]).is_err());
    }

    fn session(metadata: bool, drafts: bool) -> Session {
        Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: "unused".into(),
            writable: true,
            acp_drafts_writable: true,
            project_metadata_write: metadata,
            project_synthetic_chat: true,
            project_generated_composer: false,
            project_acp_drafts: drafts,
        }
    }

    #[test]
    fn project_draft_scope_is_separate_from_old_drafts_and_chat() {
        for (metadata, drafts) in [(false, true), (true, false), (false, false)] {
            let session = session(metadata, drafts);
            assert!(!session.can_manage_project_drafts());
            assert_eq!(session.project_drafts(), Err(DISABLED));
            assert_eq!(session.project_draft_create(json!({})), Err(DISABLED));
            assert_eq!(
                session.project_draft_rename("local", REV, None),
                Err(DISABLED)
            );
            assert_eq!(session.project_draft_remove("local", REV), Err(DISABLED));
        }
        let active = session(true, true);
        assert!(active.can_manage_project_drafts());
        assert!(active.project_draft_remove("local", "old-token").is_err());
        let remote = Session {
            server: "192.0.2.1:9".parse().unwrap(),
            ..active
        };
        assert_eq!(
            remote.project_drafts(),
            Err("Use a loopback native metadata server.")
        );
    }

    #[test]
    fn availability_is_exactly_bound_to_one_disabled_draft_revision() {
        const OTHER: &str = "0ea1b8e3-3050-4d6b-b52a-ae35fa1078e8";
        let receipt = json!({"instanceId":"local-preview","revision":REV,"state":"disabled"});
        let decode = |value: Value| {
            let bytes = serde_json::to_vec(&value).unwrap();
            decode_availability(200, &bytes, "local-preview", REV)
        };
        assert_eq!(
            decode(receipt.clone()),
            Ok(ProjectDraftAvailability::Disabled)
        );
        for (key, value) in [
            ("instanceId", json!("other-preview")),
            ("revision", json!(OTHER)),
            ("state", json!("ready")),
            ("state", json!(null)),
            ("commandPath", json!("private literal")),
            ("capabilities", json!({})),
        ] {
            let mut wrong = receipt.clone();
            wrong[key] = value;
            assert_eq!(decode(wrong), Err(INVALID_AVAILABILITY));
        }
        let canonical = serde_json::to_string(&receipt).unwrap();
        let duplicate = format!(r#"{{"state":"ready",{}"#, &canonical[1..]);
        assert_eq!(
            decode_availability(200, duplicate.as_bytes(), "local-preview", REV),
            Err(INVALID_AVAILABILITY)
        );
        let oversized = format!("{}{}", canonical, " ".repeat(AVAILABILITY_REPLY_LIMIT));
        assert_eq!(
            decode_availability(200, oversized.as_bytes(), "local-preview", REV),
            Err(INVALID_AVAILABILITY)
        );
    }

    #[test]
    fn availability_fails_closed_without_scope_and_preserves_read_only_conflicts() {
        for (metadata, drafts) in [(false, true), (true, false), (false, false)] {
            assert_eq!(
                session(metadata, drafts).project_draft_availability("local", REV),
                Err(DISABLED)
            );
        }
        let active = session(true, true);
        for (id, revision) in [("../local", REV), ("local?x=1", REV), ("local", "stale")] {
            assert_eq!(
                active.project_draft_availability(id, revision),
                Err("This native ACP draft ID or revision is invalid.")
            );
        }
        for (status, state, expected) in [
            (404, "missing", ProjectDraftAvailability::Missing),
            (409, "stale", ProjectDraftAvailability::Stale),
        ] {
            let receipt = json!({"instanceId":"local","revision":REV,"state":state});
            let bytes = serde_json::to_vec(&receipt).unwrap();
            assert_eq!(
                decode_availability(status, &bytes, "local", REV),
                Ok(expected)
            );
            for mismatch in [200, 301, 401, 500] {
                assert_eq!(
                    decode_availability(mismatch, &bytes, "local", REV),
                    Err(INVALID_AVAILABILITY)
                );
            }
            // A legacy or unmounted route's empty HTTP status is not evidence.
            assert_eq!(
                decode_availability(status, b"", "local", REV),
                Err(INVALID_AVAILABILITY)
            );
        }
    }

    #[test]
    fn bundled_registry_uses_project_scope_and_matches_query_budget() {
        for (metadata, drafts) in [(false, true), (true, false)] {
            assert!(matches!(
                session(metadata, drafts).project_registry_search(""),
                Err(DISABLED)
            ));
        }
        assert_eq!(registry_query(""), Ok(""));
        assert_eq!(registry_query("  claude  "), Ok("claude"));
        assert_eq!(registry_query(" literal +&%=é "), Ok("literal +&%=é"));
        assert!(registry_query(&"🍏".repeat(60)).is_ok());
        assert!(registry_query(&"🍏".repeat(61)).is_err());
        assert!(registry_query("\nclaude").is_err());
        assert!(registry_query("claude\0").is_err());
    }

    #[test]
    fn bundled_registry_admits_only_bounded_display_metadata() {
        let decode = |value: Value| {
            serde_json::from_value::<BundledRegistry>(value)
                .map_err(|_| INVALID_REGISTRY)
                .and_then(BundledRegistry::checked)
        };
        let example = json!({
            "id":"claude-code", "name":"Claude Code", "version":"Not checked",
            "description":"Bundled descriptive metadata",
        });
        assert!(decode(json!({"agents":[]})).unwrap().is_empty());
        let rows = decode(json!({"agents":[example.clone()]})).unwrap();
        assert_eq!(rows[0].id, "claude-code");
        assert_eq!(rows[0].version, "Not checked");
        assert!(decode(json!({"agents":[example.clone(),example.clone()]})).is_err());
        for (key, value) in [
            ("id", json!("../unsafe")),
            ("description", json!("x".repeat(1025))),
            ("installCommand", json!("not display data")),
            ("url", json!("https://example.invalid")),
        ] {
            let mut changed = example.clone();
            changed[key] = value;
            assert!(decode(json!({"agents":[changed]})).is_err());
        }
        assert!(decode(json!({"agents": [], "next": "unexpected"})).is_err());
        let mut overflow = Vec::new();
        for i in 0..=provider_ui::REGISTRY_LIMIT {
            let mut row = example.clone();
            row["id"] = json!(format!("row-{i}"));
            overflow.push(row);
        }
        assert!(decode(json!({"agents":overflow})).is_err());
    }

    #[test]
    fn project_create_is_strictly_local_inert_data_without_unknown_fields() {
        let allowed = json!({
            "selection": {"source":"local", "commandPath":"generated-preview", "commandArgs":["one argument"]},
            "label": "", "accentColor":"#aBcDeF", "instanceIdOverride":"local_2"
        });
        let (body, expected) = create_body(allowed.clone()).unwrap();
        assert_eq!(expected.as_deref(), Some("local_2"));
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), allowed);
        let mut oversized = allowed.clone();
        oversized["selection"]["commandArgs"] = json!(["x".repeat(512), "x".repeat(512)]);
        for bad in [
            oversized,
            json!({"selection":{"source":"registry","agentId":"sample"}}),
            json!({"selection":{"source":"local","commandPath":"generated","env":{}}}),
            json!({"selection":{"source":"local","commandPath":"generated","commandArgs":["bad\nvalue"]}}),
            json!({"selection":{"source":"local","commandPath":" "}}),
            json!({"selection":{"source":"local","commandPath":"generated"},"enabled":true}),
        ] {
            assert!(create_body(bad).is_err());
        }
    }

    #[test]
    fn project_draft_list_requires_local_disabled_provenance_and_never_decodes_readiness_or_commands()
     {
        let row = json!({
            "source": "local",
            "instanceId": "local-preview",
            "displayName": "Generated draft",
            "enabled": false,
            "revision": REV,
        });
        let decode = |wire: Value| {
            serde_json::from_value::<SavedAcpDrafts>(wire)
                .map_err(|_| INVALID_LIST)
                .and_then(|list| validate_list(list.drafts))
        };

        let metadata = decode(json!({"drafts": [row.clone()]})).unwrap();
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].instance_id, "local-preview");
        assert_eq!(metadata[0].display_name.as_deref(), Some("Generated draft"));
        assert_eq!(metadata[0].source, AcpDraftSource::Local);
        assert_eq!(metadata[0].revision, REV);
        assert!(metadata[0].is_disabled());

        for key in ["source", "enabled", "revision"] {
            let mut missing = row.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert_eq!(decode(json!({"drafts": [missing]})), Err(INVALID_LIST));
        }
        let sentinel = "PRIVATE_LITERAL_SENTINEL";
        for (key, extra) in [
            ("commandPath", json!(sentinel)),
            ("commandArgs", json!([sentinel])),
            ("config", json!({"commandPath":sentinel})),
            ("readiness", json!("ready")),
            ("version", json!("9.9.9")),
        ] {
            let mut altered = row.clone();
            altered[key] = extra;
            assert_eq!(
                decode(json!({"drafts":[altered]})),
                Err(INVALID_LIST),
                "{key}"
            );
        }
        assert_eq!(
            decode(json!({"drafts":[row], "commandPath":sentinel})),
            Err(INVALID_LIST)
        );
    }

    #[test]
    fn project_draft_command_uses_only_the_captured_revision_and_reports_stale_conflicts_statically()
     {
        let fresh_revision = "0ea1b8e3-3050-4d6b-b52a-ae35fa1078e8";
        let command = "INERT_REPLACEMENT_SENTINEL";
        let args = ["inert literal argument".to_owned()];
        for revision in [REV, fresh_revision] {
            let body = replace_command_body("local-preview", revision, command, &args).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({
                    "instanceId": "local-preview",
                    "expectedRevision": revision,
                    "commandPath": command,
                    "commandArgs": args,
                })
            );
        }
        // A valid-but-stale UUID is a server conflict, not an encoder check.
        // Do not report server bodies, command text, or either revision.
        let conflict = http_error(ureq::Error::StatusCode(409), false);
        assert_eq!(
            conflict,
            "The draft changed, this ID exists, or storage is full. Refresh the list."
        );
        assert!(
            [REV, fresh_revision, command]
                .iter()
                .all(|secret| !conflict.contains(secret))
        );
    }

    #[test]
    fn project_receipts_only_admit_distinct_disabled_local_rows_without_execution_text() {
        let row = json!({
            "source": "local", "instanceId": "row", "displayName": null, "enabled": false,
            "revision": REV,
        });
        let decode = |wire: Value| {
            serde_json::from_value::<Vec<SavedAcpDraft>>(wire)
                .map_err(|_| INVALID_LIST)
                .and_then(validate_list)
        };
        assert_eq!(decode(json!([row.clone()])).unwrap().len(), 1);
        assert!(decode(json!([row.clone(), row.clone()])).is_err());
        for (key, value) in [
            ("source", json!("registry")),
            ("enabled", json!(true)),
            ("commandPath", json!("do not echo")),
            ("revision", json!("stale")),
        ] {
            let mut altered = row.clone();
            altered[key] = value;
            assert!(decode(json!([altered])).is_err());
        }
    }
}
