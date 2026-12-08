//! Headless native client proof for the explicit in-memory Stop2 supervisor.
//! This does not participate in ordinary startup or inspect a provider.

use std::{
    ffi::OsString,
    io::Write,
    thread,
    time::{Duration, Instant},
};

use t3_native_protocol::{RETAINED_PREVIEW_MAX_JSON_BYTES, RetainedPreviewTranscriptV2};

use crate::{
    bound_acp_project_client::BoundAcpProjectClient,
    bound_acp_project_handoff::BoundAcpProjectHandoff, bound_acp_project_wire::BoundRun,
};

const FLAG: &str = "--private-bound-acp-stop2-check-stdin";
pub(crate) const SUCCESS: &str = "Bound ACP desktop client verified synthetic second Stop.";
pub(crate) const FAILED: &str = "The private synthetic second Stop check failed.";
const SAME_STORE_STOP: &str = "--private-bound-acp-original-thread-stop-check-stdin";
const SAME_STORE_COMPLETE: &str = "--private-bound-acp-original-thread-history-check-stdin";
const SAME_STORE_TWO: &str = "--private-bound-acp-original-thread-two-check-stdin";
const SAME_STORE_TWO_ARCHIVE: &str = "--private-bound-acp-original-thread-two-archive-stdin";
const SELECTED_TWO: &str = "--private-selected-two-check-stdin";
const SELECTED_SECOND_STOP: &str = "--private-selected-second-stop-check-stdin";
pub(crate) const SELECTED_SECOND_STOP_SUCCESS: &str =
    "Native client verified Stop on the selected second turn.";
const SELECTED_SECOND_STOP_PREFIX: &str = "The selected thread replied with a preview before Stop.";
pub(crate) const SELECTED_TWO_SUCCESS: &str =
    "Native client verified the selected Rust thread twice.";
pub(crate) const SELECTED_TWO_FAILED: &str = "The private selected-thread check failed.";
const SAME_STORE_TWO_STOP: &str = "--private-bound-acp-original-thread-two-stop-check-stdin";
const SAME_STORE_TITLE_CHECK: &str = "--private-original-created-title-check-stdin";
pub(crate) const SAME_STORE_SUCCESS: &str = "Native client verified the original Rust thread.";
pub(crate) const SAME_STORE_FAILED: &str = "The private original-thread check failed.";
const SAME_STORE_TEXT: &str = "Check the original thread.";
const SAME_STORE_REPLY: &str = "The original thread replied.";
const SAME_STORE_PREVIEW: &str = "The original thread replied with a preview before Stop.";
const SAME_STORE_TITLE: &str = "Original Rust thread";

#[derive(Clone, Copy)]
pub(crate) enum SameStoreCheck {
    Stop,
    History,
    Two,
    TwoArchive,
    SelectedTwo,
    SelectedSecondStop,
    TwoStop,
    CreatedTitle,
}

pub(crate) fn same_store_selected(args: &[OsString]) -> Result<Option<SameStoreCheck>> {
    if !args.iter().any(|arg| {
        arg == SAME_STORE_STOP
            || arg == SAME_STORE_COMPLETE
            || arg == SAME_STORE_TWO
            || arg == SAME_STORE_TWO_ARCHIVE
            || arg == SELECTED_TWO
            || arg == SELECTED_SECOND_STOP
            || arg
                .as_encoded_bytes()
                .strip_prefix(SELECTED_SECOND_STOP.as_bytes())
                .is_some_and(|suffix| suffix.starts_with(b"="))
            || arg == SAME_STORE_TWO_STOP
            || arg == SAME_STORE_TITLE_CHECK
    }) {
        return Ok(None);
    }
    match args {
        [only] if only == SAME_STORE_STOP => Ok(Some(SameStoreCheck::Stop)),
        [only] if only == SAME_STORE_COMPLETE => Ok(Some(SameStoreCheck::History)),
        [only] if only == SAME_STORE_TWO => Ok(Some(SameStoreCheck::Two)),
        [only] if only == SAME_STORE_TWO_ARCHIVE => Ok(Some(SameStoreCheck::TwoArchive)),
        [only] if only == SELECTED_TWO => Ok(Some(SameStoreCheck::SelectedTwo)),
        [only] if only == SELECTED_SECOND_STOP => Ok(Some(SameStoreCheck::SelectedSecondStop)),
        [only] if only == SAME_STORE_TWO_STOP => Ok(Some(SameStoreCheck::TwoStop)),
        [only] if only == SAME_STORE_TITLE_CHECK => Ok(Some(SameStoreCheck::CreatedTitle)),
        _ => Err(()),
    }
}

