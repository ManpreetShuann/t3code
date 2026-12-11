//! Work-log entries: how a tool call, edit, search or thought is labelled, and
//! how a run of them is summarised when it folds.
//!
//! Ports `liveWorkEntryLabel` (MessagesTimeline.logic.ts) and
//! `summarizeToolGroup` / `toolGroupAction` / `toolGroupActionLabel` /
//! `joinClauses` (client-runtime work-log/presentation.ts). The original
//! classifies provider tools through registries of tool names and icons; this
//! port classifies by turn item type and the command's program, which covers
//! the items the Rust server projects, and leaves the integration and T3 MCP
//! tool sentences out.

use serde_json::Value;

use crate::app::icons::Icon;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lifecycle {
    InProgress,
    Completed,
    Failed,
    Declined,
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Action {
    Read,
    Edit,
    Command,
    FileSearch,
    CodeSearch,
    Search,
    Browser,
    Other,
    Update,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WorkEntry {
    pub(crate) id: String,
    pub(crate) item_type: String,
    pub(crate) lifecycle: Lifecycle,
    pub(crate) command: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) output: Option<String>,
    pub(crate) changed_files: Vec<String>,
    pub(crate) action: Action,
    pub(crate) failed: bool,
    pub(crate) created_at: Option<String>,
}

fn text(item: &Value, key: &str) -> Option<String> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn lifecycle_of(status: &str) -> Lifecycle {
    match status {
        "failed" => Lifecycle::Failed,
        "declined" => Lifecycle::Declined,
        "cancelled" | "interrupted" | "stopped" => Lifecycle::Stopped,
        "completed" => Lifecycle::Completed,
        _ => Lifecycle::InProgress,
    }
}

/// The item types the work log shows. Messages, plans, notices and errors have their own rows.
pub(crate) fn is_work_item(item_type: &str) -> bool {
    matches!(
        item_type,
        "reasoning"
            | "command_execution"
            | "file_change"
            | "file_search"
            | "web_search"
            | "dynamic_tool"
            | "approval_request"
            | "user_input_request"
            | "subagent"
    )
}

pub(crate) fn entry_of(item: &Value) -> Option<WorkEntry> {
    let item_type = item.get("type").and_then(Value::as_str)?;
    let status = item.get("status").and_then(Value::as_str).unwrap_or("");
    let lifecycle = lifecycle_of(status);
    let command = (item_type == "command_execution")
        .then(|| text(item, "input"))
        .flatten();
    let changed_files = if item_type == "file_change" {
        let from_changes: Vec<String> = item
            .get("changes")
            .and_then(Value::as_array)
            .map(|changes| {
                changes
                    .iter()
                    .filter_map(|change| {
                        change
                            .get("path")
                            .or_else(|| change.get("fileName"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if from_changes.is_empty() {
            text(item, "fileName").into_iter().collect()
        } else {
            from_changes
        }
    } else {
        Vec::new()
    };
    let action = match item_type {
        "command_execution" => Action::Command,
        "file_change" => Action::Edit,
        "file_search" => Action::CodeSearch,
        "web_search" => Action::Search,
        "dynamic_tool" => Action::Other,
        "approval_request" | "user_input_request" => Action::Update,
        "subagent" => Action::Other,
        _ => Action::Other,
    };
    let failed = lifecycle == Lifecycle::Failed
        || item
            .get("outputIndicatesFailure")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || item
            .get("exitCode")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0);
    let (detail, output) = match item_type {
        "reasoning" => (text(item, "text"), None),
        "command_execution" => (None, text(item, "output")),
        "file_change" => (None, text(item, "diffStr")),
        _ => (None, None),
    };
    Some(WorkEntry {
        id: text(item, "id")?,
        item_type: item_type.to_owned(),
        lifecycle,
        command,
        title: text(item, "title").or_else(|| text(item, "toolName")),
        detail,
        output,
        changed_files,
        action,
        failed,
        created_at: text(item, "startedAt").or_else(|| text(item, "createdAt")),
    })
}

/// liveActivityToolStatus: a live row reads in the present tense until its item settles.
fn status_of(entry: &WorkEntry, active: bool) -> Lifecycle {
    match entry.lifecycle {
        Lifecycle::Completed if active => Lifecycle::InProgress,
        other => other,
    }
}

/// `commandProgramName`, for the shapes agents emit: a program with arguments,
/// a leading `cd dir &&`, environment assignments, `sudo`/`env`/`time`, and a
/// shell wrapper (`bash -lc "..."`) around all of it.
pub(crate) fn program_name(command: &str) -> Option<String> {
    let mut command = command.trim().to_owned();
    for _ in 0..4 {
        let words = shell_words(&command);
        let program_index = words
            .iter()
            .position(|word| !is_env_assignment(word) && !matches!(word.as_str(), "sudo" | "env" | "time" | "nohup" | "command" | "exec"));
        let Some(index) = program_index else {
            return None;
        };
        let program = base_name(&words[index]);
        if matches!(program.as_str(), "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "fish") {
            let inner = words[index + 1..]
                .iter()
                .position(|word| word.starts_with('-') && word.contains('c') && !word.starts_with("--"))
                .and_then(|flag| words.get(index + 2 + flag));
            match inner {
                Some(inner) => {
                    command = inner.clone();
                    continue;
                }
                None => return Some(program),
            }
        }
        if program == "cd" || program == "pushd" {
            match command.find("&&").or_else(|| command.find(';')) {
                Some(split) => {
                    let rest = command[split..].trim_start_matches(['&', ';']).trim().to_owned();
                    if rest.is_empty() {
                        return Some(program);
                    }
                    command = rest;
                    continue;
                }
                None => return Some(program),
            }
        }
        return Some(program);
    }
    None
}

fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    })
}

fn base_name(word: &str) -> String {
    word.rsplit(['/', '\\']).next().unwrap_or(word).to_owned()
}

/// Split on whitespace, keeping a quoted run as one word without its quotes.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, c) => current.push(c),
        }
    }
    if started || !current.is_empty() {
        words.push(current);
    }
    words
}

