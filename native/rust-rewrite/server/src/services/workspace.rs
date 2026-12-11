//! The workspace family: every `workspace.*` method, the project methods `projects.createNew`
//! and `projects.mutate`, repository cloning with its progress subscription, and the worktree
//! setup subscription.
//!
//! Payloads are decoded field for field against the pinned Effect schemas; a payload that does
//! not decode fails with a tagged error from the method's own error union, or, for a method whose
//! union cannot express one, with the invalid-payload marker the connection turns into the defect
//! the original's RPC layer raises before a handler runs.
//!
//! On-disk state lives under `<state_dir>/workspace/`: the project rows and their command
//! receipts, the worktree-layout approvals, and the task-folder records.

mod clone;
mod folders;
mod git;
mod layout;
mod named;
mod paths;
mod projection;
mod store;
mod t3file;
mod worktree_container;

use std::path::Path;

use serde_json::{Map, Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use folders::TrackedFolder;
use store::{CreateInput, ProjectError, UpdateInput};

const FILES_READ: &str = "filesystem:read";
const OPERATE: &str = "orchestration:operate";
const READ: &str = "orchestration:read";
const SETTINGS_WRITE: &str = "settings:write";
const SOURCE_CONTROL_WRITE: &str = "source-control:write";
const TERMINAL_OPERATE: &str = "terminal:operate";

const LAYOUT_KINDS: [&str; 2] = ["create", "remove"];
const CLONE_PROTOCOLS: [&str; 3] = ["auto", "ssh", "https"];
const THREAD_ENV_MODES: [&str; 2] = ["local", "worktree"];
const SCRIPT_ICONS: [&str; 6] = ["play", "test", "lint", "configure", "build", "debug"];
const ICON_COLORS: [&str; 18] = [
    "gray", "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan", "sky",
    "blue", "indigo", "violet", "purple", "fuchsia", "pink", "rose",
];
const LAYOUT_COMMAND_MAX: usize = 4096;
const PROJECT_NAME_MAX: usize = 200;
const FOLDER_NAME_MAX: usize = 128;

// ---------------------------------------------------------------- tagged errors

/// `WorkspaceFoldersError`.
fn folders_error(operation: &str, detail: impl Into<String>) -> Value {
    json!({
        "_tag": "WorkspaceFoldersError",
        "operation": operation,
        "detail": detail.into(),
    })
}

/// `TaskFolderError`.
fn task_folder_error(operation: &str, detail: impl Into<String>) -> Value {
    json!({
        "_tag": "TaskFolderError",
        "operation": operation,
        "detail": detail.into(),
    })
}

/// `OrchestrationDispatchCommandError`.
fn command_error(message: impl Into<String>) -> Value {
    json!({"_tag": "OrchestrationDispatchCommandError", "message": message.into()})
}

/// `ProjectMutationError`.
fn mutation_error(command_id: &str, message: impl Into<String>) -> Value {
    json!({
        "_tag": "ProjectMutationError",
        "commandId": command_id,
        "message": message.into(),
    })
}

/// `SourceControlRepositoryError`.
fn repository_error(operation: &str, provider: &str, detail: impl Into<String>) -> Value {
    json!({
        "_tag": "SourceControlRepositoryError",
        "provider": provider,
        "operation": operation,
        "detail": detail.into(),
    })
}

/// For a method whose error union cannot carry a payload refusal. The connection turns a tag
/// ending in `InvalidPayload` into the defect the original's RPC layer raises.
fn invalid_payload(message: String) -> Value {
    json!({"_tag": "WorkspaceRpcInvalidPayload", "message": message})
}

// ---------------------------------------------------------------- payload decoding

/// One payload object; each accessor applies the matching Effect schema. Unknown keys are
/// ignored, as Effect's default `onExcessProperty: "ignore"` does.
struct Payload<'a> {
    tag: &'a str,
    fields: &'a Map<String, Value>,
}

type Decoded<T> = Result<T, String>;

impl<'a> Payload<'a> {
    fn new(tag: &'a str, payload: &'a Value) -> Decoded<Self> {
        payload
            .as_object()
            .map(|fields| Self { tag, fields })
            .ok_or_else(|| format!("Invalid {tag} payload: expected an object."))
    }

    fn of(tag: &'a str, fields: &'a Map<String, Value>) -> Self {
        Self { tag, fields }
    }

    fn invalid(&self, key: &str, expected: &str) -> String {
        format!("Invalid {} payload: `{key}` must be {expected}.", self.tag)
    }

