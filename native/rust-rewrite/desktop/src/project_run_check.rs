//! Explicit headless acceptance for the native synthetic run transport.
//! This writes only generated records; the caller must launch fresh scratch
//! state and must not use this check with a real user database.

use std::{
    thread as os_thread,
    time::{Duration, Instant},
};

use uuid::Uuid;

use crate::{
    project_chat_data::{
        ChatPage, ChatRequest, ChatTurn, PermissionDecision, PlanStepStatus, ProjectAcpMode,
        ProjectAcpModel, ProjectAcpProfile, RunPhase, RunSnapshot,
    },
    project_data::Command,
    thread::Session,
};

const PREFIX: &str = "ACP fixture: ";
const WIRE_REPLY: &str = "Generated ACP preview reply. No live provider was contacted.";
const LEGACY_BASELINE_PREFIX: &str = "ACP legacy load fixture: [Baseline] ";
const DEADLINE: Duration = Duration::from_secs(6);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

// Fixed, app-generated identities gate the read-only follow-up. The original
// write diagnostic still refuses to open a nonempty catalog.
const CHECK_PROJECT: &str = "e66e641e-4c30-49db-aebe-0aae33310001";
const CHECK_THREAD: &str = "e66e641e-4c30-49db-aebe-0aae33310002";
const CHECK_STOP: &str = "e66e641e-4c30-49db-aebe-0aae33310003";
const CHECK_COMPLETE: &str = "e66e641e-4c30-49db-aebe-0aae33310004";
const CHECK_PROJECT_TITLE: &str = "Disposable synthetic run check";
const CHECK_THREAD_TITLE: &str = "Generated test thread";
const PERMISSION_CASES: [(PermissionDecision, &str, &str, u64); 2] = [
    (
        PermissionDecision::AllowOnce,
        "e66e641e-4c30-49db-aebe-0aae33310005",
        "ACP fixture: Generated preview message.",
        2,
    ),
    (
        PermissionDecision::Deny,
        "e66e641e-4c30-49db-aebe-0aae33310006",
        "ACP fixture: Permission denied.",
        3,
    ),
];

fn committed_request() -> ChatRequest {
    ChatRequest {
        command_id: CHECK_COMPLETE.into(),
        text: "Generated turn that commits café".into(),
        profile: ProjectAcpProfile::LegacyLoad,
        model: ProjectAcpModel::Baseline,
        mode: ProjectAcpMode::Standard,
    }
}

fn permission_request(command_id: &str) -> ChatRequest {
    ChatRequest {
        command_id: command_id.into(),
        text: "Generated turn for a fixture permission decision".into(),
        profile: ProjectAcpProfile::CurrentNew,
        model: ProjectAcpModel::Alternate,
        mode: ProjectAcpMode::Selected,
    }
}

fn expected_turns() -> [ChatTurn; 3] {
    fn expected(ordinal: u64, request: ChatRequest, reply: String) -> ChatTurn {
        ChatTurn {
            ordinal,
            command_id: request.command_id,
            text: request.text,
            profile: request.profile,
            model: request.model,
            mode: request.mode,
            reply,
        }
    }
    let completed = committed_request();
    let reply = format!("{LEGACY_BASELINE_PREFIX}{}", completed.text);
    let [
        (_, allow, allow_reply, allow_ordinal),
        (_, deny, deny_reply, deny_ordinal),
    ] = PERMISSION_CASES;
    [
        expected(1, completed, reply),
        expected(
            allow_ordinal,
            permission_request(allow),
            allow_reply.to_owned(),
        ),
        expected(
            deny_ordinal,
            permission_request(deny),
            deny_reply.to_owned(),
        ),
    ]
}

fn exact_reopened_history(page: &ChatPage, expected: &[ChatTurn; 3]) -> bool {
    page.before.is_none() && page.turns.as_slice() == expected
}

