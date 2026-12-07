//! Headless native catalog lifecycle acceptance. Run only with a launcher-owned
//! disposable state directory and the ordinary non-chat metadata server.

use uuid::Uuid;

use crate::{
    project_data::{Command, Receipt, Snapshot},
    thread::{Session, ThreadPinCommand, ThreadPinSnapshot},
};

const FIRST_PROJECT_TITLE: &str = "Generated catalog project";
const OTHER_PROJECT_TITLE: &str = "Generated sibling project";
const FIRST_TITLE: &str = "Generated catalog thread";
const RENAMED_TITLE: &str = "Generated thread: café · 東京";
const OTHER_TITLE: &str = "Generated sibling thread";
const FIRST_PIN: &str = "a001";
const OTHER_PIN: &str = "b002";

struct Case {
    project: String,
    thread: String,
    sibling_project: String,
    sibling_thread: String,
}

impl Case {
    fn new() -> Self {
        Self {
            project: id(),
            thread: id(),
            sibling_project: id(),
            sibling_thread: id(),
        }
    }

    fn check_snapshot(
        &self,
        snapshot: &Snapshot,
        sequence: u64,
        title: &str,
        archived: Option<u64>,
    ) -> Result<(), &'static str> {
        if snapshot.sequence != sequence
            || snapshot.projects.len() != 2
            || snapshot.threads.len() != 2
            || !snapshot
                .projects
                .iter()
                .any(|row| row.id == self.project && row.title == FIRST_PROJECT_TITLE)
            || !snapshot
                .projects
                .iter()
                .any(|row| row.id == self.sibling_project && row.title == OTHER_PROJECT_TITLE)
            || !snapshot.threads.iter().any(|row| {
                row.id == self.thread
                    && row.project_id == self.project
                    && row.title == title
                    && row.archived_sequence == archived
            })
            || !snapshot.threads.iter().any(|row| {
                row.id == self.sibling_thread
                    && row.project_id == self.sibling_project
                    && row.title == OTHER_TITLE
                    && row.archived_sequence.is_none()
            })
        {
            return Err("The generated thread lifecycle changed unrelated catalog state.");
        }
        Ok(())
    }
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn revision(receipt: Receipt, expected: u64) -> Result<(), &'static str> {
    if receipt.sequence != expected {
        return Err("The native catalog receipt did not have the expected revision.");
    }
    Ok(())
}

fn expect_pins(
    snapshot: &ThreadPinSnapshot,
    sequence: u64,
    expected: &[(&str, &str, bool)],
) -> Result<(), &'static str> {
    if snapshot.sequence != sequence
        || !snapshot
            .pins
            .iter()
            .map(|row| {
                (
                    row.thread_id.as_str(),
                    row.order_key.as_deref(),
                    row.archived,
                )
            })
            .eq(expected
                .iter()
                .map(|(thread, key, archived)| (*thread, Some(*key), *archived)))
    {
        return Err("The native pin projection did not match the generated catalog order.");
    }
    Ok(())
}