    /// `Schema.optional` accepts an absent key, never `null`.
    fn get(&self, key: &str) -> Option<&'a Value> {
        self.fields.get(key)
    }

    fn string(&self, key: &str, expected: &str) -> Decoded<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(self.invalid(key, expected)),
        }
    }

    /// `TrimmedNonEmptyString`: trimmed, then refused when blank.
    fn trimmed(&self, key: &str) -> Decoded<String> {
        self.optional_trimmed(key)?
            .ok_or_else(|| self.invalid(key, "a non-blank string"))
    }

    fn optional_trimmed(&self, key: &str) -> Decoded<Option<String>> {
        match self.string(key, "a non-blank string")? {
            None => Ok(None),
            Some(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
            Some(_) => Err(self.invalid(key, "a non-blank string")),
        }
    }

    fn bounded_trimmed(&self, key: &str, max: usize) -> Decoded<String> {
        let text = self.trimmed(key)?;
        if text.encode_utf16().count() > max {
            return Err(self.invalid(
                key,
                &format!("a non-blank string of at most {max} characters"),
            ));
        }
        Ok(text)
    }

    /// `NonBlankString`: keeps edge whitespace, refuses a blank string.
    fn non_blank(&self, key: &str) -> Decoded<String> {
        match self.string(key, "a non-blank string")? {
            Some(text) if !text.trim().is_empty() => Ok(text.to_owned()),
            _ => Err(self.invalid(key, "a non-blank string")),
        }
    }

    /// A required `Schema.String`, which accepts the empty string.
    fn any_string(&self, key: &str) -> Decoded<String> {
        self.string(key, "a string")?
            .map(str::to_owned)
            .ok_or_else(|| self.invalid(key, "a string"))
    }

    fn flag(&self, key: &str) -> Decoded<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(self.invalid(key, "a boolean")),
        }
    }

    fn literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<Option<&'static str>> {
        let expected = format!("one of {}", allowed.join(", "));
        match self.string(key, &expected)? {
            None => Ok(None),
            Some(text) => allowed
                .iter()
                .find(|candidate| **candidate == text)
                .map(|found| Some(*found))
                .ok_or_else(|| self.invalid(key, &expected)),
        }
    }

    fn required_literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<&'static str> {
        self.literal(key, allowed)?
            .ok_or_else(|| self.invalid(key, &format!("one of {}", allowed.join(", "))))
    }

    fn array(&self, key: &str) -> Decoded<Option<&'a Vec<Value>>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Array(entries)) => Ok(Some(entries)),
            Some(_) => Err(self.invalid(key, "an array")),
        }
    }

    fn object(&self, key: &str) -> Decoded<&'a Map<String, Value>> {
        match self.get(key) {
            Some(Value::Object(fields)) => Ok(fields),
            _ => Err(self.invalid(key, "an object")),
        }
    }

    /// `Schema.optional(Schema.NullOr(T))`: absent is `None`, null is `Some(None)`.
    fn nullable<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&'a Value) -> Decoded<T>,
    ) -> Decoded<Option<Option<T>>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(value) => decode(value).map(|decoded| Some(Some(decoded))),
        }
    }
}

/// `ProjectAddedFolders`: absolute paths with a bounded name, capped in length.
fn decode_added_folders(tag: &str, key: &str, entries: &[Value]) -> Decoded<Vec<TrackedFolder>> {
    if entries.len() > folders::TRACKED_FOLDERS_MAX {
        return Err(format!(
            "Invalid {tag} payload: `{key}` must hold at most {} folders.",
            folders::TRACKED_FOLDERS_MAX
        ));
    }
    entries
        .iter()
        .map(|entry| {
            let fields = entry.as_object().ok_or_else(|| {
                format!("Invalid {tag} payload: `{key}` entries must be objects.")
            })?;
            let folder = Payload::of(tag, fields);
            Ok(TrackedFolder {
                path: folder.non_blank("path")?,
                name: folder.bounded_trimmed("name", FOLDER_NAME_MAX)?,
                discovered: false,
            })
        })
        .collect()
}

/// `ProjectScript`.
fn decode_scripts(tag: &str, entries: &[Value]) -> Decoded<Vec<Value>> {
    entries
        .iter()
        .map(|entry| {
            let fields = entry.as_object().ok_or_else(|| {
                format!("Invalid {tag} payload: `scripts` entries must be objects.")
            })?;
            let script = Payload::of(tag, fields);
            let mut out = json!({
                "id": script.trimmed("id")?,
                "name": script.trimmed("name")?,
                "command": script.trimmed("command")?,
                "icon": script.required_literal("icon", &SCRIPT_ICONS)?,
                "runOnWorktreeCreate": script
                    .flag("runOnWorktreeCreate")?
                    .ok_or_else(|| script.invalid("runOnWorktreeCreate", "a boolean"))?,
            });
            for key in ["runOnSettle", "stopOnSettle", "async", "autoOpenPreview"] {
                if let Some(value) = script.flag(key)? {
                    out[key] = json!(value);
                }
            }
            if let Some(url) = script.optional_trimmed("previewUrl")? {
                out["previewUrl"] = json!(url);
            }
            Ok(out)
        })
        .collect()
}

