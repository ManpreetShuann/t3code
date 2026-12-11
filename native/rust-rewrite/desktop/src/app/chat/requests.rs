//! Approvals and user-input questions the agent is waiting on.
//!
//! `derive_pending` is client-runtime `state/threadRequests.ts`
//! `derivePendingThreadRequests`; the answer handling is
//! `state/pendingUserInput.ts` without attachments; the command bodies are the
//! ones `operations/commands.ts` dispatches.

use serde_json::{Map, Value, json};

use crate::live::commands::new_id;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ApprovalOption {
    pub(crate) decision: String,
    pub(crate) label: String,
    pub(crate) warning: Option<String>,
}

/// ComposerPendingApprovalActions DEFAULT_APPROVAL_OPTIONS.
pub(crate) fn default_approval_options() -> Vec<ApprovalOption> {
    [
        ("cancel", "Cancel"),
        ("decline", "Decline"),
        ("acceptForSession", "Always allow this session"),
        ("accept", "Approve"),
    ]
    .into_iter()
    .map(|(decision, label)| ApprovalOption {
        decision: decision.into(),
        label: label.into(),
        warning: None,
    })
    .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingApproval {
    pub(crate) request_id: String,
    pub(crate) kind: String,
    pub(crate) detail: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) app_name: Option<String>,
    pub(crate) options: Vec<ApprovalOption>,
    pub(crate) live: bool,
    pub(crate) supports_feedback: bool,
}

impl PendingApproval {
    /// The buttons that sit in the row: Decline and Approve. The rest go behind the menu.
    pub(crate) fn primary_options(&self) -> Vec<&ApprovalOption> {
        self.options
            .iter()
            .filter(|option| matches!(option.decision.as_str(), "decline" | "accept"))
            .collect()
    }

