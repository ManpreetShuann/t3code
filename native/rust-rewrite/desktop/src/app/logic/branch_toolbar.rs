//! `BranchToolbar.logic.ts` and the ref helpers of `packages/shared/src/git.ts`
//! it re-exports. Paths are compared as POSIX paths; the original's
//! Windows-drive and UNC case folding is not ported.

use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EnvMode {
    Local,
    Worktree,
}

impl EnvMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Worktree => "New worktree",
            Self::Local => "Current checkout",
        }
    }
}

/// A `VcsRef` from `vcs.listRefs`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Ref {
    pub(crate) name: String,
    pub(crate) current: bool,
    pub(crate) is_default: bool,
    pub(crate) is_remote: bool,
    pub(crate) remote_name: Option<String>,
    pub(crate) worktree_path: Option<String>,
}

impl Ref {
    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let flag = |name: &str| value.get(name).and_then(Value::as_bool).unwrap_or(false);
        let text = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Some(Self {
            name: text("name")?,
            current: flag("current"),
            is_default: flag("isDefault"),
            is_remote: flag("isRemote"),
            remote_name: text("remoteName"),
            worktree_path: text("worktreePath"),
        })
    }
}

/// `foldRefSearchText`: lowercasing a query ending in Σ yields final ς.
pub(crate) fn fold_ref_search_text(value: &str) -> String {
    value.to_lowercase().replace('ς', "σ")
}

/// `sanitizeNewRefName`: trim ASCII whitespace, turn runs of it into one dash.
pub(crate) fn sanitize_new_ref_name(raw: &str) -> String {
    let is_space = |ch: char| matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{c}' | '\u{b}');
    let mut out = String::new();
    let mut in_run = false;
    for ch in raw.trim_matches(is_space).chars() {
        if is_space(ch) {
            if !in_run {
                out.push('-');
            }
            in_run = true;
        } else {
            out.push(ch);
            in_run = false;
        }
    }
    out
}

/// `deriveLocalBranchNameFromRemoteRef`.
pub(crate) fn derive_local_branch_name_from_remote_ref(
    branch_name: &str,
    remote_name: Option<&str>,
) -> String {
    if let Some(remote) = remote_name.filter(|remote| !remote.is_empty())
        && let Some(rest) = branch_name.strip_prefix(&format!("{remote}/"))
    {
        return rest.to_owned();
    }
    match branch_name.find('/') {
        Some(index) if index > 0 && index != branch_name.len() - 1 => {
            branch_name[index + 1..].to_owned()
        }
        _ => branch_name.to_owned(),
    }
}

/// `dedupeRemoteBranchesWithLocalMatches`.
pub(crate) fn dedupe_remote_branches_with_local_matches(refs: &[Ref]) -> Vec<Ref> {
    let local: std::collections::HashSet<&str> = refs
        .iter()
        .filter(|candidate| !candidate.is_remote)
        .map(|candidate| candidate.name.as_str())
        .collect();
    refs.iter()
        .filter(|candidate| {
            if !candidate.is_remote || candidate.remote_name.as_deref() != Some("origin") {
                return true;
            }
            let name = derive_local_branch_name_from_remote_ref(&candidate.name, None);
            name.is_empty() || !local.contains(name.as_str())
        })
        .cloned()
        .collect()
}

/// `resolveEffectiveEnvMode`.
pub(crate) fn resolve_effective_env_mode(
    active_worktree_path: Option<&str>,
    has_server_thread: bool,
    draft_env_mode: Option<EnvMode>,
    preparing_worktree: bool,
) -> EnvMode {
    if !has_server_thread {
        if active_worktree_path.is_some() {
            return EnvMode::Local;
        }
        return if draft_env_mode == Some(EnvMode::Worktree) {
            EnvMode::Worktree
        } else {
            EnvMode::Local
        };
    }
    if active_worktree_path.is_some() || preparing_worktree {
        EnvMode::Worktree
    } else {
        EnvMode::Local
    }
}

