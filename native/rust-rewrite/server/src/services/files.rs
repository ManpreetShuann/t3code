//! The files family: workspace entry listing and search, file reads and writes,
//! host folder browsing, path metadata and the editor launcher.
//!
//! The original reads anywhere its `filesystem:read` grant reaches. This port
//! serves only paths that resolve inside `ServiceContext::workspace_root`, and
//! never the server's own state folder; see `paths::Access`.

mod contents;
mod editor;
mod entries;
mod fs_ops;
mod git;
mod paths;
mod ranking;
mod wire;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};

pub use editor::{EditorHost, SystemEditorHost};

const FILESYSTEM_READ: &str = "filesystem:read";
const FILESYSTEM_WRITE: &str = "filesystem:write";
const ORCHESTRATION_OPERATE: &str = "orchestration:operate";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Method {
    ListEntries,
    ReadFile,
    WriteFile,
    SearchEntries,
    SearchContents,
    ListIgnoredFiles,
    EnsureScratch,
    Browse,
    GetMetadata,
    OpenInEditor,
}

impl Method {
    fn from_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "projects.listEntries" => Self::ListEntries,
            "projects.readFile" => Self::ReadFile,
            "projects.writeFile" => Self::WriteFile,
            "projects.searchEntries" => Self::SearchEntries,
            "projects.searchContents" => Self::SearchContents,
            "projects.listIgnoredFiles" => Self::ListIgnoredFiles,
            "projects.ensureScratch" => Self::EnsureScratch,
            "filesystem.browse" => Self::Browse,
            "filesystem.getMetadata" => Self::GetMetadata,
            "shell.openInEditor" => Self::OpenInEditor,
            _ => return None,
        })
    }

    /// The original `RPC_REQUIRED_SCOPES` entry.
    fn scope(self) -> &'static str {
        match self {
            Self::WriteFile => FILESYSTEM_WRITE,
            Self::EnsureScratch | Self::OpenInEditor => ORCHESTRATION_OPERATE,
            _ => FILESYSTEM_READ,
        }
    }

    /// The tagged error that answers a payload the original rejects before its
    /// handler runs. The original sends a defect there, which the seam cannot.
    fn invalid_payload(self, message: &str) -> Value {
        let message = format!("Invalid payload: {message}");
        let tag = match self {
            Self::ListEntries | Self::ListIgnoredFiles => "ProjectListEntriesError",
            Self::ReadFile => "ProjectReadFileError",
            Self::WriteFile => "ProjectWriteFileError",
            Self::SearchEntries => "ProjectSearchEntriesError",
            Self::SearchContents => "ProjectSearchContentsError",
            Self::EnsureScratch => "OrchestrationDispatchCommandError",
            Self::Browse => "FilesystemBrowseError",
            // The original declares no error of its own for metadata.
            Self::GetMetadata => "FilesystemGetMetadataInvalidPayload",
            // The launcher errors declare no message, and the client derives
            // "Unknown editor: {editor}", so the reason rides in `editor`.
            Self::OpenInEditor => {
                return json!({ "_tag": "ExternalLauncherUnknownEditorError", "editor": message });
            }
        };
        json!({ "_tag": tag, "message": message })
    }
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    // Boxed so callers' futures stay small whichever method runs.
    Some(match Method::from_tag(tag)? {
        Method::OpenInEditor => Box::pin(open_in_editor(ctx, payload, &SystemEditorHost)).await,
        method => Box::pin(run(ctx, method, payload)).await,
    })
}

/// `shell.openInEditor` with an injected launcher, so tests never start an editor.
pub async fn open_in_editor(
    ctx: &ServiceContext,
    payload: &Value,
    host: &dyn EditorHost,
) -> Dispatch {
    let input = match wire::decode_launch_editor(payload) {
        Ok(input) => input,
        Err(wire::LaunchDecodeError::UnknownEditor(editor)) => {
            return Dispatch::Failure(json!({
                "_tag": "ExternalLauncherUnknownEditorError",
                "editor": editor,
            }));
        }
        Err(wire::LaunchDecodeError::Invalid(message)) => {
            return Dispatch::Failure(Method::OpenInEditor.invalid_payload(&message));
        }
    };
    if !ctx.has_scope(Method::OpenInEditor.scope()) {
        return missing_scope(Method::OpenInEditor.scope());
    }
    match editor::launch(host, &paths::Access::new(ctx), input).await {
        Ok(()) => Dispatch::Success(Value::Null),
        Err(error) => Dispatch::Failure(error),
    }
}

async fn run(ctx: &ServiceContext, method: Method, payload: &Value) -> Dispatch {
    let request = match wire::Request::decode(method, payload) {
        Ok(request) => request,
        Err(message) => return Dispatch::Failure(method.invalid_payload(&message)),
    };
    if !ctx.has_scope(method.scope()) {
        return missing_scope(method.scope());
    }
    let access = paths::Access::new(ctx);
    let reply = match request {
        wire::Request::ListEntries(input) => entries::list(access, input).await,
        wire::Request::ListIgnoredFiles(input) => entries::list_ignored_files(access, input).await,
        wire::Request::SearchEntries(input) => entries::search(access, input).await,
        wire::Request::SearchContents(input) => contents::search(access, input).await,
        wire::Request::Browse(input) => entries::browse(access, input).await,
        wire::Request::ReadFile(input) => fs_ops::read_file(access, input).await,
        wire::Request::WriteFile(input) => fs_ops::write_file(access, input).await,
        wire::Request::GetMetadata(input) => Ok(fs_ops::get_metadata(access, input).await),
        wire::Request::EnsureScratch => Err(json!({
            "_tag": "OrchestrationDispatchCommandError",
            "message": "The scratch project needs the orchestration project store, which this server does not have yet.",
        })),
    };
    match reply {
        Ok(value) => Dispatch::Success(value),
        Err(error) => Dispatch::Failure(error),
    }
}