/// The one line a work row shows.
pub(crate) fn entry_label(entry: &WorkEntry, active: bool) -> String {
    let status = status_of(entry, active);
    if entry.item_type == "reasoning" {
        let summary = entry
            .detail
            .as_deref()
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|text| !text.is_empty());
        return summary.unwrap_or_else(|| {
            if status == Lifecycle::InProgress { "Thinking" } else { "Thought" }.to_owned()
        });
    }
    if let Some(command) = &entry.command {
        return match program_name(command) {
            Some(program) => {
                let verb = match status {
                    Lifecycle::InProgress => "Running",
                    Lifecycle::Failed => "Failed",
                    Lifecycle::Declined => "Declined",
                    Lifecycle::Stopped => "Stopped",
                    Lifecycle::Completed => "Ran",
                };
                format!("{verb} {program}")
            }
            None => generic_command_label(status).to_owned(),
        };
    }
    if entry.item_type == "command_execution" {
        return generic_command_label(status).to_owned();
    }
    if let Some(title) = &entry.title {
        return title.clone();
    }
    match entry.action {
        Action::Edit => match entry.changed_files.as_slice() {
            [] => "Changed files".into(),
            [one] => format!("Changed {}", base_name(one)),
            many => format!("Changed {} files", many.len()),
        },
        Action::Search => "Searched the web".into(),
        Action::CodeSearch | Action::FileSearch => "Searched code".into(),
        Action::Update => match entry.item_type.as_str() {
            "approval_request" => "Approval requested".into(),
            "user_input_request" => "Asked a question".into(),
            _ => "Update".into(),
        },
        _ => "Used a tool".into(),
    }
}

fn generic_command_label(status: Lifecycle) -> &'static str {
    match status {
        Lifecycle::InProgress => "Running command",
        Lifecycle::Failed => "Failed command",
        Lifecycle::Declined => "Declined command",
        Lifecycle::Stopped => "Stopped command",
        Lifecycle::Completed => "Ran command",
    }
}

fn plural(count: usize, one: &str, other: &str, subject: &str) -> String {
    format!("{} {count} {}", if count == 1 { one } else { other }, subject)
}