/// `resolveDraftEnvModeAfterBranchChange`.
pub(crate) fn resolve_draft_env_mode_after_branch_change(
    next_worktree_path: Option<&str>,
    current_worktree_path: Option<&str>,
    effective: EnvMode,
) -> EnvMode {
    if next_worktree_path.is_some() {
        return EnvMode::Worktree;
    }
    if effective == EnvMode::Worktree && current_worktree_path.is_none() {
        return EnvMode::Worktree;
    }
    EnvMode::Local
}

/// `currentGitBranch`: `None` outer value is "status not known yet", `Some(None)` a detached HEAD.
pub(crate) fn resolve_branch_toolbar_value(
    env_mode: EnvMode,
    active_worktree_path: Option<&str>,
    active_thread_branch: Option<&str>,
    current_git_branch: Option<Option<&str>>,
) -> Option<String> {
    if env_mode == EnvMode::Worktree && active_worktree_path.is_none() {
        return active_thread_branch
            .or(current_git_branch.flatten())
            .map(str::to_owned);
    }
    match current_git_branch {
        None => active_thread_branch.map(str::to_owned),
        Some(branch) => branch.map(str::to_owned),
    }
}

/// `resolveDefaultWorktreeBaseBranch`.
pub(crate) fn resolve_default_worktree_base_branch(refs: &[Ref]) -> Option<String> {
    refs.iter()
        .find(|candidate| candidate.is_default)
        .or_else(|| refs.iter().find(|candidate| candidate.current))
        .map(|candidate| candidate.name.clone())
}

/// `resolveBranchTriggerLabel`.
pub(crate) fn resolve_branch_trigger_label(
    active_worktree_path: Option<&str>,
    effective_env_mode: EnvMode,
    resolved_active_branch: Option<&str>,
    resolved_active_branch_is_remote: Option<bool>,
    start_from_origin: bool,
) -> String {
    let Some(branch) = resolved_active_branch else {
        return "Select ref".to_owned();
    };
    if effective_env_mode == EnvMode::Worktree && active_worktree_path.is_none() {
        return if start_from_origin && resolved_active_branch_is_remote == Some(false) {
            format!("From {branch} (remote)")
        } else {
            format!("From {branch}")
        };
    }
    branch.to_owned()
}

/// `resolveLocalCheckoutBranchMismatch`: (thread branch, checkout branch).
pub(crate) fn resolve_local_checkout_branch_mismatch(
    effective_env_mode: EnvMode,
    active_worktree_path: Option<&str>,
    active_thread_branch: Option<&str>,
    current_git_branch: Option<&str>,
) -> Option<(String, String)> {
    if effective_env_mode != EnvMode::Local || active_worktree_path.is_some() {
        return None;
    }
    match (active_thread_branch, current_git_branch) {
        (Some(thread), Some(current)) if !thread.is_empty() && !current.is_empty() && thread != current => {
            Some((thread.to_owned(), current.to_owned()))
        }
        _ => None,
    }
}

/// `resolveConfirmedSelectedRef`: `fresh_read` is `None` when the read failed.
pub(crate) fn resolve_confirmed_selected_ref(listed: &Ref, fresh_read: Option<&[Ref]>) -> Ref {
    let checked_out = fresh_read.is_some_and(|refs| {
        refs.iter()
            .any(|candidate| candidate.name == listed.name && !candidate.is_remote && candidate.current)
    });
    if checked_out {
        listed.clone()
    } else {
        Ref {
            worktree_path: None,
            ..listed.clone()
        }
    }
}