pub(crate) fn run_same_store(mode: SameStoreCheck) -> Result<Option<RetainedPreviewTranscriptV2>> {
    let handoff = BoundAcpProjectHandoff::load_stdin().map_err(|_| ())?;
    let selected_stop = matches!(mode, SameStoreCheck::SelectedSecondStop);
    let stopping_second = selected_stop || matches!(mode, SameStoreCheck::TwoStop);
    let completes_second = matches!(
        mode,
        SameStoreCheck::Two | SameStoreCheck::TwoArchive | SameStoreCheck::SelectedTwo
    );
    if handoff.second_command.is_some() != (completes_second || stopping_second)
        || handoff.allow_second_stop != stopping_second
    {
        return Err(());
    }
    let client = &handoff.client;
    let first = handoff.command.as_str();
    let by = Instant::now() + BUDGET;
    let catalog = step(by, || client.catalog(&handoff.project, &handoff.thread))?;
    let expected_title = match mode {
        SameStoreCheck::CreatedTitle => "A new native preview thread",
        SameStoreCheck::SelectedTwo | SameStoreCheck::SelectedSecondStop => "Selected demo thread",
        _ => SAME_STORE_TITLE,
    };
    if catalog.projects.len() != 1
        || catalog.threads.len() != 1
        || catalog.threads[0].title != expected_title
    {
        return Err(());
    }
    let sent = step(by, || client.send_slot(first, SAME_STORE_TEXT, 1))?;
    let expected = match mode {
        SameStoreCheck::Stop => {
            if !matches!(sent, BoundRun::Running { .. } | BoundRun::Unconfirmed) {
                return Err(());
            }
            wait(by, client, first, SAME_STORE_TEXT, Goal::FirstPrefix)?;
            match step(by, || client.stop_slot(first, Some(SAME_STORE_TEXT), 1))? {
                BoundRun::Stopping => wait(by, client, first, SAME_STORE_TEXT, Goal::FirstStopped)?,
                BoundRun::Stopped => BoundRun::Stopped,
                _ => return Err(()),
            }
        }
        SameStoreCheck::History
        | SameStoreCheck::Two
        | SameStoreCheck::TwoArchive
        | SameStoreCheck::SelectedTwo
        | SameStoreCheck::SelectedSecondStop
        | SameStoreCheck::TwoStop
        | SameStoreCheck::CreatedTitle => {
            let completed = match sent {
                BoundRun::Completed(_) => sent,
                BoundRun::Running { .. } | BoundRun::Unconfirmed => {
                    wait(by, client, first, SAME_STORE_TEXT, Goal::FirstCompleted)?
                }
                _ => return Err(()),
            };
            if !matches!(&completed, BoundRun::Completed(turn) if
                turn.reply == SAME_STORE_REPLY && turn.text == SAME_STORE_TEXT
                && turn.command_id == first && turn.ordinal == 1)
            {
                return Err(());
            }
            completed
        }
    };
    if step(by, || client.history_slot(first, Some(SAME_STORE_TEXT), 1))? != expected {
        return Err(());
    }
    if let Some(second) = handoff.second_command.as_deref() {
        let text = "Continue the original thread.";
        if second == first || !step(by, || client.second_eligible(second))? {
            return Err(());
        }
        let sent = step(by, || client.send_slot(second, text, 2))?;
        let result = if stopping_second {
            if !client.can_stop_second(second)
                || !matches!(sent, BoundRun::Running { .. } | BoundRun::Unconfirmed)
            {
                return Err(());
            }
            wait(
                by,
                client,
                second,
                text,
                if selected_stop {
                    Goal::SelectedSecondPrefix
                } else {
                    Goal::SecondRunning
                },
            )?;
            match step(by, || client.stop_slot(second, Some(text), 2))? {
                BoundRun::Stopping => wait(by, client, second, text, Goal::SecondStopped)?,
                BoundRun::Stopped => BoundRun::Stopped,
                _ => return Err(()),
            }
        } else {
            let result = match sent {
                BoundRun::Completed(_) => sent,
                BoundRun::Running { .. } | BoundRun::Unconfirmed => {
                    wait(by, client, second, text, Goal::SecondCompleted)?
                }
                _ => return Err(()),
            };
            if !matches!(&result, BoundRun::Completed(turn) if
                turn.ordinal == 2 && turn.command_id == second && turn.text == text
                && turn.reply == "The same original thread replied again.")
            {
                return Err(());
            }
            result
        };
        if step(by, || client.history_slot(second, Some(text), 2))? != result
            || step(by, || client.history_slot(first, Some(SAME_STORE_TEXT), 1))? != expected
            || step(by, || client.second_eligible(second))?
        {
            return Err(());
        }
        if completes_second {
            let (BoundRun::Completed(first_turn), BoundRun::Completed(second_turn)) =
                (&expected, &result)
            else {
                return Err(());
            };
            if matches!(mode, SameStoreCheck::SelectedTwo) {
                step(by, || {
                    client.verify_selected_two_turn_history(
                        by,
                        &handoff.thread,
                        [first_turn, second_turn],
                    )
                })?;
                return Ok(None);
            }
            if matches!(mode, SameStoreCheck::TwoArchive) {
                return step(by, || {
                    client.capture_original_two_turn_history(
                        by,
                        &handoff.thread,
                        [first_turn, second_turn],
                        catalog.threads[0].title.clone(),
                    )
                })
                .map(Some);
            }
            step(by, || {
                client.verify_original_two_turn_history(
                    by,
                    &handoff.thread,
                    [first_turn, second_turn],
                )
            })?;
        }
    }
    Ok(None)
}

