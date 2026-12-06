//! Bounded literal search of completed synthetic preview turns only.

use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{ProjectStore, StoreError, safe_title_characters, valid_id};

const MAX_QUERY_BYTES: usize = 128;
const MAX_HITS: usize = 24;
const MAX_SNIPPET_CHARS: usize = 192;
const MAX_SCANNED_TURNS: usize = 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchTranscriptRequest {
    pub query: String,
    #[serde(default)]
    pub include_archived: bool,
}

// No Debug implementations: an authenticated explicit search may include
// portions of the user's preview text; they are not runtime diagnostics.
#[derive(Serialize)]
pub struct SearchTranscriptResults {
    pub hits: Vec<TranscriptSearchHit>,
    pub truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSearchHit {
    pub thread_id: String,
    pub project_id: String,
    pub thread_title: String,
    pub project_title: String,
    pub command_id: String,
    pub ordinal: u64,
    pub role: TranscriptSearchRole,
    pub archived: bool,
    pub snippet: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptSearchRole {
    User,
    Assistant,
}

impl ProjectStore {
    /// Search only completed rows with their current, atomically read catalog
    /// metadata. Ordering is stable catalog order, then descending ordinal
    /// within a thread; native preview rows have no global turn clock.
    pub fn search_transcript(
        &self,
        request: &SearchTranscriptRequest,
    ) -> Result<SearchTranscriptResults, StoreError> {
        let query = request.query.trim();
        if request.query.len() > MAX_QUERY_BYTES
            || query.chars().take(2).count() < 2
            || !safe_text(&request.query)
        {
            return Err(StoreError::Invalid);
        }
        let mut folded = String::new();
        for ch in query.chars() {
            fold_char(&mut folded, ch);
        }

        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let result = {
            let mut statement = tx.prepare(
                "SELECT threads.id, projects.id, threads.title, projects.title,
                        turns.command_id, turns.ordinal, threads.archived_sequence IS NOT NULL,
                        CASE WHEN length(CAST(turns.text AS BLOB)) <= 512 THEN turns.text END,
                        CASE WHEN length(CAST(turns.reply AS BLOB)) <= 1024 THEN turns.reply END
                 FROM chat_turns AS turns
                 JOIN threads ON threads.id = turns.thread_id
                 JOIN projects ON projects.id = threads.project_id
                 WHERE ?1 OR threads.archived_sequence IS NULL
                 ORDER BY threads.archived_sequence IS NOT NULL,
                          projects.title COLLATE NOCASE, projects.id,
                          threads.title COLLATE NOCASE, threads.id, turns.ordinal DESC
                 LIMIT ?2",
            )?;
            let mut rows =
                statement.query(params![request.include_archived, MAX_SCANNED_TURNS + 1])?;
            let mut scanned = 0;
            let mut hits = Vec::new();
            let mut truncated = false;

            'turns: while let Some(row) = rows.next()? {
                scanned += 1;
                if scanned > MAX_SCANNED_TURNS {
                    return Err(StoreError::Limit);
                }

                let thread_id: String = row.get(0)?;
                let project_id: String = row.get(1)?;
                let thread_title: String = row.get(2)?;
                let project_title: String = row.get(3)?;
                let command_id: String = row.get(4)?;
                let ordinal: u64 = row.get(5)?;
                let archived: bool = row.get(6)?;

                if !valid_id(&thread_id)
                    || !valid_id(&project_id)
                    || !valid_id(&command_id)
                    || !(1..=64).contains(&ordinal)
                    || !valid_title(&thread_title)
                    || !valid_title(&project_title)
                {
                    return Err(StoreError::Storage);
                }

                for (role, column) in [
                    (TranscriptSearchRole::User, 7),
                    (TranscriptSearchRole::Assistant, 8),
                ] {
                    let text: String = row.get(column)?;
                    if !safe_text(&text) || text.trim().is_empty() {
                        return Err(StoreError::Storage);
                    }
                    let Some(snippet) = matching_snippet(&text, &folded) else {
                        continue;
                    };
                    if hits.len() == MAX_HITS {
                        // Do not say truncated merely because there are more
                        // unrelated rows. Observe another actual match first.
                        truncated = true;
                        break 'turns;
                    }
                    hits.push(TranscriptSearchHit {
                        thread_id: thread_id.clone(),
                        project_id: project_id.clone(),
                        thread_title: thread_title.clone(),
                        project_title: project_title.clone(),
                        command_id: command_id.clone(),
                        ordinal,
                        role,
                        archived,
                        snippet,
                    });
                }
            }
            SearchTranscriptResults { hits, truncated }
        };
        tx.commit()?;
        Ok(result)
    }
}

fn valid_title(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.len() <= super::MAX_TITLE_BYTES
        && safe_title_characters(text)
}

fn safe_text(text: &str) -> bool {
    !text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(
                c,
                '\u{061c}' | '\u{200e}' | '\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
    })
}

fn fold_char(output: &mut String, ch: char) {
    // Locale-independent Unicode lowercase with common symmetric cases:
    // final/non-final sigma are equivalent; sharp S may match literal SS.
    // This is not fuzzy matching or canonical combining-form normalization.
    match ch {
        'Σ' | 'ς' => output.push('σ'),
        'ß' | 'ẞ' => output.push_str("ss"),
        _ => output.extend(ch.to_lowercase()),
    }
}