fn action_count(action: Action, entries: &[&WorkEntry]) -> usize {
    if action != Action::Edit {
        return entries.len();
    }
    let mut files: Vec<&str> = Vec::new();
    let mut without = 0;
    for entry in entries {
        if entry.changed_files.is_empty() {
            without += 1;
        }
        for file in &entry.changed_files {
            if !files.contains(&file.as_str()) {
                files.push(file);
            }
        }
    }
    files.len() + without
}

fn action_label(action: Action, count: usize) -> String {
    let times = |one: &str, other: &str| {
        if count == 1 { one.to_owned() } else { format!("{other} {count} times") }
    };
    match action {
        Action::Read => format!("Read {count} {}", if count == 1 { "file" } else { "files" }),
        Action::Edit => format!("Changed {count} {}", if count == 1 { "file" } else { "files" }),
        Action::Command => plural(count, "Ran", "Ran", if count == 1 { "command" } else { "commands" }),
        Action::Browser => times("Used browser 1 time", "Used browser"),
        Action::Search => times("Searched the web 1 time", "Searched the web"),
        Action::FileSearch => "Searched files".to_owned(),
        Action::CodeSearch => times("Searched code 1 time", "Searched code"),
        Action::Other => format!("Used {count} {}", if count == 1 { "tool" } else { "tools" }),
        Action::Update => format!("Received {count} {}", if count == 1 { "update" } else { "updates" }),
    }
}

/// `summaryActionPriority`: commands and edits lead, then the rest, then tool and update noise.
fn priority(action: Action) -> u8 {
    match action {
        Action::Command | Action::Edit => 0,
        Action::Other | Action::Update => 2,
        _ => 1,
    }
}

pub(crate) fn join_clauses(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [init @ .., last] => format!("{}, and {last}", init.join(", ")),
    }
}

pub(crate) struct GroupSummary {
    pub(crate) summary: String,
    pub(crate) has_failure: bool,
}

fn action_icon(action: Action) -> Icon {
    match action {
        Action::Read => Icon::Eye,
        Action::Edit => Icon::SquarePen,
        Action::Command => Icon::Terminal,
        Action::FileSearch | Action::CodeSearch => Icon::Search,
        Action::Search => Icon::Globe,
        Action::Browser => Icon::Browser,
        Action::Other => Icon::Wrench,
        Action::Update => Icon::Hammer,
    }
}

/// `workEntryIconName`: what a row's leading glyph shows.
pub(crate) fn entry_icon(entry: &WorkEntry) -> Icon {
    if entry.failed || matches!(entry.lifecycle, Lifecycle::Failed | Lifecycle::Declined) {
        return Icon::CircleAlert;
    }
    match entry.item_type.as_str() {
        "reasoning" => Icon::Brain,
        "approval_request" | "user_input_request" => Icon::MessageCircle,
        "subagent" => Icon::Bot,
        _ => action_icon(entry.action),
    }
}

/// `toolGroupSummaryIconName`: one glyph when the group does one kind of thing.
pub(crate) fn group_icon(entries: &[WorkEntry]) -> Icon {
    let mut icons = entries.iter().filter(|entry| entry.item_type != "approval_request").map(|entry| match entry.item_type.as_str() {
        "reasoning" => Icon::Brain,
        "subagent" => Icon::Bot,
        "user_input_request" => Icon::MessageCircle,
        _ => action_icon(entry.action),
    });
    let Some(first) = icons.next() else {
        return Icon::Hammer;
    };
    let tools_only: Vec<Icon> = std::iter::once(first).chain(icons).filter(|icon| *icon != Icon::Brain).collect();
    match tools_only.split_first() {
        None => Icon::Brain,
        Some((first, rest)) if rest.iter().all(|icon| icon == first) => *first,
        _ => Icon::Hammer,
    }
}

