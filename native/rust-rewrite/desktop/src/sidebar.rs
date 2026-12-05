//! The synthetic sidebar reads only labels and known fixture identities.
use serde::Deserialize;
use serde_json::Value;

const PROJECT_ID: &str = "launch-check-project";
const MAX_TITLE_BYTES: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub struct Sidebar {
    pub sequence: u64,
    pub project_title: String,
    pub thread_title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wire {
    schema_version: u64,
    snapshot_sequence: u64,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    archived_threads: Vec<Thread>,
}

#[derive(Deserialize)]
struct Project {
    id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    id: String,
    project_id: String,
    title: String,
}

pub fn decode(value: Value, expected_thread: &str) -> Result<Sidebar, &'static str> {
    let invalid = "The server returned invalid fixture sidebar data.";
    let data: Wire = serde_json::from_value(value).map_err(|_| invalid)?;
    let [project] = data.projects.try_into().map_err(|_| invalid)?;
    let project: Project = project;
    if data.schema_version != 2
        || project.id != PROJECT_ID
        || data.threads.len() + data.archived_threads.len() > 1
        || !valid_title(&project.title)
    {
        return Err(invalid);
    }
    let valid_thread = |thread: &Thread| {
        thread.id == expected_thread
            && thread.project_id == PROJECT_ID
            && valid_title(&thread.title)
    };
    if !data
        .threads
        .iter()
        .chain(&data.archived_threads)
        .all(valid_thread)
    {
        return Err(invalid);
    }
    Ok(Sidebar {
        sequence: data.snapshot_sequence,
        project_title: project.title,
        thread_title: data.threads.into_iter().next().map(|row| row.title),
    })
}

fn valid_title(title: &str) -> bool {
    title.len() <= MAX_TITLE_BYTES
        && !title.trim().is_empty()
        && !title.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD_ID: &str = "launch-check-thread";

    fn snapshot() -> Value {
        json!({
            "schemaVersion":2, "snapshotSequence":4,
            "projects":[{"id":PROJECT_ID,"title":"Launch Check","workspaceRoot":"/ignored/path"}],
            "threads":[{"id":THREAD_ID,"projectId":PROJECT_ID,"title":"Fixture"}],
            "archivedThreads":[],
        })
    }

    #[test]
    fn accepts_fixed_fixture_rows_and_ignores_workspace_paths() {
        assert_eq!(
            decode(snapshot(), THREAD_ID).unwrap(),
            Sidebar {
                sequence: 4,
                project_title: "Launch Check".into(),
                thread_title: Some("Fixture".into())
            }
        );
        let mut empty = snapshot();
        empty["archivedThreads"] = empty["threads"].take();
        empty["threads"] = json!([]);
        assert_eq!(decode(empty, THREAD_ID).unwrap().thread_title, None);
    }

    #[test]
    fn rejects_mismatched_duplicate_or_oversized_rows() {
        let mut duplicate = snapshot();
        duplicate["archivedThreads"] = duplicate["threads"].clone();
        assert!(decode(duplicate, THREAD_ID).is_err());
        let mut mismatch = snapshot();
        mismatch["threads"][0]["projectId"] = json!("other");
        assert!(decode(mismatch, THREAD_ID).is_err());
        let mut invalid = snapshot();
        invalid["projects"][0]["title"] = json!("X".repeat(MAX_TITLE_BYTES + 1));
        assert!(decode(invalid, THREAD_ID).is_err());
    }
}