pub fn check(session: &Session) -> Result<(), &'static str> {
    if !session.can_read_projects()
        || !session.can_edit_projects()
        || session.can_chat_projects()
        || session.can_manage_project_drafts()
        || session.is_generated_project_composer()
    {
        return Err("Use an ordinary isolated metadata server without chat or drafts.");
    }
    let fresh = session.project_snapshot()?;
    let fresh_pins = session.project_thread_pins()?;
    if fresh.sequence != 0
        || !fresh.projects.is_empty()
        || !fresh.threads.is_empty()
        || fresh_pins.sequence != 0
        || !fresh_pins.pins.is_empty()
    {
        return Err("Use a fresh disposable catalog for the native lifecycle check.");
    }

    let fixture = Case::new();
    let Case {
        project,
        thread,
        sibling_project,
        sibling_thread,
    } = &fixture;

    for (sequence, project, title) in [
        (1, project, FIRST_PROJECT_TITLE),
        (2, sibling_project, OTHER_PROJECT_TITLE),
    ] {
        revision(
            session.project_dispatch(&Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: title.into(),
            })?,
            sequence,
        )?;
    }
    for (sequence, thread, project, title) in [
        (3, thread, project, FIRST_TITLE),
        (4, sibling_thread, sibling_project, OTHER_TITLE),
    ] {
        revision(
            session.project_dispatch(&Command::ThreadCreate {
                command_id: id(),
                project_id: project.clone(),
                thread_id: thread.clone(),
                title: title.into(),
            })?,
            sequence,
        )?;
    }
    fixture.check_snapshot(&session.project_snapshot()?, 4, FIRST_TITLE, None)?;

    let rename_key = id();
    let rename = |title: &str| Command::ThreadUpdate {
        command_id: rename_key.clone(),
        thread_id: thread.clone(),
        title: title.into(),
    };
    revision(session.project_dispatch(&rename(RENAMED_TITLE))?, 5)?;
    fixture.check_snapshot(&session.project_snapshot()?, 5, RENAMED_TITLE, None)?;

    let pin_key = id();
    let pin = |key: &str| ThreadPinCommand::Pin {
        command_id: pin_key.clone(),
        thread_id: thread.clone(),
        order_key: Some(key.into()),
    };
    revision(session.dispatch_thread_pin(&pin(FIRST_PIN))?, 6)?;
    revision(
        session.dispatch_thread_pin(&ThreadPinCommand::Pin {
            command_id: id(),
            thread_id: sibling_thread.clone(),
            order_key: Some(OTHER_PIN.into()),
        })?,
        7,
    )?;
    let pinned = session.project_thread_pins()?;
    let active = [
        (thread.as_str(), FIRST_PIN, false),
        (sibling_thread.as_str(), OTHER_PIN, false),
    ];
    expect_pins(&pinned, 7, &active)?;

    let archive = Command::ThreadArchive {
        command_id: id(),
        thread_id: thread.clone(),
    };
    revision(session.project_dispatch(&archive)?, 8)?;
    fixture.check_snapshot(&session.project_snapshot()?, 8, RENAMED_TITLE, Some(8))?;
    let dormant = session.project_thread_pins()?;
    expect_pins(
        &dormant,
        8,
        &[
            (sibling_thread.as_str(), OTHER_PIN, false),
            (thread.as_str(), FIRST_PIN, true),
        ],
    )?;
    if dormant.pins[1].pinned_at != pinned.pins[0].pinned_at {
        return Err("Archiving the generated thread replaced its existing pin.");
    }
    revision(session.project_dispatch(&archive)?, 8)?;
    if session
        .dispatch_thread_pin(&ThreadPinCommand::Unpin {
            command_id: id(),
            thread_id: thread.clone(),
        })
        .is_ok()
        || session.project_thread_pins()? != dormant
    {
        return Err("An archived thread accepted a fresh pin change.");
    }

    let restore = Command::ThreadUnarchive {
        command_id: id(),
        thread_id: thread.clone(),
    };
    revision(session.project_dispatch(&restore)?, 9)?;
    fixture.check_snapshot(&session.project_snapshot()?, 9, RENAMED_TITLE, None)?;
    let restored = session.project_thread_pins()?;
    expect_pins(&restored, 9, &active)?;
    if restored.pins != pinned.pins {
        return Err("Restoring the generated thread replaced a previously saved pin.");
    }

    let unpin = ThreadPinCommand::Unpin {
        command_id: id(),
        thread_id: thread.clone(),
    };
    revision(session.dispatch_thread_pin(&unpin)?, 10)?;
    let final_pins = session.project_thread_pins()?;
    expect_pins(
        &final_pins,
        10,
        &[(sibling_thread.as_str(), OTHER_PIN, false)],
    )?;
    if final_pins.pins[0] != pinned.pins[1] {
        return Err("Unpinning the generated thread modified its sibling.");
    }

    // Replay stale exact receipts after the final state, not immediately
    // after write: a replay may never reapply the old rename, archive or pin.
    revision(session.project_dispatch(&rename(RENAMED_TITLE))?, 5)?;
    revision(session.dispatch_thread_pin(&pin(FIRST_PIN))?, 6)?;
    revision(session.project_dispatch(&archive)?, 8)?;
    revision(session.project_dispatch(&restore)?, 9)?;
    revision(session.dispatch_thread_pin(&unpin)?, 10)?;
    if session.project_dispatch(&rename("Changed retry")).is_ok()
        || session.dispatch_thread_pin(&pin("z999")).is_ok()
        || session.project_thread_pins()? != final_pins
    {
        return Err("Replay modified the generated catalog or accepted a changed request.");
    }
    fixture.check_snapshot(&session.project_snapshot()?, 10, RENAMED_TITLE, None)?;

    println!(
        "Native catalog lifecycle verified rename, archive, restore, pin, unpin, and exact replay."
    );
    Ok(())
}