/// `workspaceRelativeFilePath` for POSIX paths.
pub(crate) fn workspace_relative_file_path(path: &str, workspace_root: Option<&str>) -> Option<String> {
    let root = workspace_root.filter(|root| !root.is_empty())?;
    let root = root.trim_end_matches('/');
    if path.trim_end_matches('/') == root {
        return Some(".".to_owned());
    }
    let relative = path.strip_prefix(&format!("{root}/"))?;
    let relative = relative.trim_start_matches('/');
    let mut depth = 0_i32;
    for segment in relative.split('/') {
        if segment == ".." {
            depth -= 1;
        } else if !segment.is_empty() && segment != "." {
            depth += 1;
        }
        if depth < 0 {
            return None;
        }
    }
    Some(relative.to_owned())
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SelectionTarget {
    pub(crate) checkout_cwd: String,
    pub(crate) next_worktree_path: Option<String>,
    pub(crate) reuse_existing_worktree: bool,
    pub(crate) stays_in_active_checkout: bool,
}

/// `resolveBranchSelectionTarget`.
pub(crate) fn resolve_branch_selection_target(
    active_project_cwd: &str,
    active_project_checkout_root: Option<&str>,
    active_worktree_path: Option<&str>,
    ref_is_default: bool,
    ref_worktree_path: Option<&str>,
) -> SelectionTarget {
    if let Some(worktree) = ref_worktree_path.filter(|path| !path.is_empty()) {
        let is_project_checkout = match active_project_checkout_root {
            None => workspace_relative_file_path(active_project_cwd, Some(worktree)).is_some(),
            Some(root) => workspace_relative_file_path(root, Some(worktree)).as_deref() == Some("."),
        };
        let next = (!is_project_checkout).then(|| worktree.to_owned());
        return SelectionTarget {
            checkout_cwd: worktree.to_owned(),
            stays_in_active_checkout: next.as_deref() == active_worktree_path,
            next_worktree_path: next,
            reuse_existing_worktree: true,
        };
    }
    let next = match active_worktree_path {
        Some(_) if ref_is_default => None,
        other => other.map(str::to_owned),
    };
    SelectionTarget {
        checkout_cwd: next
            .clone()
            .unwrap_or_else(|| active_project_cwd.to_owned()),
        stays_in_active_checkout: next.as_deref() == active_worktree_path,
        next_worktree_path: next,
        reuse_existing_worktree: false,
    }
}

/// The part of a thread's runtime `isWorktreeChangeBlocked` reads.
pub(crate) struct Runtime<'a> {
    pub(crate) status: &'a str,
    pub(crate) has_active_run: bool,
}

/// `deriveCanInterruptRunningThread(true, runtime)`.
fn can_interrupt(runtime: Option<&Runtime<'_>>) -> bool {
    let Some(runtime) = runtime else {
        return false;
    };
    let running = matches!(runtime.status, "running" | "waiting");
    let active = matches!(
        runtime.status,
        "preparing" | "starting" | "queued" | "running" | "waiting"
    );
    running || (active && runtime.has_active_run)
}

/// `isWorktreeChangeBlocked`.
pub(crate) fn is_worktree_change_blocked(
    runtime: Option<&Runtime<'_>>,
    current_worktree_path: Option<&str>,
    next_worktree_path: Option<&str>,
) -> bool {
    next_worktree_path != current_worktree_path && can_interrupt(runtime)
}

/// `shouldIncludeBranchPickerItem`.
pub(crate) fn should_include_branch_picker_item(
    item_value: &str,
    normalized_query: &str,
    create_branch_item_value: Option<&str>,
    checkout_pull_request_item_value: Option<&str>,
) -> bool {
    let query = fold_ref_search_text(normalized_query);
    if query.is_empty() {
        return true;
    }
    if create_branch_item_value == Some(item_value)
        || checkout_pull_request_item_value == Some(item_value)
    {
        return true;
    }
    let item = fold_ref_search_text(item_value);
    if item.contains(&query) {
        return true;
    }
    let sanitized = sanitize_new_ref_name(&query);
    !sanitized.is_empty() && sanitized != query && item.contains(&sanitized)
}

/// What a held branch name needs to know about the current status.
pub(crate) struct Hold<'a> {
    pub(crate) environment_id: &'a str,
    pub(crate) checkouts: &'a [(&'a str, Option<&'a str>)],
}