/// `ProjectIconOverride`.
fn decode_project_icon(tag: &str, value: &Value) -> Decoded<Value> {
    let fields = value
        .as_object()
        .ok_or_else(|| format!("Invalid {tag} payload: `projectIcon` must be an object."))?;
    let icon = Payload::of(tag, fields);
    match icon.required_literal("kind", &["lucide", "emoji", "monogram"])? {
        "lucide" => {
            let name = icon.bounded_trimmed("name", 64)?;
            if !is_lucide_name(&name) {
                return Err(icon.invalid("name", "a lowercase, hyphen-separated icon name"));
            }
            Ok(json!({
                "kind": "lucide",
                "name": name,
                "color": icon.required_literal("color", &ICON_COLORS)?,
            }))
        }
        "emoji" => Ok(json!({
            "kind": "emoji",
            "emoji": icon.bounded_trimmed("emoji", 32)?,
        })),
        _ => {
            let text = icon.bounded_trimmed("text", 32)?;
            if !is_monogram_text(&text) {
                return Err(icon.invalid("text", "letters, digits and combining marks only"));
            }
            Ok(json!({
                "kind": "monogram",
                "text": text,
                "color": icon.required_literal("color", &ICON_COLORS)?,
            }))
        }
    }
}

/// `ProjectLucideIconName`: `^[a-z0-9]+(?:-[a-z0-9]+)*$`.
fn is_lucide_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        })
}

/// `ProjectMonogramText`: a letter or digit, then letters, digits, marks or the two joiners.
fn is_monogram_text(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphanumeric())
        && chars.all(|ch| {
            ch.is_alphanumeric()
                || matches!(ch, '\u{200c}' | '\u{200d}')
                || ('\u{300}'..='\u{36f}').contains(&ch)
        })
}

/// `ModelSelection`: the source shape, decoded to the wire shape clients read back.
fn decode_model_selection(tag: &str, value: &Value) -> Decoded<Value> {
    let fields = value.as_object().ok_or_else(|| {
        format!("Invalid {tag} payload: `defaultModelSelection` must be an object.")
    })?;
    let selection = Payload::of(tag, fields);
    // `instanceId` falls back to a string `provider`, as the original's decode does.
    let instance = match selection.get("instanceId") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => None,
        None => match selection.get("provider") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        },
    };
    let instance = instance
        .map(|text| text.trim().to_owned())
        .filter(|text| is_provider_slug(text))
        .ok_or_else(|| selection.invalid("instanceId", "a provider instance slug"))?;
    let mut out = json!({"instanceId": instance, "model": selection.trimmed("model")?});
    match selection.get("options") {
        None | Some(Value::Null) => {}
        Some(options) => out["options"] = json!(decode_option_selections(tag, options)?),
    }
    Ok(out)
}

/// `ProviderInstanceId`: `^[a-zA-Z][a-zA-Z0-9_-]*$`, at most 64 characters.
fn is_provider_slug(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    text.encode_utf16().count() <= 64
        && first.is_ascii_alphabetic()
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// `ProviderOptionSelections`: the array form, or the legacy object form coerced to it.
fn decode_option_selections(tag: &str, value: &Value) -> Decoded<Vec<Value>> {
    let refused = || format!("Invalid {tag} payload: `options` must be option selections.");
    match value {
        Value::Array(entries) => entries
            .iter()
            .map(|entry| {
                let fields = entry.as_object().ok_or_else(refused)?;
                let option = Payload::of(tag, fields);
                let id = option.trimmed("id")?;
                let selected = match option.get("value") {
                    Some(Value::String(text)) if !text.trim().is_empty() => json!(text.trim()),
                    Some(Value::Bool(flag)) => json!(flag),
                    _ => return Err(refused()),
                };
                Ok(json!({"id": id, "value": selected}))
            })
            .collect(),
        Value::Object(record) => Ok(record
            .iter()
            .filter_map(|(key, entry)| {
                let id = key.trim();
                if id.is_empty() {
                    return None;
                }
                match entry {
                    Value::String(text) if !text.trim().is_empty() => {
                        Some(json!({"id": id, "value": text.trim()}))
                    }
                    Value::Bool(flag) => Some(json!({"id": id, "value": flag})),
                    _ => None,
                }
            })
            .collect()),
        _ => Err(refused()),
    }
}

/// One decoded `ProjectMutation`.
enum Mutation {
    Create(CreateInput),
    Update(UpdateInput),
    Delete {
        command_id: String,
        project_id: String,
        force: bool,
    },
}

impl Mutation {
    fn command_id(&self) -> &str {
        match self {
            Self::Create(input) => &input.command_id,
            Self::Update(input) => &input.command_id,
            Self::Delete { command_id, .. } => command_id,
        }
    }

    /// `requiredScopesForProjectMutation`: a saved script is a command the host will run, so it
    /// needs settings-write authority on top of orchestration:operate.
    fn required_scopes(&self) -> Vec<&'static str> {
        let scripts = match self {
            Self::Create(input) => input.scripts.is_some(),
            Self::Update(input) => input.scripts.is_some(),
            Self::Delete { .. } => false,
        };
        if scripts {
            vec![OPERATE, SETTINGS_WRITE]
        } else {
            vec![OPERATE]
        }
    }
}

