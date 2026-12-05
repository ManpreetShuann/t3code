//! Bounded conversation persistence for the native synthetic chat. The caller
//! supplies a fixture reply; storage does not launch or contact a provider.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{ProjectStore, StoreError, valid_id};

const PAGE_SIZE: usize = 8;
const MAX_TURNS_PER_THREAD: u64 = 64;
const MAX_TURNS_TOTAL: u64 = 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatRequest {
    pub command_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTurn {
    pub ordinal: u64,
    pub command_id: String,
    pub text: String,
    pub reply: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ChatPage {
    pub turns: Vec<ChatTurn>,
    pub before: Option<u64>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ChatPreparation {
    Replay(ChatTurn),
    Pending(u64),
}

pub(super) fn create_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE threads ADD COLUMN chat_generation INTEGER NOT NULL DEFAULT 0
         CHECK (chat_generation >= 0);
        CREATE TABLE chat_turns (
            thread_id TEXT NOT NULL REFERENCES threads(id),
            ordinal INTEGER NOT NULL CHECK (ordinal > 0),
            command_id TEXT NOT NULL,
            text TEXT NOT NULL,
            reply TEXT NOT NULL,
            PRIMARY KEY (thread_id, ordinal),
            UNIQUE (thread_id, command_id)
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= limit
        && !value.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t'))
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn validate(thread_id: &str, request: &ChatRequest) -> Result<(), StoreError> {
    if !valid_id(thread_id) || !valid_id(&request.command_id) || !valid_text(&request.text, 512) {
        return Err(StoreError::Invalid);
    }
    Ok(())
}

fn thread_state(conn: &Connection, thread_id: &str) -> Result<(bool, u64), StoreError> {
    conn.query_row(
        "SELECT archived_sequence IS NOT NULL, chat_generation FROM threads WHERE id = ?1",
        [thread_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or(StoreError::NotFound)
}

fn find_turn(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChatTurn> {
    Ok(ChatTurn {
        ordinal: row.get(0)?,
        command_id: row.get(1)?,
        text: row.get(2)?,
        reply: row.get(3)?,
    })
}

fn prepared(
    conn: &Connection,
    thread_id: &str,
    request: &ChatRequest,
) -> Result<ChatPreparation, StoreError> {
    let (archived, generation) = thread_state(conn, thread_id)?;
    let existing = conn
        .query_row(
            "SELECT ordinal, command_id, text, reply FROM chat_turns
         WHERE thread_id = ?1 AND command_id = ?2",
            params![thread_id, request.command_id],
            find_turn,
        )
        .optional()?;
    if let Some(turn) = existing {
        return if turn.text == request.text {
            Ok(ChatPreparation::Replay(turn))
        } else {
            Err(StoreError::Conflict)
        };
    }
    if archived {
        return Err(StoreError::Conflict);
    }
    Ok(ChatPreparation::Pending(generation))
}

impl ProjectStore {
    /// Return a completed receipt scoped to this exact thread and command.
    /// The caller must authenticate first; interrupted runs are never stored.
    pub fn chat_receipt(&self, thread_id: &str, command_id: &str) -> Result<ChatTurn, StoreError> {
        if !valid_id(thread_id) || !valid_id(command_id) {
            return Err(StoreError::Invalid);
        }
        self.connect(true)?
            .query_row(
                "SELECT ordinal, command_id, text, reply FROM chat_turns
                 WHERE thread_id = ?1 AND command_id = ?2",
                params![thread_id, command_id],
                find_turn,
            )
            .optional()?
            .ok_or(StoreError::NotFound)
    }
    /// Latest bounded page or the rows strictly older than the ordinal cursor.
    pub fn chat_history(
        &self,
        thread_id: &str,
        before: Option<u64>,
    ) -> Result<ChatPage, StoreError> {
        if !valid_id(thread_id)
            || before.is_some_and(|cursor| !(1..=MAX_TURNS_PER_THREAD).contains(&cursor))
        {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        thread_state(&tx, thread_id)?;
        let mut turns = {
            let mut query = tx.prepare(
                "SELECT ordinal, command_id, text, reply FROM chat_turns
                 WHERE thread_id = ?1 AND ordinal < ?2 ORDER BY ordinal DESC LIMIT ?3",
            )?;
            query
                .query_map(
                    params![
                        thread_id,
                        before.unwrap_or(MAX_TURNS_PER_THREAD + 1),
                        PAGE_SIZE + 1
                    ],
                    find_turn,
                )?
                .collect::<Result<Vec<_>, _>>()?
        };
        let has_more = turns.len() > PAGE_SIZE;
        turns.truncate(PAGE_SIZE);
        turns.reverse();
        let before = turns.first().filter(|_| has_more).map(|turn| turn.ordinal);
        tx.commit()?;
        Ok(ChatPage { turns, before })
    }

    /// Return an exact completed replay, or check whether a new reply may be
    /// computed. This check is not a reservation; commit validates again.
    pub fn prepare_chat(
        &self,
        thread_id: &str,
        request: &ChatRequest,
    ) -> Result<ChatPreparation, StoreError> {
        validate(thread_id, request)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let result = prepared(&tx, thread_id, request)?;
        if matches!(result, ChatPreparation::Pending(_)) {
            next_ordinal(&tx, thread_id)?;
        }
        tx.commit()?;
        Ok(result)
    }

    pub fn commit_chat(
        &self,
        thread_id: &str,
        request: &ChatRequest,
        reply: &str,
        expected_generation: u64,
    ) -> Result<ChatTurn, StoreError> {
        validate(thread_id, request)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match prepared(&tx, thread_id, request)? {
            ChatPreparation::Replay(turn) => return Ok(turn),
            ChatPreparation::Pending(generation) if generation == expected_generation => {}
            ChatPreparation::Pending(_) => return Err(StoreError::Conflict),
        }
        if !valid_text(reply, 1024) {
            return Err(StoreError::Invalid);
        }
        let ordinal = next_ordinal(&tx, thread_id)?;
        tx.execute(
            "INSERT INTO chat_turns (thread_id, ordinal, command_id, text, reply)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![thread_id, ordinal, request.command_id, request.text, reply],
        )?;
        tx.commit()?;
        Ok(ChatTurn {
            ordinal,
            command_id: request.command_id.clone(),
            text: request.text.clone(),
            reply: reply.to_owned(),
        })
    }
}

fn next_ordinal(conn: &Connection, thread_id: &str) -> Result<u64, StoreError> {
    let head: u64 = conn.query_row(
        "SELECT coalesce(max(ordinal), 0) FROM chat_turns WHERE thread_id = ?1",
        [thread_id],
        |row| row.get(0),
    )?;
    let total: u64 = conn.query_row("SELECT count(*) FROM chat_turns", [], |row| row.get(0))?;
    if head >= MAX_TURNS_PER_THREAD || total >= MAX_TURNS_TOTAL {
        return Err(StoreError::Limit);
    }
    Ok(head + 1)
}

#[cfg(test)]
mod tests {
    use super::{
        super::{ARCHIVE_VERSION, Command, VERSION, identity},
        *,
    };
    use uuid::Uuid;

    fn uuid() -> String {
        Uuid::new_v4().to_string()
    }

    fn request(text: &str) -> ChatRequest {
        ChatRequest {
            command_id: uuid(),
            text: text.into(),
        }
    }

    fn setup() -> (tempfile::TempDir, ProjectStore, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = uuid();
        store
            .dispatch(Command::ProjectCreate {
                command_id: uuid(),
                project_id: project_id.clone(),
                title: "Project".into(),
            })
            .unwrap();
        let a = uuid();
        let b = uuid();
        for id in [&a, &b] {
            store
                .dispatch(Command::ThreadCreate {
                    command_id: uuid(),
                    project_id: project_id.clone(),
                    thread_id: id.clone(),
                    title: "Synthetic thread".into(),
                })
                .unwrap();
        }
        (dir, store, a, b)
    }

    #[test]
    fn bounded_exclusive_pages_and_per_thread_ordinals_survive_reopen() {
        let (dir, store, a, b) = setup();
        let common = request("  keep tabs\t and LF\nexactly  ");
        let first = store.commit_chat(&a, &common, "Fixture reply", 0).unwrap();
        assert_eq!(first.text, common.text);
        for n in 2..=18 {
            assert_eq!(
                store
                    .commit_chat(&a, &request("Generated"), "Fixture", 0)
                    .unwrap()
                    .ordinal,
                n
            );
        }
        assert_eq!(
            store
                .commit_chat(&b, &common, "Different thread", 0)
                .unwrap()
                .ordinal,
            1
        );
        assert_eq!(store.snapshot().unwrap().sequence, 3);
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let mut before = None;
        for expected in [11..=18, 3..=10, 1..=2] {
            let page = store.chat_history(&a, before).unwrap();
            assert!(
                page.turns
                    .into_iter()
                    .map(|t| t.ordinal)
                    .eq(expected.clone())
            );
            before = page.before;
            assert_eq!(before, (*expected.start() > 1).then_some(*expected.start()));
        }
        assert_eq!(
            store.chat_history(&a, Some(1)),
            Ok(ChatPage {
                turns: vec![],
                before: None
            })
        );
        assert_eq!(
            store.chat_history(&b, None).unwrap().turns[0].reply,
            "Different thread"
        );
        assert_eq!(
            store.prepare_chat(&a, &common),
            Ok(ChatPreparation::Replay(first))
        );
        assert_eq!(store.chat_history(&a, Some(65)), Err(StoreError::Invalid));
        assert_eq!(store.chat_history(&uuid(), None), Err(StoreError::NotFound));
    }

    #[test]
    fn compares_exact_request_and_archive_is_rechecked_before_commit() {
        let (_dir, store, a, _) = setup();
        let typed = request("Keep exact whitespace ");
        assert_eq!(
            store.prepare_chat(&a, &typed),
            Ok(ChatPreparation::Pending(0))
        );
        let completed = store.commit_chat(&a, &typed, "First response", 0).unwrap();
        let second = request("In flight");
        assert_eq!(
            store.prepare_chat(&a, &second),
            Ok(ChatPreparation::Pending(0))
        );
        store
            .dispatch(Command::ThreadArchive {
                command_id: uuid(),
                thread_id: a.clone(),
            })
            .unwrap();
        assert_eq!(
            store.commit_chat(&a, &second, "Late", 0),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.prepare_chat(&a, &second), Err(StoreError::Conflict));
        assert_eq!(
            store.prepare_chat(&a, &typed),
            Ok(ChatPreparation::Replay(completed))
        );
        assert_eq!(
            store
                .commit_chat(&a, &typed, "Another response", 0)
                .unwrap()
                .reply,
            "First response"
        );
        assert_eq!(
            store.prepare_chat(
                &a,
                &ChatRequest {
                    command_id: typed.command_id,
                    text: "Keep exact whitespace".into()
                }
            ),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.chat_history(&a, None).unwrap().turns.len(), 1);
    }

    #[test]
    fn a_pending_send_cannot_cross_an_archive_restore_cycle() {
        let (_dir, store, a, _) = setup();
        let pending = request("In flight");
        assert_eq!(
            store.prepare_chat(&a, &pending),
            Ok(ChatPreparation::Pending(0))
        );
        store
            .dispatch(Command::ThreadArchive {
                command_id: uuid(),
                thread_id: a.clone(),
            })
            .unwrap();
        let restored = store
            .dispatch(Command::ThreadUnarchive {
                command_id: uuid(),
                thread_id: a.clone(),
            })
            .unwrap();
        assert_eq!(
            store.commit_chat(&a, &pending, "Stale reply", 0),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.prepare_chat(&a, &pending),
            Ok(ChatPreparation::Pending(restored.sequence))
        );
        let fresh = store
            .commit_chat(&a, &pending, "Fresh reply", restored.sequence)
            .unwrap();
        assert_eq!(fresh.ordinal, 1);
        assert_eq!(fresh.reply, "Fresh reply");
        // Completed receipts still win over stale preparations of the same request.
        assert_eq!(store.commit_chat(&a, &pending, "Stale reply", 0), Ok(fresh));
    }

    #[test]
    fn rejects_invalid_text_and_preserves_replay_at_turn_cap() {
        let (_dir, store, a, _) = setup();
        for text in [" \t\n ", "control\r", "bidi\u{202e}", "nul\0"] {
            assert_eq!(
                store.prepare_chat(&a, &request(text)),
                Err(StoreError::Invalid)
            );
        }
        assert_eq!(
            store.prepare_chat(&a, &request(&"é".repeat(257))),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.commit_chat(&a, &request("Valid"), &"x".repeat(1025), 0),
            Err(StoreError::Invalid)
        );
        let first = request(&"é".repeat(256));
        assert_eq!(
            store
                .commit_chat(&a, &first, &"x".repeat(1024), 0)
                .unwrap()
                .ordinal,
            1
        );
        for ordinal in 2..=MAX_TURNS_PER_THREAD {
            assert_eq!(
                store
                    .commit_chat(&a, &request("Valid"), "Reply", 0)
                    .unwrap()
                    .ordinal,
                ordinal
            );
        }
        assert_eq!(
            store.prepare_chat(&a, &request("Full")),
            Err(StoreError::Limit)
        );
        assert_eq!(
            store.commit_chat(&a, &request("Full"), "Reply", 0),
            Err(StoreError::Limit)
        );
        let ChatPreparation::Replay(turn) = store.prepare_chat(&a, &first).unwrap() else {
            panic!("expected previously committed turn");
        };
        assert_eq!(turn.ordinal, 1);
    }

    #[test]
    fn v2_migration_preserves_archive_and_metadata_receipts() {
        let (dir, store, a, b) = setup();
        let archive_id = uuid();
        let archive = || Command::ThreadArchive {
            command_id: archive_id.clone(),
            thread_id: a.clone(),
        };
        let receipt = store.dispatch(archive()).unwrap();
        let before = store.snapshot().unwrap();
        let conn = store.connect(true).unwrap();
        conn.execute_batch(
            "DROP TABLE chat_turns; ALTER TABLE threads DROP COLUMN chat_generation;",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", ARCHIVE_VERSION)
            .unwrap();
        drop(conn);
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(identity(&store.connect(true).unwrap()).unwrap().1, VERSION);
        assert_eq!(store.snapshot().unwrap(), before);
        assert_eq!(store.dispatch(archive()), Ok(receipt));
        assert_eq!(
            store.chat_history(&a, None),
            Ok(ChatPage {
                turns: vec![],
                before: None
            })
        );
        assert_eq!(
            store.prepare_chat(&a, &request("Blocked")),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store
                .commit_chat(&b, &request("Allowed"), "Fixture", 0)
                .unwrap()
                .ordinal,
            1
        );
    }
}
