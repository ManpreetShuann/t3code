//! Inert local provider drafts for the native project session, not execution.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ACP_DRAFT_REPLY_LIMIT, ACP_DRAFT_REQUEST_LIMIT, AcpDraftSource, PreviewResult, SavedAcpDraft,
    SavedAcpDraftId, SavedAcpDrafts, Session, http_agent, trim_acp_display_name,
    valid_acp_display_name, valid_acp_draft_revision, valid_acp_instance_id,
    validate_saved_acp_drafts,
};

pub(super) const SCOPE: &str = "native-projects:acp-drafts";
const PATH: &str = "/api/native-projects/acp-drafts";
const RENAME_PATH: &str = "/api/native-projects/acp-drafts/rename";
const REMOVE_PATH: &str = "/api/native-projects/acp-drafts/remove";
const DISABLED: &str = "Native ACP draft storage is not enabled in this session.";
const INVALID: &str = "Use a valid local ACP draft.";
const INVALID_LIST: &str = "The server returned an invalid native ACP draft list.";
const INVALID_SAVE: &str =
    "The server did not confirm this native ACP draft save. Refresh the list.";
const UNCERTAIN: &str =
    "Could not confirm the native ACP draft change. Refresh the list before retrying.";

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

    fn session(metadata: bool, drafts: bool) -> Session {
        Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: "unused".into(),
            writable: true,
            acp_drafts_writable: true,
            project_metadata_write: metadata,
            project_synthetic_chat: true,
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
