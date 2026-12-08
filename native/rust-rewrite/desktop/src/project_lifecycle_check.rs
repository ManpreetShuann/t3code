//! Headless native catalog lifecycle acceptance. Run only with a launcher-owned
//! disposable state directory and the ordinary non-chat metadata server.

use uuid::Uuid;

use crate::{
    project_data::{Command, Receipt, Snapshot},
    thread::{
        Session, ThreadPinCommand, ThreadPinSnapshot,
        project_pin_data::{ProjectPinCommand, ProjectPinSnapshot},
    },
};

const FIRST_PROJECT_TITLE: &str = "Generated catalog project";
const OTHER_PROJECT_TITLE: &str = "Generated sibling project";
const FIRST_TITLE: &str = "Generated catalog thread";
const RENAMED_TITLE: &str = "Generated thread: café · 東京";
const OTHER_TITLE: &str = "Generated sibling thread";
const SECOND_TITLE: &str = "Generated second catalog thread";
const REOPEN_SEQUENCE: u64 = 15;
const REOPEN_ENV: &str = "T3_NATIVE_CATALOG_REOPEN";
const REOPEN_RECEIPT: &str =
    "Native catalog reopened two same-project threads and verified scoped navigation.";
const INVALID_REOPEN: &str =
    "The reopened generated catalog did not match the exact saved navigation fixture.";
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

fn expect_project_pins(
    snapshot: &ProjectPinSnapshot,
    sequence: u64,
    expected: &[&str],
) -> Result<(), &'static str> {
    if snapshot.sequence != sequence
        || !snapshot
            .pins
            .iter()
            .map(|row| row.project_id.as_str())
            .eq(expected.iter().copied())
    {
        return Err("The native project pin projection did not match the generated catalog.");
    }
    Ok(())
}

pub fn check(session: &Session) -> Result<(), &'static str> {
    if !session.can_read_projects()
        || !session.can_edit_projects()
        || !session.can_edit_project_pins()
        || session.can_chat_projects()
        || session.can_manage_project_drafts()
        || session.is_generated_project_composer()
    {
        return Err("Use an ordinary isolated metadata server without chat or drafts.");
    }
    if let Some(reopen) = std::env::var_os(REOPEN_ENV) {
        return check_reopen(session, reopen.to_str().ok_or(INVALID_REOPEN)?);
    }
    let fresh = session.project_snapshot()?;
    let fresh_pins = session.project_thread_pins()?;
    let fresh_project_pins = session.project_pins()?;
    if fresh.sequence != 0
        || !fresh.projects.is_empty()
        || !fresh.threads.is_empty()
        || fresh_pins.sequence != 0
        || !fresh_pins.pins.is_empty()
        || fresh_project_pins.sequence != 0
        || !fresh_project_pins.pins.is_empty()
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

    let project_pin_key = id();
    let pin_project = |pinned| ProjectPinCommand::Update {
        command_id: project_pin_key.clone(),
        project_id: project.clone(),
        pinned,
    };
    revision(session.dispatch_project_pin(&pin_project(true))?, 8)?;
    let first_project_pin = session.project_pins()?;
    expect_project_pins(&first_project_pin, 8, &[project.as_str()])?;
    revision(
        session.dispatch_project_pin(&ProjectPinCommand::Update {
            command_id: id(),
            project_id: sibling_project.clone(),
            pinned: true,
        })?,
        9,
    )?;
    revision(
        session.dispatch_project_pin(&ProjectPinCommand::Update {
            command_id: id(),
            project_id: project.clone(),
            pinned: true,
        })?,
        10,
    )?;
    let project_order = [sibling_project.as_str(), project.as_str()];
    let project_pins = session.project_pins()?;
    expect_project_pins(&project_pins, 10, &project_order)?;
    if project_pins.pins[1] != first_project_pin.pins[0] {
        return Err("A repeated project pin changed the first pin's time or position.");
    }

    let archive = Command::ThreadArchive {
        command_id: id(),
        thread_id: thread.clone(),
    };
    revision(session.project_dispatch(&archive)?, 11)?;
    fixture.check_snapshot(&session.project_snapshot()?, 11, RENAMED_TITLE, Some(11))?;
    let dormant = session.project_thread_pins()?;
    let archived_project_pins = session.project_pins()?;
    expect_project_pins(&archived_project_pins, 11, &project_order)?;
    if archived_project_pins.pins != project_pins.pins {
        return Err("Archiving the generated thread changed the project pins.");
    }
    expect_pins(
        &dormant,
        11,
        &[
            (sibling_thread.as_str(), OTHER_PIN, false),
            (thread.as_str(), FIRST_PIN, true),
        ],
    )?;
    if dormant.pins[1].pinned_at != pinned.pins[0].pinned_at {
        return Err("Archiving the generated thread replaced its existing pin.");
    }
    revision(session.project_dispatch(&archive)?, 11)?;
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
    revision(session.project_dispatch(&restore)?, 12)?;
    fixture.check_snapshot(&session.project_snapshot()?, 12, RENAMED_TITLE, None)?;
    let restored = session.project_thread_pins()?;
    let restored_project_pins = session.project_pins()?;
    expect_project_pins(&restored_project_pins, 12, &project_order)?;
    if restored_project_pins.pins != project_pins.pins {
        return Err("Restoring the generated thread changed the project pins.");
    }
    expect_pins(&restored, 12, &active)?;
    if restored.pins != pinned.pins {
        return Err("Restoring the generated thread replaced a previously saved pin.");
    }

    let unpin = ThreadPinCommand::Unpin {
        command_id: id(),
        thread_id: thread.clone(),
    };
    revision(session.dispatch_thread_pin(&unpin)?, 13)?;
    let final_pins = session.project_thread_pins()?;
    expect_pins(
        &final_pins,
        13,
        &[(sibling_thread.as_str(), OTHER_PIN, false)],
    )?;
    if final_pins.pins[0] != pinned.pins[1] {
        return Err("Unpinning the generated thread modified its sibling.");
    }

    // Replay stale exact receipts after the final state, not immediately
    // after write: a replay may never reapply the old rename, archive or pin.
    revision(session.project_dispatch(&rename(RENAMED_TITLE))?, 5)?;
    revision(session.dispatch_thread_pin(&pin(FIRST_PIN))?, 6)?;
    revision(session.project_dispatch(&archive)?, 11)?;
    revision(session.project_dispatch(&restore)?, 12)?;
    revision(session.dispatch_thread_pin(&unpin)?, 13)?;
    if session.project_dispatch(&rename("Changed retry")).is_ok()
        || session.dispatch_thread_pin(&pin("z999")).is_ok()
        || session.project_thread_pins()? != final_pins
    {
        return Err("Replay modified the generated catalog or accepted a changed request.");
    }
    fixture.check_snapshot(&session.project_snapshot()?, 13, RENAMED_TITLE, None)?;

    let unpin_project = ProjectPinCommand::Update {
        command_id: id(),
        project_id: project.clone(),
        pinned: false,
    };
    revision(session.dispatch_project_pin(&unpin_project)?, 14)?;
    let final_project_pins = session.project_pins()?;
    expect_project_pins(&final_project_pins, 14, &[sibling_project.as_str()])?;
    if final_project_pins.pins[0] != project_pins.pins[0] {
        return Err("Unpinning the generated project changed its sibling pin.");
    }
    revision(session.dispatch_project_pin(&pin_project(true))?, 8)?;
    revision(session.dispatch_project_pin(&unpin_project)?, 14)?;
    if session.dispatch_project_pin(&pin_project(false)).is_ok()
        || session.project_pins()? != final_project_pins
    {
        return Err("Project pin replay reapplied an old update or accepted a changed request.");
    }
    expect_pins(
        &session.project_thread_pins()?,
        14,
        &[(sibling_thread.as_str(), OTHER_PIN, false)],
    )?;
    fixture.check_snapshot(&session.project_snapshot()?, 14, RENAMED_TITLE, None)?;

    let second = id();
    revision(
        session.project_dispatch(&Command::ThreadCreate {
            command_id: id(),
            thread_id: second.clone(),
            project_id: project.clone(),
            title: SECOND_TITLE.into(),
        })?,
        REOPEN_SEQUENCE,
    )?;
    let final_snapshot = session.project_snapshot()?;
    check_navigation_fixture(
        &final_snapshot,
        project,
        thread,
        &second,
        sibling_project,
        sibling_thread,
    )?;

    println!(
        "Native catalog lifecycle verified rename, archive, restore, thread and project pins, and exact replay."
    );
    // Only generated IDs, captured by the owning launcher and passed to the
    // second process. The public terminal output never includes this handoff.
    println!("reopen:{project}:{thread}:{second}:{sibling_project}:{sibling_thread}");
    Ok(())
}

