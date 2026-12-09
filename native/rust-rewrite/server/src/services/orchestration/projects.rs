//! Read the pinned ProjectSnapshot wire subset from an explicitly supplied,
//! read-only SQLite connection. The caller owns the database authorization.
//! This module does not open a path, initialize a schema, run Git or scripts,
//! scan folders, or populate enrichment. No HTTP route is registered here.

use jiff::Timestamp;
use regex::Regex;
use rusqlite::{Connection, Row, types::ValueRef};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, sync::LazyLock};

use super::db::{StoreError, Stored};

const MAX_ROWS: usize = 4_096;
const MAX_ROW_BYTES: usize = 256 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRACKED_FOLDERS: usize = 128;

const SELECT: &str = "
    SELECT project_id, title, workspace_root, has_custom_title,
           default_model_selection_json, default_thread_env_mode, auto_pull,
           favicon_path, project_icon_json, scripts_json, tracked_folders_json,
           pinned_at, archived_at, created_at, updated_at
    FROM main.projection_projects
    WHERE deleted_at IS NULL
    ORDER BY created_at ASC, project_id ASC
    LIMIT ?1";

const SELECT_OWNED: &str = "
    SELECT project_id, title, workspace_root, has_custom_title,
           default_model_selection_json, default_thread_env_mode, auto_pull,
           favicon_path, project_icon_json, scripts_json, tracked_folders_json,
           pinned_at, archived_at, created_at, updated_at
    FROM main.projection_projects
    WHERE deleted_at IS NULL AND workspace_root COLLATE BINARY = ?1
      AND project_id COLLATE BINARY IN (SELECT value FROM json_each(?2))
    ORDER BY created_at ASC, project_id ASC
    LIMIT ?3";

/// An already-authorized read boundary for a held connection to a copied
/// original store. Exact stored text is compared, never a resolved path. This
/// does not authenticate callers or assert that a stored path is trustworthy.
pub struct PersistedProjectScope {
    workspace_root: String,
    approved_projects: String,
}

impl PersistedProjectScope {
    /// Supply the workspace and IDs established by the owner, not request
    /// parameters. An empty authorized set is valid and cannot expose rows.
    pub fn new(workspace_root: &str, approved_ids: &[&str]) -> Stored<Self> {
        if workspace_root.len() > 4096
            || clean(workspace_root)? != workspace_root
            || workspace_root.chars().any(char::is_control)
            || approved_ids.len() > MAX_ROWS
        {
            return Err(invalid());
        }
        let mut unique = HashSet::new();
        for &id in approved_ids {
            if id.len() > 256
                || clean(id)? != id
                || id.chars().any(char::is_control)
                || !unique.insert(id)
            {
                return Err(invalid());
            }
        }
        Ok(Self {
            workspace_root: workspace_root.to_owned(),
            approved_projects: serde_json::to_string(approved_ids).map_err(|_| invalid())?,
        })
    }
}

/// Read several approved projects from one exact workspace, retaining the
/// original DTO and creation/ID ordering. Authorization filters in SQLite
/// before row decoding, so unauthorized bytes cannot affect the response.
pub fn read_scoped_persisted_project_snapshot(
    sql: &Connection,
    scope: &PersistedProjectScope,
    observed_at: Timestamp,
) -> Stored<Value> {
    read_snapshot(sql, Some(scope), observed_at)
}

/// Implements ProjectStoreV2.list()'s filter and ordering, and
/// ProjectService.toProject's persisted fields at the pinned baseline.
/// Repository identity and discovered favicon are null unless a favicon
/// override was stored. Legacy unordered model options are unsupported.
pub fn read_persisted_project_snapshot(sql: &Connection, observed_at: Timestamp) -> Stored<Value> {
    read_snapshot(sql, None, observed_at)
}