// The private supervisor expects exactly one bounded JSON object, not a line,
// receipt or token. Serialize and bound it before touching stdout at all.
pub(crate) fn write_archive(
    archive: &RetainedPreviewTranscriptV2,
    mut output: impl Write,
) -> Result<()> {
    let encoded = serde_json::to_vec(archive).map_err(|_| ())?;
    if encoded.is_empty() || encoded.len() > RETAINED_PREVIEW_MAX_JSON_BYTES {
        return Err(());
    }
    output.write_all(&encoded).map_err(|_| ())?;
    output.flush().map_err(|_| ())
}

const FIRST: &str = "First synthetic desktop check.";
const SECOND: &str = "Second synthetic desktop check.";
// One in-flight client's independent four-second timeout is the maximum
// extra time, and no other operation starts after this workflow deadline.
const BUDGET: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(40);

type Result<T> = std::result::Result<T, ()>;

pub(crate) fn startup_selected(args: &[OsString]) -> Result<bool> {
    if !args.iter().any(|arg| arg == FLAG) {
        return Ok(false);
    }
    match args {
        [only] if only == FLAG => Ok(true),
        _ => Err(()),
    }
}

pub(crate) fn run() -> Result<()> {
    let handoff = BoundAcpProjectHandoff::load_stdin().map_err(|_| ())?;
    let second = handoff.second_command.as_deref().ok_or(())?;
    if !handoff.allow_second_stop
        || second == handoff.command
        || !handoff.client.can_stop_second(second)
    {
        return Err(());
    }
    let client = &handoff.client;
    let first = handoff.command.as_str();
    let by = Instant::now() + BUDGET;
    let catalog = step(by, || client.catalog(&handoff.project, &handoff.thread))?;
    if catalog.projects.len() != 1 || catalog.threads.len() != 1 {
        return Err(());
    }

    let first_sent = step(by, || client.send_slot(first, FIRST, 1))?;
    let first_status = match first_sent {
        BoundRun::Completed(turn) => BoundRun::Completed(turn),
        BoundRun::Running { .. } => wait(by, client, first, FIRST, Goal::FirstCompleted)?,
        _ => return Err(()),
    };
    let first_history = step(by, || client.history_slot(first, Some(FIRST), 1))?;
    if first_history != first_status || !step(by, || client.second_eligible(second))? {
        return Err(());
    }

    let second_sent = step(by, || client.send_slot(second, SECOND, 2))?;
    match second_sent {
        BoundRun::Running { prefix } if prefix.is_empty() => {}
        BoundRun::Unconfirmed => {
            wait(by, client, second, SECOND, Goal::SecondRunning)?;
        }
        _ => return Err(()),
    }

    // Exactly one Stop request; any disputed receipt fails this diagnostic.
    // A validated Stopping response is not proof of terminal settlement.
    match step(by, || client.stop_slot(second, Some(SECOND), 2))? {
        BoundRun::Stopping => {
            wait(by, client, second, SECOND, Goal::SecondStopped)?;
        }
        BoundRun::Stopped => {}
        _ => return Err(()),
    }
    if step(by, || client.history_slot(second, Some(SECOND), 2))? != BoundRun::Stopped
        || step(by, || client.history_slot(first, Some(FIRST), 1))? != first_history
        || step(by, || client.second_eligible(second))?
    {
        return Err(());
    }
    Ok(())
}