fn check_reopen(session: &Session, handoff: &str) -> Result<(), &'static str> {
    let mut ids = handoff.split(':');
    let project = ids.next().ok_or(INVALID_REOPEN)?;
    let first = ids.next().ok_or(INVALID_REOPEN)?;
    let second = ids.next().ok_or(INVALID_REOPEN)?;
    let other_project = ids.next().ok_or(INVALID_REOPEN)?;
    let foreign = ids.next().ok_or(INVALID_REOPEN)?;
    if ids.next().is_some()
        || [project, first, second, other_project, foreign]
            .iter()
            .any(|id| id.len() != 36)
    {
        return Err(INVALID_REOPEN);
    }
    let snapshot = session.project_snapshot()?;
    check_navigation_fixture(&snapshot, project, first, second, other_project, foreign)?;
    crate::project_app::check_persisted_navigation(&snapshot, project, first, second, foreign)?;
    if session.project_snapshot()? != snapshot {
        return Err(INVALID_REOPEN);
    }
    println!("{REOPEN_RECEIPT}");
    Ok(())
}

fn check_navigation_fixture(
    snapshot: &Snapshot,
    project: &str,
    first: &str,
    second: &str,
    other_project: &str,
    foreign: &str,
) -> Result<(), &'static str> {
    if snapshot.sequence != REOPEN_SEQUENCE
        || snapshot.projects.len() != 2
        || snapshot.threads.len() != 3
        || project == other_project
        || first == second
        || foreign == first
        || foreign == second
        || ![
            (project, FIRST_PROJECT_TITLE),
            (other_project, OTHER_PROJECT_TITLE),
        ]
        .into_iter()
        .all(|(id, title)| {
            snapshot
                .projects
                .iter()
                .any(|row| row.id == id && row.title == title)
        })
        || ![
            (first, project, RENAMED_TITLE),
            (second, project, SECOND_TITLE),
            (foreign, other_project, OTHER_TITLE),
        ]
        .into_iter()
        .all(|(id, owner, title)| {
            snapshot.threads.iter().any(|row| {
                row.id == id
                    && row.project_id == owner
                    && row.title == title
                    && row.archived_sequence.is_none()
            })
        })
    {
        return Err(INVALID_REOPEN);
    }
    Ok(())
}
