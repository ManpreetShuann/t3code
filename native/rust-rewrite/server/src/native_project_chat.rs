//! Bounded conversation persistence for the native synthetic chat. The caller
//! supplies a fixture reply; storage does not launch or contact a provider.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ProjectStore, StoreError, valid_id};
use crate::fixture_acp_peer::{FixtureMode, FixtureModel, FixtureProfile};

const PAGE_SIZE: usize = 8;
const MAX_TURNS_PER_THREAD: u64 = 64;
const MAX_TURNS_TOTAL: u64 = 1024;
const MAX_STOP_RECEIPTS: u64 = 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatRequest {
    pub command_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub profile: FixtureProfile,
    #[serde(default, skip_serializing_if = "is_default")]
    pub model: FixtureModel,
    #[serde(default, skip_serializing_if = "FixtureMode::is_default")]
    pub mode: FixtureMode,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTurn {
    pub ordinal: u64,
    pub command_id: String,
    pub text: String,
    pub reply: String,
    #[serde(skip_serializing_if = "is_default")]
    pub profile: FixtureProfile,
    #[serde(skip_serializing_if = "is_default")]
    pub model: FixtureModel,
    #[serde(skip_serializing_if = "FixtureMode::is_default")]
    pub mode: FixtureMode,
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

pub(super) fn add_fixture_choices(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE chat_turns ADD COLUMN profile TEXT NOT NULL DEFAULT 'current-new'
         CHECK (profile IN ('current-new', 'legacy-load', 'current-resume'));
         ALTER TABLE chat_turns ADD COLUMN model TEXT NOT NULL DEFAULT 'alternate'
         CHECK (model IN ('alternate', 'baseline'));",
    )?;
    Ok(())
}

pub(super) fn migrate_mode(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE chat_turns ADD COLUMN mode TEXT NOT NULL DEFAULT 'selected'
         CHECK (mode IN ('selected', 'standard'));",
    )?;
    Ok(())
}

/// Terminal synthetic stops reserve the command ID but are not history.
pub(super) fn migrate_stops(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_stopped (
            thread_id TEXT NOT NULL REFERENCES threads(id),
            command_id TEXT NOT NULL,
            fingerprint BLOB NOT NULL CHECK (length(fingerprint) = 32),
            PRIMARY KEY (thread_id, command_id)
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn profile_name(profile: FixtureProfile) -> &'static str {
    match profile {
        FixtureProfile::CurrentNew => "current-new",
        FixtureProfile::LegacyLoad => "legacy-load",
        FixtureProfile::CurrentResume => "current-resume",
    }
}

fn model_name(model: FixtureModel) -> &'static str {
    match model {
        FixtureModel::Alternate => "alternate",
        FixtureModel::Baseline => "baseline",
    }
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

impl ChatRequest {
    pub(crate) fn stop_fingerprint(&self, permission_mode: bool, plan_mode: bool) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"t3-native-stopped-fixture-v1\0");
        for field in [
            self.command_id.as_str(),
            self.text.as_str(),
            profile_name(self.profile),
            model_name(self.model),
            self.mode.storage_name(),
        ] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
        hash.update([u8::from(permission_mode), u8::from(plan_mode)]);
        hash.finalize().into()
    }

    pub(crate) fn validate(&self, thread_id: &str) -> Result<(), StoreError> {
        if !valid_id(thread_id) || !valid_id(&self.command_id) || !valid_text(&self.text, 512) {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }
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
        profile: match row.get_ref(4)?.as_str()? {
            "current-new" => FixtureProfile::CurrentNew,
            "legacy-load" => FixtureProfile::LegacyLoad,
            "current-resume" => FixtureProfile::CurrentResume,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        mode: FixtureMode::from_storage_name(row.get_ref(6)?.as_str()?)
            .ok_or(rusqlite::Error::InvalidQuery)?,
        model: match row.get_ref(5)?.as_str()? {
            "alternate" => FixtureModel::Alternate,
            "baseline" => FixtureModel::Baseline,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
    })
}

