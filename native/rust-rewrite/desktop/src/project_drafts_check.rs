//! Generated acceptance for project-owned disabled ACP drafts.
//! This check deliberately refuses any populated catalog or draft store.
use serde_json::json;
use uuid::Uuid;

use crate::{
    provider_ui::RegistryResults,
    thread::{AcpDraftSource, ProjectDraftAvailability, Session},
};

pub fn check(session: &Session) -> Result<(), &'static str> {
    if !session.can_manage_project_drafts() {
        return Err("The disposable native project server did not enable ACP drafts.");
    }
    let catalog = session.project_snapshot()?;
    if catalog.sequence != 0
        || !catalog.projects.is_empty()
        || !catalog.threads.is_empty()
        || !session.project_drafts()?.is_empty()
    {
        return Err("Use an empty disposable catalog and provider draft store.");
    }

    check_registry(session)?;

    let id = format!("generated-acp-{}", Uuid::new_v4().simple());
    let created = session.project_draft_create(json!({
        "selection": {
            "source": "local",
            "commandPath": "/generated-preview/never-run",
            "commandArgs": ["--generated-value", "literal argument"],
        },
        "label": "Generated disabled ACP draft",
        "instanceIdOverride": id,
    }))?;
    if created != id {
        return Err("Draft creation did not confirm the exact generated identifier.");
    }
    let initial = session.project_drafts()?;
    let [draft] = initial.as_slice() else {
        return Err("Expected exactly one disposable native project provider draft.");
    };
    if draft.instance_id != id
        || draft.source != AcpDraftSource::Local
        || !draft.is_disabled()
        || draft.display_name.as_deref() != Some("Generated disabled ACP draft")
    {
        return Err("The native client did not reload the generated disabled local draft.");
    }

    if session.project_draft_availability(&id, &draft.revision)?
        != ProjectDraftAvailability::Disabled
    {
        return Err("The exact saved draft did not report disabled.");
    }
    session.project_draft_rename(&id, &draft.revision, Some("Generated rename"))?;
    let renamed = session.project_drafts()?;
    let [new] = renamed.as_slice() else {
        return Err("Renaming must preserve exactly one disabled ACP draft.");
    };
    if new.instance_id != id
        || new.revision == draft.revision
        || new.display_name.as_deref() != Some("Generated rename")
        || !new.is_disabled()
    {
        return Err("The native client did not receive the exact renamed draft.");
    }
    if session.project_draft_availability(&id, &draft.revision)? != ProjectDraftAvailability::Stale
        || session.project_draft_availability(&id, &new.revision)?
            != ProjectDraftAvailability::Disabled
    {
        return Err("The availability read did not distinguish stale and current revisions.");
    }
    if session.project_draft_remove(&id, &draft.revision).is_ok()
        || session.project_drafts()? != renamed
    {
        return Err("The stale revision changed the stored draft.");
    }
    let arguments = vec!["literal with space".into(), String::new(), "café".into()];
    let path = "/generated-preview/replacement-never-run";
    session.project_acp_draft_replace_command(&id, &new.revision, path, &arguments)?;
    let replaced = session.project_drafts()?;
    let [replacement] = replaced.as_slice() else {
        return Err("Command replacement must preserve exactly one disabled draft.");
    };
    if replacement.instance_id != id
        || replacement.revision == new.revision
        || replacement.source != AcpDraftSource::Local
        || replacement.display_name != new.display_name
        || !replacement.is_disabled()
    {
        return Err("Command replacement did not preserve the original disabled identity.");
    }
    session.project_acp_draft_replace_command(&id, &replacement.revision, path, &arguments)?;
    if session
        .project_acp_draft_replace_command(&id, &new.revision, path, &arguments)
        .is_ok()
        || session.project_drafts()? != replaced
    {
        return Err("Exact replacement replay or stale revision changed the draft.");
    }
    session.project_draft_remove(&id, &replacement.revision)?;
    if session.project_draft_availability(&id, &replacement.revision)?
        != ProjectDraftAvailability::Missing
    {
        return Err("The removed draft did not report missing.");
    }
    if !session.project_drafts()?.is_empty() || session.project_snapshot()? != catalog {
        return Err("Draft removal did not preserve the original disposable catalog.");
    }

    println!("Saved, renamed, replaced the command and removed a disabled local ACP draft.");
    Ok(())
}

fn check_registry(session: &Session) -> Result<(), &'static str> {
    let RegistryResults::Available(browse) = session.project_registry_search("")? else {
        return Err("The bundled ACP reference list was not available.");
    };
    if browse.is_empty() || browse.iter().any(|entry| entry.version != "Not checked") {
        return Err("The bundled reference list implied unverified provider versions.");
    }
    let RegistryResults::Available(search) = session.project_registry_search("OpenCode")? else {
        return Err("The bundled ACP reference search was not available.");
    };
    if search.first().map(|entry| entry.id.as_str()) != Some("opencode")
        || !search.iter().any(|entry| entry.id == "opencode-v2")
    {
        return Err("The bundled ACP reference search did not rank the exact name first.");
    }
    if !matches!(
        session.project_registry_search("unmatched-generated-registry-term")?,
        RegistryResults::Available(entries) if entries.is_empty()
    ) {
        return Err("An unmatched ACP reference search did not return an empty list.");
    }
    Ok(())
}
