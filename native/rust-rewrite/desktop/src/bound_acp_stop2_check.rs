//! Headless native client proof for the explicit in-memory Stop2 supervisor.
//! This does not participate in ordinary startup or inspect a provider.

use std::{
    ffi::OsString,
    thread,
    time::{Duration, Instant},
};

use crate::{
    bound_acp_project_client::BoundAcpProjectClient,
    bound_acp_project_handoff::BoundAcpProjectHandoff, bound_acp_project_wire::BoundRun,
};

const FLAG: &str = "--private-bound-acp-stop2-check-stdin";
pub(crate) const SUCCESS: &str = "Bound ACP desktop client verified synthetic second Stop.";
pub(crate) const FAILED: &str = "The private synthetic second Stop check failed.";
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
    SecondRunning,
    SecondStopped,
}

impl Goal {
    fn ordinal(self) -> u64 {
        match self {
            Self::FirstCompleted => 1,
            Self::SecondRunning | Self::SecondStopped => 2,
        }
    }

    fn reached(self, status: &BoundRun) -> Result<bool> {
        match (self, status) {
            (Self::FirstCompleted, BoundRun::Completed(_)) => Ok(true),
            (Self::SecondRunning, BoundRun::Running { prefix }) if prefix.is_empty() => Ok(true),
            (Self::SecondStopped, BoundRun::Stopped) => Ok(true),
            (Self::FirstCompleted, BoundRun::Running { .. }) => Ok(false),
            (Self::SecondRunning, BoundRun::Unconfirmed)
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