/// Read-only second half of the provider-free run diagnostic. Run using a
/// fresh client and one-use bootstrap after restarting the same scratch server.
pub fn check_reopened(session: &Session) -> Result<(), &'static str> {
    if !session.can_edit_projects()
        || !session.can_chat_projects()
        || session.is_generated_project_composer()
    {
        return Err("Use the disposable native synthetic run check state to verify reopen.");
    }
    let catalog = session.project_snapshot()?;
    let exact_fixture = catalog.sequence == 2
        && matches!(catalog.projects.as_slice(), [project]
            if project.id == CHECK_PROJECT && project.title == CHECK_PROJECT_TITLE)
        && matches!(catalog.threads.as_slice(), [thread]
            if thread.id == CHECK_THREAD && thread.project_id == CHECK_PROJECT
                && thread.title == CHECK_THREAD_TITLE && thread.archived_sequence.is_none());
    if !exact_fixture {
        return Err("The reopened catalog does not match the disposable native run check.");
    }
    let expected = expected_turns();
    let history = session.project_chat_history(CHECK_THREAD, None)?;
    if !exact_reopened_history(&history, &expected) {
        return Err(
            "The reopened native history changed the committed turns or included stopped text.",
        );
    }
    for turn in expected {
        let status = session.project_run_status(CHECK_THREAD, &turn.command_id)?;
        if status.phase != RunPhase::Completed
            || status.text != turn.reply
            || status.turn.as_ref() != Some(&turn)
            || status.permission.is_some()
            || status.plan.is_some()
        {
            return Err("A reopened native completion did not match its exact persisted turn.");
        }
    }
    let stopped = session.project_run_status(CHECK_THREAD, CHECK_STOP)?;
    if stopped.phase != RunPhase::Stopped
        || !stopped.text.is_empty()
        || stopped.turn.is_some()
        || stopped.permission.is_some()
        || stopped.plan.is_some()
    {
        return Err("The reopened native Stop receipt was not settled and empty.");
    }
    println!("Native synthetic project history and empty Stop receipt restored after restart.");
    Ok(())
}