fn step<T>(by: Instant, read: impl FnOnce() -> std::result::Result<T, &'static str>) -> Result<T> {
    if Instant::now() >= by {
        return Err(());
    }
    let value = read().map_err(|_| ())?;
    if Instant::now() >= by {
        return Err(());
    }
    Ok(value)
}

#[derive(Clone, Copy)]
enum Goal {
    FirstCompleted,
    FirstPrefix,
    FirstStopped,
    SecondRunning,
    SelectedSecondPrefix,
    SecondCompleted,
    SecondStopped,
}

impl Goal {
    fn ordinal(self) -> u64 {
        match self {
            Self::FirstCompleted | Self::FirstPrefix | Self::FirstStopped => 1,
            Self::SecondRunning
            | Self::SelectedSecondPrefix
            | Self::SecondStopped
            | Self::SecondCompleted => 2,
        }
    }

    fn reached(self, status: &BoundRun) -> Result<bool> {
        match (self, status) {
            (Self::FirstCompleted | Self::SecondCompleted, BoundRun::Completed(_)) => Ok(true),
            (Self::FirstPrefix, BoundRun::Running { prefix }) if prefix == SAME_STORE_PREVIEW => {
                Ok(true)
            }
            (Self::FirstPrefix, BoundRun::Running { prefix }) if prefix.is_empty() => Ok(false),
            (Self::FirstStopped, BoundRun::Stopped) => Ok(true),
            (Self::FirstPrefix | Self::FirstCompleted, BoundRun::Unconfirmed)
            | (Self::FirstStopped, BoundRun::Stopping) => Ok(false),
            (Self::SecondRunning, BoundRun::Running { prefix }) if prefix.is_empty() => Ok(true),
            (Self::SelectedSecondPrefix, BoundRun::Running { prefix }) => {
                if prefix == SELECTED_SECOND_STOP_PREFIX {
                    Ok(true)
                } else if SELECTED_SECOND_STOP_PREFIX.starts_with(prefix.as_str()) {
                    Ok(false)
                } else {
                    Err(())
                }
            }
            (Self::SecondStopped, BoundRun::Stopped) => Ok(true),
            (Self::FirstCompleted | Self::SecondCompleted, BoundRun::Running { .. }) => Ok(false),
            (
                Self::SecondRunning | Self::SelectedSecondPrefix | Self::SecondCompleted,
                BoundRun::Unconfirmed,
            )
            | (Self::SecondStopped, BoundRun::Stopping) => Ok(false),
            _ => Err(()),
        }
    }
}