fn read_snapshot(
    sql: &Connection,
    scope: Option<&PersistedProjectScope>,
    observed_at: Timestamp,
) -> Stored<Value> {
    if !sql.is_readonly("main").map_err(unavailable)? {
        return Err(invalid());
    }
    let tx = sql.unchecked_transaction().map_err(unavailable)?;
    let ordinary_table: bool = tx
        .query_row(
            "SELECT EXISTS (
                SELECT 1 FROM pragma_table_list
                WHERE schema='main' AND name='projection_projects' AND type='table'
            )",
            [],
            |row| row.get(0),
        )
        .map_err(unavailable)?;
    if !ordinary_table {
        return Err(invalid());
    }
    let projects = {
        let mut statement = tx
            .prepare(if scope.is_some() {
                SELECT_OWNED
            } else {
                SELECT
            })
            .map_err(unavailable)?;
        let row_limit = (MAX_ROWS + 1) as i64;
        let mut rows = match scope {
            Some(scope) => statement.query(rusqlite::params![
                scope.workspace_root,
                scope.approved_projects,
                row_limit
            ]),
            None => statement.query([row_limit]),
        }
        .map_err(unavailable)?;
        let mut projects = Vec::new();
        let mut limit = MAX_SNAPSHOT_BYTES;
        while let Some(row) = rows.next().map_err(unavailable)? {
            if projects.len() == MAX_ROWS {
                return Err(invalid());
            }
            let mut row_bytes = 0usize;
            for column in 0..15 {
                match row.get_ref(column).map_err(unavailable)? {
                    ValueRef::Text(bytes) => row_bytes = row_bytes.saturating_add(bytes.len()),
                    ValueRef::Integer(_) | ValueRef::Null => {}
                    _ => return Err(invalid()),
                }
            }
            if row_bytes > MAX_ROW_BYTES {
                return Err(invalid());
            }
            let project = project(row)?;
            limit = limit
                .checked_sub(project.to_string().len().saturating_add(1))
                .ok_or_else(invalid)?;
            projects.push(project);
        }
        projects
    };
    tx.commit().map_err(unavailable)?;
    Ok(json!({
        "projects": projects,
        "updatedAt": observed_at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
    }))
}

pub(super) fn project(row: &Row<'_>) -> Stored<Value> {
    let text = |column| row.get::<_, String>(column).map_err(unavailable);
    let optional = |column| row.get::<_, Option<String>>(column).map_err(unavailable);
    let bit = |column| match row.get::<_, i64>(column).map_err(unavailable)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid()),
    };
    let _has_custom_title = bit(3)?;
    let model = optional(4)?.map(|value| model(&value)).transpose()?;
    let mode = optional(5)?;
    if mode
        .as_deref()
        .is_some_and(|mode| !matches!(mode, "local" | "worktree"))
    {
        return Err(invalid());
    }
    let icon = optional(8)?.map(|value| icon(&value)).transpose()?;
    let scripts = array(&text(9)?, script)?;
    let folders = array(&text(10)?, tracked_folder)?;
    if folders.len() > MAX_TRACKED_FOLDERS {
        return Err(invalid());
    }
    Ok(json!({
        "id": clean(&text(0)?)?,
        "title": clean(&text(1)?)?,
        "workspaceRoot": clean(&text(2)?)?,
        "repositoryIdentity": null,
        "faviconPath": optional(7)?.as_deref().map(clean).transpose()?,
        "defaultModelSelection": model,
        "defaultThreadEnvMode": mode,
        "autoPull": bit(6)?,
        "projectIcon": icon,
        "scripts": scripts,
        "trackedFolders": folders,
        "pinnedAt": optional(11)?.map(date).transpose()?,
        "archivedAt": optional(12)?.map(date).transpose()?,
        "createdAt": date(text(13)?)?,
        "updatedAt": date(text(14)?)?,
        "deletedAt": null,
    }))
}

fn invalid() -> StoreError {
    StoreError("persisted project snapshot unavailable".to_owned())
}