pub fn check(session: &Session) -> Result<(), &'static str> {
    if !session.can_edit_projects() || !session.can_chat_projects() {
        return Err("Native metadata and synthetic chat are required for this check.");
    }
    let fresh = session.project_snapshot()?;
    if fresh.sequence != 0 || !fresh.projects.is_empty() || !fresh.threads.is_empty() {
        return Err("Use fresh empty disposable state for the native synthetic run check.");
    }

    let project_id = CHECK_PROJECT.to_owned();
    let thread_id = CHECK_THREAD.to_owned();
    let project = session.project_dispatch(&Command::ProjectCreate {
        command_id: Uuid::new_v4().to_string(),
        project_id: project_id.clone(),
        title: CHECK_PROJECT_TITLE.into(),
    })?;
    if project.sequence != 1 {
        return Err("The disposable project did not start from an empty snapshot.");
    }
    let thread = session.project_dispatch(&Command::ThreadCreate {
        command_id: Uuid::new_v4().to_string(),
        project_id,
        thread_id: thread_id.clone(),
        title: CHECK_THREAD_TITLE.into(),
    })?;
    if thread.sequence != 2 {
        return Err("The generated thread was not the second isolated metadata change.");
    }

    let interrupted = ChatRequest {
        command_id: CHECK_STOP.into(),
        text: "Generated turn for Stop".into(),
        profile: ProjectAcpProfile::CurrentNew,
        model: ProjectAcpModel::Alternate,
        mode: ProjectAcpMode::Selected,
    };
    session.project_run_start(&thread_id, &interrupted)?;
    let initial = session.project_run_status(&thread_id, &interrupted.command_id)?;
    wait_for(
        session,
        &thread_id,
        &interrupted.command_id,
        initial,
        |status| {
            status.phase == RunPhase::Running && status.text == PREFIX && status.plan.is_none()
        },
    )?;
    let stopping = session.project_run_stop(&thread_id, &interrupted.command_id)?;
    if !matches!(stopping.phase, RunPhase::Stopping | RunPhase::Stopped) {
        return Err("The synthetic run did not accept the Stop request.");
    }
    let stopped = wait_for(
        session,
        &thread_id,
        &interrupted.command_id,
        stopping,
        |status| status.phase == RunPhase::Stopped,
    )?;
    if stopped.turn.is_some()
        || session.project_run_status(&thread_id, &interrupted.command_id)? != stopped
    {
        return Err("The stopped run did not retain a stable, uncommitted result.");
    }
    let after_stop = session.project_chat_history(&thread_id, None)?;
    if !after_stop.turns.is_empty() || after_stop.before.is_some() {
        return Err("The stopped run wrote to the generated thread history.");
    }

    let completed = committed_request();
    if session.project_permission_run_start(
        &thread_id,
        &ChatRequest {
            profile: ProjectAcpProfile::CurrentNew,
            ..completed.clone()
        },
    ) != Err("The permission demo requires the Selected synthetic mode.")
    {
        return Err("The native client accepted a nondefault mode for the permission demo.");
    }
    let initial = session.project_plan_run_start(&thread_id, &completed)?;
    if initial.plan.is_some() {
        return Err("The native plan start response unexpectedly exposed a task snapshot.");
    }
    let with_plan = wait_for(
        session,
        &thread_id,
        &completed.command_id,
        initial,
        |status| status.phase == RunPhase::Running && status.plan.is_some(),
    )?;
    let plan = with_plan
        .plan
        .as_ref()
        .ok_or("The generated plan did not reach the native client.")?;
    let expected = [
        ("Review the preview request", PlanStepStatus::Completed),
        ("Prepare the preview reply", PlanStepStatus::Running),
        ("Finish the preview run", PlanStepStatus::Pending),
    ];
    if plan.revision != 1
        || !plan
            .steps
            .iter()
            .map(|step| (step.text.as_str(), step.status))
            .eq(expected)
        || with_plan.permission.is_some()
        || !format!("{LEGACY_BASELINE_PREFIX}{}", completed.text).starts_with(&with_plan.text)
    {
        return Err("The live plan did not match the isolated generated tasks.");
    }
    let finished = wait_for(
        session,
        &thread_id,
        &completed.command_id,
        with_plan,
        |status| status.phase == RunPhase::Completed,
    )?;
    let turn = finished
        .turn
        .as_ref()
        .ok_or("The completed run had no committed turn.")?;
    if turn.ordinal != 1
        || !turn.matches_submission(&completed)
        || turn.reply != format!("{LEGACY_BASELINE_PREFIX}{}", completed.text)
    {
        return Err("The completed run did not preserve its generated chat and ACP choices.");
    }
    if finished.plan.is_some()
        || session.project_plan_run_start(&thread_id, &completed)? != finished
        || session.project_run_start(&thread_id, &completed)? != finished
    {
        return Err("Replaying the completed command did not return the same confirmation.");
    }
    let history = session.project_chat_history(&thread_id, None)?;
    if history.before.is_some() || history.turns.as_slice() != std::slice::from_ref(turn) {
        return Err("The generated thread did not contain exactly the committed turn.");
    }

    for (decision, command_id, expected_reply, ordinal) in PERMISSION_CASES {
        let request = permission_request(command_id);
        let initial = session.project_permission_run_start(&thread_id, &request)?;
        let awaiting = wait_for(
            session,
            &thread_id,
            &request.command_id,
            initial,
            |status| status.permission.is_some(),
        )?;
        let offered = awaiting
            .permission
            .ok_or("The synthetic ACP peer did not present a permission challenge.")?;
        if awaiting.phase != RunPhase::Running
            || awaiting.turn.is_some()
            || offered.label != "Show a generated preview message"
        {
            return Err("The permission challenge did not carry the expected safe fixture label.");
        }
        let accepted = session.project_run_permission(
            &thread_id,
            &request.command_id,
            &offered.challenge,
            decision,
        )?;
        if accepted.permission.is_some() {
            return Err("The synthetic permission challenge remained accessible after decision.");
        }
        let finished = wait_for(
            session,
            &thread_id,
            &request.command_id,
            accepted,
            |status| status.phase == RunPhase::Completed,
        )?;
        let saved = finished
            .turn
            .ok_or("The permission demo did not commit the expected generated result.")?;
        if saved.reply != expected_reply
            || saved.ordinal != ordinal
            || !saved.matches_submission(&request)
        {
            return Err("The saved turn does not match the explicit synthetic decision.");
        }
    }
    if session.project_chat_history(&thread_id, None)?.turns.len() != 3 {
        return Err("The permission demo persisted an unexpected number of turns.");
    }

    println!("Native synthetic project streaming and Stop verified.");
    Ok(())
}