/// What a folded group says: "Ran 3 commands and changed 2 files".
pub(crate) fn summarize_group(entries: &[WorkEntry]) -> GroupSummary {
    let tools: Vec<&WorkEntry> = entries.iter().filter(|entry| entry.item_type != "reasoning").collect();
    if !entries.is_empty() && tools.is_empty() {
        return GroupSummary {
            summary: if entries.len() == 1 {
                "Thought".to_owned()
            } else {
                format!("Thought (\u{d7}{})", entries.len())
            },
            has_failure: false,
        };
    }
    let steps: Vec<&WorkEntry> = {
        let steps: Vec<&WorkEntry> = tools
            .iter()
            .copied()
            .filter(|entry| entry.item_type != "approval_request")
            .collect();
        if steps.is_empty() { tools } else { steps }
    };
    let mut groups: Vec<(Action, Vec<&WorkEntry>)> = Vec::new();
    for entry in &steps {
        match groups.iter_mut().find(|(action, _)| *action == entry.action) {
            Some((_, group)) => group.push(entry),
            None => groups.push((entry.action, vec![entry])),
        }
    }
    let mut ranked: Vec<(usize, u8, usize, String)> = groups
        .iter()
        .enumerate()
        .map(|(index, (action, group))| {
            (
                index,
                priority(*action),
                group.len(),
                action_label(*action, action_count(*action, group)),
            )
        })
        .collect();
    ranked.sort_by_key(|(index, priority, _, _)| (*priority, *index));
    ranked.truncate(2);
    ranked.sort_by_key(|(index, ..)| *index);
    let covered: usize = ranked.iter().map(|(_, _, count, _)| count).sum();
    let mut labels: Vec<String> = ranked.into_iter().map(|(.., label)| label).collect();
    let remaining = steps.len().saturating_sub(covered);
    if remaining > 0 {
        labels.push(format!(
            "Performed {remaining} other {}",
            if remaining == 1 { "action" } else { "actions" }
        ));
    }
    let sentence: Vec<String> = labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            if index == 0 {
                return label;
            }
            let mut chars = label.chars();
            chars
                .next()
                .map(|first| first.to_lowercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect();
    GroupSummary {
        summary: join_clauses(&sentence),
        has_failure: steps.iter().any(|entry| entry.failed),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(item: Value) -> WorkEntry {
        entry_of(&item).expect("an entry")
    }

    fn command(id: &str, input: &str, status: &str) -> WorkEntry {
        entry(json!({"id": id, "type": "command_execution", "input": input, "status": status}))
    }

    #[test]
    fn a_command_reads_as_its_program_in_the_tense_of_its_status() {
        assert_eq!(entry_label(&command("a", "cargo test --offline", "running"), true), "Running cargo");
        assert_eq!(entry_label(&command("a", "cargo test", "completed"), false), "Ran cargo");
        assert_eq!(entry_label(&command("a", "cargo test", "failed"), false), "Failed cargo");
        assert_eq!(entry_label(&command("a", "ls", "cancelled"), false), "Stopped ls");
    }

    #[test]
    fn program_names_see_through_wrappers_env_and_a_leading_cd() {
        assert_eq!(program_name("/usr/bin/git status").as_deref(), Some("git"));
        assert_eq!(program_name("FOO=1 BAR=2 npm run build").as_deref(), Some("npm"));
        assert_eq!(program_name("sudo env X=1 make install").as_deref(), Some("make"));
        assert_eq!(program_name("bash -lc 'rg -n foo src'").as_deref(), Some("rg"));
        assert_eq!(program_name("/bin/zsh -c \"cd app && pnpm test\"").as_deref(), Some("pnpm"));
        assert_eq!(program_name("cd /repo && cargo fmt").as_deref(), Some("cargo"));
        assert_eq!(program_name("   ").as_deref(), None);
    }

    #[test]
    fn a_command_without_text_uses_the_generic_label() {
        let bare = entry(json!({"id": "a", "type": "command_execution", "status": "completed"}));
        assert_eq!(entry_label(&bare, false), "Ran command");
        let live = entry(json!({"id": "a", "type": "command_execution", "status": "running"}));
        assert_eq!(entry_label(&live, true), "Running command");
    }

    #[test]
    fn reasoning_shows_its_first_line_or_thinking_and_thought() {
        let thought = entry(json!({"id": "r", "type": "reasoning", "text": "Looking at\n the   parser", "status": "completed"}));
        assert_eq!(entry_label(&thought, false), "Looking at the parser");
        let live = entry(json!({"id": "r", "type": "reasoning", "status": "running"}));
        assert_eq!(entry_label(&live, true), "Thinking");
        let done = entry(json!({"id": "r", "type": "reasoning", "status": "completed"}));
        assert_eq!(entry_label(&done, false), "Thought");
    }

    #[test]
    fn a_folded_group_names_its_two_leading_actions() {
        let edit = |id: &str, file: &str| {
            entry(json!({"id": id, "type": "file_change", "fileName": file, "status": "completed"}))
        };
        let entries = [
            command("c1", "ls", "completed"),
            command("c2", "pwd", "completed"),
            command("c3", "git status", "completed"),
            edit("e1", "a.rs"),
            edit("e2", "a.rs"),
            edit("e3", "b.rs"),
        ];
        let summary = summarize_group(&entries);
        assert_eq!(summary.summary, "Ran 3 commands and changed 2 files");
        assert!(!summary.has_failure);
    }

    #[test]
    fn leftovers_are_counted_and_failures_flagged() {
        let search = |id: &str| entry(json!({"id": id, "type": "web_search", "status": "completed"}));
        let entries = [
            command("c1", "ls", "completed"),
            entry(json!({"id": "e1", "type": "file_change", "fileName": "a", "status": "completed"})),
            search("s1"),
            command("c2", "make", "failed"),
        ];
        let summary = summarize_group(&entries);
        assert_eq!(summary.summary, "Ran 2 commands, changed 1 file, and performed 1 other action");
        assert!(summary.has_failure);
    }

    #[test]
    fn reasoning_only_groups_are_thought_and_approvals_are_not_steps() {
        let think = |id: &str| entry(json!({"id": id, "type": "reasoning", "status": "completed"}));
        assert_eq!(summarize_group(&[think("a")]).summary, "Thought");
        assert_eq!(summarize_group(&[think("a"), think("b")]).summary, "Thought (\u{d7}2)");
        let approval = entry(json!({"id": "ap", "type": "approval_request", "status": "completed"}));
        let both = [command("c", "ls", "completed"), approval];
        assert_eq!(summarize_group(&both).summary, "Ran 1 command");
    }

    #[test]
    fn clauses_join_like_an_english_list() {
        let list = |items: &[&str]| join_clauses(&items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>());
        assert_eq!(list(&["a"]), "a");
        assert_eq!(list(&["a", "b"]), "a and b");
        assert_eq!(list(&["a", "b", "c"]), "a, b, and c");
    }

    #[test]
    fn failure_comes_from_status_exit_code_or_the_output_flag() {
        let by_code = entry(json!({"id": "a", "type": "command_execution", "input": "x", "status": "completed", "exitCode": 2}));
        assert!(by_code.failed);
        let by_flag = entry(json!({"id": "a", "type": "command_execution", "input": "x", "status": "completed", "outputIndicatesFailure": true}));
        assert!(by_flag.failed);
        assert!(!command("a", "x", "completed").failed);
    }

    #[test]
    fn rows_and_groups_pick_their_glyph() {
        let mut command = entry_of(&json!({"id": "c", "type": "command_execution", "status": "completed", "input": "ls"})).unwrap();
        assert_eq!(entry_icon(&command), Icon::Terminal);
        let thought = entry_of(&json!({"id": "r", "type": "reasoning", "status": "completed", "text": "hmm"})).unwrap();
        assert_eq!(entry_icon(&thought), Icon::Brain);
        assert_eq!(group_icon(&[thought.clone()]), Icon::Brain);
        assert_eq!(group_icon(&[thought.clone(), command.clone()]), Icon::Terminal);
        let edit = entry_of(&json!({"id": "e", "type": "file_change", "status": "completed", "fileName": "a.rs"})).unwrap();
        assert_eq!(entry_icon(&edit), Icon::SquarePen);
        assert_eq!(group_icon(&[command.clone(), edit]), Icon::Hammer);
        command.lifecycle = Lifecycle::Failed;
        assert_eq!(entry_icon(&command), Icon::CircleAlert);
    }
}