fn decode_mutation(payload: &Value) -> Decoded<Mutation> {
    let tag = "projects.mutate";
    let fields = Payload::new(tag, payload)?;
    let command_id = fields.trimmed("commandId")?;
    let project_id = fields.trimmed("projectId")?;
    match fields.required_literal(
        "type",
        &["project.create", "project.update", "project.delete"],
    )? {
        "project.create" => Ok(Mutation::Create(CreateInput {
            command_id,
            project_id,
            title: fields.trimmed("title")?,
            workspace_root: fields.trimmed("workspaceRoot")?,
            create_workspace_root_if_missing: fields
                .flag("createWorkspaceRootIfMissing")?
                .unwrap_or(false),
            default_model_selection: fields.nullable("defaultModelSelection", |value| {
                decode_model_selection(tag, value)
            })?,
            scripts: match fields.array("scripts")? {
                None => None,
                Some(entries) => Some(decode_scripts(tag, entries)?),
            },
            tracked_folders: match fields.array("trackedFolders")? {
                None => None,
                Some(entries) => Some(decode_added_folders(tag, "trackedFolders", entries)?),
            },
        })),
        "project.update" => Ok(Mutation::Update(UpdateInput {
            command_id,
            project_id,
            title: fields.optional_trimmed("title")?,
            workspace_root: fields.optional_trimmed("workspaceRoot")?,
            default_model_selection: fields.nullable("defaultModelSelection", |value| {
                decode_model_selection(tag, value)
            })?,
            auto_pull: fields.flag("autoPull")?,
            project_icon: fields
                .nullable("projectIcon", |value| decode_project_icon(tag, value))?,
            favicon_path: fields.nullable("faviconPath", |value| match value {
                Value::String(text) if !text.trim().is_empty() => Ok(text.trim().to_owned()),
                _ => Err(fields.invalid("faviconPath", "a non-blank string or null")),
            })?,
            default_thread_env_mode: fields.nullable(
                "defaultThreadEnvMode",
                |value| match value
                    .as_str()
                    .filter(|text| THREAD_ENV_MODES.contains(text))
                {
                    Some(mode) => Ok(mode.to_owned()),
                    None => Err(fields.invalid("defaultThreadEnvMode", "local, worktree or null")),
                },
            )?,
            scripts: match fields.array("scripts")? {
                None => None,
                Some(entries) => Some(decode_scripts(tag, entries)?),
            },
            tracked_folders: match fields.array("trackedFolders")? {
                None => None,
                Some(entries) => Some(decode_added_folders(tag, "trackedFolders", entries)?),
            },
            track_folders: match fields.array("trackFolders")? {
                None => None,
                Some(entries) => Some(decode_added_folders(tag, "trackFolders", entries)?),
            },
            untrack_folders: match fields.array("untrackFolders")? {
                None => None,
                Some(entries) => Some(
                    entries
                        .iter()
                        .map(|entry| {
                            entry
                                .as_str()
                                .filter(|text| !text.trim().is_empty())
                                .map(str::to_owned)
                                .ok_or_else(|| {
                                    fields
                                        .invalid("untrackFolders", "an array of non-blank strings")
                                })
                        })
                        .collect::<Decoded<Vec<String>>>()?,
                ),
            },
            pinned: fields.flag("pinned")?,
            archived: fields.flag("archived")?,
        })),
        _ => {
            let force = fields.flag("force")?.unwrap_or(false);
            Ok(Mutation::Delete {
                command_id,
                project_id,
                force,
            })
        }
    }
}

// ---------------------------------------------------------------- routing

/// Which scope a tag needs, and which tagged error it reports for a refusal.
struct Route {
    scope: &'static str,
    refusal: Refusal,
}