fn unavailable(_: rusqlite::Error) -> StoreError {
    invalid()
}

fn clean(value: &str) -> Stored<&str> {
    // ECMAScript trim excludes NEXT LINE but includes the BOM.
    let value =
        value.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    if value.is_empty() {
        return Err(invalid());
    }
    Ok(value)
}

// The baseline's IsoDateTime schema is a string, but this bounded reader
// refuses malformed timestamps instead of publishing ambiguous client state.
fn date(value: String) -> Stored<String> {
    value.parse::<Timestamp>().map_err(|_| invalid())?;
    Ok(value)
}

fn decoded(value: &str) -> Stored<Value> {
    serde_json::from_str(value).map_err(|_| invalid())
}

fn array(value: &str, parse: fn(&Value) -> Stored<Value>) -> Stored<Vec<Value>> {
    decoded(value)?
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(parse)
        .collect()
}

fn object(value: &Value) -> Stored<&Map<String, Value>> {
    value.as_object().ok_or_else(invalid)
}

fn string(value: Option<&Value>) -> Stored<&str> {
    clean(value.and_then(Value::as_str).ok_or_else(invalid)?)
}

fn boolean(value: Option<&Value>) -> Stored<bool> {
    value.and_then(Value::as_bool).ok_or_else(invalid)
}

fn script(value: &Value) -> Stored<Value> {
    let fields = object(value)?;
    let icon = fields
        .get("icon")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if !matches!(
        icon,
        "play" | "test" | "lint" | "configure" | "build" | "debug"
    ) {
        return Err(invalid());
    }
    let mut script = json!({
        "id": string(fields.get("id"))?,
        "name": string(fields.get("name"))?,
        "command": string(fields.get("command"))?,
        "icon": icon,
        "runOnWorktreeCreate": boolean(fields.get("runOnWorktreeCreate"))?,
    });
    for key in ["runOnSettle", "stopOnSettle", "async", "autoOpenPreview"] {
        if let Some(value) = fields.get(key) {
            script[key] = json!(boolean(Some(value))?);
        }
    }
    if let Some(value) = fields.get("previewUrl") {
        script["previewUrl"] = json!(string(Some(value))?);
    }
    Ok(script)
}

fn tracked_folder(value: &Value) -> Stored<Value> {
    let fields = object(value)?;
    let name = string(fields.get("name"))?;
    if name.encode_utf16().count() > 128 {
        return Err(invalid());
    }
    let mut folder = json!({"path": string(fields.get("path"))?, "name": name});
    if let Some(value) = fields.get("discovered") {
        folder["discovered"] = json!(boolean(Some(value))?);
    }
    Ok(folder)
}

fn model(raw: &str) -> Stored<Value> {
    let value = decoded(raw)?;
    let fields = object(&value)?;
    let instance = string(fields.get("instanceId").or_else(|| fields.get("provider")))?;
    const SLUG_TAIL: &str = "_-";
    if instance.len() > 64
        || !instance.as_bytes()[0].is_ascii_alphabetic()
        || !instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || SLUG_TAIL.contains(c))
    {
        return Err(invalid());
    }
    let mut selection = json!({"instanceId": instance, "model": string(fields.get("model"))?});
    if let Some(options) = fields.get("options").filter(|value| !value.is_null()) {
        let options = options.as_array().ok_or_else(invalid)?;
        let normalized = options
            .iter()
            .map(|option| {
                let fields = object(option)?;
                let id = string(fields.get("id"))?;
                let value = match fields.get("value") {
                    Some(Value::Bool(value)) => json!(value),
                    other => json!(string(other)?),
                };
                Ok(json!({"id": id, "value": value}))
            })
            .collect::<Stored<Vec<_>>>()?;
        selection["options"] = json!(normalized);
    }
    Ok(selection)
}

