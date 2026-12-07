use super::{Direction, PromptHistory};
use crate::project_chat_data::{ChatTurn, MAX_MESSAGE_BYTES, MAX_ORDINAL};

const THREAD: &str = "c6c31ee1-8f57-412d-b20c-f095a1e6d9d2";
const SIBLING: &str = "d6c31ee1-8f57-412d-b20c-f095a1e6d9d2";
const EPOCH: u64 = 23;

fn turn(ordinal: u64, text: &str) -> ChatTurn {
    ChatTurn {
        ordinal,
        command_id: format!("e57bbdf1-a5d5-489a-bd0c-{ordinal:012x}"),
        text: text.into(),
        reply: "Assistant text is not prompt history.".into(),
        profile: Default::default(),
        model: Default::default(),
        mode: Default::default(),
    }
}

fn step(
    history: &mut PromptHistory,
    turns: &[ChatTurn],
    draft: &str,
    direction: Direction,
) -> Option<String> {
    history.step(THREAD, EPOCH, turns, draft, direction)
}

#[test]
fn recall_walks_loaded_committed_prompts_then_restores_the_original_blank() {
    use Direction::{Newer, Older};

    // Gaps represent unavailable or noncompleted history. Recall is local:
    // it skips absent ordinals and always preserves the loaded text literally.
    let oldest = "  ਪਹਿਲੀ ਗੱਲ\n\tcafé  ";
    let latest = "latest 🧪\nsecond line";
    let turns = [turn(4, oldest), turn(8, latest)];
    let mut history = PromptHistory::default();

    assert_eq!(step(&mut history, &turns, "", Newer), None);
    assert_eq!(step(&mut history, &turns, " ", Older), None);
    assert_eq!(step(&mut history, &turns, "scratch draft", Older), None);
    assert_eq!(step(&mut history, &turns, latest, Older), None);
    assert_eq!(
        step(&mut history, &turns, "", Older).as_deref(),
        Some(latest)
    );
    assert_eq!(
        step(&mut history, &turns, latest, Older).as_deref(),
        Some(oldest)
    );
    assert_eq!(step(&mut history, &turns, oldest, Older), None);
    assert_eq!(
        step(&mut history, &turns, oldest, Newer).as_deref(),
        Some(latest)
    );
    assert_eq!(
        step(&mut history, &turns, latest, Newer).as_deref(),
        Some("")
    );
    assert_eq!(step(&mut history, &turns, "", Newer), None);
}

#[test]
fn adjacent_duplicates_keep_the_newest_exact_row_without_hiding_separate_runs() {
    use Direction::{Newer, Older};

    let turns = [
        turn(1, "same"),
        turn(2, "between"),
        turn(3, "same"),
        turn(4, "same"),
    ];
    let mut history = PromptHistory::default();

    assert_eq!(
        step(&mut history, &turns, "", Older).as_deref(),
        Some("same")
    );

    // Dropping the older duplicate does not invalidate selection: its exact
    // representative is ordinal 4. An earlier distinct "same" remains a step.
    let mut without_earlier_duplicate = turns.to_vec();
    without_earlier_duplicate.remove(2);
    assert_eq!(
        step(&mut history, &without_earlier_duplicate, "same", Older).as_deref(),
        Some("between")
    );
    assert_eq!(
        step(&mut history, &without_earlier_duplicate, "between", Older).as_deref(),
        Some("same")
    );
    assert_eq!(
        step(&mut history, &without_earlier_duplicate, "same", Older),
        None
    );
    assert_eq!(
        step(&mut history, &without_earlier_duplicate, "same", Newer).as_deref(),
        Some("between")
    );
}

#[test]
fn typed_edits_and_stale_thread_epoch_or_row_identity_do_not_retarget_recall() {
    use Direction::{Newer, Older};

    let turns = [turn(1, "old"), turn(2, "exact")];
    let seed = || {
        let mut history = PromptHistory::default();
        assert_eq!(
            step(&mut history, &turns, "", Older).as_deref(),
            Some("exact")
        );
        history
    };

    let mut history = seed();
    assert_eq!(
        step(&mut history, &turns, "exact plus my wording", Older),
        None
    );
    assert_eq!(step(&mut history, &turns, "exact", Older), None);

    for (thread, epoch) in [(SIBLING, EPOCH), (THREAD, EPOCH + 1)] {
        let mut history = seed();
        assert_eq!(history.step(thread, epoch, &turns, "exact", Older), None);
        assert_eq!(step(&mut history, &turns, "exact", Newer), None);
    }

    let mut changed_literal = turns.clone();
    changed_literal[1].text = "replacement".into();
    let mut changed_command = turns.clone();
    changed_command[1].command_id = turn(3, "exact").command_id;
    let mut changed_ordinal = turns.clone();
    changed_ordinal[1].ordinal = 3;
    let newly_deduped = vec![turns[0].clone(), turns[1].clone(), turn(3, "exact")];

    for stale in [
        changed_literal.to_vec(),
        changed_command.to_vec(),
        changed_ordinal.to_vec(),
        newly_deduped,
    ] {
        let mut history = seed();
        assert_eq!(step(&mut history, &stale, "exact", Newer), None);
        assert_eq!(step(&mut history, &turns, "exact", Newer), None);
    }
}

#[test]
fn loading_earlier_rows_preserves_the_recalled_identity() {
    use Direction::Older;
    let latest = turn(8, "newest");
    let older = turn(6, "newly loaded old prompt");
    let mut history = PromptHistory::default();

    assert_eq!(
        step(&mut history, std::slice::from_ref(&latest), "", Older).as_deref(),
        Some("newest")
    );
    assert_eq!(
        step(&mut history, &[older, latest], "newest", Older).as_deref(),
        Some("newly loaded old prompt")
    );
}

#[test]
fn malformed_rows_even_behind_a_valid_latest_entry_are_rejected() {
    use Direction::Older;
    let good = turn(2, "valid latest");
    let mut duplicate_command = turn(1, "older");
    duplicate_command.command_id = good.command_id.clone();
    let mut noncanonical_command = turn(1, "older");
    noncanonical_command.command_id.make_ascii_uppercase();

    for malformed in [
        turn(0, "zero ordinal"),
        turn(2, "duplicate ordinal"),
        turn(MAX_ORDINAL + 1, "invalid ordinal"),
        turn(1, ""),
        turn(1, "only hidden controls\u{202e}"),
        turn(1, &"x".repeat(MAX_MESSAGE_BYTES + 1)),
        duplicate_command,
        noncanonical_command,
    ] {
        assert_eq!(
            step(
                &mut PromptHistory::default(),
                &[malformed, good.clone()],
                "",
                Older
            ),
            None
        );
    }

    assert_eq!(
        PromptHistory::default().step(&THREAD.to_ascii_uppercase(), EPOCH, &[good], "", Older),
        None
    );
}
