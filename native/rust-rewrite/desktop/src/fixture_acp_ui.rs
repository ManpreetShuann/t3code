//! Transient UI for the deliberately isolated synthetic ACP test turn.
use std::{
    thread,
    time::{Duration, Instant},
};

use crate::{
    appearance::DARK,
    thread::{AcpTurnSnapshot, AcpTurnStatus, Draft, Session},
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
        AcpTurnStatus::Completed => "Test turn complete",
        AcpTurnStatus::Cancelled => "Test turn stopped",
        AcpTurnStatus::Failed => "Test turn failed",
    }
}

pub fn turn(snapshot: Option<&AcpTurnSnapshot>, pending: bool) -> Option<Div> {
    let label = match snapshot {
        Some(value) => status_label(value.status, pending),
        None if pending => "Starting test turn…",
        None => return None,
    };
    Some(
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgba(DARK.border_rgba))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(DARK.muted))
                    .child(format!("Temporary ACP result · {label}")),
            )
            .children(
                snapshot
                    .filter(|value| !value.text.is_empty())
                    .map(|value| div().pt_2().child(transcript_markup::render(&value.text))),
            ),
    )
}

pub fn headless_check(session: &Session) -> Result<(), &'static str> {
    if !session.fixture_acp_enabled() {
        return Err("The server did not enable synthetic ACP chat.");
    }
    let first = Draft::new("Read this fixed test prompt.".into())?;
    let starting = Operation::Start.execute(session, &first)?;
    let completed = poll(session, &first, starting)?;
    if completed.status != AcpTurnStatus::Completed || completed.text.trim().is_empty() {
        return Err("The ACP test turn did not complete with a reply.");
    }
    let second = Draft::new("Stop this fixed synthetic turn.".into())?;
    if Operation::Start.execute(session, &second)?.status != AcpTurnStatus::Running {
        return Err("The ACP test turn could not start before the stop check.");
    }
    let stopping = Operation::Stop.execute(session, &second)?;
    let stopped = poll(session, &second, stopping)?;
    if stopped.status != AcpTurnStatus::Cancelled {
        return Err("The server did not confirm that the ACP test turn stopped.");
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
