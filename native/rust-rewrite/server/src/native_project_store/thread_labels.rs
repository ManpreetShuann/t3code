//! Bounded lookup of only selected labels in the app-owned metadata
//! catalog. Original archived threads keep their title; no transport,
//! workspace paths, provider records or synthetic labels participate.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use super::{MAX_TITLE_BYTES, ProjectStore, StoreError, safe_title_characters, valid_id};

pub(crate) const MAX_SELECTED_THREAD_LABELS: usize = 128;
const MAX_LOOKUP_ID_BYTES: usize = 128;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SelectedThreadLabel {
    pub(crate) title: String,
    pub(crate) project_id: String,
}

impl ProjectStore {
    pub(crate) fn selected_thread_labels(
        &self,
        ids: &[String],
    ) -> Result<BTreeMap<String, SelectedThreadLabel>, StoreError> {
        if ids.len() > MAX_SELECTED_THREAD_LABELS {
            return Err(StoreError::Invalid);
        }
        let mut selected = BTreeSet::new();
        for raw in ids {
            // The original trims each branded ThreadId. Restrict native
            // selection to canonical local UUIDs; other well-formed original
            // IDs are unknown in this catalog and do not hit the database.
            let key = raw.trim_matches(js_trimmed);
            if key.is_empty()
                || raw.len() > MAX_LOOKUP_ID_BYTES
                || key.chars().any(char::is_control)
            {
                return Err(StoreError::Invalid);
            }
            if valid_id(key) {
                selected.insert(key);
            }
        }
        if selected.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let labels = {
            let mut query = tx.prepare(
                "SELECT
                   CASE WHEN typeof(t.title)='text' AND octet_length(t.title) BETWEEN 1 AND ?2 THEN t.title END,
                   CASE WHEN typeof(t.project_id)='text' AND octet_length(t.project_id)=36 THEN t.project_id END,
                   EXISTS(SELECT 1 FROM projects p WHERE p.id=t.project_id)
                 FROM threads t WHERE t.id=?1",
            )?;
            let mut labels = BTreeMap::new();
            for key in selected {
                let values: Option<(Option<String>, Option<String>, bool)> = query
                    .query_row(params![key, MAX_TITLE_BYTES], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()?;
                let (title, project_id) = match values {
                    Some((Some(title), Some(project_id), true))
                        if valid_id(&project_id)
                            && title.trim() == title
                            && !title.is_empty()
                            && safe_title_characters(&title) =>
                    {
                        (title, project_id)
                    }
                    Some(_) => return Err(StoreError::Storage),
                    None => continue,
                };
                labels.insert(key.to_owned(), SelectedThreadLabel { title, project_id });
            }
            labels
        };
        tx.commit()?;
        Ok(labels)
    }
}

// ECMAScript String.prototype.trim, the pinned codec's normalization.
fn js_trimmed(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_project_store::Command;
    use uuid::Uuid;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    #[test]
    fn labels_read_exact_persisted_active_and_archived_rows_without_inventory_leak() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(directory.path()).unwrap();
        let project = id();
        let active = id();
        let archive = id();
        let unselected = id();
        let unknown = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Selected project".into(),
            })
            .unwrap();
        for (thread, title) in [
            (&active, "Initial"),
            (&archive, "Archived"),
            (&unselected, "Unselected"),
        ] {
            store
                .dispatch(Command::ThreadCreate {
                    command_id: id(),
                    project_id: project.clone(),
                    thread_id: thread.clone(),
                    title: title.into(),
                })
                .unwrap();
        }
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: archive.clone(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadUpdate {
                command_id: id(),
                thread_id: active.clone(),
                title: "Renamed".into(),
            })
            .unwrap();
        drop(store);

        let store = ProjectStore::open(directory.path()).unwrap();
        let before = store.snapshot().unwrap();
        let labels = store
            .selected_thread_labels(&[
                format!("\u{feff}{active}\u{00a0}"),
                active.clone(),
                archive.clone(),
                unknown,
                "original-non-native-id".into(),
            ])
            .unwrap();
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[&active].title, "Renamed");
        assert_eq!(labels[&archive].title, "Archived");
        assert_eq!(labels[&archive].project_id, project);
        assert!(!labels.contains_key(&unselected));
        assert_eq!(store.snapshot().unwrap(), before);
        assert!(store.selected_thread_labels(&[]).unwrap().is_empty());
        assert_eq!(
            store.selected_thread_labels(&vec![active; MAX_SELECTED_THREAD_LABELS + 1]),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.selected_thread_labels(&[" \u{feff}".into()]),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.selected_thread_labels(&["a".repeat(MAX_LOOKUP_ID_BYTES + 1)]),
            Err(StoreError::Invalid)
        );
    }
}