fn wait_for(
    session: &Session,
    thread_id: &str,
    command_id: &str,
    mut status: RunSnapshot,
    accepts: impl Fn(&RunSnapshot) -> bool,
) -> Result<RunSnapshot, &'static str> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if accepts(&status) {
            return Ok(status);
        }
        if matches!(
            status.phase,
            RunPhase::Completed | RunPhase::Stopped | RunPhase::Failed
        ) {
            return Err("The synthetic run ended before its expected state.");
        }
        if Instant::now() >= deadline {
            return Err("Timed out waiting for the native synthetic run.");
        }
        os_thread::sleep(POLL_INTERVAL);
        status = session.project_run_status(thread_id, command_id)?;
    }
}

/// Exercise the existing desktop Session transport against the isolated
/// generated runtime, not the older synthetic catalog or a direct actor.
pub fn check_generated(session: &Session) -> Result<(), &'static str> {
    check_isolated(session, IsolatedMode::Generated)
}

/// Verify the opt-in in-memory ACP transport through the native Session.
pub fn check_wire(session: &Session) -> Result<(), &'static str> {
    check_isolated(session, IsolatedMode::WireOne)
}

/// Verify the separately negotiated two-turn ACP fixture through the desktop API.
pub fn check_wire_two(session: &Session) -> Result<(), &'static str> {
    check_isolated(session, IsolatedMode::WireTwo)
}

/// Exercise the staged, process-free ACP fixture through the native Session.
pub fn check_wire_stream(session: &Session) -> Result<(), &'static str> {
    const PROJECT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647100";
    const LEFT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
    const RIGHT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
    const STAGED_PREFIX: &str = "Generated ACP preview reply.";

    if !session.is_generated_project_composer()
        || !session.can_read_projects()
        || !session.can_chat_projects()
        || session.can_edit_projects()
        || session.can_manage_project_drafts()
    {
        return Err("Use the opt-in isolated staged wire composer with no metadata writes.");
    }
    let catalog = session.project_snapshot()?;
    if catalog.projects.len() != 1
        || catalog.projects[0].id != PROJECT
        || catalog.threads.len() != 2
        || ![LEFT, RIGHT].iter().all(|id| {
            catalog.threads.iter().any(|row| {
                row.id == *id && row.project_id == PROJECT && row.archived_sequence.is_none()
            })
        })
    {
        return Err("The staged composer did not return the isolated two-thread catalog.");
    }
    let empty_history = |thread| -> Result<(), &'static str> {
        let page = session.project_chat_history(thread, None)?;
        if !page.turns.is_empty() || page.before.is_some() {
            return Err("An unsettled staged wire run appeared in committed history.");
        }
        Ok(())
    };
    empty_history(LEFT)?;
    empty_history(RIGHT)?;

    let request = |prompt: &str| ChatRequest {
        command_id: Uuid::new_v4().to_string(),
        text: prompt.into(),
        profile: ProjectAcpProfile::CurrentNew,
        model: ProjectAcpModel::Alternate,
        mode: ProjectAcpMode::Selected,
    };
    let start = |thread: &str, request: &ChatRequest| -> Result<RunSnapshot, &'static str> {
        let run = session.project_run_start(thread, request)?;
        if run.phase != RunPhase::Running
            || run.turn.is_some()
            || run.provider_acknowledged
            || (!run.text.is_empty() && run.text != STAGED_PREFIX)
        {
            return Err("The staged wire run did not begin in a scoped running state.");
        }
        Ok(run)
    };
    let wait_for_prefix = |thread: &str, request: &ChatRequest, run| {
        wait_for(session, thread, &request.command_id, run, |current| {
            current.phase == RunPhase::Running
                && current.text == STAGED_PREFIX
                && current.provider_acknowledged
                && current.turn.is_none()
        })
    };

    let interrupted_request = request("Native staged wire prompt to interrupt");
    let started = start(LEFT, &interrupted_request)?;
    wait_for_prefix(LEFT, &interrupted_request, started)?;
    let stopped = session.project_run_stop(LEFT, &interrupted_request.command_id)?;
    if stopped.phase != RunPhase::Stopped
        || !stopped.text.is_empty()
        || stopped.provider_acknowledged
        || stopped.turn.is_some()
        || session.project_run_status(LEFT, &interrupted_request.command_id)? != stopped
        || session.project_run_start(LEFT, &interrupted_request)? != stopped
        || session
            .project_run_status(RIGHT, &interrupted_request.command_id)
            .is_ok()
    {
        return Err("Stopping after a partial leaked text or changed scoped replay.");
    }
    empty_history(LEFT)?;
    empty_history(RIGHT)?;

    // Both new runs should complete independently. Reusing the canceled ID
    // across the sibling thread verifies the run's key is thread-scoped.
    let successor = request("Native staged successor café");
    let sibling = ChatRequest {
        command_id: interrupted_request.command_id.clone(),
        ..request("Native staged sibling thread")
    };
    let next = start(LEFT, &successor)?;
    let other = start(RIGHT, &sibling)?;
    wait_for_prefix(LEFT, &successor, next)?;
    wait_for_prefix(RIGHT, &sibling, other)?;
    if session.project_run_start(LEFT, &interrupted_request)? != stopped {
        return Err("A new partial resurrected the canceled run.");
    }
    empty_history(LEFT)?;
    empty_history(RIGHT)?;

    for (thread, request) in [(LEFT, &successor), (RIGHT, &sibling)] {
        let finished = wait_for(
            session,
            thread,
            &request.command_id,
            session.project_run_status(thread, &request.command_id)?,
            |current| current.phase == RunPhase::Completed,
        )?;
        let turn = finished
            .turn
            .as_ref()
            .ok_or("The completed staged wire run had no committed turn.")?;
        let history = session.project_chat_history(thread, None)?;
        if finished.text != WIRE_REPLY
            || finished.provider_acknowledged
            || turn.reply != WIRE_REPLY
            || turn.ordinal != 1
            || !turn.matches_submission(request)
            || history.before.is_some()
            || history.turns.as_slice() != std::slice::from_ref(turn)
            || session.project_run_start(thread, request)? != finished
            || session.project_run_stop(thread, &request.command_id)? != finished
        {
            return Err("The staged completion did not match its authoritative isolated history.");
        }
    }
    if session.project_run_status(LEFT, &interrupted_request.command_id)? != stopped
        || session.project_snapshot()? != catalog
    {
        return Err(
            "The staged runs changed the prior Stop receipt or unrelated catalog metadata.",
        );
    }

    println!(
        "Native staged ACP acknowledgement, streaming, Stop-after-prefix, and isolated history verified."
    );
    Ok(())
}