fn stopped_fingerprint(
    conn: &Connection,
    thread_id: &str,
    command_id: &str,
) -> Result<Option<[u8; 32]>, StoreError> {
    let raw: Option<Vec<u8>> = conn
        .query_row(
            "SELECT fingerprint FROM chat_stopped WHERE thread_id = ?1 AND command_id = ?2",
            params![thread_id, command_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|blob| blob.try_into().map_err(|_| StoreError::Storage))
        .transpose()
}

fn prepared(
    conn: &Connection,
    thread_id: &str,
    request: &ChatRequest,
) -> Result<ChatPreparation, StoreError> {
    let (archived, generation) = thread_state(conn, thread_id)?;
    if stopped_fingerprint(conn, thread_id, &request.command_id)?.is_some() {
        return Err(StoreError::Conflict);
    }
    let existing = conn
        .query_row(
            "SELECT ordinal, command_id, text, reply, profile, model, mode FROM chat_turns
         WHERE thread_id = ?1 AND command_id = ?2",
            params![thread_id, request.command_id],
            find_turn,
        )
        .optional()?;
    if let Some(turn) = existing {
        return if turn.text == request.text
            && turn.profile == request.profile
            && turn.model == request.model
            && turn.mode == request.mode
        {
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
    pub(crate) fn read_chat_stop(
        &self,
        thread_id: &str,
        command_id: &str,
    ) -> Result<Option<[u8; 32]>, StoreError> {
        if !valid_id(thread_id) || !valid_id(command_id) {
            return Err(StoreError::Invalid);
        }
        stopped_fingerprint(&self.connect(true)?, thread_id, command_id)
    }

    pub(crate) fn record_chat_stop(
        &self,
        thread_id: &str,
        request: &ChatRequest,
        expected_generation: u64,
        fingerprint: [u8; 32],
    ) -> Result<(), StoreError> {
        request.validate(thread_id)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(existing) = stopped_fingerprint(&tx, thread_id, &request.command_id)? {
            return if existing == fingerprint {
                Ok(())
            } else {
                Err(StoreError::Conflict)
            };
        }
        match prepared(&tx, thread_id, request)? {
            ChatPreparation::Pending(generation) if generation == expected_generation => {}
            _ => return Err(StoreError::Conflict),
        }
        let count: u64 = tx.query_row("SELECT count(*) FROM chat_stopped", [], |row| row.get(0))?;
        if count >= MAX_STOP_RECEIPTS {
            return Err(StoreError::Limit);
        }
        tx.execute(
            "INSERT INTO chat_stopped (thread_id, command_id, fingerprint) VALUES (?1, ?2, ?3)",
            params![thread_id, request.command_id, fingerprint.as_slice()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Return a completed receipt scoped to this exact thread and command.
    /// The caller must authenticate first; stopped receipts are stored separately.
    pub fn chat_receipt(&self, thread_id: &str, command_id: &str) -> Result<ChatTurn, StoreError> {
        if !valid_id(thread_id) || !valid_id(command_id) {
            return Err(StoreError::Invalid);
        }
        self.connect(true)?
            .query_row(
                "SELECT ordinal, command_id, text, reply, profile, model, mode FROM chat_turns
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
                "SELECT ordinal, command_id, text, reply, profile, model, mode FROM chat_turns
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
        request.validate(thread_id)?;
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
        request.validate(thread_id)?;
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
            "INSERT INTO chat_turns (thread_id, ordinal, command_id, text, reply, profile, model, mode)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                thread_id,
                ordinal,
                request.command_id,
                request.text,
                reply,
                profile_name(request.profile),
                model_name(request.model),
                request.mode.storage_name(),
            ],
        )?;
        tx.commit()?;
        Ok(ChatTurn {
            ordinal,
            command_id: request.command_id.clone(),
            text: request.text.clone(),
            reply: reply.to_owned(),
            profile: request.profile,
            model: request.model,
            mode: request.mode,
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
        super::{ARCHIVE_VERSION, CHAT_VERSION, Command, VERSION, identity},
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
            profile: FixtureProfile::default(),
            model: FixtureModel::default(),
            mode: crate::fixture_acp_peer::FixtureMode::Selected,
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
    fn stopped_reservation_is_exact_and_survives_reopen_without_history() {
        let (dir, store, left, right) = setup();
        let input = request("  exact stopped input  ");
        let signature = input.stop_fingerprint(false, false);
        assert_ne!(signature, input.stop_fingerprint(true, false));
        assert_ne!(signature, input.stop_fingerprint(false, true));
        let mut altered = input.clone();
        altered.text = altered.text.trim().to_owned();
        assert_ne!(signature, altered.stop_fingerprint(false, false));

        assert_eq!(
            store.record_chat_stop(&left, &input, 1, signature),
            Err(StoreError::Conflict)
        );
        store.record_chat_stop(&left, &input, 0, signature).unwrap();
        store.record_chat_stop(&left, &input, 0, signature).unwrap();
        assert_eq!(
            store.record_chat_stop(&left, &altered, 0, altered.stop_fingerprint(false, false)),
            Err(StoreError::Conflict)
        );
        drop(store);
        let reopened = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened.read_chat_stop(&left, &input.command_id),
            Ok(Some(signature))
        );
        assert_eq!(reopened.read_chat_stop(&right, &input.command_id), Ok(None));
        assert_eq!(
            reopened.prepare_chat(&left, &input),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            reopened.commit_chat(&left, &input, "Never committed", 0),
            Err(StoreError::Conflict)
        );
        assert!(reopened.chat_history(&left, None).unwrap().turns.is_empty());
        assert_eq!(
            reopened.chat_receipt(&left, &input.command_id),
            Err(StoreError::NotFound)
        );

        let turn = reopened
            .commit_chat(&right, &input, "Independent", 0)
            .unwrap();
        assert_eq!(
            reopened.record_chat_stop(&right, &input, 0, signature),
            Err(StoreError::Conflict)
        );
        assert_eq!(reopened.chat_receipt(&right, &input.command_id), Ok(turn));
    }

    #[test]
    fn stopped_receipt_limit_never_evicts_a_settled_command() {
        let (_dir, store, left, _) = setup();
        let settled = request("Older exact stop");
        let other = request("Cannot be recorded at capacity");
        let sig = settled.stop_fingerprint(false, false);
        store.record_chat_stop(&left, &settled, 0, sig).unwrap();
        let conn = store.connect(true).unwrap();
        conn.execute(
            "WITH RECURSIVE ids(n) AS (
                SELECT 1 UNION ALL SELECT n + 1 FROM ids WHERE n < ?2
             )
             INSERT INTO chat_stopped (thread_id, command_id, fingerprint)
             SELECT ?1, printf('synthetic-capacity-row-%d', n), zeroblob(32) FROM ids",
            params![left, MAX_STOP_RECEIPTS - 1],
        )
        .unwrap();
        drop(conn);
        assert_eq!(
            store.record_chat_stop(&left, &other, 0, other.stop_fingerprint(false, false)),
            Err(StoreError::Limit)
        );
        assert_eq!(store.read_chat_stop(&left, &other.command_id), Ok(None));
        assert_eq!(
            store.read_chat_stop(&left, &settled.command_id),
            Ok(Some(sig))
        );
        store.record_chat_stop(&left, &settled, 0, sig).unwrap();
    }

    #[test]
    fn version_sixteen_upgrade_preserves_completed_chat_and_adds_stop_receipts() {
        let (dir, store, left, right) = setup();
        let completed = request("Existing completed input");
        let turn = store
            .commit_chat(&left, &completed, "Existing reply", 0)
            .unwrap();
        let conn = store.connect(true).unwrap();
        conn.execute_batch("DROP TABLE chat_stopped;").unwrap();
        conn.pragma_update(None, "user_version", super::super::PROJECT_PIN_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let reopened = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            reopened.chat_receipt(&left, &completed.command_id),
            Ok(turn)
        );
        let stopped = request("Newly stopped input");
        let sig = stopped.stop_fingerprint(false, false);
        reopened.record_chat_stop(&right, &stopped, 0, sig).unwrap();
        assert_eq!(
            reopened.read_chat_stop(&right, &stopped.command_id),
            Ok(Some(sig))
        );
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
    fn uncommitted_sends_do_not_consume_dense_utf8_pages_or_cross_thread_receipts() {
        use serde_json::json;

        let (dir, store, a, b) = setup();
        let mut abandoned = Vec::new();
        let mut completed = Vec::new();
        let reply = "界🧪".repeat(146); // 1,022 UTF-8 bytes, near the per-reply cap.
        for ordinal in 1..=17_u64 {
            if [1, 8, 9, 16, 17].contains(&ordinal) {
                let pending = request("Prepared, never committed");
                assert_eq!(
                    store.prepare_chat(&a, &pending),
                    Ok(ChatPreparation::Pending(0))
                );
                abandoned.push(pending);
            }
            let input = request(&format!("第{ordinal}回 café\t🧪\n끝  "));
            let turn = store.commit_chat(&a, &input, &reply, 0).unwrap();
            assert_eq!(turn.ordinal, ordinal);
            completed.push(json!({
                "ordinal": ordinal,
                "commandId": input.command_id,
                "text": input.text,
                "reply": reply,
            }));
        }
        // The same id is completed in a sibling, where it has its own prompt
        // and ordinal. It remains uncommitted in the target thread.
        let sibling = ChatRequest {
            text: "Sibling café".into(),
            ..abandoned[0].clone()
        };
        let sibling_row = store.commit_chat(&b, &sibling, "Sibling reply", 0).unwrap();
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        for pending in &abandoned {
            assert_eq!(
                store.chat_receipt(&a, &pending.command_id),
                Err(StoreError::NotFound)
            );
            assert_eq!(
                store.prepare_chat(&a, pending),
                Ok(ChatPreparation::Pending(0))
            );
        }
        assert_eq!(store.chat_receipt(&b, &sibling.command_id), Ok(sibling_row));

        let mut cursor = None;
        for (range, next) in [(9..17, Some(10)), (1..9, Some(2)), (0..1, None)] {
            let page = store.chat_history(&a, cursor).unwrap();
            assert_eq!(page.before, next);
            assert_eq!(
                serde_json::to_value(&page).unwrap(),
                json!({"turns": &completed[range], "before": next})
            );
            cursor = next;
        }
        assert_eq!(
            serde_json::to_value(store.chat_history(&a, Some(1)).unwrap()).unwrap(),
            json!({"turns": [], "before": null})
        );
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
                    command_id: typed.command_id.clone(),
                    text: "Keep exact whitespace".into(),
                    ..typed.clone()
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
    fn profile_model_and_mode_are_binding_parts_of_the_exact_receipt() {
        let (_dir, store, thread_id, _) = setup();
        let original = ChatRequest {
            profile: FixtureProfile::CurrentResume,
            model: FixtureModel::Baseline,
            mode: FixtureMode::Standard,
            ..request("Options")
        };
        let result = store
            .commit_chat(&thread_id, &original, "Generated", 0)
            .unwrap();
        assert_eq!(result.profile, original.profile);
        assert_eq!(result.model, original.model);
        assert_eq!(result.mode, original.mode);
        assert_eq!(
            store.prepare_chat(&thread_id, &original),
            Ok(ChatPreparation::Replay(result.clone()))
        );
        let profile = ChatRequest {
            profile: FixtureProfile::LegacyLoad,
            ..original.clone()
        };
        let model = ChatRequest {
            model: FixtureModel::Alternate,
            ..original.clone()
        };
        let mode = ChatRequest {
            mode: FixtureMode::Selected,
            ..original.clone()
        };
        for modified in [profile, model, mode] {
            assert_eq!(
                store.prepare_chat(&thread_id, &modified),
                Err(StoreError::Conflict)
            );
            assert_eq!(
                store.commit_chat(&thread_id, &modified, "Other", 0),
                Err(StoreError::Conflict)
            );
        }
        assert_eq!(
            store.chat_receipt(&thread_id, &original.command_id),
            Ok(result.clone())
        );
        assert_eq!(
            store
                .chat_history(&thread_id, None)
                .unwrap()
                .turns
                .as_slice(),
            std::slice::from_ref(&result)
        );
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["profile"], "current-resume");
        assert_eq!(wire["model"], "baseline");
        assert_eq!(wire["mode"], "standard");
    }

    #[test]
    fn reconciliation_after_reopen_binds_same_text_to_its_own_command_and_preferences() {
        use super::super::ComposerPreferences;

        let (dir, store, a, b) = setup();
        let first = request("Identical visible prompt");
        let first_turn = store.commit_chat(&a, &first, "Original answer", 0).unwrap();
        let preferences = ComposerPreferences {
            profile: FixtureProfile::CurrentResume,
            model: FixtureModel::Baseline,
            mode: FixtureMode::Standard,
        };
        store.save_composer_preferences(&a, preferences).unwrap();
        let second = ChatRequest {
            profile: preferences.profile,
            model: preferences.model,
            mode: preferences.mode,
            ..request(&first.text)
        };
        let second_turn = store.commit_chat(&a, &second, "Another answer", 0).unwrap();
        let foreign = ChatRequest {
            command_id: uuid(),
            ..second.clone()
        };
        let foreign_turn = store
            .commit_chat(&b, &foreign, "Sibling answer", 0)
            .unwrap();
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(store.composer_preferences(&a), Ok(preferences));
        for (input, expected) in [(&first, &first_turn), (&second, &second_turn)] {
            let receipt = store.chat_receipt(&a, &input.command_id).unwrap();
            assert_eq!(&receipt, expected);
            assert_eq!(
                store.prepare_chat(&a, input),
                Ok(ChatPreparation::Replay(receipt))
            );
        }

        // The receipt lookup is an identity read, not an approval of the
        // caller's payload. A retry with same text but changed options must
        // conflict instead of reusing the receipt under the new selection.
        let changed = ChatRequest {
            command_id: first.command_id.clone(),
            ..second.clone()
        };
        assert_eq!(store.prepare_chat(&a, &changed), Err(StoreError::Conflict));
        assert_eq!(
            store.commit_chat(&a, &changed, "Do not replace", 0),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.chat_receipt(&a, &foreign.command_id),
            Err(StoreError::NotFound)
        );
        assert_eq!(
            store.chat_receipt(&b, &foreign.command_id),
            Ok(foreign_turn)
        );
        assert_eq!(
            store.chat_history(&a, None).unwrap().turns,
            vec![first_turn, second_turn]
        );
    }

    #[test]
    fn v13_migration_keeps_default_preference_and_turn_wire_identical() {
        use super::super::{ComposerPreferences, PROVIDER_MODEL_VERSION};

        let (dir, store, thread_id, _) = setup();
        let original = request("Legacy nonempty content ");
        let old_request_wire = serde_json::to_vec(&original).unwrap();
        let preferences = ComposerPreferences {
            model: FixtureModel::Baseline,
            ..ComposerPreferences::default()
        };
        store
            .save_composer_preferences(&thread_id, preferences)
            .unwrap();
        let previous = store
            .commit_chat(&thread_id, &original, "Original answer", 0)
            .unwrap();
        let old_turn_wire = serde_json::to_vec(&previous).unwrap();
        let old_preference_wire = serde_json::to_vec(&preferences).unwrap();

        let conn = store.connect(true).unwrap();
        super::super::remove_preview_mode_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", PROVIDER_MODEL_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(store.composer_preferences(&thread_id), Ok(preferences));
        assert_eq!(
            serde_json::to_vec(&store.composer_preferences(&thread_id).unwrap()).unwrap(),
            old_preference_wire
        );
        let turn = store
            .chat_receipt(&thread_id, &original.command_id)
            .unwrap();
        assert_eq!(turn, previous);
        assert_eq!(serde_json::to_vec(&turn).unwrap(), old_turn_wire);
        assert_eq!(
            store.chat_history(&thread_id, None).unwrap().turns,
            vec![turn.clone()]
        );
        let mut explicit = serde_json::to_value(&original).unwrap();
        explicit["mode"] = serde_json::json!("selected");
        let explicit: ChatRequest = serde_json::from_value(explicit).unwrap();
        assert_eq!(serde_json::to_vec(&explicit).unwrap(), old_request_wire);
        assert_eq!(
            store.prepare_chat(&thread_id, &explicit),
            Ok(ChatPreparation::Replay(turn))
        );
        let changed = ChatRequest {
            mode: FixtureMode::Standard,
            ..explicit
        };
        assert_eq!(
            store.prepare_chat(&thread_id, &changed),
            Err(StoreError::Conflict)
        );
    }

    #[test]
    fn v3_migration_preserves_legacy_turn_wire_and_default_replay() {
        let (dir, store, thread_id, _) = setup();
        let original = request("Keep original exact wire ");
        let conn = store.connect(true).unwrap();
        // Recreate the exact v3 schema before inserting its legacy row.
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        super::super::appearance_preference::remove_table_for_migration_test(&conn).unwrap();
        super::super::project_workspace::remove_table_for_migration_test(&conn).unwrap();
        super::super::provider_identity::remove_table_for_migration_test(&conn).unwrap();
        super::super::dates::remove_columns_for_migration_test(&conn).unwrap();
        conn.execute_batch(
            "DROP TABLE chat_turns; ALTER TABLE threads DROP COLUMN chat_generation;",
        )
        .unwrap();
        create_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO chat_turns VALUES (?1, 1, ?2, ?3, ?4)",
            params![thread_id, original.command_id, original.text, "Old answer"],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", CHAT_VERSION)
            .unwrap();
        drop(conn);
        drop(store);
        let store = ProjectStore::open(dir.path()).unwrap();
        let turn = store
            .chat_receipt(&thread_id, &original.command_id)
            .unwrap();
        assert_eq!(turn.profile, FixtureProfile::CurrentNew);
        assert_eq!(turn.model, FixtureModel::Alternate);
        assert_eq!(
            serde_json::to_value(&turn).unwrap(),
            serde_json::json!({
                "ordinal":1, "commandId": original.command_id, "text":original.text, "reply":"Old answer"
            })
        );
        let default_wire =
            serde_json::json!({"commandId":original.command_id,"text":original.text});
        let legacy: ChatRequest = serde_json::from_value(default_wire.clone()).unwrap();
        assert_eq!(legacy, original);
        assert_eq!(serde_json::to_value(&legacy).unwrap(), default_wire);
        assert_eq!(
            store.prepare_chat(&thread_id, &legacy),
            Ok(ChatPreparation::Replay(turn))
        );
        assert_eq!(store.snapshot().unwrap().sequence, 3);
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
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        super::super::appearance_preference::remove_table_for_migration_test(&conn).unwrap();
        super::super::project_workspace::remove_table_for_migration_test(&conn).unwrap();
        super::super::provider_identity::remove_table_for_migration_test(&conn).unwrap();
        super::super::dates::remove_columns_for_migration_test(&conn).unwrap();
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