    pub(crate) fn more_options(&self) -> Vec<&ApprovalOption> {
        self.options
            .iter()
            .filter(|option| !matches!(option.decision.as_str(), "decline" | "accept"))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuestionOption {
    pub(crate) label: String,
    pub(crate) description: String,
    pub(crate) value: Option<String>,
}

impl QuestionOption {
    /// An option with a provider value answers with it exactly; one without answers with its label.
    pub(crate) fn answer(&self) -> &str {
        self.value.as_deref().unwrap_or(&self.label)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Question {
    pub(crate) id: String,
    pub(crate) header: String,
    pub(crate) question: String,
    pub(crate) options: Vec<QuestionOption>,
    pub(crate) multi_select: bool,
    pub(crate) min_selections: Option<usize>,
    pub(crate) allow_custom_answer: Option<bool>,
    pub(crate) initial_answer: Option<String>,
    pub(crate) required: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingUserInput {
    pub(crate) request_id: String,
    pub(crate) questions: Vec<Question>,
    pub(crate) live: bool,
    pub(crate) dismissible: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Pending {
    pub(crate) approvals: Vec<PendingApproval>,
    pub(crate) user_inputs: Vec<PendingUserInput>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn question_of(value: &Value) -> Option<Question> {
    Some(Question {
        id: text(value, "id")?,
        header: text(value, "header").unwrap_or_default(),
        question: text(value, "question").unwrap_or_default(),
        options: value
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        Some(QuestionOption {
                            label: text(option, "label")?,
                            description: text(option, "description").unwrap_or_default(),
                            value: option
                                .get("value")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        multi_select: value
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        min_selections: value
            .get("minSelections")
            .and_then(Value::as_u64)
            .map(|count| count as usize),
        allow_custom_answer: value.get("allowCustomAnswer").and_then(Value::as_bool),
        initial_answer: value
            .get("initialAnswer")
            .and_then(Value::as_str)
            .map(str::to_owned),
        required: value.get("required").and_then(Value::as_bool),
    })
}

fn options_of(item: &Value) -> Option<Vec<ApprovalOption>> {
    let options = item.get("options")?.as_array()?;
    Some(
        options
            .iter()
            .filter_map(|option| {
                Some(ApprovalOption {
                    decision: text(option, "decision")?,
                    label: text(option, "label")?,
                    warning: text(option, "warning"),
                })
            })
            .collect(),
    )
}

/// The requests still waiting on the user, oldest first. A request whose turn
/// item has not arrived yet is held back when it needs one (a question) and
/// shown bare when it does not (an approval).
pub(crate) fn derive_pending<'a>(
    requests: impl Iterator<Item = &'a Value>,
    items: &[&Value],
) -> Pending {
    let mut pending: Vec<&Value> = requests
        .filter(|request| request.get("status").and_then(Value::as_str) == Some("pending"))
        .collect();
    pending.sort_by(|a, b| {
        let created = |request: &Value| request.get("createdAt").and_then(Value::as_str).map(str::to_owned);
        created(a)
            .cmp(&created(b))
            .then_with(|| text(a, "id").cmp(&text(b, "id")))
    });
    let item_for = |kind: &str, request_id: &str| {
        items.iter().rev().copied().find(|item| {
            item.get("type").and_then(Value::as_str) == Some(kind)
                && item.get("requestId").and_then(Value::as_str) == Some(request_id)
        })
    };
    let mut out = Pending::default();
    for request in pending {
        let Some(request_id) = text(request, "id") else {
            continue;
        };
        let capability = request
            .get("responseCapability")
            .and_then(|capability| capability.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let kind = text(request, "kind").unwrap_or_default();
        if kind == "user_input" {
            let Some(item) = item_for("user_input_request", &request_id) else {
                continue;
            };
            let message_mode = item.get("responseMode").and_then(Value::as_str) == Some("message")
                || capability == "message";
            out.user_inputs.push(PendingUserInput {
                request_id,
                questions: item
                    .get("questions")
                    .and_then(Value::as_array)
                    .map(|questions| questions.iter().filter_map(question_of).collect())
                    .unwrap_or_default(),
                live: capability == "live",
                dismissible: message_mode,
            });
            continue;
        }
        if matches!(kind.as_str(), "auth_refresh" | "dynamic_tool_call") {
            continue;
        }
        let item = item_for("approval_request", &request_id);
        out.approvals.push(PendingApproval {
            request_id,
            kind,
            detail: item.and_then(|item| text(item, "prompt")),
            reason: item.and_then(|item| text(item, "reason")),
            app_name: item.and_then(|item| text(item, "appName")),
            options: item
                .and_then(options_of)
                .unwrap_or_else(default_approval_options),
            live: capability == "live",
            supports_feedback: request
                .get("responseCapability")
                .and_then(|capability| capability.get("supportsFeedback"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && capability == "live",
        });
    }
    out
}

/// A request the provider can no longer answer.
pub(crate) const NOT_RESUMABLE: &str =
    "Provider process is gone. Interrupt or restart the run to respond.";

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Draft {
    pub(crate) selected: Vec<String>,
    pub(crate) custom: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Answer {
    One(String),
    Many(Vec<String>),
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn resolve_option_value(question: &Question, value: &str) -> Option<String> {
    if question
        .options
        .iter()
        .any(|option| option.value.as_deref() == Some(value))
    {
        return Some(value.to_owned());
    }
    let label = value.trim();
    (!label.is_empty()
        && question
            .options
            .iter()
            .any(|option| option.value.is_none() && option.label.trim() == label))
    .then(|| label.to_owned())
}

/// The draft's selections that name an offered option, deduplicated, in selection order.
pub(crate) fn normalize_selected(question: &Question, selected: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in selected {
        if let Some(resolved) = resolve_option_value(question, value)
            && !out.contains(&resolved)
        {
            out.push(resolved);
        }
    }
    out
}

/// The answer to submit for one question, or None while it is unanswered.
pub(crate) fn resolve_answer(question: &Question, draft: Option<&Draft>) -> Option<Answer> {
    let selections_required =
        question.multi_select && question.required == Some(true) && question.min_selections.is_some();
    let custom_draft = draft.and_then(|draft| draft.custom.as_deref());
    let custom = if question.allow_custom_answer == Some(false) {
        None
    } else if question.initial_answer.is_some() {
        custom_draft.map(str::to_owned)
    } else {
        trimmed(custom_draft)
    };
    if let Some(custom) = &custom
        && !custom.is_empty()
        && !selections_required
    {
        return Some(Answer::One(custom.clone()));
    }
    if question.required == Some(false) && question.options.is_empty() {
        return Some(Answer::One(String::new()));
    }
    let selected = normalize_selected(question, draft.map_or(&[][..], |draft| draft.selected.as_slice()));
    if question.multi_select {
        if selected.is_empty() {
            return if selections_required {
                None
            } else if let Some(custom) = custom {
                Some(Answer::One(custom))
            } else if question.required == Some(true) {
                None
            } else {
                Some(Answer::Many(Vec::new()))
            };
        }
        return (selected.len() >= question.min_selections.unwrap_or(1))
            .then_some(Answer::Many(selected));
    }
    selected.into_iter().next().map(Answer::One).or(custom.map(Answer::One))
}

pub(crate) fn set_custom_answer(question: &Question, draft: Option<&Draft>, custom: &str) -> Draft {
    if question.allow_custom_answer == Some(false) {
        return draft.cloned().unwrap_or_default();
    }
    let selected = if question.initial_answer.is_some() || !custom.trim().is_empty() {
        Vec::new()
    } else {
        normalize_selected(question, draft.map_or(&[][..], |draft| draft.selected.as_slice()))
    };
    Draft {
        selected,
        custom: Some(custom.to_owned()),
    }
}

pub(crate) fn is_selected(question: &Question, draft: Option<&Draft>, value: &str) -> bool {
    if question.allow_custom_answer != Some(false)
        && trimmed(draft.and_then(|draft| draft.custom.as_deref())).is_some()
    {
        return false;
    }
    resolve_option_value(question, value).is_some_and(|resolved| {
        normalize_selected(question, draft.map_or(&[][..], |draft| draft.selected.as_slice())).contains(&resolved)
    })
}

/// Toggles an offered option. An unknown option returns the draft unchanged.
pub(crate) fn toggle_option(question: &Question, draft: Option<&Draft>, value: &str) -> Draft {
    let Some(resolved) = resolve_option_value(question, value) else {
        return draft.cloned().unwrap_or_default();
    };
    if question.multi_select {
        let mut selected = normalize_selected(question, draft.map_or(&[][..], |draft| draft.selected.as_slice()));
        match selected.iter().position(|entry| *entry == resolved) {
            Some(index) => {
                selected.remove(index);
            }
            None => selected.push(resolved),
        }
        return Draft {
            selected,
            custom: Some(String::new()),
        };
    }
    Draft {
        selected: vec![resolved],
        custom: Some(String::new()),
    }
}

/// The answers keyed by question id, or None while a question still needs one.
/// An optional single choice left unselected is skipped.
pub(crate) fn build_answers(
    questions: &[Question],
    drafts: &std::collections::HashMap<String, Draft>,
) -> Option<Value> {
    let mut answers = Map::new();
    for question in questions {
        match resolve_answer(question, drafts.get(&question.id)) {
            Some(Answer::One(answer)) => {
                answers.insert(question.id.clone(), Value::String(answer));
            }
            Some(Answer::Many(answer)) => {
                answers.insert(question.id.clone(), json!(answer));
            }
            None if question.required == Some(false) => {}
            None => return None,
        }
    }
    Some(Value::Object(answers))
}

/// operations/commands.ts `respondToThreadApproval`.
pub(crate) fn approval_response(
    thread_id: &str,
    request_id: &str,
    decision: &str,
    feedback: Option<&str>,
) -> Value {
    let mut command = json!({
        "type": "runtime-request.respond",
        "commandId": new_id(),
        "threadId": thread_id,
        "requestId": request_id,
        "decision": decision,
    });
    if let Some(feedback) = feedback {
        command["feedback"] = json!(feedback);
    }
    command
}

/// operations/commands.ts `respondToThreadUserInput`.
pub(crate) fn user_input_response(thread_id: &str, request_id: &str, answers: Value) -> Value {
    json!({
        "type": "runtime-request.respond",
        "commandId": new_id(),
        "threadId": thread_id,
        "requestId": request_id,
        "answers": answers,
    })
}

/// ComposerPendingUserInputPanel digit shortcuts: `1` to `9` pick the option
/// at that position, when there is one.
pub(crate) fn digit_option(key: &str, option_count: usize) -> Option<usize> {
    let mut chars = key.chars();
    let digit = chars.next()?.to_digit(10)?;
    if chars.next().is_some() || digit == 0 {
        return None;
    }
    let position = digit as usize - 1;
    (position < option_count).then_some(position)
}

/// The prefix `proposedPlan.ts` puts before a plan sent for implementation.
pub(crate) const PLAN_IMPLEMENTATION_PROMPT_PREFIX: &str = "PLEASE IMPLEMENT THIS PLAN:\n";

/// `startThreadTurn` with `sourceProposedPlan`: the plan's markdown as the
/// message, and `sourcePlanRef` naming the plan it came from.
pub(crate) fn plan_implementation(thread_id: &str, plan_id: &str, markdown: &str) -> Value {
    let mut command = crate::live::commands::message_dispatch(
        &new_id(),
        thread_id,
        &new_id(),
        &format!("{PLAN_IMPLEMENTATION_PROMPT_PREFIX}{markdown}"),
        None,
        None,
    );
    command["sourcePlanRef"] = json!({"threadId": thread_id, "planId": plan_id});
    command
}

/// operations/commands.ts `dismissThreadUserInput`.
pub(crate) fn dismiss_user_input(thread_id: &str, request_id: &str) -> Value {
    json!({
        "type": "thread.user-input.dismiss",
        "commandId": new_id(),
        "threadId": thread_id,
        "requestId": request_id,
    })
}

/// operations/commands.ts `revertThreadCheckpoint` with a checkpoint and scope in hand.
pub(crate) fn checkpoint_rollback(
    thread_id: &str,
    scope_id: &str,
    checkpoint_id: &str,
    restore_files: Option<bool>,
) -> Value {
    let mut command = json!({
        "type": "checkpoint.rollback",
        "commandId": new_id(),
        "threadId": thread_id,
        "scopeId": scope_id,
        "checkpointId": checkpoint_id,
    });
    if let Some(restore) = restore_files {
        command["restoreFiles"] = json!(restore);
    }
    command
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn question(value: Value) -> Question {
        question_of(&value).expect("a question")
    }

    fn choice() -> Question {
        question(json!({"id": "q1", "header": "H", "question": "Which?",
            "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b", "value": "b-value"}]}))
    }

    #[test]
    fn pending_requests_pair_with_their_turn_items_and_skip_the_rest() {
        let requests = [
            json!({"id": "r2", "kind": "command", "status": "pending", "createdAt": "2026-01-01T00:00:02Z",
                "responseCapability": {"type": "live", "supportsFeedback": true}}),
            json!({"id": "r1", "kind": "user_input", "status": "pending", "createdAt": "2026-01-01T00:00:01Z",
                "responseCapability": {"type": "message"}}),
            json!({"id": "r3", "kind": "command", "status": "resolved", "createdAt": "2026-01-01T00:00:03Z"}),
            json!({"id": "r4", "kind": "auth_refresh", "status": "pending", "createdAt": "2026-01-01T00:00:04Z"}),
            json!({"id": "r5", "kind": "user_input", "status": "pending", "createdAt": "2026-01-01T00:00:05Z",
                "responseCapability": {"type": "live"}}),
        ];
        let items = [
            json!({"id": "i1", "type": "user_input_request", "requestId": "r1",
                "questions": [{"id": "q1", "header": "H", "question": "Q", "options": []}]}),
            json!({"id": "i2", "type": "approval_request", "requestId": "r2", "prompt": "Run ls?",
                "reason": "needs shell", "options": [{"decision": "decline", "label": "No"}, {"decision": "accept", "label": "Yes", "warning": "careful"}]}),
        ];
        let refs: Vec<&Value> = items.iter().collect();
        let pending = derive_pending(requests.iter(), &refs);
        assert_eq!(pending.user_inputs.len(), 1, "r5 has no item yet");
        assert!(pending.user_inputs[0].dismissible);
        assert!(!pending.user_inputs[0].live);
        let [approval] = pending.approvals.as_slice() else {
            panic!("one approval");
        };
        assert_eq!(approval.detail.as_deref(), Some("Run ls?"));
        assert_eq!(approval.options.len(), 2);
        assert_eq!(approval.options[1].warning.as_deref(), Some("careful"));
        assert!(approval.live && approval.supports_feedback);
    }

    #[test]
    fn an_approval_without_options_offers_the_four_defaults_split_primary_and_more() {
        let requests = [json!({"id": "r", "kind": "file_change", "status": "pending",
            "responseCapability": {"type": "not_resumable"}})];
        let pending = derive_pending(requests.iter(), &[]);
        let approval = &pending.approvals[0];
        assert!(!approval.live);
        let primary: Vec<_> = approval.primary_options().iter().map(|o| o.decision.as_str()).collect();
        let more: Vec<_> = approval.more_options().iter().map(|o| o.decision.as_str()).collect();
        assert_eq!(primary, ["decline", "accept"]);
        assert_eq!(more, ["cancel", "acceptForSession"]);
    }

    #[test]
    fn a_single_choice_answers_with_its_value_or_its_label() {
        let q = choice();
        let mut drafts = HashMap::new();
        assert_eq!(build_answers(std::slice::from_ref(&q), &drafts), None);
        drafts.insert("q1".to_owned(), toggle_option(&q, None, "b-value"));
        assert_eq!(
            build_answers(std::slice::from_ref(&q), &drafts),
            Some(json!({"q1": "b-value"}))
        );
        drafts.insert("q1".to_owned(), toggle_option(&q, drafts.get("q1"), "A"));
        assert_eq!(build_answers(std::slice::from_ref(&q), &drafts), Some(json!({"q1": "A"})));
        assert_eq!(toggle_option(&q, None, "nope"), Draft::default());
    }

    #[test]
    fn a_custom_answer_replaces_the_selection_and_deselects_the_options() {
        let q = choice();
        let picked = toggle_option(&q, None, "A");
        let typed = set_custom_answer(&q, Some(&picked), "  something else ");
        assert!(!is_selected(&q, Some(&typed), "A"));
        assert_eq!(resolve_answer(&q, Some(&typed)), Some(Answer::One("something else".into())));
        let blank = set_custom_answer(&q, Some(&picked), "  ");
        assert!(is_selected(&q, Some(&blank), "A"));
        let locked = question(json!({"id": "q", "header": "h", "question": "q", "allowCustomAnswer": false,
            "options": [{"label": "A", "description": "a"}]}));
        assert_eq!(set_custom_answer(&locked, None, "x"), Draft::default());
    }

    #[test]
    fn multi_select_collects_in_order_and_honours_the_minimum() {
        let q = question(json!({"id": "m", "header": "h", "question": "q", "multiSelect": true, "minSelections": 2, "required": true,
            "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b"}, {"label": "C", "description": "c"}]}));
        let one = toggle_option(&q, None, "C");
        assert_eq!(resolve_answer(&q, Some(&one)), None);
        let two = toggle_option(&q, Some(&one), "A");
        assert_eq!(resolve_answer(&q, Some(&two)), Some(Answer::Many(vec!["C".into(), "A".into()])));
        let back = toggle_option(&q, Some(&two), "C");
        assert_eq!(back.selected, ["A"]);
        let optional = question(json!({"id": "m", "header": "h", "question": "q", "multiSelect": true,
            "options": [{"label": "A", "description": "a"}]}));
        assert_eq!(resolve_answer(&optional, None), Some(Answer::Many(Vec::new())));
    }

    #[test]
    fn optional_questions_without_an_answer_are_skipped() {
        let optional = question(json!({"id": "o", "header": "h", "question": "q", "required": false,
            "options": [{"label": "A", "description": "a"}]}));
        let required = choice();
        let mut drafts = HashMap::new();
        drafts.insert("q1".to_owned(), toggle_option(&required, None, "A"));
        let both = [required, optional];
        assert_eq!(build_answers(&both, &drafts), Some(json!({"q1": "A"})));
    }

    #[test]
    fn digits_pick_the_option_at_that_position() {
        assert_eq!(digit_option("1", 3), Some(0));
        assert_eq!(digit_option("3", 3), Some(2));
        assert_eq!(digit_option("4", 3), None);
        assert_eq!(digit_option("0", 3), None);
        assert_eq!(digit_option("enter", 3), None);
        assert_eq!(digit_option("12", 20), None);
    }

    #[test]
    fn implementing_a_plan_sends_its_markdown_and_names_its_source() {
        let command = plan_implementation("t1", "plan-9", "# Do it\n- a");
        assert_eq!(command["type"], "message.dispatch");
        assert_eq!(command["text"], "PLEASE IMPLEMENT THIS PLAN:\n# Do it\n- a");
        assert_eq!(command["sourcePlanRef"], json!({"threadId": "t1", "planId": "plan-9"}));
        assert_eq!(command["threadId"], "t1");
    }

    #[test]
    fn the_command_bodies_are_the_originals() {
        let approve = approval_response("t1", "r1", "accept", None);
        assert_eq!(approve["type"], "runtime-request.respond");
        assert_eq!(approve["decision"], "accept");
        assert!(approve.get("feedback").is_none());
        assert!(approve["commandId"].as_str().is_some_and(|id| id.len() == 36));
        let decline = approval_response("t1", "r1", "decline", Some("no thanks"));
        assert_eq!(decline["feedback"], "no thanks");
        let answered = user_input_response("t1", "r2", json!({"q1": "A"}));
        assert_eq!(answered["answers"], json!({"q1": "A"}));
        assert!(answered.get("decision").is_none());
        let dismissed = dismiss_user_input("t1", "r2");
        assert_eq!(dismissed["type"], "thread.user-input.dismiss");
        let rollback = checkpoint_rollback("t1", "s1", "c1", Some(false));
        assert_eq!(
            (rollback["scopeId"].clone(), rollback["checkpointId"].clone(), rollback["restoreFiles"].clone()),
            (json!("s1"), json!("c1"), json!(false))
        );
        assert!(checkpoint_rollback("t1", "s1", "c1", None).get("restoreFiles").is_none());
    }
}