fn icon(raw: &str) -> Stored<Value> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").expect("static regex"));
    static MONOGRAM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N}\p{M}\u200c\u200d]*$").expect("static regex")
    });
    let value = decoded(raw)?;
    let fields = object(&value)?;
    let short = |key, max| {
        let value = string(fields.get(key))?;
        if value.encode_utf16().count() > max {
            return Err(invalid());
        }
        Ok(value)
    };
    let monogram = |key| {
        let text = short(key, 32)?;
        if !MONOGRAM.is_match(text) {
            return Err(invalid());
        }
        Ok(text)
    };
    let color = || {
        let color = fields
            .get("color")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if !matches!(
            color,
            "gray"
                | "red"
                | "orange"
                | "amber"
                | "yellow"
                | "lime"
                | "green"
                | "emerald"
                | "teal"
                | "cyan"
                | "sky"
                | "blue"
                | "indigo"
                | "violet"
                | "purple"
                | "fuchsia"
                | "pink"
                | "rose"
        ) {
            return Err(invalid());
        }
        Ok(color)
    };
    match fields.get("kind").and_then(Value::as_str) {
        Some("emoji") => Ok(json!({"kind":"emoji","emoji":short("emoji", 32)?})),
        Some("monogram") => {
            Ok(json!({"kind":"monogram","text":monogram("text")?,"color":color()?}))
        }
        Some("lucide") => {
            let name = short("name", 64)?;
            if !NAME.is_match(name) {
                return Err(invalid());
            }
            let current = fields
                .contains_key("monogramText")
                .then(|| monogram("monogramText"))
                .transpose()?;
            let legacy = fields
                .contains_key("monogram")
                .then(|| monogram("monogram"))
                .transpose()?;
            let color = color()?;
            Ok(match current.or(legacy) {
                Some(text) => json!({"kind":"monogram","text":text,"color":color}),
                None => json!({"kind":"lucide","name":name,"color":color}),
            })
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use rusqlite::{OpenFlags, params};

    use super::*;

    const D1: &str = "2026-05-01T10:00:00.000Z";
    const D2: &str = "2026-05-02T10:00:00.000Z";
    const OBSERVED: &str = "2026-05-03T10:00:00.000Z";

    fn read(path: &Path) -> Stored<Value> {
        let sql = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(unavailable)?;
        read_persisted_project_snapshot(&sql, OBSERVED.parse().unwrap())
    }

    fn fixture(path: &Path) -> Connection {
        let sql = Connection::open(path).unwrap();
        let ddl = include_str!("schema.sql")
            .split("\n--;\n")
            .find(|ddl| {
                ddl.trim_start()
                    .starts_with("CREATE TABLE projection_projects (")
            })
            .unwrap();
        sql.execute_batch(ddl).unwrap();
        sql
    }

    fn insert(sql: &Connection, id: &str, title: &str, created: &str, deleted: Option<&str>) {
        sql.execute(
            "INSERT INTO projection_projects (
                project_id, title, workspace_root, scripts_json, created_at, updated_at, deleted_at
             ) VALUES(?1, ?2, ?3, '[]', ?4, ?5, ?6)",
            params![
                id,
                title,
                format!("/generated-not-a-repository/{id}"),
                created,
                D2,
                deleted
            ],
        )
        .unwrap();
    }

    #[test]
    fn persisted_project_snapshot_reopens_in_pinned_order_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        let sql = fixture(&path);
        insert(&sql, "older-b", "Pinned project", D1, None);
        insert(&sql, "older-a", "Archived project", D1, None);
        insert(&sql, "newer", "Regular project", D2, None);
        insert(&sql, "removed", "Deleted project", D1, Some(D2));
        sql.execute(
            "UPDATE projection_projects SET pinned_at=?1, has_custom_title=1,
                 default_model_selection_json=?2, default_thread_env_mode='worktree',
                 auto_pull=1, scripts_json=?3, tracked_folders_json=?4, project_icon_json=?5,
                 favicon_path='res/icon.svg'
             WHERE project_id='older-b'",
            params![
                D2,
                json!({"provider":"fixture-acp","model":"nested model","options":[
                    {"id":"thinking","value":"medium"},{"id":"safe","value":true}
                ]})
                .to_string(),
                json!([{"id":"check","name":"Run checks","command":"generated-inert-command",
                    "icon":"test","runOnWorktreeCreate":false,"runOnSettle":true,
                    "async":false,"autoOpenPreview":false}])
                .to_string(),
                json!([{"path":"/generated-not-a-repository/folder","name":"Fixture",
                    "discovered":true}])
                .to_string(),
                json!({"kind":"lucide","name":"folder-open","color":"sky",
                    "monogramText":"FA"})
                .to_string(),
            ],
        )
        .unwrap();
        sql.execute(
            "UPDATE projection_projects SET archived_at=?1 WHERE project_id='older-a'",
            [D2],
        )
        .unwrap();
        assert!(read_persisted_project_snapshot(&sql, OBSERVED.parse().unwrap()).is_err());
        drop(sql);
        let before = fs::read(&path).unwrap();

        let snapshot = read(&path).unwrap();
        assert_eq!(snapshot["updatedAt"], OBSERVED);
        let rows = snapshot["projects"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["older-a", "older-b", "newer"]
        );
        assert_eq!(rows[0]["archivedAt"], D2);
        assert_eq!(rows[0]["pinnedAt"], Value::Null);
        assert_eq!(
            rows[1],
            json!({
                "id":"older-b", "title":"Pinned project",
                "workspaceRoot":"/generated-not-a-repository/older-b",
                "repositoryIdentity":null, "faviconPath":"res/icon.svg",
                "defaultModelSelection":{"instanceId":"fixture-acp","model":"nested model","options":[
                    {"id":"thinking","value":"medium"},{"id":"safe","value":true}
                ]},
                "defaultThreadEnvMode":"worktree", "autoPull":true,
                "projectIcon":{"kind":"monogram","text":"FA","color":"sky"},
                "scripts":[{"id":"check","name":"Run checks","command":"generated-inert-command",
                    "icon":"test","runOnWorktreeCreate":false,"runOnSettle":true,
                    "async":false,"autoOpenPreview":false}],
                "trackedFolders":[{"path":"/generated-not-a-repository/folder","name":"Fixture",
                    "discovered":true}],
                "pinnedAt":D2,"archivedAt":null,"createdAt":D1,"updatedAt":D2,"deletedAt":null,
            })
        );
        assert_eq!(rows[2]["repositoryIdentity"], Value::Null);
        assert_eq!(rows[2]["defaultModelSelection"], Value::Null);
        assert_eq!(rows[2]["scripts"], json!([]));
        assert_eq!(read(&path).unwrap(), snapshot);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn scoped_persisted_project_snapshot_filters_before_decode_and_preserves_order() {
        const ROOT: &str = "/generated-workspace/exact";
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        let sql = fixture(&path);
        for (id, root, created, deleted, scripts) in [
            ("at-b", ROOT, D1, None, "[]"),
            ("at-a", ROOT, D1, None, "[]"),
            ("later", ROOT, D2, None, "[]"),
            ("removed", ROOT, D1, Some(D2), "[]"),
            ("unapproved", ROOT, D1, None, "malformed unauthorized row"),
            (
                "other-root",
                "/generated-workspace/exact/",
                D1,
                None,
                "malformed row",
            ),
        ] {
            sql.execute(
                "INSERT INTO projection_projects
                 (project_id,title,workspace_root,scripts_json,created_at,updated_at,deleted_at)
                 VALUES(?1,?1,?2,?3,?4,?5,?6)",
                params![id, root, scripts, created, D2, deleted],
            )
            .unwrap();
        }
        sql.execute(
            "UPDATE projection_projects SET archived_at=?1 WHERE project_id='at-a'",
            [D2],
        )
        .unwrap();
        sql.execute(
            "UPDATE projection_projects SET pinned_at=?1, favicon_path='icon.svg'
             WHERE project_id='at-b'",
            [D2],
        )
        .unwrap();
        let scope =
            PersistedProjectScope::new(ROOT, &["other-root", "later", "removed", "at-b", "at-a"])
                .unwrap();
        let at = OBSERVED.parse().unwrap();
        assert!(read_scoped_persisted_project_snapshot(&sql, &scope, at).is_err());
        drop(sql);
        let before = fs::read(&path).unwrap();
        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .unwrap();
        reader.pragma_update(None, "trusted_schema", false).unwrap();
        let snapshot = read_scoped_persisted_project_snapshot(&reader, &scope, at).unwrap();
        let rows = snapshot["projects"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["at-a", "at-b", "later"]
        );
        assert_eq!(rows[0]["archivedAt"], D2);
        assert_eq!(rows[1]["pinnedAt"], D2);
        assert_eq!(rows[1]["faviconPath"], "icon.svg");
        assert_eq!(snapshot["updatedAt"], OBSERVED);
        let empty = PersistedProjectScope::new(ROOT, &[]).unwrap();
        assert_eq!(
            read_scoped_persisted_project_snapshot(&reader, &empty, at).unwrap(),
            json!({"projects":[],"updatedAt":OBSERVED})
        );
        let damaged = PersistedProjectScope::new(ROOT, &["at-a", "unapproved"]).unwrap();
        assert!(read_scoped_persisted_project_snapshot(&reader, &damaged, at).is_err());
        assert!(PersistedProjectScope::new(ROOT, &["at-a", "at-a"]).is_err());
        assert!(PersistedProjectScope::new(ROOT, &[" at-a"]).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn missing_wrong_or_unsupported_project_state_never_becomes_empty_success() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        assert!(read(&path).is_err());
        assert!(!path.exists());

        let sql = Connection::open(&path).unwrap();
        sql.execute_batch("CREATE VIEW projection_projects AS SELECT 'not a table' AS project_id")
            .unwrap();
        drop(sql);
        assert!(read(&path).is_err());
        fs::remove_file(&path).unwrap();

        let sql = fixture(&path);
        assert_eq!(
            read(&path).unwrap(),
            json!({"projects":[],"updatedAt":OBSERVED})
        );
        insert(&sql, "ok", "Good project", D1, None);
        insert(&sql, "problem", "Invalid project", D2, None);
        for (column, value) in [
            ("scripts_json", "not json"),
            ("project_icon_json", r#"{"kind":"unported"}"#),
            (
                "default_model_selection_json",
                r#"{"instanceId":"test","model":"test","options":{"legacy":true}}"#,
            ),
            ("default_thread_env_mode", "unported"),
            ("auto_pull", "2"),
            ("updated_at", "bad timestamp"),
        ] {
            sql.execute_batch("SAVEPOINT bad").unwrap();
            sql.execute(
                &format!("UPDATE projection_projects SET {column}=?1 WHERE project_id='problem'"),
                [value],
            )
            .unwrap();
            sql.execute_batch("RELEASE bad").unwrap();
            assert!(read(&path).is_err(), "unexpected success for {column}");
            sql.execute(
                "DELETE FROM projection_projects WHERE project_id='problem'",
                [],
            )
            .unwrap();
            insert(&sql, "problem", "Invalid project", D2, None);
        }
        sql.execute(
            "UPDATE projection_projects SET scripts_json=?1 WHERE project_id='problem'",
            [format!("[]{}", " ".repeat(MAX_ROW_BYTES))],
        )
        .unwrap();
        assert!(read(&path).is_err());
        assert!(!temp.path().join("statev2.sqlite-journal").exists());
    }
}
