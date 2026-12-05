//! Transient UI and transcript handoff for the isolated synthetic ACP test turn.
use std::{
    thread,
    time::{Duration, Instant},
};

use crate::{
    appearance::Palette,
    thread::{
        AcpFixtureModel, AcpFixtureProfile, AcpTurnSnapshot, AcpTurnStatus, Draft, Session,
        Transcript,
    },
    transcript_markup,
};
use gpui::{Div, div, prelude::*, rgb, rgba};

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Stop {
    None,
    Requested,
    AwaitingConfirmation,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Operation {
    Start,
    Read,
    Stop,
}

impl Operation {
    pub fn execute(
        self,
        session: &Session,
        draft: &Draft,
    ) -> Result<AcpTurnSnapshot, &'static str> {
        match self {
            Self::Start => session.start_fixture_acp(draft),
            Self::Read => session.read_fixture_acp(draft),
            Self::Stop => session.cancel_fixture_acp(draft),
        }
    }
}

fn status_label(status: AcpTurnStatus, pending: bool) -> &'static str {
    match status {
        AcpTurnStatus::Running if pending => "Streaming test reply…",
        AcpTurnStatus::Running => "Outcome unconfirmed",
        AcpTurnStatus::Completed => "Saved test reply",
        AcpTurnStatus::Cancelled => "Test turn stopped",
        AcpTurnStatus::Failed => "Test turn failed",
    }
}

fn covered_by_transcript(status: AcpTurnStatus, persisted: bool) -> bool {
    // The thread update can reach the app before the terminal HTTP poll. If
    // durable history already contains the exact reply ID, do not show a
    // duplicate interim copy. Failed or cancelled outcomes stay visible.
    persisted && matches!(status, AcpTurnStatus::Running | AcpTurnStatus::Completed)
}

pub fn turn(
    palette: Palette,
    snapshot: Option<&AcpTurnSnapshot>,
    transcript: &Transcript,
    pending: bool,
) -> Option<Div> {
    if snapshot.is_some_and(|value| {
        covered_by_transcript(value.status, transcript.has_acp_reply(value.id()))
    }) {
        return None;
    }
    let label = match snapshot {
        Some(value) => value
            .failure_message()
            .unwrap_or_else(|| status_label(value.status, pending)),
        None if pending => "Starting test turn…",
        None => return None,
    };
    Some(
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgba(palette.border_rgba))
            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                if snapshot.is_some_and(|value| value.status == AcpTurnStatus::Completed) {
                    format!("ACP fixture · {label}")
                } else {
                    format!("Temporary ACP result · {label}")
                },
            ))
            .children(
                snapshot
                    .filter(|value| !value.text.is_empty())
                    .map(|value| {
                        div()
                            .pt_2()
                            .child(transcript_markup::render(&value.text, palette))
                    }),
            ),
    )
}

pub const PROFILES: [(AcpFixtureProfile, &str, &str); 3] = [
    (
        AcpFixtureProfile::CurrentNew,
        "Current New",
        "ACP fixture: ",
    ),
    (
        AcpFixtureProfile::LegacyLoad,
        "Legacy Load",
        "ACP legacy load fixture: ",
    ),
    (
        AcpFixtureProfile::CurrentResume,
        "Current Resume",
        "ACP current resume fixture: ",
    ),
];

pub const MODELS: [(AcpFixtureModel, &str, &str); 2] = [
    (AcpFixtureModel::Alternate, "Fixture Alternate", ""),
    (AcpFixtureModel::Baseline, "Fixture Baseline", "[Baseline] "),
];

pub fn headless_check(session: &Session) -> Result<(), &'static str> {
    if !session.fixture_acp_enabled() {
        return Err("The server did not enable synthetic ACP chat.");
    }
    let mut completed_replies = Vec::with_capacity(PROFILES.len() * MODELS.len());
    for (profile, _, prefix) in PROFILES {
        for (model, _, marker) in MODELS {
            let prompt = "Read this fixed test prompt.";
            let draft = Draft::for_acp_choice(prompt.into(), profile, model)?;
            let starting = Operation::Start.execute(session, &draft)?;
            let completed = poll(session, &draft, starting)?;
            if completed.status != AcpTurnStatus::Completed
                || completed
                    .text
                    .strip_prefix(prefix)
                    .and_then(|text| text.strip_prefix(marker))
                    != Some(prompt)
            {
                return Err("The ACP test profile/model did not return its expected reply.");
            }
            completed_replies.push(completed);
        }
    }
    let saved = session.transcript()?;
    let saved_matches = |transcript: &Transcript| {
        completed_replies
            .iter()
            .all(|reply| transcript.acp_reply_text(reply.id()) == Some(reply.text.as_str()))
    };
    if !saved_matches(&saved) {
        return Err("An ACP profile reply was missing from the saved test thread.");
    }
    let stop_draft = Draft::for_acp_choice(
        "Stop this fixed synthetic turn.".into(),
        AcpFixtureProfile::CurrentResume,
        AcpFixtureModel::Baseline,
    )?;
    if Operation::Start.execute(session, &stop_draft)?.status != AcpTurnStatus::Running {
        return Err("The restored ACP test turn could not start before the stop check.");
    }
    let stopping = Operation::Stop.execute(session, &stop_draft)?;
    let stopped = poll(session, &stop_draft, stopping)?;
    if stopped.status != AcpTurnStatus::Cancelled {
        return Err("The server did not confirm that the restored ACP test turn stopped.");
    }
    let final_thread = session.transcript()?;
    if final_thread.has_acp_reply(stopped.id())
        || final_thread.sequence != saved.sequence
        || !saved_matches(&final_thread)
    {
        return Err("Stopping an ACP test turn unexpectedly changed the saved thread.");
    }
    println!("Synthetic ACP chat completed and confirmed stop.");
    Ok(())
}

fn poll(
    session: &Session,
    draft: &Draft,
    mut snapshot: AcpTurnSnapshot,
) -> Result<AcpTurnSnapshot, &'static str> {
    let deadline = Instant::now() + Duration::from_secs(6);
    while snapshot.status == AcpTurnStatus::Running {
        if Instant::now() >= deadline {
            return Err("The ACP test turn did not confirm an outcome.");
        }
        thread::sleep(Duration::from_millis(40));
        snapshot = Operation::Read.execute(session, draft)?;
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_duplicate_activity_only_once_the_saved_reply_exists() {
        for status in [AcpTurnStatus::Running, AcpTurnStatus::Completed] {
            assert!(!covered_by_transcript(status, false));
            assert!(covered_by_transcript(status, true));
        }
        for status in [AcpTurnStatus::Failed, AcpTurnStatus::Cancelled] {
            assert!(!covered_by_transcript(status, true));
        }
    }

    #[test]
    fn stop_label_never_claims_unconfirmed_cancellation() {
        assert_eq!(
            status_label(AcpTurnStatus::Running, true),
            "Streaming test reply…"
        );
        assert_eq!(
            status_label(AcpTurnStatus::Running, false),
            "Outcome unconfirmed"
        );
        assert_eq!(
            status_label(AcpTurnStatus::Cancelled, false),
            "Test turn stopped"
        );
    }
}
