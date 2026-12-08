//! Original thread labels, confined to the one thread/project owned by this lane.
use rusqlite::Connection;
use serde_json::{Value, json};

use super::ids::{ProjectId, ThreadId};
use crate::services::orchestration::{
    db::{StoreError, Stored},
    reads::{thread_link_metadata, thread_titles},
};

#[derive(Clone, Copy)]
pub(crate) enum ThreadLabels {
    Titles,
    Links,
}

impl ThreadLabels {
    pub(crate) fn read(
        self,
        sql: &Connection,
        project: &ProjectId,
        thread: &ThreadId,
        requested: &[String],
    ) -> Stored<Value> {
        if !requested.iter().any(|id| id == thread.as_str()) {
            return Ok(json!({}));
        }
        // Query only the sealed ID. A missing/deleted row is not an error.
        let owned = [thread.as_str().to_owned()];
        let links = thread_link_metadata(sql, &owned)?;
        let Some(link) = links.get(thread.as_str()) else {
            return Ok(links);
        };
        if link["projectId"].as_str() != Some(project.as_str()) {
            return Err(StoreError("private thread labels unavailable".into()));
        }
        match self {
            Self::Titles => thread_titles(sql, &owned),
            Self::Links => Ok(links),
        }
    }
}
