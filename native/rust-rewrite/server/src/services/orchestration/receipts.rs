//! Command receipts, ported from `persistence/OrchestrationCommandReceipts.ts`
//! and the `orchestration-v2/CommandReceiptStore.ts` that wraps it.
//!
//! A receipt records that one command id was accepted or rejected and which
//! sequence it wrote, so a retried dispatch answers from the receipt instead
//! of running the command twice. The V2 store reads and writes the
//! application table `orchestration_command_receipts`, not the dormant
//! `orchestration_v2_command_receipts` preview table.

use rusqlite::{Connection, OptionalExtension};

use super::db::{Store, Stored};

/// Which aggregate a receipt belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Aggregate {
    Project,
    Thread,
}

impl Aggregate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Thread => "thread",
        }
    }

    /// The same name, as a bindable value.
    fn as_sql(self) -> &'static dyn rusqlite::ToSql {
        match self {
            Self::Project => &"project",
            Self::Thread => &"thread",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "project" => Some(Self::Project),
            "thread" => Some(Self::Thread),
            _ => None,
        }
    }
}

/// `OrchestrationCommandReceipt`.
#[derive(Clone, Debug)]
pub struct Receipt {
    pub command_id: String,
    pub aggregate_kind: Aggregate,
    pub aggregate_id: String,
    pub command_type: String,
    /// An ISO timestamp, as the original stores it.
    pub accepted_at: String,
    pub result_sequence: i64,
    /// `accepted` or `rejected`.
    pub status: String,
    pub error: Option<String>,
}

pub struct ReceiptStore<'a> {
    sql: &'a Connection,
}

const COLUMNS: &str = "command_id, aggregate_kind, aggregate_id, command_type, accepted_at,
                       result_sequence, status, error";

impl<'a> ReceiptStore<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self::on_connection(store.connection())
    }

    /// Use the same connection (or a dereferenced transaction) as the other writes.
    pub(crate) fn on_connection(sql: &'a Connection) -> Self {
        Self { sql }
    }

    /// `insertIfAbsent`: true when this call wrote the receipt, false when
    /// one was already there, which is how a duplicate dispatch is caught.
    pub fn insert_if_absent(&self, receipt: &Receipt) -> Stored<bool> {
        let written = self
            .sql
            .query_row(
                &format!(
                    "INSERT INTO orchestration_command_receipts ({COLUMNS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(command_id) DO NOTHING
                     RETURNING command_id"
                ),
                &Self::values(receipt)[..],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(written.is_some())
    }

    /// `upsert`: the receipt a settled command leaves behind, replacing the
    /// one its accepted dispatch wrote.
    pub fn upsert(&self, receipt: &Receipt) -> Stored<()> {
        self.sql.execute(
            &format!(
                "INSERT INTO orchestration_command_receipts ({COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (command_id) DO UPDATE SET
                   aggregate_kind = excluded.aggregate_kind,
                   aggregate_id = excluded.aggregate_id,
                   command_type = excluded.command_type,
                   accepted_at = excluded.accepted_at,
                   result_sequence = excluded.result_sequence,
                   status = excluded.status,
                   error = excluded.error"
            ),
            &Self::values(receipt)[..],
        )?;
        Ok(())
    }

    /// `getByCommandId`.
    pub fn get(&self, command_id: &str) -> Stored<Option<Receipt>> {
        let receipt = self
            .sql
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM orchestration_command_receipts WHERE command_id = ?1"
                ),
                [command_id],
                |row| {
                    Ok(Receipt {
                        command_id: row.get(0)?,
                        aggregate_kind: Aggregate::parse(&row.get::<_, String>(1)?)
                            .unwrap_or(Aggregate::Thread),
                        aggregate_id: row.get(2)?,
                        command_type: row.get(3)?,
                        accepted_at: row.get(4)?,
                        result_sequence: row.get(5)?,
                        status: row.get(6)?,
                        error: row.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(receipt)
    }

    /// The V2 `getByCommandId`, which answers nothing for a project command.
    pub fn get_thread(&self, command_id: &str) -> Stored<Option<Receipt>> {
        Ok(self
            .get(command_id)?
            .filter(|receipt| receipt.aggregate_kind == Aggregate::Thread))
    }

    /// The V2 `getProjectByCommandId`, which answers nothing for a thread
    /// command.
    pub fn get_project(&self, command_id: &str) -> Stored<Option<Receipt>> {
        Ok(self
            .get(command_id)?
            .filter(|receipt| receipt.aggregate_kind == Aggregate::Project))
    }

    /// One receipt's columns, in the order both statements write them.
    fn values(receipt: &Receipt) -> [&dyn rusqlite::ToSql; 8] {
        [
            &receipt.command_id,
            receipt.aggregate_kind.as_sql(),
            &receipt.aggregate_id,
            &receipt.command_type,
            &receipt.accepted_at,
            &receipt.result_sequence,
            &receipt.status,
            &receipt.error,
        ]
    }
}
