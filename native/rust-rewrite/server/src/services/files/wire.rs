//! Payload decoding and tagged error shapes, field for field as the original
//! contracts in `packages/contracts/src/{project,filesystem,editor}.ts`.

use serde_json::{Map, Value, json};

use super::Method;
use super::editor::{EDITORS, EditorDef};

const SEARCH_ENTRIES_MAX_LIMIT: u64 = 200;
const SEARCH_CONTENTS_MAX_LIMIT: u64 = 500;
const QUERY_MAX_LENGTH: usize = 256;
const FILE_PATH_MAX_LENGTH: usize = 4096;
const METADATA_BATCH_LIMIT: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntryKind {
    File,
    Directory,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

pub struct ListEntriesInput {
    pub cwd: String,
    pub directory_path: Option<String>,
}

pub struct ListIgnoredFilesInput {
    pub cwd: String,
    pub query: Option<String>,
}

pub struct SearchEntriesInput {
    pub cwd: String,
    pub query: String,
    pub limit: usize,
    pub kind: Option<EntryKind>,
    pub image_only: bool,
}

pub struct SearchContentsInput {
    pub cwd: String,
    pub query: String,
    pub limit: usize,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
}

pub struct BrowseInput {
    pub partial_path: String,
    pub cwd: Option<String>,
}

pub struct ReadFileInput {
    pub cwd: String,
    pub relative_path: String,
    pub allow_missing: bool,
    pub image_preview: bool,
}

pub struct WriteFileInput {
    pub cwd: String,
    pub relative_path: String,
    pub contents: String,
}

pub struct GetMetadataInput {
    pub paths: Vec<String>,
}

pub struct LaunchEditorInput {
    pub cwd: String,
    pub editor: &'static EditorDef,
    /// `Some` means `cwd` is an exact path; `{}` opens it without a position.
    pub position: Option<Position>,
    pub project_root: Option<String>,
    pub reveal: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: Option<u64>,
    pub column: Option<u64>,
}

pub enum Request {
    ListEntries(ListEntriesInput),
    ListIgnoredFiles(ListIgnoredFilesInput),
    SearchEntries(SearchEntriesInput),
    SearchContents(SearchContentsInput),
    Browse(BrowseInput),
    ReadFile(ReadFileInput),
    WriteFile(WriteFileInput),
    GetMetadata(GetMetadataInput),
    EnsureScratch,
}

impl Request {
    pub fn decode(method: Method, payload: &Value) -> Result<Self, String> {
        let fields = Fields::new(payload)?;
        Ok(match method {
            Method::ListEntries => Self::ListEntries(ListEntriesInput {
                cwd: fields.trimmed_non_empty("cwd", None)?,
                directory_path: fields.optional_string("directoryPath")?.map(str::to_owned),
            }),
            Method::ListIgnoredFiles => Self::ListIgnoredFiles(ListIgnoredFilesInput {
                cwd: fields.trimmed_non_empty("cwd", None)?,
                query: fields
                    .optional_string("query")?
                    .map(|query| checked_max(query.trim(), "query", QUERY_MAX_LENGTH))
                    .transpose()?,
            }),
            Method::SearchEntries => Self::SearchEntries(SearchEntriesInput {
                cwd: fields.trimmed_non_empty("cwd", None)?,
                query: checked_max(fields.string("query")?.trim(), "query", QUERY_MAX_LENGTH)?,
                limit: fields.positive_int("limit", SEARCH_ENTRIES_MAX_LIMIT)?,
                kind: match fields.optional_string("kind")? {
                    None => None,
                    Some("file") => Some(EntryKind::File),
                    Some("directory") => Some(EntryKind::Directory),
                    Some(_) => return Err(r#""kind" must be "file" or "directory""#.into()),
                },
                image_only: fields.optional_bool("imageOnly")?.unwrap_or(false),
            }),
            Method::SearchContents => {
                let query = fields.string("query")?;
                if query.is_empty() {
                    return Err(r#""query" must not be empty"#.into());
                }
                Self::SearchContents(SearchContentsInput {
                    cwd: fields.trimmed_non_empty("cwd", None)?,
                    query: checked_max(query, "query", QUERY_MAX_LENGTH)?,
                    limit: fields.positive_int("limit", SEARCH_CONTENTS_MAX_LIMIT)?,
                    case_sensitive: fields.bool("caseSensitive")?,
                    whole_word: fields.bool("wholeWord")?,
                    use_regex: fields.bool("useRegex")?,
                })
            }
            Method::Browse => Self::Browse(BrowseInput {
                partial_path: fields
                    .trimmed_non_empty("partialPath", Some(FILE_PATH_MAX_LENGTH))?,
                cwd: fields
                    .optional_string("cwd")?
                    .map(|cwd| non_blank(cwd, "cwd"))
                    .transpose()?,
            }),
            Method::ReadFile => Self::ReadFile(ReadFileInput {
                cwd: fields.trimmed_non_empty("cwd", None)?,
                relative_path: fields.file_path("relativePath")?,
                image_preview: fields.optional_bool("imagePreview")?.unwrap_or(false),
                allow_missing: fields.optional_bool("allowMissing")?.unwrap_or(false),
            }),
            Method::WriteFile => Self::WriteFile(WriteFileInput {
                cwd: fields.trimmed_non_empty("cwd", None)?,
                relative_path: fields.file_path("relativePath")?,
                contents: fields.string("contents")?.to_owned(),
            }),
            Method::GetMetadata => {
                let Some(Value::Array(items)) = fields.0.get("paths") else {
                    return Err(r#""paths" must be an array"#.into());
                };
                if items.is_empty() || items.len() > METADATA_BATCH_LIMIT {
                    return Err(format!(
                        r#""paths" must hold 1 to {METADATA_BATCH_LIMIT} items"#
                    ));
                }
                let paths = items
                    .iter()
                    .map(|item| {
                        let path = item.as_str().ok_or(r#""paths" items must be strings"#)?;
                        non_blank(path, "paths").map(|_| path.to_owned())
                    })
                    .collect::<Result<_, _>>()?;
                Self::GetMetadata(GetMetadataInput { paths })
            }
            Method::EnsureScratch => Self::EnsureScratch,
            Method::OpenInEditor => unreachable!("decoded by decode_launch_editor"),
        })
    }
}

pub enum LaunchDecodeError {
    UnknownEditor(String),
    Invalid(String),
}

pub fn decode_launch_editor(payload: &Value) -> Result<LaunchEditorInput, LaunchDecodeError> {
    let invalid = LaunchDecodeError::Invalid;
    let fields = Fields::new(payload).map_err(invalid)?;
    let cwd = fields.string("cwd").map_err(invalid)?;
    if cwd.is_empty() {
        return Err(invalid(r#""cwd" must not be empty"#.into()));
    }
    let editor_id = fields.string("editor").map_err(invalid)?;
    let Some(editor) = EDITORS.iter().find(|editor| editor.id == editor_id) else {
        return Err(LaunchDecodeError::UnknownEditor(editor_id.to_owned()));
    };
    let position = match fields.0.get("position") {
        None => None,
        Some(value) => {
            let position = Fields::new(value).map_err(invalid)?;
            Some(Position {
                line: position.optional_positive_int("line").map_err(invalid)?,
                column: position.optional_positive_int("column").map_err(invalid)?,
            })
        }
    };
    Ok(LaunchEditorInput {
        cwd: cwd.to_owned(),
        editor,
        position,
        project_root: fields
            .optional_string("projectRoot")
            .map_err(invalid)?
            .map(|root| trimmed_non_empty(root, "projectRoot", None))
            .transpose()
            .map_err(invalid)?,
        reveal: fields
            .optional_bool("reveal")
            .map_err(invalid)?
            .unwrap_or(false),
    })
}

struct Fields<'a>(&'a Map<String, Value>);

impl<'a> Fields<'a> {
    fn new(payload: &'a Value) -> Result<Self, String> {
        payload
            .as_object()
            .map(Self)
            .ok_or_else(|| "expected an object".to_owned())
    }

    fn string(&self, key: &str) -> Result<&'a str, String> {
        match self.0.get(key) {
            Some(Value::String(value)) => Ok(value),
            Some(_) => Err(format!(r#""{key}" must be a string"#)),
            None => Err(format!(r#""{key}" is missing"#)),
        }
    }

    /// `Schema.optional`: an absent key, never `null`.
    fn optional_string(&self, key: &str) -> Result<Option<&'a str>, String> {
        match self.0.get(key) {
            None => Ok(None),
            Some(_) => self.string(key).map(Some),
        }
    }

    fn bool(&self, key: &str) -> Result<bool, String> {
        match self.0.get(key) {
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(format!(r#""{key}" must be a boolean"#)),
            None => Err(format!(r#""{key}" is missing"#)),
        }
    }

    fn optional_bool(&self, key: &str) -> Result<Option<bool>, String> {
        match self.0.get(key) {
            None => Ok(None),
            Some(_) => self.bool(key).map(Some),
        }
    }

    fn positive_int(&self, key: &str, max: u64) -> Result<usize, String> {
        let value = self
            .optional_positive_int(key)?
            .ok_or_else(|| format!(r#""{key}" is missing"#))?;
        if value > max {
            return Err(format!(r#""{key}" must be at most {max}"#));
        }
        Ok(value as usize)
    }

    fn optional_positive_int(&self, key: &str) -> Result<Option<u64>, String> {
        let Some(value) = self.0.get(key) else {
            return Ok(None);
        };
        let number = value
            .as_f64()
            .filter(|number| number.fract() == 0.0 && *number >= 1.0 && *number <= u64::MAX as f64)
            .ok_or_else(|| format!(r#""{key}" must be a positive integer"#))?;
        Ok(Some(number as u64))
    }

    fn trimmed_non_empty(&self, key: &str, max: Option<usize>) -> Result<String, String> {
        trimmed_non_empty(self.string(key)?, key, max)
    }

    /// `NonEmptyString` up to the original path limit; spaces are kept.
    fn file_path(&self, key: &str) -> Result<String, String> {
        let value = self.string(key)?;
        if value.is_empty() {
            return Err(format!(r#""{key}" must not be empty"#));
        }
        checked_max(value, key, FILE_PATH_MAX_LENGTH)
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn checked_max(value: &str, key: &str, max: usize) -> Result<String, String> {
    if utf16_len(value) > max {
        return Err(format!(r#""{key}" must be at most {max} characters"#));
    }
    Ok(value.to_owned())
}

/// `TrimmedNonEmptyString`: decoding trims, then the value must not be blank.
fn trimmed_non_empty(value: &str, key: &str, max: Option<usize>) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!(r#""{key}" must not be blank"#));
    }
    checked_max(trimmed, key, max.unwrap_or(usize::MAX))
}

/// `NonBlankString` keeps edge whitespace; these callers cap it at the path limit.
fn non_blank(value: &str, key: &str) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err(format!(r#""{key}" must not be blank"#));
    }
    checked_max(value, key, FILE_PATH_MAX_LENGTH)
}

pub fn entry_json(path: &str, kind: EntryKind, ignored: bool) -> Value {
    let mut entry = json!({ "path": path, "kind": kind.as_str() });
    if ignored {
        entry["ignored"] = Value::Bool(true);
    }
    entry
}

/// The internal failure the original wraps as `cause`, encoded as a defect.
pub struct Cause {
    pub name: &'static str,
    pub message: String,
}

impl Cause {
    pub fn new(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            message: message.into(),
        }
    }

    fn json(&self) -> Value {
        json!({ "name": self.name, "message": self.message })
    }
}

/// `ProjectEntriesFailure` with the context `projectEntriesFailureContext` adds.
pub enum EntriesFailure {
    RootNotFound {
        normalized: String,
    },
    RootStatFailed {
        normalized: String,
        cause: String,
    },
    RootNotDirectory {
        normalized: String,
    },
    /// Listing one folder failed; the cause is the internal read error's message.
    DirectoryList {
        normalized: String,
        cause: Cause,
    },
}

impl EntriesFailure {
    fn context(&self) -> (Map<String, Value>, Cause) {
        let mut fields = Map::new();
        let cause = match self {
            Self::RootNotFound { normalized } => {
                fields.insert("failure".into(), "workspace_root_not_found".into());
                fields.insert("normalizedCwd".into(), normalized.as_str().into());
                Cause::new(
                    "WorkspaceRootNotExistsError",
                    format!("Workspace root does not exist: {normalized}"),
                )
            }
            Self::RootStatFailed { normalized, cause } => {
                fields.insert("failure".into(), "workspace_root_stat_failed".into());
                fields.insert("normalizedCwd".into(), normalized.as_str().into());
                fields.insert("detail".into(), "validate-existing".into());
                Cause::new(
                    "WorkspaceRootStatFailedError",
                    format!(
                        "Failed to stat workspace root '{normalized}' during 'validate-existing': {cause}"
                    ),
                )
            }
            Self::RootNotDirectory { normalized } => {
                fields.insert("failure".into(), "workspace_root_not_directory".into());
                fields.insert("normalizedCwd".into(), normalized.as_str().into());
                Cause::new(
                    "WorkspaceRootNotDirectoryError",
                    format!("Workspace root is not a directory: {normalized}"),
                )
            }
            Self::DirectoryList { normalized, cause } => {
                fields.insert("failure".into(), "directory_list_failed".into());
                fields.insert("normalizedCwd".into(), normalized.as_str().into());
                fields.insert("detail".into(), cause.message.as_str().into());
                Cause::new(cause.name, cause.message.clone())
            }
        };
        (fields, cause)
    }
}

/// `ProjectListEntriesError`, `ProjectSearchEntriesError` or `ProjectSearchContentsError`.
pub fn entries_error(
    tag: &'static str,
    cwd: &str,
    search: Option<(&str, usize)>,
    failure: &EntriesFailure,
) -> Value {
    let (mut fields, cause) = failure.context();
    fields.insert("_tag".into(), tag.into());
    fields.insert("cwd".into(), cwd.into());
    let message = match (tag, search) {
        ("ProjectSearchContentsError", _) => {
            format!("Failed to search workspace contents in '{cwd}'.")
        }
        (_, Some(_)) => format!("Failed to search workspace entries in '{cwd}'."),
        _ => format!("Failed to list workspace entries in '{cwd}'."),
    };
    if let Some((query, limit)) = search {
        fields.insert("queryLength".into(), utf16_len(query).into());
        fields.insert("limit".into(), limit.into());
    }
    fields.insert("message".into(), message.into());
    fields.insert("cause".into(), cause.json());
    Value::Object(fields)
}

/// `ProjectFileFailure` with the context `projectFileFailureContext` adds.
pub enum FileFailure {
    OutsideRoot(Cause),
    Operation {
        resolved: String,
        operation: &'static str,
        operation_path: String,
        cause: String,
    },
    Escape {
        resolved: String,
        resolved_root: String,
    },
    NotFile {
        resolved: String,
    },
    Binary {
        resolved: String,
    },
}

impl FileFailure {
    pub fn outside_root(relative_path: &str) -> Self {
        Self::OutsideRoot(Cause::new(
            "WorkspacePathOutsideRootError",
            format!("Workspace file path must be relative to the project root: {relative_path}"),
        ))
    }
}

/// `ProjectReadFileError` or `ProjectWriteFileError`.
pub fn file_error(write: bool, cwd: &str, relative_path: &str, failure: FileFailure) -> Value {
    let mut fields = Map::new();
    let tag = if write {
        "ProjectWriteFileError"
    } else {
        "ProjectReadFileError"
    };
    let mut put = |key: &str, value: &str| {
        fields.insert(key.into(), value.into());
    };
    let cause = match failure {
        FileFailure::OutsideRoot(cause) => {
            put("failure", "workspace_path_outside_root");
            cause
        }
        FileFailure::Operation {
            resolved,
            operation,
            operation_path,
            cause,
        } => {
            put("failure", "operation_failed");
            put("resolvedPath", &resolved);
            put("operation", operation);
            put("operationPath", &operation_path);
            Cause::new(
                "WorkspaceFileSystemOperationError",
                format!(
                    "Workspace file operation '{operation}' failed at '{operation_path}' for resolved path '{resolved}' (requested as '{relative_path}' in '{cwd}'): {cause}"
                ),
            )
        }
        FileFailure::Escape {
            resolved,
            resolved_root,
        } => {
            put("failure", "resolved_path_outside_root");
            put("resolvedPath", &resolved);
            put("resolvedWorkspaceRoot", &resolved_root);
            Cause::new(
                "WorkspaceFilePathEscapeError",
                format!(
                    "Workspace file '{relative_path}' resolves outside workspace root '{cwd}': {resolved}"
                ),
            )
        }
        FileFailure::NotFile { resolved } => {
            put("failure", "path_not_file");
            put("resolvedPath", &resolved);
            Cause::new(
                "WorkspacePathNotFileError",
                format!("Workspace path '{relative_path}' in '{cwd}' is not a file: {resolved}"),
            )
        }
        FileFailure::Binary { resolved } => {
            put("failure", "binary_file");
            put("resolvedPath", &resolved);
            Cause::new(
                "WorkspaceBinaryFileError",
                format!(
                    "Workspace file '{relative_path}' in '{cwd}' is binary and cannot be previewed as text."
                ),
            )
        }
    };
    let verb = if write { "write" } else { "read" };
    put("_tag", tag);
    put("cwd", cwd);
    put("relativePath", relative_path);
    put(
        "message",
        &format!("Failed to {verb} workspace file '{relative_path}' in '{cwd}'."),
    );
    fields.insert("cause".into(), cause.json());
    Value::Object(fields)
}

pub enum BrowseFailure {
    WindowsPathUnsupported { platform: &'static str },
    CurrentProjectRequired,
    ReadDirectory { parent: String, missing: bool },
}

/// `FilesystemBrowseError`, after `filesystemBrowseFailureContext`.
pub fn browse_error(partial_path: &str, cwd: Option<&str>, failure: BrowseFailure) -> Value {
    let from = cwd.map(|cwd| format!(" from '{cwd}'")).unwrap_or_default();
    let mut error = json!({
        "_tag": "FilesystemBrowseError",
        "partialPath": partial_path,
        "message": format!("Failed to browse filesystem path '{partial_path}'{from}."),
    });
    if let Some(cwd) = cwd {
        error["cwd"] = cwd.into();
    }
    let cause = match failure {
        BrowseFailure::WindowsPathUnsupported { platform } => {
            error["failure"] = "windows_path_unsupported".into();
            error["platform"] = platform.into();
            Cause::new(
                "WorkspaceEntriesWindowsPathUnsupportedError",
                format!(
                    "Windows-style workspace path '{partial_path}' is not supported on '{platform}'{from}."
                ),
            )
        }
        BrowseFailure::CurrentProjectRequired => {
            error["failure"] = "current_project_required".into();
            Cause::new(
                "WorkspaceEntriesCurrentProjectRequiredError",
                format!(
                    "A current project is required to browse relative workspace path '{partial_path}'."
                ),
            )
        }
        BrowseFailure::ReadDirectory { parent, missing } => {
            error["failure"] = "read_directory_failed".into();
            if missing {
                error["pathMissing"] = true.into();
            }
            let message = format!(
                "Failed to read workspace directory '{parent}' while browsing '{partial_path}'{from}."
            );
            error["parentPath"] = parent.into();
            Cause::new("WorkspaceEntriesReadDirectoryError", message)
        }
    };
    error["cause"] = cause.json();
    error
}