/// `isBranchHoldCurrent`.
pub(crate) fn is_branch_hold_current(
    hold: &Hold<'_>,
    canonical_branch: Option<&str>,
    environment_id: &str,
    cwd: Option<&str>,
) -> bool {
    hold.environment_id == environment_id
        && hold
            .checkouts
            .iter()
            .any(|(hold_cwd, replaces)| Some(*hold_cwd) == cwd && *replaces == canonical_branch)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreviousWorktreeSeed {
    pub(crate) branch: Option<String>,
    pub(crate) worktree_path: String,
}

/// The most recently updated worktree among the project's unarchived threads, other than the one
/// in use. `threads` are shell thread values (`branch`, `worktreePath`, `updatedAt`, `archivedAt`).
pub(crate) fn resolve_previous_worktree_seed(
    threads: &[&Value],
    current_worktree_path: Option<&str>,
) -> Option<PreviousWorktreeSeed> {
    let mut latest: Option<(i64, PreviousWorktreeSeed)> = None;
    for thread in threads {
        let text = |key: &str| thread.get(key).and_then(Value::as_str).filter(|text| !text.is_empty());
        let Some(path) = text("worktreePath") else { continue };
        if Some(path) == current_worktree_path || thread.get("archivedAt").is_some_and(|at| !at.is_null()) {
            continue;
        }
        let Some(updated) = text("updatedAt").and_then(super::snooze::parse_iso) else { continue };
        if latest.as_ref().is_none_or(|(best, _)| updated > *best) {
            latest = Some((
                updated,
                PreviousWorktreeSeed {
                    branch: text("branch").map(str::to_owned),
                    worktree_path: path.to_owned(),
                },
            ));
        }
    }
    latest.map(|(_, seed)| seed)
}

pub(crate) fn previous_worktree_label(seed: &PreviousWorktreeSeed) -> String {
    match &seed.branch {
        Some(branch) => format!("Previous worktree ({branch})"),
        None => "Previous worktree".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test below is the original's case in BranchToolbar.logic.test.ts.

    #[test]
    fn draft_env_mode_after_a_branch_change() {
        assert_eq!(
            resolve_draft_env_mode_after_branch_change(
                None,
                Some("/repo/.t3/worktrees/feature-a"),
                EnvMode::Worktree
            ),
            EnvMode::Local
        );
        assert_eq!(
            resolve_draft_env_mode_after_branch_change(
                Some("/repo/.t3/worktrees/feature-a"),
                None,
                EnvMode::Local
            ),
            EnvMode::Worktree
        );
    }

    #[test]
    fn the_toolbar_shows_the_checkout_branch_the_thread_branch_or_the_worktree_base() {
        let cases = [
            (EnvMode::Local, Some(Some("feature")), Some("feature")),
            (EnvMode::Local, None, Some("main")),
            (EnvMode::Worktree, Some(None), Some("main")),
        ];
        for (mode, current, expected) in cases {
            assert_eq!(
                resolve_branch_toolbar_value(mode, None, Some("main"), current).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn a_local_thread_on_another_branch_than_the_checkout_is_a_mismatch() {
        assert_eq!(
            resolve_local_checkout_branch_mismatch(
                EnvMode::Local,
                None,
                Some("feature/thread"),
                Some("feature/current")
            ),
            Some(("feature/thread".to_owned(), "feature/current".to_owned()))
        );
        assert_eq!(
            resolve_local_checkout_branch_mismatch(EnvMode::Worktree, None, Some("a"), Some("b")),
            None
        );
    }

    #[test]
    fn origin_refs_with_a_local_match_are_hidden() {
        for (local, remote, hidden) in [
            ("feature/demo", "origin/feature/demo", true),
            ("feature/demo", "feature/demo", false),
        ] {
            let input = vec![
                Ref { name: local.into(), ..Ref::default() },
                Ref {
                    name: remote.into(),
                    is_remote: true,
                    remote_name: Some("origin".into()),
                    ..Ref::default()
                },
                Ref {
                    name: "origin/feature/remote-only".into(),
                    is_remote: true,
                    remote_name: Some("origin".into()),
                    ..Ref::default()
                },
            ];
            let expected = if hidden {
                vec![input[0].clone(), input[2].clone()]
            } else {
                input.clone()
            };
            assert_eq!(dedupe_remote_branches_with_local_matches(&input), expected);
        }
    }

    #[test]
    fn selecting_a_ref_that_has_a_secondary_worktree_reuses_it() {
        let target = resolve_branch_selection_target(
            "/repo/nested-checkout/packages/app",
            Some("/repo/nested-checkout"),
            None,
            true,
            Some("/repo"),
        );
        assert_eq!(
            target,
            SelectionTarget {
                checkout_cwd: "/repo".into(),
                next_worktree_path: Some("/repo".into()),
                reuse_existing_worktree: true,
                stays_in_active_checkout: false,
            }
        );
        let target = resolve_branch_selection_target(
            "/repo",
            None,
            Some("/repo/.t3/worktrees/feature-a"),
            false,
            Some("/repo/.t3/worktrees/feature-b"),
        );
        assert_eq!(target.checkout_cwd, "/repo/.t3/worktrees/feature-b");
        assert_eq!(
            target.next_worktree_path.as_deref(),
            Some("/repo/.t3/worktrees/feature-b")
        );
        assert!(target.reuse_existing_worktree && !target.stays_in_active_checkout);
    }

    #[test]
    fn a_ref_living_in_the_main_repo_switches_back_to_it() {
        let cases = [
            ("/repo", Some("/repo/.t3/worktrees/feature-a"), Some("/repo")),
            ("/repo/packages/app", Some("/repo/.t3/worktrees/feature-a"), Some("/repo")),
            ("/repo/packages/app", None, Some("/repo")),
            ("/repo/packages/app", Some("/repo/.t3/worktrees/feature-a"), None),
            ("/repo/packages/app", None, None),
        ];
        for (cwd, worktree, root) in cases {
            let target = resolve_branch_selection_target(cwd, root, worktree, true, Some("/repo"));
            assert_eq!(target.checkout_cwd, "/repo");
            assert_eq!(target.next_worktree_path, None);
            assert!(target.reuse_existing_worktree);
            assert_eq!(target.stays_in_active_checkout, worktree.is_none());
        }
    }

    #[test]
    fn a_non_default_ref_stays_in_the_current_worktree() {
        let target = resolve_branch_selection_target(
            "/repo",
            None,
            Some("/repo/.t3/worktrees/feature-a"),
            false,
            None,
        );
        assert_eq!(target.checkout_cwd, "/repo/.t3/worktrees/feature-a");
        assert_eq!(
            target.next_worktree_path.as_deref(),
            Some("/repo/.t3/worktrees/feature-a")
        );
        assert!(!target.reuse_existing_worktree && target.stays_in_active_checkout);
    }

    #[test]
    fn a_worktree_change_is_blocked_only_while_a_turn_can_be_interrupted() {
        let cases = [
            ("preparing", Some("/repo/wt-a"), None, true),
            ("running", Some("/repo/wt-a"), Some("/repo/wt-b"), true),
            ("running", Some("/repo/wt-a"), Some("/repo/wt-a"), false),
            ("completed", Some("/repo/wt-a"), None, false),
        ];
        for (status, current, next, blocked) in cases {
            let runtime = Runtime {
                status,
                has_active_run: status != "completed",
            };
            assert_eq!(
                is_worktree_change_blocked(Some(&runtime), current, next),
                blocked,
                "{status} {current:?} -> {next:?}"
            );
        }
    }

    #[test]
    fn a_greek_branch_matches_when_the_lowercased_query_ends_in_final_sigma() {
        for query in ["feature/ΟΣ".to_lowercase(), "feature/οσ".to_owned()] {
            assert!(should_include_branch_picker_item("feature/ΟΣΑ", &query, None, None));
        }
    }

    #[test]
    fn a_branch_hold_lasts_until_status_reports_any_change() {
        let checkouts = [("/repo", Some("main"))];
        let hold = Hold { environment_id: "env-a", checkouts: &checkouts };
        assert!(is_branch_hold_current(&hold, Some("main"), "env-a", Some("/repo")));
        for canonical in [Some("feature"), Some("other"), None] {
            assert!(!is_branch_hold_current(&hold, canonical, "env-a", Some("/repo")));
        }
    }

    #[test]
    fn whitespace_in_a_new_ref_name_becomes_one_dash() {
        assert_eq!(sanitize_new_ref_name("new   branch"), "new-branch");
        assert_eq!(sanitize_new_ref_name("  a\tb \n"), "a-b");
    }

    #[test]
    fn a_ref_keeps_its_worktree_claim_only_when_checked_out_there() {
        let listed = Ref {
            name: "previous".into(),
            worktree_path: Some("/worktree-b".into()),
            ..Ref::default()
        };
        let current = Ref { current: true, ..listed.clone() };
        assert_eq!(
            resolve_confirmed_selected_ref(&listed, Some(&[current])).worktree_path.as_deref(),
            Some("/worktree-b")
        );
        assert_eq!(
            resolve_confirmed_selected_ref(&listed, Some(&[listed.clone()])).worktree_path,
            None
        );
        assert_eq!(resolve_confirmed_selected_ref(&listed, None).worktree_path, None);
    }

    #[test]
    fn labels_and_defaults() {
        assert_eq!(EnvMode::Worktree.label(), "New worktree");
        assert_eq!(resolve_branch_trigger_label(None, EnvMode::Local, None, None, false), "Select ref");
        assert_eq!(
            resolve_branch_trigger_label(None, EnvMode::Worktree, Some("main"), Some(false), true),
            "From main (remote)"
        );
        assert_eq!(
            resolve_branch_trigger_label(None, EnvMode::Worktree, Some("main"), Some(true), true),
            "From main"
        );
        assert_eq!(
            resolve_branch_trigger_label(None, EnvMode::Local, Some("main"), None, false),
            "main"
        );
        let refs = [
            Ref { name: "dev".into(), current: true, ..Ref::default() },
            Ref { name: "main".into(), is_default: true, ..Ref::default() },
        ];
        assert_eq!(resolve_default_worktree_base_branch(&refs).as_deref(), Some("main"));
        assert_eq!(resolve_default_worktree_base_branch(&refs[..1]).as_deref(), Some("dev"));
        assert_eq!(
            derive_local_branch_name_from_remote_ref("origin/feature/x", None),
            "feature/x"
        );
        assert_eq!(
            derive_local_branch_name_from_remote_ref("up/stream/x", Some("up/stream")),
            "x"
        );
    }

    #[test]
    fn effective_env_mode_follows_the_thread_and_the_draft() {
        use EnvMode::*;
        assert_eq!(resolve_effective_env_mode(None, false, Some(Worktree), false), Worktree);
        assert_eq!(resolve_effective_env_mode(Some("/w"), false, Some(Worktree), false), Local);
        assert_eq!(resolve_effective_env_mode(Some("/w"), true, None, false), Worktree);
        assert_eq!(resolve_effective_env_mode(None, true, None, true), Worktree);
        assert_eq!(resolve_effective_env_mode(None, true, None, false), Local);
    }

    #[test]
    fn the_previous_worktree_is_the_latest_unarchived_other_one() {
        use serde_json::json;
        let threads = [
            json!({"branch": "a", "worktreePath": "/w/a", "updatedAt": "2026-01-01T00:00:00.000Z"}),
            json!({"branch": "b", "worktreePath": "/w/b", "updatedAt": "2026-02-01T00:00:00.000Z"}),
            json!({"branch": "c", "worktreePath": "/w/c", "updatedAt": "2026-03-01T00:00:00.000Z", "archivedAt": "2026-03-02T00:00:00.000Z"}),
            json!({"branch": "d", "worktreePath": null, "updatedAt": "2026-04-01T00:00:00.000Z"}),
            json!({"branch": "e", "worktreePath": "/w/e", "updatedAt": "not a time"}),
        ];
        let refs: Vec<&Value> = threads.iter().collect();
        let seed = resolve_previous_worktree_seed(&refs, None).unwrap();
        assert_eq!((seed.worktree_path.as_str(), seed.branch.as_deref()), ("/w/b", Some("b")));
        assert_eq!(previous_worktree_label(&seed), "Previous worktree (b)");
        let skipping = resolve_previous_worktree_seed(&refs, Some("/w/b")).unwrap();
        assert_eq!(skipping.worktree_path, "/w/a");
        assert_eq!(resolve_previous_worktree_seed(&[], None), None);
        let bare = PreviousWorktreeSeed { branch: None, worktree_path: "/x".into() };
        assert_eq!(previous_worktree_label(&bare), "Previous worktree");
    }
}