fn matching_snippet(source: &str, needle: &str) -> Option<String> {
    let mut fold = String::new();
    let mut boundaries = Vec::new();
    for (offset, ch) in source.char_indices() {
        boundaries.push((fold.len(), offset));
        fold_char(&mut fold, ch);
    }
    boundaries.push((fold.len(), source.len()));
    let found = fold.find(needle)?;
    let first = boundaries.partition_point(|(folded, _)| *folded <= found) - 1;
    let last = boundaries.partition_point(|(folded, _)| *folded < found + needle.len());

    // Reserve one scalar for each possible ellipsis and keep the matching
    // source scalars together; normalized expansions never split UTF-8.
    let window = (MAX_SNIPPET_CHARS - 2).min(boundaries.len() - 1);
    let surrounding = window.saturating_sub(last - first);
    let start = first
        .saturating_sub(surrounding / 2)
        .min(boundaries.len() - 1 - window);
    let end = start + window;
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&source[boundaries[start].1..boundaries[end].1]);
    if end + 1 < boundaries.len() {
        snippet.push('…');
    }
    Some(snippet)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        super::{ChatPreparation, ChatRequest, Command},
        *,
    };

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn add_thread(store: &ProjectStore) -> (String, String) {
        let project = id();
        let thread = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                project_id: project.clone(),
                thread_id: thread.clone(),
                title: "Generated thread".into(),
            })
            .unwrap();
        (project, thread)
    }

    fn add_turn(store: &ProjectStore, thread: &str, text: &str, reply: &str) -> String {
        let request = ChatRequest {
            command_id: id(),
            text: text.into(),
            profile: Default::default(),
            model: Default::default(),
            mode: Default::default(),
        };
        let ChatPreparation::Pending(generation) = store.prepare_chat(thread, &request).unwrap()
        else {
            panic!("unexpected completed generated turn");
        };
        store
            .commit_chat(thread, &request, reply, generation)
            .unwrap();
        request.command_id
    }

    fn search(
        store: &ProjectStore,
        query: &str,
        include_archived: bool,
    ) -> SearchTranscriptResults {
        store
            .search_transcript(&SearchTranscriptRequest {
                query: query.into(),
                include_archived,
            })
            .unwrap()
    }

    #[test]
    fn near_end_unicode_search_bounds_excerpt_and_has_precise_wire_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(directory.path()).unwrap();
        let (project, thread) = add_thread(&store);
        let message = format!("{} Straße CAFÉ ος", "🧪".repeat(225));
        let command = add_turn(&store, &thread, "Unrelated", &message);
        store
            .dispatch(Command::ThreadUpdate {
                command_id: id(),
                thread_id: thread.clone(),
                title: "Current title".into(),
            })
            .unwrap();
        let value = serde_json::to_value(search(&store, " STRASSE café ΟΣ ", false)).unwrap();
        let snippet = value["hits"][0]["snippet"].as_str().unwrap();
        assert!(snippet.starts_with('…') && snippet.ends_with("Straße CAFÉ ος"));
        assert!(snippet.chars().count() <= MAX_SNIPPET_CHARS && snippet.len() <= 768);
        assert_eq!(
            value,
            serde_json::json!({
                "hits":[{"threadId":thread,"projectId":project,"threadTitle":"Current title",
                     "projectTitle":"Generated project","commandId":command,"ordinal":1,
                     "role":"assistant","archived":false,"snippet":snippet}],
                "truncated":false
            })
        );
    }

    #[test]
    fn drafts_and_incomplete_turns_are_not_searched_and_archives_are_opt_in() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(directory.path()).unwrap();
        let (_, thread) = add_thread(&store);
        store
            .save_composer_draft(&thread, None, "Draft sentinel")
            .unwrap();
        let request = ChatRequest {
            command_id: id(),
            text: "Pending sentinel".into(),
            profile: Default::default(),
            model: Default::default(),
            mode: Default::default(),
        };
        assert!(matches!(
            store.prepare_chat(&thread, &request),
            Ok(ChatPreparation::Pending(_))
        ));
        add_turn(&store, &thread, "Completed sentinel", "Reply only");
        assert!(search(&store, "Draft sentinel", true).hits.is_empty());
        assert!(search(&store, "Pending sentinel", true).hits.is_empty());
        assert_eq!(search(&store, "completed sentinel", false).hits.len(), 1);
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: thread,
            })
            .unwrap();
        assert!(search(&store, "completed sentinel", false).hits.is_empty());
        let archive = search(&store, "completed sentinel", true);
        assert_eq!(archive.hits.len(), 1);
        assert!(archive.hits[0].archived);
    }

    #[test]
    fn cap_requires_another_match_and_ordinal_role_order_is_stable() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(directory.path()).unwrap();
        let (_, thread) = add_thread(&store);
        for _ in 0..12 {
            add_turn(&store, &thread, "find literal", "find reply");
        }
        add_turn(&store, &thread, "Other", "unrelated");
        let hits = search(&store, "find", false);
        assert_eq!(hits.hits.len(), MAX_HITS);
        assert!(!hits.truncated);
        assert_eq!(hits.hits[0].ordinal, 12);
        assert!(matches!(hits.hits[0].role, TranscriptSearchRole::User));
        assert!(matches!(hits.hits[1].role, TranscriptSearchRole::Assistant));

        add_turn(&store, &thread, "find", "extra");
        let hits = search(&store, "find", false);
        assert_eq!(hits.hits.len(), MAX_HITS);
        assert!(hits.truncated);
        assert_eq!(hits.hits[0].ordinal, 14);
        for invalid in ["  x\t", "\u{202e}unsafe", " \n ", &"é".repeat(65)] {
            assert!(matches!(
                store.search_transcript(&SearchTranscriptRequest {
                    query: invalid.into(),
                    include_archived: false
                }),
                Err(StoreError::Invalid)
            ));
        }
    }
}