/// Exercise the plan-enabled staged wire fixture without changing the text-only smoke.
pub fn check_wire_stream_plan(session: &Session) -> Result<(), &'static str> {
    const PROJECT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647100";
    const LEFT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
    const RIGHT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
    const STAGED_PREFIX: &str = "Generated ACP preview reply.";

    if !session.is_generated_project_composer()
        || !session.can_read_projects()
        || !session.can_chat_projects()
        || session.can_edit_projects()
        || session.can_manage_project_drafts()
    {
        return Err("Use the isolated staged wire plan fixture.");
    }
    let catalog = session.project_snapshot()?;
    if catalog.projects.len() != 1
        || catalog.projects[0].id != PROJECT
        || catalog.threads.len() != 2
        || ![LEFT, RIGHT].iter().all(|id| {
            catalog.threads.iter().any(|row| {
                row.id == *id && row.project_id == PROJECT && row.archived_sequence.is_none()
            })
        })
    {
        return Err("The plan fixture did not return its isolated two-thread catalog.");
    }
    let empty = |thread| -> Result<(), &'static str> {
        let page = session.project_chat_history(thread, None)?;
        if page.before.is_some() || !page.turns.is_empty() {
            return Err("A provisional staged plan or reply appeared in committed history.");
        }
        Ok(())
    };
    empty(LEFT)?;
    empty(RIGHT)?;

    let wait_plan = |thread: &str,
                     command: &str,
                     run: RunSnapshot,
                     revision: u64,
                     [first, second]: [PlanStepStatus; 2]| {
        let live = wait_for(session, thread, command, run, |status| {
            status.phase == RunPhase::Running
                && status.text == STAGED_PREFIX
                && status.provider_acknowledged
                && status
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.revision >= revision)
        })?;
        let plan = live.plan.as_ref().ok_or("Missing staged wire plan.")?;
        if plan.revision != revision
            || live.turn.is_some()
            || live.permission.is_some()
            || !plan
                .steps
                .iter()
                .map(|step| (step.text.as_str(), step.status))
                .eq([
                    ("Read synthetic preview context", first),
                    ("Prepare the generated reply", second),
                ])
        {
            return Err("The staged wire plan did not match its exact typed revision.");
        }
        Ok(live)
    };
    let request = ChatRequest {
        command_id: Uuid::new_v4().to_string(),
        text: "Generated wire plan to interrupt".into(),
        profile: ProjectAcpProfile::CurrentNew,
        model: ProjectAcpModel::Alternate,
        mode: ProjectAcpMode::Selected,
    };
    let first_steps = [PlanStepStatus::Running, PlanStepStatus::Pending];
    wait_plan(
        LEFT,
        &request.command_id,
        session.project_run_start(LEFT, &request)?,
        1,
        first_steps,
    )?;
    let stopped = session.project_run_stop(LEFT, &request.command_id)?;
    if stopped.phase != RunPhase::Stopped
        || stopped.plan.is_some()
        || stopped.provider_acknowledged
        || stopped.turn.is_some()
        || !stopped.text.is_empty()
        || session.project_run_start(LEFT, &request)? != stopped
        || session
            .project_run_status(RIGHT, &request.command_id)
            .is_ok()
    {
        return Err("An interrupted staged wire plan leaked or was not thread-scoped.");
    }
    empty(LEFT)?;
    empty(RIGHT)?;

    // Reuse the client command ID on the sibling to exercise the plan's binding.
    let sibling = ChatRequest {
        text: "Generated sibling wire plan to complete".into(),
        ..request.clone()
    };
    let first = wait_plan(
        RIGHT,
        &sibling.command_id,
        session.project_run_start(RIGHT, &sibling)?,
        1,
        first_steps,
    )?;
    let second = wait_plan(
        RIGHT,
        &sibling.command_id,
        first,
        2,
        [PlanStepStatus::Completed, PlanStepStatus::Completed],
    )?;
    empty(RIGHT)?;
    let finished = wait_for(session, RIGHT, &sibling.command_id, second, |status| {
        status.phase == RunPhase::Completed
    })?;
    let turn = finished
        .turn
        .as_ref()
        .ok_or("The completed staged wire plan had no committed reply.")?;
    let history = session.project_chat_history(RIGHT, None)?;
    if finished.plan.is_some()
        || finished.provider_acknowledged
        || finished.text != WIRE_REPLY
        || turn.reply != WIRE_REPLY
        || turn.ordinal != 1
        || !turn.matches_submission(&sibling)
        || history.before.is_some()
        || history.turns.as_slice() != std::slice::from_ref(turn)
        || session.project_run_start(RIGHT, &sibling)? != finished
        || session.project_run_status(LEFT, &request.command_id)? != stopped
        || session.project_snapshot()? != catalog
    {
        return Err("Staged plan settlement changed the isolated run history or catalog.");
    }
    empty(LEFT)?;

    println!("Native staged ACP wire plan revisions, Stop, and authoritative history verified.");
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum IsolatedMode {
    Generated,
    WireOne,
    WireTwo,
}