fn wait(
    by: Instant,
    client: &BoundAcpProjectClient,
    command: &str,
    submitted: &str,
    goal: Goal,
) -> Result<BoundRun> {
    loop {
        let status = step(by, || {
            client.status_slot(command, Some(submitted), goal.ordinal())
        })?;
        if goal.reached(&status)? {
            return Ok(status);
        }
        let remaining = by.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(());
        }
        thread::sleep(POLL.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_flag_never_combines_with_other_startups() {
        let parse = |args: &[&str]| {
            startup_selected(&args.iter().copied().map(OsString::from).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]), Ok(false));
        assert_eq!(parse(&["--native-projects"]), Ok(false));
        assert_eq!(parse(&[FLAG]), Ok(true));
        assert_eq!(parse(&[FLAG, FLAG]), Err(()));
        assert_eq!(parse(&[FLAG, "--native-projects"]), Err(()));
        assert_eq!(parse(&["--app", FLAG]), Err(()));
    }

    #[test]
    fn original_thread_checks_never_accept_another_startup_or_unrelated_prefix() {
        let parse = |args: &[&str]| {
            same_store_selected(&args.iter().copied().map(OsString::from).collect::<Vec<_>>())
        };
        assert!(matches!(parse(&[]), Ok(None)));
        assert!(matches!(
            parse(&[SAME_STORE_STOP]),
            Ok(Some(SameStoreCheck::Stop))
        ));
        assert!(matches!(
            parse(&[SAME_STORE_COMPLETE]),
            Ok(Some(SameStoreCheck::History))
        ));
        assert!(matches!(
            parse(&[SAME_STORE_TWO_STOP]),
            Ok(Some(SameStoreCheck::TwoStop))
        ));
        assert!(matches!(
            parse(&[SAME_STORE_TWO_ARCHIVE]),
            Ok(Some(SameStoreCheck::TwoArchive))
        ));
        assert!(matches!(
            parse(&[SELECTED_TWO]),
            Ok(Some(SameStoreCheck::SelectedTwo))
        ));
        assert!(matches!(
            parse(&[SELECTED_SECOND_STOP]),
            Ok(Some(SameStoreCheck::SelectedSecondStop))
        ));
        assert!(parse(&[SELECTED_SECOND_STOP, SELECTED_TWO]).is_err());
        assert!(parse(&["--private-selected-second-stop-check-stdin=1"]).is_err());
        assert!(parse(&[SELECTED_TWO, SAME_STORE_TWO]).is_err());
        assert!(parse(&[SELECTED_TWO, "--app"]).is_err());
        assert!(parse(&[SELECTED_TWO, SELECTED_TWO]).is_err());
        assert!(parse(&[SAME_STORE_TWO_ARCHIVE, SAME_STORE_TWO]).is_err());
        assert!(parse(&[SAME_STORE_TWO_ARCHIVE, "--app"]).is_err());
        assert!(parse(&[SAME_STORE_STOP, SAME_STORE_COMPLETE]).is_err());
        assert!(parse(&[SAME_STORE_STOP, FLAG]).is_err());
        assert_eq!(
            Goal::FirstPrefix.reached(&BoundRun::Running {
                prefix: String::new()
            }),
            Ok(false)
        );
        assert_eq!(
            Goal::FirstPrefix.reached(&BoundRun::Running {
                prefix: SAME_STORE_PREVIEW.into()
            }),
            Ok(true)
        );
        assert_eq!(
            Goal::FirstPrefix.reached(&BoundRun::Running {
                prefix: "unrelated".into()
            }),
            Err(())
        );
        assert_eq!(Goal::FirstStopped.reached(&BoundRun::Stopping), Ok(false));
    }

    #[test]
    fn archive_stdout_is_exactly_one_display_record() {
        use t3_native_protocol::RetainedPreviewTurn;

        let archive = RetainedPreviewTranscriptV2::new(
            SAME_STORE_TITLE.into(),
            [
                RetainedPreviewTurn::new(
                    SAME_STORE_TEXT.into(),
                    SAME_STORE_REPLY.into(),
                    "2026-12-08T05:00:00.000Z".into(),
                )
                .unwrap(),
                RetainedPreviewTurn::new(
                    "Continue the original thread.".into(),
                    "The same original thread replied again.".into(),
                    "2026-12-08T05:00:01.000Z".into(),
                )
                .unwrap(),
            ],
        )
        .unwrap();

        let mut bytes = Vec::new();
        assert_eq!(write_archive(&archive, &mut bytes), Ok(()));
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({
                "formatVersion": 2,
                "title": SAME_STORE_TITLE,
                "turns": [
                    {"prompt": SAME_STORE_TEXT, "reply": SAME_STORE_REPLY, "completedAt": "2026-12-08T05:00:00.000Z"},
                    {"prompt": "Continue the original thread.", "reply": "The same original thread replied again.", "completedAt": "2026-12-08T05:00:01.000Z"}
                ]
            })
        );
        assert_eq!(bytes.last(), Some(&b'}'));
    }

    #[test]
    fn no_partial_or_ambiguous_settlement_can_pass_as_stopped() {
        assert_eq!(Goal::SecondStopped.reached(&BoundRun::Stopping), Ok(false));
        assert_eq!(Goal::SecondStopped.reached(&BoundRun::Stopped), Ok(true));
        assert_eq!(Goal::SecondStopped.reached(&BoundRun::Unconfirmed), Err(()));
        assert_eq!(
            Goal::SecondRunning.reached(&BoundRun::Running {
                prefix: "not authorized".into()
            }),
            Err(())
        );
    }
}