#[derive(Clone, Copy)]
enum Refusal {
    Folders(&'static str),
    TaskFolder(&'static str),
    Command,
    Mutation,
    Repository(&'static str),
    /// No member of the union fits, so the connection raises a defect.
    Defect,
}

impl Refusal {
    fn error(self, tag: &str, detail: String) -> Value {
        match self {
            Self::Folders(operation) => folders_error(operation, detail),
            Self::TaskFolder(operation) => task_folder_error(operation, detail),
            Self::Command => command_error(detail),
            Self::Mutation => mutation_error("", detail),
            Self::Repository(operation) => repository_error(operation, "unknown", detail),
            Self::Defect => invalid_payload(format!("{tag}: {detail}")),
        }
    }
}

fn route(tag: &str) -> Option<Route> {
    let (scope, refusal) = match tag {
        "workspace.listFolders" => (FILES_READ, Refusal::Folders("list")),
        "workspace.scanFolders" => (FILES_READ, Refusal::Folders("scan")),
        "workspace.taskFolder" => (FILES_READ, Refusal::TaskFolder("read")),
        "workspace.layoutCommands" => (FILES_READ, Refusal::TaskFolder("read")),
        "workspace.addTaskFolderRepository" => {
            (SOURCE_CONTROL_WRITE, Refusal::TaskFolder("add-repository"))
        }
        "workspace.approveLayoutCommands" => (TERMINAL_OPERATE, Refusal::TaskFolder("approve")),
        "projects.createNew" => (OPERATE, Refusal::Command),
        "projects.createFromThread" => (OPERATE, Refusal::Command),
        "threads.moveWorkspace" => (OPERATE, Refusal::Command),
        "projects.mutate" => (OPERATE, Refusal::Mutation),
        "projectClone.start" => (SOURCE_CONTROL_WRITE, Refusal::Repository("cloneRepository")),
        "projectClone.retry" => (SOURCE_CONTROL_WRITE, Refusal::Repository("cloneRepository")),
        "projectClone.cancel" => (SOURCE_CONTROL_WRITE, Refusal::Defect),
        "subscribeProjectClones" => (READ, Refusal::Defect),
        "subscribeWorktreeSetup" => (READ, Refusal::Defect),
        "worktreeSetup.cancel" => (OPERATE, Refusal::Defect),
        _ => return None,
    };
    Some(Route { scope, refusal })
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let route = route(tag)?;
    // The original reads the mutation to decide its scopes, so it is decoded first there too.
    if tag == "projects.mutate" {
        let mutation = match decode_mutation(payload) {
            Ok(mutation) => mutation,
            Err(detail) => return Some(Dispatch::Failure(mutation_error("", detail))),
        };
        for scope in mutation.required_scopes() {
            if !ctx.has_scope(scope) {
                return Some(missing_scope(scope));
            }
        }
        return Some(Box::pin(mutate(ctx, mutation)).await);
    }
    if !ctx.has_scope(route.scope) {
        return Some(missing_scope(route.scope));
    }
    Some(match Box::pin(run(ctx, tag, payload)).await {
        Ok(dispatch) => dispatch,
        Err(Refused::Payload(detail)) => Dispatch::Failure(route.refusal.error(tag, detail)),
        Err(Refused::Error(error)) => Dispatch::Failure(error),
    })
}

enum Refused {
    Payload(String),
    Error(Value),
}

impl From<String> for Refused {
    fn from(detail: String) -> Self {
        Self::Payload(detail)
    }
}

async fn run(ctx: &ServiceContext, tag: &str, payload: &Value) -> Result<Dispatch, Refused> {
    let fields = Payload::new(tag, payload)?;
    let state_dir = ctx.state_dir.as_path();
    let base = ctx.workspace_root.as_path();
    Ok(match tag {
        "workspace.listFolders" => {
            let project_id = fields.trimmed("projectId")?;
            let row = read_project(state_dir, &project_id, |detail| {
                Refused::Error(folders_error("list", detail))
            })
            .await?;
            let tracked: Vec<TrackedFolder> = row
                .tracked_folders
                .iter()
                .map(TrackedFolder::from)
                .collect();
            Dispatch::Success(json!({
                "folders": folders::list(&row.workspace_root, &tracked).await,
            }))
        }
        "workspace.scanFolders" => {
            let workspace_root = fields.trimmed("workspaceRoot")?;
            let scan = folders::scan(&workspace_root, folders::TRACKED_FOLDERS_MAX)
                .map_err(|detail| Refused::Error(folders_error("scan", detail)))?;
            Dispatch::Success(json!({
                "workspaceRoot": paths::display(&scan.workspace_root),
                "isGitRepository": scan.is_git_repository,
                "codeWorkspaceFile": scan
                    .code_workspace_file
                    .as_deref()
                    .map_or(Value::Null, |path| json!(paths::display(path))),
                "folders": scan.folders.iter().map(|(path, name, is_git, source)| json!({
                    "path": paths::display(path),
                    "name": name,
                    "isGitRepository": is_git,
                    "source": source,
                })).collect::<Vec<_>>(),
            }))
        }
        "workspace.taskFolder" => {
            let worktree_path = fields.trimmed("worktreePath")?;
            Dispatch::Success(json!({
                "taskFolder": layout::find_containing(state_dir, &worktree_path)
                    .as_ref()
                    .map_or(Value::Null, layout::to_task_folder),
            }))
        }
        "workspace.addTaskFolderRepository" => {
            fields.trimmed("threadId")?;
            fields.non_blank("repositoryPath")?;
            // Laying out a repository's worktree needs the thread's branch and worktree path,
            // which only the orchestration store has; this port keeps no threads.
            return Err(Refused::Error(task_folder_error(
                "add-repository",
                "Adding a repository to a thread's task folder needs the thread's worktree, \
                 which this environment does not keep.",
            )));
        }
        "workspace.layoutCommands" => {
            let project_id = fields.trimmed("projectId")?;
            let row = read_project(state_dir, &project_id, |detail| {
                Refused::Error(task_folder_error("read", detail))
            })
            .await?;
            Dispatch::Success(json!({
                "commands": layout::layout_commands(state_dir, &project_id, &row.workspace_root),
            }))
        }
        "workspace.approveLayoutCommands" => {
            let project_id = fields.trimmed("projectId")?;
            let approvals = fields
                .array("approvals")?
                .ok_or_else(|| fields.invalid("approvals", "an array"))?;
            let mut decoded = Vec::new();
            for entry in approvals {
                let entry = entry
                    .as_object()
                    .ok_or_else(|| fields.invalid("approvals", "an array of objects"))?;
                let approval = Payload::of(tag, entry);
                let kind = approval.required_literal("kind", &LAYOUT_KINDS)?;
                let command = match approval.get("command") {
                    Some(Value::Null) => None,
                    Some(Value::String(_)) => {
                        let text = approval.any_string("command")?;
                        if text.encode_utf16().count() > LAYOUT_COMMAND_MAX {
                            return Err(approval
                                .invalid(
                                    "command",
                                    &format!("a string of at most {LAYOUT_COMMAND_MAX} characters"),
                                )
                                .into());
                        }
                        Some(text)
                    }
                    _ => return Err(approval.invalid("command", "a string or null").into()),
                };
                decoded.push((kind, command));
            }
            // The one place an approval is recorded, and it happens before the project is read.
            for (kind, command) in &decoded {
                layout::set_approval(state_dir, &project_id, kind, command.as_deref())
                    .map_err(|detail| Refused::Error(task_folder_error("approve", detail)))?;
            }
            let row = read_project(state_dir, &project_id, |detail| {
                Refused::Error(task_folder_error("read", detail))
            })
            .await?;
            Dispatch::Success(json!({
                "commands": layout::layout_commands(state_dir, &project_id, &row.workspace_root),
            }))
        }
        "projects.createNew" => {
            let name = fields.bounded_trimmed("name", PROJECT_NAME_MAX)?;
            match named::create_named_project(state_dir, base, &name).await {
                Ok(result) => Dispatch::Success(result),
                Err(message) => return Err(Refused::Error(command_error(message))),
            }
        }
        "projects.createFromThread" => {
            fields.trimmed("threadId")?;
            return Err(Refused::Error(command_error(
                "Turning a thread's folder into a project needs the thread record, \
                 which this environment does not keep.",
            )));
        }
        "threads.moveWorkspace" => {
            fields.trimmed("threadId")?;
            let target = Payload::of(tag, fields.object("target")?);
            match target.required_literal(
                "type",
                &["project", "scratch", "directory", "project-directory"],
            )? {
                "project" => {
                    target.trimmed("projectId")?;
                }
                "scratch" => {}
                _ => {
                    target.trimmed("path")?;
                }
            }
            return Err(Refused::Error(command_error(
                "Moving a thread to another folder needs the thread record, \
                 which this environment does not keep.",
            )));
        }
        "projectClone.start" => {
            let project_id = fields.trimmed("projectId")?;
            let title = fields.trimmed("title")?;
            let created_at = fields.any_string("createdAt")?;
            let provider = fields.optional_trimmed("provider")?;
            let repository = fields.optional_trimmed("repository")?;
            let remote_url = fields.optional_trimmed("remoteUrl")?;
            let destination_path = fields.trimmed("destinationPath")?;
            fields.literal("protocol", &CLONE_PROTOCOLS)?;
            if let Some(provider) = provider.as_deref()
                && !is_provider_kind(provider)
            {
                return Err(fields
                    .invalid("provider", "a lowercase provider kind")
                    .into());
            }
            let named_provider = provider.clone().unwrap_or_else(|| "unknown".to_owned());
            let destination =
                clone::prepare_destination(base, &destination_path).map_err(|detail| {
                    Refused::Error(repository_error("cloneRepository", "unknown", detail))
                })?;
            let Some(clone_url) = remote_url else {
                // A provider lookup would read the forge's clone URLs; no provider driver is
                // registered here, so the original's registry failure is reported instead.
                let detail = match (repository.is_some(), provider.as_deref()) {
                    // `ensureConcreteProvider` runs before any lookup.
                    (true, Some("unknown")) => {
                        "Choose a source control provider before continuing."
                    }
                    (true, Some(_)) => "The source control operation could not be completed.",
                    _ => "Enter a repository path or clone URL before cloning.",
                };
                return Err(Refused::Error(repository_error(
                    "cloneRepository",
                    &named_provider,
                    detail,
                )));
            };
            let lane = clone::lane(state_dir);
            let input = clone::CloneInput {
                remote_url: clone::redact_remote_url(&clone_url),
                clone_url,
                destination_path: destination.clone(),
            };
            let started = lane.start(&project_id, input, paths::now_iso()).await;
            let result = match started {
                Ok(result) => result,
                Err(detail) => {
                    return Err(Refused::Error(repository_error(
                        "cloneRepository",
                        &named_provider,
                        detail,
                    )));
                }
            };
            // Registered before creation in the original so racing commands see the clone; the
            // project owns the destination folder either way.
            let created = store::create(
                state_dir,
                base,
                &CreateInput {
                    command_id: format!("project-clone-create:{project_id}"),
                    project_id: project_id.clone(),
                    title,
                    workspace_root: destination,
                    create_workspace_root_if_missing: true,
                    default_model_selection: None,
                    scripts: None,
                    tracked_folders: None,
                },
            )
            .await;
            let _ = created_at;
            match created {
                Ok(_) => Dispatch::Success(result),
                Err(ProjectError::Conflict {
                    conflicting_project_id,
                }) => {
                    // A failed clone's project still owns its empty folder after a restart
                    // forgets the clone; clone for that project instead.
                    lane.discard(&project_id).await;
                    return Err(Refused::Error(repository_error(
                        "cloneRepository",
                        &named_provider,
                        format!(
                            "The destination already belongs to project {conflicting_project_id}."
                        ),
                    )));
                }
                Err(error) => {
                    lane.discard(&project_id).await;
                    let detail = error
                        .detail()
                        .unwrap_or("Failed to create clone project.")
                        .to_owned();
                    return Err(Refused::Error(command_error(detail)));
                }
            }
        }
        "projectClone.cancel" => {
            let project_id = fields.trimmed("projectId")?;
            let applied = clone::lane(state_dir).cancel(&project_id).await;
            Dispatch::Success(json!({"applied": applied}))
        }
        "projectClone.retry" => {
            let project_id = fields.trimmed("projectId")?;
            let applied = clone::lane(state_dir)
                .retry(&project_id)
                .await
                .map_err(|detail| {
                    Refused::Error(repository_error("discardClone", "unknown", detail))
                })?;
            Dispatch::Success(json!({"applied": applied}))
        }
        "subscribeProjectClones" => {
            let (initial, updates) = clone::lane(state_dir).stream().await;
            Dispatch::Stream { initial, updates }
        }
        "subscribeWorktreeSetup" => {
            fields.trimmed("threadId")?;
            // No worktree setup runs in this port, so the stream reports what the original
            // reports for a thread it is not tracking: one null snapshot, then nothing. The
            // subscription stays open until the client drops it, as the original's does.
            let (tx, updates) = tokio::sync::mpsc::channel(1);
            tokio::spawn(async move { tx.closed().await });
            Dispatch::Stream {
                initial: vec![Value::Null],
                updates,
            }
        }
        "worktreeSetup.cancel" => {
            fields.trimmed("threadId")?;
            Dispatch::Success(json!({"cancelled": false}))
        }
        _ => return Err(Refused::Payload(format!("Unsupported method: {tag}"))),
    })
}

/// `SourceControlProviderKind`: `^[a-z][a-z0-9-]*$`, at most 64 characters.
fn is_provider_kind(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    text.len() <= 64
        && first.is_ascii_lowercase()
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

async fn read_project(
    state_dir: &Path,
    project_id: &str,
    refuse: impl FnOnce(String) -> Refused,
) -> Result<store::ProjectRow, Refused> {
    match store::get(state_dir, project_id).await {
        Some(row) if row.deleted_at.is_none() => Ok(row),
        _ => Err(refuse(format!("Project {project_id} was not found."))),
    }
}

async fn apply_mutation(
    ctx: &ServiceContext,
    mutation: &Mutation,
) -> Result<store::ProjectRow, ProjectError> {
    let state_dir = ctx.state_dir.as_path();
    let base = ctx.workspace_root.as_path();
    match mutation {
        Mutation::Create(input) => store::create(state_dir, base, input).await,
        Mutation::Update(input) => store::update(state_dir, base, input).await,
        Mutation::Delete {
            command_id,
            project_id,
            force,
        } => {
            let deleted = store::delete(state_dir, command_id, project_id, *force).await;
            // A disconnect after the deletion commits must not leave the clone record behind.
            if deleted.is_ok() {
                clone::lane(state_dir).discard(project_id).await;
            }
            deleted
        }
    }
}

async fn mutate(ctx: &ServiceContext, mutation: Mutation) -> Dispatch {
    match apply_mutation(ctx, &mutation).await {
        Ok(row) => Dispatch::Success(store::to_project(&row)),
        Err(error) => Dispatch::Failure(mutation_error(
            mutation.command_id(),
            error.mutation_message(),
        )),
    }
}

/// Snapshot from the same persistent owner as HTTP/WebSocket project mutations.
pub(crate) async fn http_project_snapshot(state_dir: &Path) -> Option<Value> {
    store::snapshot(state_dir).await
}

#[cfg(target_os = "linux")]
pub(crate) use store::HttpThreadProjectError;

/// Join the canonical workspace registration and a bounded orchestration read
/// without allowing our project's JSON writer to move or retire the owner
/// between them. The callback receives only the one verified project ID.
#[cfg(target_os = "linux")]
pub(crate) async fn with_http_thread_project<T: Send + 'static>(
    state_dir: &Path,
    configured_root: &Path,
    inspect: impl FnOnce(String) -> T + Send + 'static,
) -> Result<T, HttpThreadProjectError> {
    store::inspect_active_thread_project(state_dir, configured_root, inspect).await
}

pub(crate) enum HttpProjectMutationError {
    InvalidCommand,
    MissingScope(&'static str),
    DeleteUnavailable,
    Internal,
}

/// HTTP uses the same decoder, permissions and command receipts as the RPC.
/// Keep the typed failure until the transport maps it to its original union.
pub(crate) async fn http_project_mutation(
    ctx: &ServiceContext,
    payload: &Value,
) -> Result<Value, HttpProjectMutationError> {
    use HttpProjectMutationError as Error;
    let mutation = decode_mutation(payload).map_err(|_| Error::InvalidCommand)?;
    for scope in mutation.required_scopes() {
        if !ctx.has_scope(scope) {
            return Err(Error::MissingScope(scope));
        }
    }
    // The current workspace catalog alone cannot prove that a project is
    // empty in the orchestration store. Do not delete without that guard.
    if matches!(mutation, Mutation::Delete { .. }) {
        return Err(Error::DeleteUnavailable);
    }
    apply_mutation(ctx, &mutation)
        .await
        .map(|row| store::to_project(&row))
        .map_err(|error| match error {
            ProjectError::NotFound
            | ProjectError::Conflict { .. }
            | ProjectError::NotEmpty { .. }
            | ProjectError::Invalid { .. } => Error::InvalidCommand,
            ProjectError::Operation { .. } => Error::Internal,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mutation_with_scripts_also_needs_settings_write() {
        let with_scripts = decode_mutation(&json!({
            "type": "project.update",
            "commandId": "c1",
            "projectId": "p1",
            "scripts": [],
        }))
        .expect("decodes");
        assert_eq!(
            with_scripts.required_scopes(),
            vec![OPERATE, SETTINGS_WRITE]
        );
        let without = decode_mutation(&json!({
            "type": "project.update",
            "commandId": "c1",
            "projectId": "p1",
            "pinned": true,
        }))
        .expect("decodes");
        assert_eq!(without.required_scopes(), vec![OPERATE]);
    }

    #[test]
    fn a_model_selection_takes_its_instance_from_a_string_provider() {
        let decoded = decode_model_selection(
            "t",
            &json!({"provider": "anthropic", "model": " sonnet ", "options": {"effort": " high "}}),
        )
        .expect("decodes");
        assert_eq!(
            decoded,
            json!({
                "instanceId": "anthropic",
                "model": "sonnet",
                "options": [{"id": "effort", "value": "high"}],
            })
        );
    }

    #[test]
    fn an_unusable_instance_id_is_refused() {
        assert!(decode_model_selection("t", &json!({"model": "m"})).is_err());
        assert!(decode_model_selection("t", &json!({"instanceId": "1bad", "model": "m"})).is_err());
    }

    #[test]
    fn icon_names_and_monograms_follow_their_patterns() {
        assert!(is_lucide_name("rocket-2"));
        assert!(!is_lucide_name("Rocket"));
        assert!(!is_lucide_name("rocket-"));
        assert!(is_monogram_text("AB"));
        assert!(!is_monogram_text("-A"));
        assert!(!is_monogram_text(""));
    }

    #[test]
    fn unowned_tags_are_left_to_other_families() {
        assert!(route("vcs.pull").is_none());
        assert!(route("projects.readFile").is_none());
        assert!(route("workspace.listFolders").is_some());
    }
}
