//! Inert navigation metadata for one already-approved project. No caller
//! paths, repository data, provider fields, transcript, routes, or mutations.
//! The caller is responsible for approving the project and opening its DB.

use rusqlite::{Connection, Row, Transaction, types::ValueRef};
use serde::Serialize;

use super::{
    db::{StoreError, Stored},
    shell::JAVASCRIPT_TRIM_WHITESPACE,
};

const PROJECTS: &str = "projection_projects";
const THREADS: &str = "orchestration_v2_projection_threads";
const MAX_THREADS: usize = 512;
const MAX_ID_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_PAYLOAD_BYTES: usize = 256 * 1024;

// Pinned ProjectionStore.ts reads metadata ordered by updated_at, thread_id.
// We keep archived rows (still navigable) in this inert combined catalog,
// not the separate active/archive sections of the original shell.
const SELECT_THREADS: &str = "
    SELECT t.thread_id, t.project_id, t.title, t.updated_at, t.archived_at,
           CASE WHEN typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=?3
                AND json_valid(t.payload_json)
           THEN CASE WHEN json_type(t.payload_json, '$')='object'
                AND json_type(t.payload_json, '$.id')='text'
                AND json_type(t.payload_json, '$.projectId')='text'
                AND json_type(t.payload_json, '$.title')='text'
                AND json_type(t.payload_json, '$.updatedAt')='text'
                AND json_type(t.payload_json, '$.deletedAt')='null'
                AND COALESCE(json_type(t.payload_json, '$.archivedAt') IN ('null','text'), 0)
           THEN json_extract(t.payload_json, '$.id')=t.thread_id COLLATE BINARY
                AND json_extract(t.payload_json, '$.projectId')=t.project_id COLLATE BINARY
                AND json_extract(t.payload_json, '$.title')=t.title COLLATE BINARY
                AND json_extract(t.payload_json, '$.updatedAt')=t.updated_at COLLATE BINARY
                AND json_extract(t.payload_json, '$.archivedAt') IS t.archived_at COLLATE BINARY
           ELSE 0 END ELSE 0 END
    FROM main.orchestration_v2_projection_threads AS t
    WHERE t.project_id=?1 COLLATE BINARY AND t.deleted_at IS NULL
    ORDER BY t.updated_at COLLATE BINARY ASC, t.thread_id COLLATE BINARY ASC
    LIMIT ?2";

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ProjectThreadsCatalog {
    pub project: CatalogProject,
    pub threads: Vec<CatalogThread>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct CatalogProject {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogThread {
    pub id: String,
    pub project_id: String,
    pub title: String,
}

/// One SQLite read transaction verifies the project and returns only its
/// non-deleted, internally consistent thread rows. A valid empty project is
/// distinct from a missing/deleted project or unusable state. No partial
/// results are returned past the bounds.
pub fn read_persisted_project_threads_catalog(
    sql: &Connection,
    approved_project_id: &str,
) -> Stored<ProjectThreadsCatalog> {
    if !valid_text(approved_project_id, MAX_ID_BYTES)
        || !sql.is_readonly("main").map_err(unavailable)?
    {
        return Err(invalid());
    }
    let tx = sql.unchecked_transaction().map_err(unavailable)?;
    let catalog = read_project_threads_in_snapshot(&tx, approved_project_id)?;
    tx.commit().map_err(unavailable)?;
    Ok(catalog)
}

pub(super) fn read_project_threads_in_snapshot(
    tx: &Transaction<'_>,
    approved_project_id: &str,
) -> Stored<ProjectThreadsCatalog> {
    if !valid_text(approved_project_id, MAX_ID_BYTES) {
        return Err(invalid());
    }
    for name in [PROJECTS, THREADS] {
        let ordinary: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                            WHERE schema='main' AND name=?1 AND type='table')",
                [name],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if !ordinary {
            return Err(invalid());
        }
    }
    let project = {
        let mut select = tx
            .prepare(
                "SELECT project_id, title FROM main.projection_projects
             WHERE project_id=?1 COLLATE BINARY AND deleted_at IS NULL LIMIT 2",
            )
            .map_err(unavailable)?;
        let mut rows = select.query([approved_project_id]).map_err(unavailable)?;
        let row = rows.next().map_err(unavailable)?.ok_or_else(invalid)?;
        let id = checked_text(row, 0, MAX_ID_BYTES)?;
        let title = checked_text(row, 1, MAX_TITLE_BYTES)?;
        if id != approved_project_id || rows.next().map_err(unavailable)?.is_some() {
            return Err(invalid());
        }
        CatalogProject { id, title }
    };
    let threads = {
        let mut select = tx.prepare(SELECT_THREADS).map_err(unavailable)?;
        let mut rows = select
            .query(rusqlite::params![
                approved_project_id,
                (MAX_THREADS + 1) as i64,
                MAX_PAYLOAD_BYTES as i64,
            ])
            .map_err(unavailable)?;
        let mut seen = std::collections::HashSet::new();
        let mut threads = Vec::new();
        while let Some(row) = rows.next().map_err(unavailable)? {
            if threads.len() == MAX_THREADS || row.get::<_, i64>(5).map_err(unavailable)? != 1 {
                return Err(invalid());
            }
            let id = checked_text(row, 0, MAX_ID_BYTES)?;
            let project_id = checked_text(row, 1, MAX_ID_BYTES)?;
            let title = checked_text(row, 2, MAX_TITLE_BYTES)?;
            let updated = checked_text(row, 3, 64)?;
            updated.parse::<jiff::Timestamp>().map_err(|_| invalid())?;
            if !matches!(row.get_ref(4).map_err(unavailable)?, ValueRef::Null) {
                checked_text(row, 4, 64)?
                    .parse::<jiff::Timestamp>()
                    .map_err(|_| invalid())?;
            }
            if project_id != approved_project_id || !seen.insert(id.clone()) {
                return Err(invalid());
            }
            threads.push(CatalogThread {
                id,
                project_id,
                title,
            });
        }
        threads
    };
    Ok(ProjectThreadsCatalog { project, threads })
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim_matches(|c| JAVASCRIPT_TRIM_WHITESPACE.contains(c)) == value
        && !value.chars().any(char::is_control)
}

fn checked_text(row: &Row<'_>, index: usize, max: usize) -> Stored<String> {
    let ValueRef::Text(bytes) = row.get_ref(index).map_err(unavailable)? else {
        return Err(invalid());
    };
    if bytes.len() > max {
        return Err(invalid());
    }
    let value = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    if !valid_text(value, max) {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn invalid() -> StoreError {
    StoreError("persisted project navigation catalog unavailable".into())
}

fn unavailable(_: rusqlite::Error) -> StoreError {
    invalid()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use rusqlite::{OpenFlags, params};
    use serde_json::{Value, json};

    use super::*;

    const ID: &str = "approved-project";
    const OTHER: &str = "Approved-project";
    const FIRST: &str = "2026-05-01T10:00:00.000Z";
    const SECOND: &str = "2026-05-02T10:00:00.000Z";

    fn read(path: &Path, project_id: &str) -> Stored<ProjectThreadsCatalog> {
        let sql = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(unavailable)?;
        read_persisted_project_threads_catalog(&sql, project_id)
    }

    fn create(path: &Path) -> Connection {
        let sql = Connection::open(path).unwrap();
        let schema = include_str!("schema.sql");
        for name in [PROJECTS, THREADS] {
            let prefix = format!("CREATE TABLE {name} (");
            let ddl = schema
                .split("\n--;\n")
                .find(|ddl| ddl.trim_start().starts_with(&prefix))
                .unwrap();
            sql.execute_batch(ddl).unwrap();
        }
        sql
    }

    fn project(sql: &Connection, id: &str, title: &str, deleted: Option<&str>) {
        sql.execute(
            "INSERT INTO projection_projects
                (project_id,title,workspace_root,scripts_json,created_at,updated_at,deleted_at)
             VALUES(?1,?2,'inert-unread-workspace','unread-script-field',?3,?3,?4)",
            params![id, title, FIRST, deleted],
        )
        .unwrap();
    }

    fn thread(
        sql: &Connection,
        id: &str,
        project: &str,
        title: &str,
        updated: &str,
        archived: Option<&str>,
        deleted: Option<&str>,
    ) {
        let payload = json!({
            "id": id, "projectId": project, "title": title, "updatedAt": updated,
            "archivedAt": archived, "deletedAt":deleted,
            "worktreePath":"inert-unread-worktree","provider":"inert-unread-provider",
        });
        sql.execute(
            "INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                 created_at,updated_at,archived_at,deleted_at,payload_json)
             VALUES(?1,?2,?3,'fixture','approval-required','default',?4,?4,?5,?6,?7)",
            params![
                id,
                project,
                title,
                updated,
                archived,
                deleted,
                payload.to_string()
            ],
        )
        .unwrap();
    }

    #[test]
    fn scoped_navigation_retains_original_ids_order_and_no_extra_fields_on_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        let sql = create(&path);
        project(&sql, ID, "Stored project", None);
        project(&sql, OTHER, "Excluded project", None);
        project(&sql, "deleted-project", "Deleted project", Some(SECOND));
        thread(
            &sql,
            "thread-b",
            ID,
            "Archived thread",
            FIRST,
            Some(SECOND),
            None,
        );
        thread(&sql, "thread-a", ID, "First thread", FIRST, None, None);
        thread(&sql, "thread-new", ID, "Newest thread", SECOND, None, None);
        thread(
            &sql,
            "thread-deleted",
            ID,
            "Deleted thread",
            FIRST,
            None,
            Some(SECOND),
        );
        thread(
            &sql,
            "foreign",
            OTHER,
            "Excluded foreign thread",
            FIRST,
            None,
            None,
        );
        thread(
            &sql,
            "orphan",
            "deleted-project",
            "Excluded orphan",
            FIRST,
            None,
            None,
        );
        // The foreign/deleted payloads should not be inspected at all.
        sql.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json='unreadable'
             WHERE thread_id IN ('foreign','thread-deleted','orphan')",
            [],
        )
        .unwrap();
        assert!(read_persisted_project_threads_catalog(&sql, ID).is_err());
        drop(sql);
        let before = fs::read(&path).unwrap();

        let view = read(&path, ID).unwrap();
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            json!({
                "project":{"id":ID,"title":"Stored project"},
                "threads":[
                    {"id":"thread-a","projectId":ID,"title":"First thread"},
                    {"id":"thread-b","projectId":ID,"title":"Archived thread"},
                    {"id":"thread-new","projectId":ID,"title":"Newest thread"}
                ]
            })
        );
        assert_eq!(read(&path, ID).unwrap(), view);
        for project in ["unknown", "deleted-project", "approved-project ", ""] {
            assert!(read(&path, project).is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn missing_schema_and_inconsistent_or_oversized_selected_rows_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        assert!(read(&path, ID).is_err());
        assert!(!path.exists());
        let sql = Connection::open(&path).unwrap();
        sql.execute_batch(
            "CREATE VIEW projection_projects AS
                SELECT 'approved-project' AS project_id, 'not a table' AS title, NULL AS deleted_at;"
        ).unwrap();
        assert!(read(&path, ID).is_err());
        drop(sql);
        fs::remove_file(&path).unwrap();

        let sql = create(&path);
        project(&sql, ID, "Fixture project", None);
        assert!(read(&path, ID).unwrap().threads.is_empty());
        thread(&sql, "ok", ID, "Eligible row", FIRST, None, None);
        thread(&sql, "bad", ID, "Corrupt row", SECOND, None, None);
        let original: String = sql.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id='bad'",
            [], |row| row.get(0),
        ).unwrap();
        let payload: Value = serde_json::from_str(&original).unwrap();
        for (key, value) in [
            ("id", json!("other-thread")),
            ("projectId", json!(OTHER)),
            ("title", json!(null)),
            ("updatedAt", json!(FIRST)),
            ("archivedAt", json!(SECOND)),
            ("deletedAt", json!(SECOND)),
        ] {
            let mut invalid = payload.clone();
            invalid[key] = value;
            sql.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?1 WHERE thread_id='bad'",
                [invalid.to_string()],
            ).unwrap();
            assert!(read(&path, ID).is_err(), "unexpected success for {key}");
        }
        let mut missing = payload.clone();
        missing.as_object_mut().unwrap().remove("archivedAt");
        for invalid in [
            missing.to_string(),
            "{".to_owned(),
            format!("{original}{}", " ".repeat(MAX_PAYLOAD_BYTES)),
        ] {
            sql.execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json=?1 WHERE thread_id='bad'",
                [invalid],
            ).unwrap();
            assert!(read(&path, ID).is_err());
        }
        sql.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?1, title=?2 WHERE thread_id='bad'",
            params![original, "\x1b[1mbad"],
        ).unwrap();
        assert!(read(&path, ID).is_err());
    }

    #[test]
    fn too_many_selected_threads_is_an_error_not_a_truncated_catalog() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        let mut sql = create(&path);
        project(&sql, ID, "Fixture project", None);
        let tx = sql.transaction().unwrap();
        for number in 0..=MAX_THREADS {
            let id = format!("fixture-thread-{number}");
            thread(&tx, &id, ID, "Fixture thread", FIRST, None, None);
        }
        tx.commit().unwrap();
        assert!(read(&path, ID).is_err());
    }
}
