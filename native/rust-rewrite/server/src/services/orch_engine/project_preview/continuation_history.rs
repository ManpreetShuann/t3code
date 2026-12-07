//! Bounded completed-only history for exact generated Send identities.
//! This is a read projection, not a route or authorization decision.

use uuid::Uuid;

use super::{FirstSendOutcome, PreviewError, PreviewSend, PreviewStore, identity::is_random_uuid};
use crate::native_project_store::{ChatPage, ChatTurn};

const MAX_BEFORE_ORDINAL: u64 = 64;

impl PreviewStore {
    /// Read history for these supplied fixture commands in one SQLite snapshot.
    /// Nothing enumerates a thread or discovers additional command identities.
    /// A stopped or still-pending turn contributes neither text nor an ordinal.
    /// The optional cursor is exclusive and the whole bounded page fits at once.
    pub fn generated_history(
        &self,
        prior: &PreviewSend,
        next: Option<&PreviewSend>,
        before: Option<u64>,
    ) -> Result<ChatPage, PreviewError> {
        if before.is_some_and(|ordinal| !(1..=MAX_BEFORE_ORDINAL).contains(&ordinal))
            || next.is_some_and(|next| {
                prior.project != next.project
                    || prior.thread_id() != next.thread_id()
                    || prior.command_id() == next.command_id()
            })
        {
            return Err(PreviewError::Invalid);
        }

        let tx = self
            .db
            .connection()
            .unchecked_transaction()
            .map_err(|_| PreviewError::State)?;
        let first = self.outcome(prior)?;
        let second = next
            .map(|send| self.continuation_outcome(prior, send))
            .transpose()?
            .flatten();
        if second.is_some() && matches!(first, None | Some(FirstSendOutcome::Pending)) {
            return Err(PreviewError::State);
        }
        let mut turns = Vec::with_capacity(2);
        append(&mut turns, prior, first)?;
        if let Some(next) = next {
            append(&mut turns, next, second)?;
        }
        tx.commit().map_err(|_| PreviewError::State)?;
        Ok(page(turns, before))
    }
}

fn append(
    turns: &mut Vec<ChatTurn>,
    send: &PreviewSend,
    outcome: Option<FirstSendOutcome>,
) -> Result<(), PreviewError> {
    if let Some(FirstSendOutcome::Completed { reply, .. }) = outcome {
        let command_id = send
            .command_id()
            .as_str()
            .strip_prefix("fixture-project:send:")
            .and_then(|tail| tail.strip_prefix(send.thread_id().as_str()))
            .and_then(|tail| tail.strip_prefix(':'))
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .filter(|uuid| is_random_uuid(*uuid))
            .ok_or(PreviewError::State)?;
        turns.push(ChatTurn {
            ordinal: if turns.is_empty() { 1 } else { 2 },
            command_id: command_id.to_string(),
            text: send.prompt().to_owned(),
            reply,
            profile: Default::default(),
            model: Default::default(),
            mode: Default::default(),
        });
    }
    Ok(())
}

fn page(mut turns: Vec<ChatTurn>, before: Option<u64>) -> ChatPage {
    if let Some(before) = before {
        turns.retain(|turn| turn.ordinal < before);
    }
    ChatPage {
        turns,
        before: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(reply: &str) -> Option<FirstSendOutcome> {
        Some(FirstSendOutcome::Completed {
            reply: reply.to_owned(),
            completed_at: "2026-12-07T04:31:00.000Z".to_owned(),
        })
    }

    #[test]
    fn dense_ordinals_count_only_completed_turns_and_cursor_is_exclusive() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let first = PreviewSend::new(project, thread, Uuid::new_v4(), "first").unwrap();
        let second_id = Uuid::new_v4();
        let second = PreviewSend::new(project, thread, second_id, "second").unwrap();
        let mut turns = Vec::new();

        for omitted in [
            None,
            Some(FirstSendOutcome::Pending),
            Some(FirstSendOutcome::Interrupted),
        ] {
            append(&mut turns, &first, omitted).unwrap();
        }
        assert!(turns.is_empty());
        append(&mut turns, &second, completed("second reply")).unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].ordinal, 1);
        assert_eq!(turns[0].command_id, second_id.to_string());
        assert_eq!(turns[0].text, "second");
        assert_eq!(turns[0].reply, "second reply");
        assert!(page(turns, Some(1)).turns.is_empty());

        let mut turns = Vec::new();
        append(&mut turns, &first, completed("first reply")).unwrap();
        append(&mut turns, &second, completed("second reply")).unwrap();
        assert_eq!(turns[1].ordinal, 2);
        let older = page(turns, Some(2));
        assert_eq!(older.turns.len(), 1);
        assert_eq!(older.turns[0].reply, "first reply");
        assert_eq!(older.before, None);
    }

    #[test]
    fn no_admission_is_empty_and_wrong_scope_or_cursor_is_rejected() {
        let store = PreviewStore::new().unwrap();
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let prior = PreviewSend::new(project, thread, Uuid::new_v4(), "first").unwrap();
        let next = PreviewSend::new(project, thread, Uuid::new_v4(), "second").unwrap();
        let other = PreviewSend::new(project, Uuid::new_v4(), Uuid::new_v4(), "other").unwrap();
        store.register(&prior).unwrap();
        assert!(
            store
                .generated_history(&prior, Some(&next), None)
                .unwrap()
                .turns
                .is_empty()
        );
        assert_eq!(
            store.generated_history(&prior, Some(&prior), None),
            Err(PreviewError::Invalid)
        );
        assert_eq!(
            store.generated_history(&prior, Some(&other), None),
            Err(PreviewError::Invalid)
        );
        assert_eq!(
            store.generated_history(&prior, None, Some(0)),
            Err(PreviewError::Invalid)
        );
        assert_eq!(
            store.generated_history(&prior, None, Some(65)),
            Err(PreviewError::Invalid)
        );
    }
}