fn check_isolated(session: &Session, mode: IsolatedMode) -> Result<(), &'static str> {
    const PROJECT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647100";
    const STOP: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
    const COMPLETE: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
    if !session.is_generated_project_composer()
        || !session.can_read_projects()
        || !session.can_chat_projects()
        || session.can_edit_projects()
        || session.can_manage_project_drafts()
    {
        return Err("The generated composer did not advertise its isolated capability.");
    }
    let catalog = session.project_snapshot()?;
    if catalog.projects.len() != 1
        || catalog.projects[0].id != PROJECT
        || catalog.threads.len() != 2
        || ![STOP, COMPLETE].iter().all(|id| {
            catalog.threads.iter().any(|thread| {
                thread.id == *id
                    && thread.project_id == PROJECT
                    && thread.archived_sequence.is_none()
            })
        })
    {
        return Err("The generated composer did not return its isolated catalog.");
    }
    for id in [STOP, COMPLETE] {
        if session.project_composer_preferences(id)? != Default::default()
            || !session.project_chat_history(id, None)?.turns.is_empty()
        {
            return Err("Use a fresh generated composer with default choices for this check.");
        }
    }

    let stop_request = ChatRequest {
        command_id: Uuid::new_v4().to_string(),
        text: "Stop this generated turn".into(),
        profile: ProjectAcpProfile::CurrentNew,
        model: ProjectAcpModel::Alternate,
        mode: ProjectAcpMode::Selected,
    };
    let started = session.project_run_start(STOP, &stop_request)?;
    if started.phase != RunPhase::Running || !started.text.is_empty() {
        return Err("The generated composer did not begin running without exposing a reply.");
    }
    let stopped = session.project_run_stop(STOP, &stop_request.command_id)?;
    if stopped.phase != RunPhase::Stopped
        || !stopped.text.is_empty()
        || session.project_run_status(STOP, &stop_request.command_id)? != stopped
        || session.project_run_start(STOP, &stop_request)? != stopped
        || !session.project_chat_history(STOP, None)?.turns.is_empty()
    {
        return Err("The stopped generated turn was not stable and excluded from history.");
    }

    let complete_request = ChatRequest {
        text: "Complete this generated café turn".into(),
        // The same command UUID is permitted in a differently scoped thread.
        ..stop_request.clone()
    };
    let started = session.project_run_start(COMPLETE, &complete_request)?;
    if started.phase != RunPhase::Running {
        return Err("The second generated thread did not start independently.");
    }
    let completed = wait_for(
        session,
        COMPLETE,
        &complete_request.command_id,
        started,
        |run| run.phase == RunPhase::Completed,
    )?;
    let turn = completed
        .turn
        .as_ref()
        .ok_or("Completed generated turn is missing.")?;
    if turn.ordinal != 1
        || !turn.matches_submission(&complete_request)
        || session.project_run_start(COMPLETE, &complete_request)? != completed
        || session.project_run_stop(COMPLETE, &complete_request.command_id)? != completed
        || session
            .project_chat_history(COMPLETE, None)?
            .turns
            .as_slice()
            != std::slice::from_ref(turn)
        || !session
            .project_chat_history(COMPLETE, Some(1))?
            .turns
            .is_empty()
    {
        return Err("The completed generated turn did not match its durable history.");
    }
    if mode != IsolatedMode::Generated && turn.reply != WIRE_REPLY {
        return Err("The reply did not match the isolated ACP wire peer.");
    }
    if mode == IsolatedMode::WireOne {
        let changed = ChatRequest {
            text: "An edited retry must not replace the admitted wire prompt".into(),
            ..complete_request.clone()
        };
        let second = ChatRequest {
            command_id: Uuid::new_v4().to_string(),
            ..changed.clone()
        };
        for id in [STOP, COMPLETE] {
            for rejected in [&changed, &second] {
                if session.project_run_start(id, rejected)
                    != Err(crate::thread::GENERATED_COMPOSER_CONFLICT)
                {
                    return Err("The ACP wire preview accepted an edited retry or a second turn.");
                }
            }
        }
        println!("Native ACP wire composer verified first-turn Send, Stop, replay, and history.");
        return Ok(());
    }
    let next_request = ChatRequest {
        command_id: Uuid::new_v4().to_string(),
        text: "Continue after the previous generated turn".into(),
        ..stop_request.clone()
    };
    let after_stop = session.project_run_start(STOP, &next_request)?;
    let after_complete = session.project_run_start(COMPLETE, &next_request)?;
    if after_stop.phase != RunPhase::Running
        || after_complete.phase != RunPhase::Running
        || !after_stop.text.is_empty()
        || !after_complete.text.is_empty()
        || session.project_run_start(STOP, &stop_request)? != stopped
        || session.project_run_stop(COMPLETE, &complete_request.command_id)? != completed
        || session
            .project_run_status(COMPLETE, &next_request.command_id)?
            .phase
            != RunPhase::Running
    {
        return Err("A prior generated receipt changed or disturbed its running successor.");
    }

    let stopped_second = session.project_run_stop(COMPLETE, &next_request.command_id)?;
    if stopped_second.phase != RunPhase::Stopped
        || stopped_second.turn.is_some()
        || !stopped_second.text.is_empty()
        || session.project_run_status(COMPLETE, &next_request.command_id)? != stopped_second
        || session.project_run_start(COMPLETE, &next_request)? != stopped_second
        || session
            .project_chat_history(COMPLETE, Some(2))?
            .turns
            .as_slice()
            != std::slice::from_ref(turn)
    {
        return Err("The second generated Stop changed the completed history.");
    }
    let completed_second = wait_for(session, STOP, &next_request.command_id, after_stop, |run| {
        run.phase == RunPhase::Completed
    })?;
    let dense = completed_second
        .turn
        .as_ref()
        .ok_or("Completed second generated turn is missing.")?;
    if dense.ordinal != 1
        || !dense.matches_submission(&next_request)
        || (mode == IsolatedMode::WireTwo && dense.reply != WIRE_REPLY)
        || session.project_run_start(STOP, &next_request)? != completed_second
        || session.project_run_stop(STOP, &next_request.command_id)? != completed_second
        || session
            .project_chat_history(STOP, Some(2))?
            .turns
            .as_slice()
            != std::slice::from_ref(dense)
        || !session
            .project_chat_history(STOP, Some(1))?
            .turns
            .is_empty()
    {
        return Err("A stopped predecessor left a gap in the second generated reply's history.");
    }

    if mode == IsolatedMode::WireTwo {
        for (id, first_request, original, history_turn) in [
            (STOP, &stop_request, &stopped, dense),
            (COMPLETE, &complete_request, &completed, turn),
        ] {
            let modified_first = ChatRequest {
                text: "An edited first retry must still be refused".into(),
                ..first_request.clone()
            };
            let history = session.project_chat_history(id, None)?;
            if history.before.is_some()
                || history.turns.as_slice() != std::slice::from_ref(history_turn)
                || session.project_run_start(id, first_request)? != *original
                || session.project_run_status(id, &first_request.command_id)? != *original
                || session.project_run_start(id, &modified_first)
                    != Err(crate::thread::GENERATED_COMPOSER_CONFLICT)
            {
                return Err("The second wire terminal changed its predecessor or durable history.");
            }
        }
    }

    let changed = ChatRequest {
        text: "An edited retry must not replace an admitted prompt".into(),
        ..next_request.clone()
    };
    let third = ChatRequest {
        command_id: Uuid::new_v4().to_string(),
        ..next_request
    };
    for id in [STOP, COMPLETE] {
        for rejected in [&changed, &third] {
            if session.project_run_start(id, rejected)
                != Err(crate::thread::GENERATED_COMPOSER_CONFLICT)
            {
                return Err("The generated composer accepted a changed retry or a third turn.");
            }
        }
    }
    match mode {
        IsolatedMode::Generated => println!(
            "Native generated composer verified two turns per thread, Stop, replay, and dense history."
        ),
        IsolatedMode::WireTwo => println!(
            "Native ACP wire composer verified two turns per thread, both Stop orders, exact replay, and dense history."
        ),
        IsolatedMode::WireOne => unreachable!("the separate one-turn check already returned"),
    }
    Ok(())
}

#[cfg(test)]
mod reopen_tests {
    use super::*;

    #[test]
    fn reopened_history_requires_the_exact_committed_rows_with_no_stopped_row() {
        let expected = expected_turns();
        let mut page = ChatPage {
            turns: expected.to_vec(),
            before: None,
        };
        assert!(exact_reopened_history(&page, &expected));
        page.turns[0].command_id = CHECK_STOP.into();
        assert!(!exact_reopened_history(&page, &expected));
        page.turns = expected.to_vec();
        page.turns[1].profile = ProjectAcpProfile::LegacyLoad;
        assert!(!exact_reopened_history(&page, &expected));
        page.turns = expected.to_vec();
        page.before = Some(1);
        assert!(!exact_reopened_history(&page, &expected));
    }
}
