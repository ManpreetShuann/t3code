//! Headless acceptance for an explicitly saved unsent text draft. This
//! workflow never submits a prompt to a run endpoint, even in the fixture.

use uuid::Uuid;

use crate::{project_data::Command, thread::Session};

const ONE: &str = "Generated draft café\n第二行";
const TWO: &str = "Generated replacement 📝\n\tIndented";
const OTHER: &str = "Generated sibling draft";

fn id() -> String {
    Uuid::new_v4().to_string()
}

pub fn check(session: &Session) -> Result<(), &'static str> {
    if !session.can_read_projects()
        || !session.can_edit_projects()
        || !session.can_chat_projects()
        || session.can_manage_project_drafts()
        || session.is_generated_project_composer()
    {
        return Err("Use the isolated synthetic metadata catalog for the unsent draft check.");
    }
    let fresh = session.project_snapshot()?;
    let pins = session.project_thread_pins()?;
    if fresh.sequence != 0
        || !fresh.projects.is_empty()
        || !fresh.threads.is_empty()
        || pins.sequence != 0
        || !pins.pins.is_empty()
    {
        return Err("Use fresh disposable state for the unsent draft check.");
    }

    let project = id();
    let thread = id();
    let sibling = id();
    if session
        .project_dispatch(&Command::ProjectCreate {
            command_id: id(),
            project_id: project.clone(),
            title: "Generated unsent drafts".into(),
        })?
        .sequence
        != 1
    {
        return Err("The synthetic draft project did not start from empty metadata.");
    }
    for (sequence, thread_id) in [(2, &thread), (3, &sibling)] {
        if session
            .project_dispatch(&Command::ThreadCreate {
                command_id: id(),
                project_id: project.clone(),
                thread_id: thread_id.clone(),
                title: "Generated draft thread".into(),
            })?
            .sequence
            != sequence
            || session.project_composer_draft(thread_id)?.is_some()
        {
            return Err("An unexpected draft or revision appeared in the new catalog.");
        }
    }

    let empty_history = || -> Result<(), &'static str> {
        for thread_id in [&thread, &sibling] {
            let history = session.project_chat_history(thread_id, None)?;
            if history.before.is_some() || !history.turns.is_empty() {
                return Err("An unsent draft appeared in synthetic chat history.");
            }
        }
        Ok(())
    };
    let one = session.save_project_composer_draft(&thread, ONE, None)?;
    if one.text != ONE
        || session.project_composer_draft(&thread)?.as_ref() != Some(&one)
        || session.project_composer_draft(&sibling)?.is_some()
    {
        return Err("The native draft did not retain the exact text and thread binding.");
    }
    let other = session.save_project_composer_draft(&sibling, OTHER, None)?;
    let two = session.save_project_composer_draft(&thread, TWO, Some(&one.revision))?;
    if two.text != TWO
        || two.revision == one.revision
        || session
            .save_project_composer_draft(&thread, ONE, Some(&one.revision))
            .is_ok()
        || session
            .clear_project_composer_draft(&thread, &one.revision)
            .is_ok()
        || session.project_composer_draft(&thread)?.as_ref() != Some(&two)
        || session.project_composer_draft(&sibling)?.as_ref() != Some(&other)
        || session.project_snapshot()?.sequence != 3
    {
        return Err("An incorrect draft revision changed the saved draft or catalog.");
    }
    empty_history()?;

    if session
        .project_dispatch(&Command::ThreadArchive {
            command_id: id(),
            thread_id: thread.clone(),
        })?
        .sequence
        != 4
    {
        return Err("The draft thread was not archived at the expected revision.");
    }
    let archived = session
        .project_composer_draft(&thread)?
        .ok_or("Archiving the thread removed its unsent draft.")?;
    if archived.text != TWO
        || [&one.revision, &two.revision].contains(&&archived.revision)
        || session
            .save_project_composer_draft(&thread, ONE, Some(&archived.revision))
            .is_ok()
        || session
            .clear_project_composer_draft(&thread, &archived.revision)
            .is_ok()
        || session.project_composer_draft(&thread)?.as_ref() != Some(&archived)
    {
        return Err("The archived thread did not retain a read-only, revised draft.");
    }

    if session
        .project_dispatch(&Command::ThreadUnarchive {
            command_id: id(),
            thread_id: thread.clone(),
        })?
        .sequence
        != 5
    {
        return Err("The draft thread was not restored at the expected revision.");
    }
    let restored = session
        .project_composer_draft(&thread)?
        .ok_or("Restoring the thread removed its unsent draft.")?;
    if restored.text != TWO
        || [&one.revision, &two.revision, &archived.revision].contains(&&restored.revision)
        || session
            .clear_project_composer_draft(&thread, &archived.revision)
            .is_ok()
        || session
            .clear_project_composer_draft(&thread, &two.revision)
            .is_ok()
    {
        return Err("Restoring the thread did not reject the obsolete draft revisions.");
    }
    session.clear_project_composer_draft(&thread, &restored.revision)?;
    if session.project_composer_draft(&thread)?.is_some() {
        return Err("Clearing the current draft did not remove it.");
    }
    let recreated = session.save_project_composer_draft(&thread, TWO, None)?;
    if recreated.text != TWO
        || [
            &one.revision,
            &two.revision,
            &archived.revision,
            &restored.revision,
        ]
        .contains(&&recreated.revision)
        || session
            .clear_project_composer_draft(&thread, &restored.revision)
            .is_ok()
        || session.project_composer_draft(&thread)?.as_ref() != Some(&recreated)
        || session.project_composer_draft(&sibling)?.as_ref() != Some(&other)
        || session.project_snapshot()?.sequence != 5
    {
        return Err("Recreating the draft accepted a stale clear or changed unrelated state.");
    }
    session.clear_project_composer_draft(&thread, &recreated.revision)?;
    session.clear_project_composer_draft(&sibling, &other.revision)?;
    if session.project_composer_draft(&thread)?.is_some()
        || session.project_composer_draft(&sibling)?.is_some()
        || session.project_snapshot()?.sequence != 5
    {
        return Err("The generated drafts did not clear without changing the catalog.");
    }
    empty_history()?;
    println!(
        "Native unsent draft lifecycle verified exact revisions, archive and restore, and empty chat history."
    );
    Ok(())
}
