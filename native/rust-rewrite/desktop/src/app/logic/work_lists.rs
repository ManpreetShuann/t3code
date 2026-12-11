//! Data for the work routes: Issues, Pull requests, Workflows and Usage.
//!
//! Request bodies follow `IssueListInput`, `PullRequestListInput`,
//! `WorkflowRunsSubscribeInput` and `UsageSummaryInput`
//! (packages/contracts/src); number formats are `usageFormat.ts`.

use serde_json::{Value, json};

use crate::app::chat::time::relative_label;
#[cfg(test)]
use crate::app::chat::time::parse_iso_ms;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) meta: String,
    pub(crate) badge: Option<String>,
    pub(crate) url: Option<String>,
    /// The wire entry the row came from, which a detail view builds its ref from.
    pub(crate) raw: Value,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn person(value: Option<&Value>) -> Option<String> {
    let value = value?;
    ["login", "name", "displayName"].iter().find_map(|key| text(value, key)).map(str::to_owned)
}

fn join(parts: Vec<Option<String>>) -> String {
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" \u{b7} ")
}

fn plural(count: u64, one: &str) -> String {
    if count == 1 { format!("{count} {one}") } else { format!("{count} {one}s") }
}

pub(crate) const ISSUE_STATES: [(&str, &str); 3] = [("open", "Open"), ("closed", "Closed"), ("all", "All")];
pub(crate) const PULL_REQUEST_STATES: [(&str, &str); 4] =
    [("open", "Open"), ("merged", "Merged"), ("closed", "Closed"), ("all", "All")];

pub(crate) const ISSUE_INVOLVEMENT: [(&str, &str); 4] = [("all", "Anyone"), ("assigned", "Assigned to me"), ("authored", "Created by me"), ("mentioned", "Mentioning me")];
pub(crate) const PULL_REQUEST_INVOLVEMENT: [(&str, &str); 3] = [("all", "Anyone"), ("reviewing", "Reviewing"), ("authored", "Created by me")];

/// `involvement` of `all` is the default and is left off the wire.
fn listing(state: &str, involvement: &str) -> Value {
    let mut input = json!({"state": state, "limit": 50});
    if involvement != "all" {
        input["involvement"] = json!(involvement);
    }
    input
}

pub(crate) fn issues_request(state: &str, involvement: &str) -> (&'static str, Value) {
    ("issues.list", listing(state, involvement))
}

pub(crate) fn pull_requests_request(state: &str, involvement: &str) -> (&'static str, Value) {
    ("pullRequests.list", listing(state, involvement))
}

/// The cursors a listing answered with, where more rows wait; None once every scope is done.
pub(crate) fn next_cursors(reply: &Value) -> Option<Value> {
    reply.get("nextCursors").filter(|cursors| cursors.as_object().is_some_and(|map| !map.is_empty())).cloned()
}

/// The same request continued from `cursors`.
pub(crate) fn continued(request: (&'static str, Value), cursors: &Value) -> (&'static str, Value) {
    let (tag, mut payload) = request;
    payload["cursors"] = cursors.clone();
    (tag, payload)
}

/// Appends a later slice and re-sorts newest first by `updatedAt`, as the
/// original does because one scope's older slice can outrank another's rows.
/// A row seen twice keeps its newer copy.
pub(crate) fn append_page(rows: &mut Vec<Row>, page: Vec<Row>) {
    for row in page {
        match rows.iter_mut().find(|existing| existing.id == row.id) {
            Some(existing) => *existing = row,
            None => rows.push(row),
        }
    }
    rows.sort_by(|left, right| text(&right.raw, "updatedAt").unwrap_or("").cmp(text(&left.raw, "updatedAt").unwrap_or("")));
}

pub(crate) fn workflows_request() -> (&'static str, Value) {
    ("workflows.subscribe", json!({}))
}

pub(crate) fn parse_issues(reply: &Value, now_ms: i64) -> Vec<Row> {
    let entries = reply.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
    entries
        .iter()
        .filter_map(|issue| {
            let display = text(issue, "displayKey")?;
            let updated = text(issue, "updatedAt").map(|at| format!("updated {}", relative_label(at, now_ms)));
            let comments = issue.get("commentCount").and_then(Value::as_u64).filter(|count| *count > 0).map(|count| plural(count, "comment"));
            let labels = issue
                .get("labels")
                .and_then(Value::as_array)
                .map(|labels| labels.iter().filter_map(|label| text(label, "name")).collect::<Vec<_>>().join(", "))
                .filter(|labels| !labels.is_empty());
            Some(Row {
                id: format!("{}:{}:{}", text(issue, "host").unwrap_or(""), text(issue, "scope").unwrap_or(""), text(issue, "key").unwrap_or(display)),
                title: text(issue, "title")?.to_owned(),
                meta: join(vec![
                    Some(display.to_owned()),
                    text(issue, "projectTitle").map(str::to_owned),
                    person(issue.get("author")),
                    comments,
                    labels,
                    updated,
                ]),
                badge: issue.get("state").and_then(|state| text(state, "name")).map(str::to_owned),
                url: text(issue, "url").map(str::to_owned),
                raw: issue.clone(),
            })
        })
        .collect()
}

pub(crate) fn parse_pull_requests(reply: &Value, now_ms: i64) -> Vec<Row> {
    let entries = reply.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
    entries
        .iter()
        .filter_map(|pull| {
            let number = pull.get("number").and_then(Value::as_u64)?;
            let repository = text(pull, "repository").unwrap_or("");
            let draft = pull.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
            let state = text(pull, "state").unwrap_or("open");
            let badge = match (state, draft) {
                ("open", true) => "Draft".to_owned(),
                ("open", false) => "Open".to_owned(),
                ("merged", _) => "Merged".to_owned(),
                _ => "Closed".to_owned(),
            };
            let additions = pull.get("additions").and_then(Value::as_u64).unwrap_or(0);
            let deletions = pull.get("deletions").and_then(Value::as_u64).unwrap_or(0);
            let lines = (additions + deletions > 0).then(|| format!("+{additions} \u{2212}{deletions}"));
            let review = text(pull, "reviewDecision").map(|decision| {
                match decision {
                    "approved" => "Approved",
                    "changes-requested" => "Changes requested",
                    _ => "Review required",
                }
                .to_owned()
            });
            let checks = text(pull, "checksState").map(|checks| {
                match checks {
                    "passing" => "Checks passing",
                    "failing" => "Checks failing",
                    _ => "Checks pending",
                }
                .to_owned()
            });
            Some(Row {
                id: format!("{repository}#{number}"),
                title: text(pull, "title")?.to_owned(),
                meta: join(vec![
                    Some(format!("{repository}#{number}")),
                    Some(format!("{} \u{2192} {}", text(pull, "headBranch").unwrap_or(""), text(pull, "baseBranch").unwrap_or(""))),
                    person(pull.get("author")),
                    lines,
                    review,
                    checks,
                    text(pull, "updatedAt").map(|at| format!("updated {}", relative_label(at, now_ms))),
                ]),
                badge: Some(badge),
                url: text(pull, "url").map(str::to_owned),
                raw: pull.clone(),
            })
        })
        .collect()
}

/// A `workflows.subscribe` snapshot: the runs, newest first.
pub(crate) fn parse_workflow_runs(update: &Value, now_ms: i64) -> Option<Vec<Row>> {
    let runs = update.get("runs")?.as_array()?;
    Some(
        runs.iter()
            .filter_map(|run| {
                let status = text(run, "status")?;
                let workflow = text(run, "workflow").unwrap_or("");
                let title = text(run, "title").filter(|title| !title.is_empty()).unwrap_or(workflow);
                Some(Row {
                    id: text(run, "runId")?.to_owned(),
                    title: title.to_owned(),
                    meta: join(vec![
                        Some(workflow.to_owned()),
                        text(run, "detail").map(str::to_owned),
                        text(run, "startedAt").map(|at| format!("started {}", relative_label(at, now_ms))),
                    ]),
                    badge: Some(status[..1].to_uppercase() + &status[1..]),
                    url: run.get("subject").and_then(|subject| text(subject, "url")).map(str::to_owned),
                    raw: Value::Null,
                })
            })
            .collect(),
    )
}

pub(crate) const USAGE_WINDOWS: [(u32, &str); 4] = [(1, "24 hours"), (7, "7 days"), (30, "30 days"), (90, "90 days")];

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub(crate) fn day_string(ms: i64) -> String {
    let (year, month, day) = civil_from_days(ms.div_euclid(86_400_000));
    format!("{year:04}-{month:02}-{day:02}")
}

/// `UsageSummaryInput` for the last `days` days. The window is widened by a day
/// on both sides because the client does not know the bucketing zone's offset.
pub(crate) fn usage_request(days: u32, now_ms: i64, time_zone: &str) -> (&'static str, Value) {
    let day = 86_400_000;
    (
        "server.getUsageSummary",
        json!({
            "sinceDay": day_string(now_ms - i64::from(days) * day),
            "untilDay": day_string(now_ms + day),
            "timeZone": time_zone,
        }),
    )
}

/// The machine's IANA zone, or UTC when it cannot be read.
pub(crate) fn local_time_zone() -> String {
    if let Ok(zone) = std::env::var("TZ")
        && !zone.is_empty()
    {
        return zone.trim_start_matches(':').to_owned();
    }
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|path| path.to_string_lossy().split_once("zoneinfo/").map(|(_, zone)| zone.to_owned()))
        .unwrap_or_else(|| "UTC".into())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UsageModel {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) tokens: u64,
    pub(crate) cost: f64,
    pub(crate) unpriced: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UsageTotals {
    pub(crate) tokens: u64,
    pub(crate) cached_input: u64,
    pub(crate) uncached_input: u64,
    pub(crate) output: u64,
    pub(crate) cost: f64,
    pub(crate) savings: f64,
    pub(crate) models: Vec<UsageModel>,
    pub(crate) days: Vec<(String, u64, f64)>,
}

pub(crate) fn summarize_usage(summary: &Value) -> UsageTotals {
    let mut totals = UsageTotals::default();
    let count = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    for bucket in summary.get("buckets").and_then(Value::as_array).into_iter().flatten() {
        let Some(tokens) = bucket.get("totals") else { continue };
        let uncached = count(tokens, "uncachedInputTokens");
        let cached = count(tokens, "cachedInputTokens");
        let created = count(tokens, "cacheCreationTokens");
        let output = count(tokens, "outputTokens");
        let sum = uncached + cached + created + output;
        let cost = bucket.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0);
        let unpriced = text(bucket, "costSource") == Some("unpriced");
        totals.tokens += sum;
        totals.cached_input += cached;
        totals.uncached_input += uncached + created;
        totals.output += output;
        totals.cost += cost;
        totals.savings += bucket.get("cacheSavingsUsd").and_then(Value::as_f64).unwrap_or(0.0);
        let provider = text(bucket, "provider").unwrap_or("").to_owned();
        let model = text(bucket, "model").unwrap_or("").to_owned();
        match totals.models.iter_mut().find(|entry| entry.provider == provider && entry.model == model) {
            Some(entry) => {
                entry.tokens += sum;
                entry.cost += cost;
                entry.unpriced |= unpriced;
            }
            None => totals.models.push(UsageModel { provider, model, tokens: sum, cost, unpriced }),
        }
        let day = text(bucket, "day").unwrap_or("").to_owned();
        match totals.days.iter_mut().find(|entry| entry.0 == day) {
            Some(entry) => {
                entry.1 += sum;
                entry.2 += cost;
            }
            None => totals.days.push((day, sum, cost)),
        }
    }
    totals.models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(b.cost.total_cmp(&a.cost)));
    totals.days.sort_by(|a, b| b.0.cmp(&a.0));
    totals
}

pub(crate) fn format_usd(value: f64) -> String {
    let cents = (value.abs() * 100.0).round() as u64;
    let whole = (cents / 100).to_string();
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{}${grouped}.{:02}", if value < 0.0 && cents > 0 { "-" } else { "" }, cents % 100)
}

fn trim_scaled(value: f64) -> String {
    let digits = match value.abs() {
        abs if abs >= 100.0 => 0,
        abs if abs >= 10.0 => 1,
        _ => 2,
    };
    let fixed = format!("{value:.digits$}");
    match fixed.split_once('.') {
        Some((whole, fraction)) if fraction.chars().all(|c| c == '0') => whole.to_owned(),
        _ => fixed,
    }
}

/// `formatTokens`: 999 stays 999, 1,234 reads 1.23K, 999,999 reads 1M.
pub(crate) fn format_tokens(value: u64) -> String {
    if value < 1000 {
        return value.to_string();
    }
    const SUFFIXES: [&str; 4] = ["K", "M", "B", "T"];
    let mut scaled = value as f64 / 1e3;
    let mut unit = 0;
    while trim_scaled(scaled).parse::<f64>().unwrap_or(0.0).abs() >= 1e3 && unit < SUFFIXES.len() - 1 {
        scaled /= 1e3;
        unit += 1;
    }
    format!("{}{}", trim_scaled(scaled), SUFFIXES[unit])
}

/// `formatPercent` with one digit.
pub(crate) fn format_percent(share: f64) -> String {
    let percent = share * 100.0;
    let shown = |value: f64| {
        let rounded = format!("{value:.1}");
        format!("{}%", rounded.strip_suffix(".0").unwrap_or(&rounded))
    };
    if percent > 0.0 && percent < 0.1 {
        return format!("<{}", shown(0.1));
    }
    if percent < 100.0 && percent > 99.9 {
        return format!(">{}", shown(99.9));
    }
    shown(percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_768_046_400_000;

    #[test]
    fn paging_continues_from_the_cursors_and_resorts() {
        let first = json!({"entries": [], "nextCursors": {"github.com org/a": "c1"}});
        let cursors = next_cursors(&first).unwrap();
        assert_eq!(continued(issues_request("open", "all"), &cursors).1, json!({"state": "open", "limit": 50, "cursors": {"github.com org/a": "c1"}}));
        assert_eq!(next_cursors(&json!({"nextCursors": {}})), None);
        assert_eq!(next_cursors(&json!({})), None);
        let row = |id: &str, updated: &str, title: &str| Row { id: id.into(), title: title.into(), meta: String::new(), badge: None, url: None, raw: json!({"updatedAt": updated}) };
        let mut rows = vec![row("a", "2026-01-03T00:00:00Z", "a"), row("b", "2026-01-01T00:00:00Z", "b")];
        append_page(&mut rows, vec![row("c", "2026-01-02T00:00:00Z", "c"), row("b", "2026-01-01T00:00:00Z", "b2")]);
        assert_eq!(rows.iter().map(|row| row.title.as_str()).collect::<Vec<_>>(), ["a", "c", "b2"]);
    }

    #[test]
    fn requests_match_the_contracts() {
        assert_eq!(issues_request("open", "all"), ("issues.list", json!({"state": "open", "limit": 50})));
        assert_eq!(issues_request("closed", "assigned").1, json!({"state": "closed", "limit": 50, "involvement": "assigned"}));
        assert_eq!(pull_requests_request("merged", "reviewing").1["involvement"], "reviewing");
        assert_eq!(pull_requests_request("merged", "all").0, "pullRequests.list");
        assert_eq!(workflows_request(), ("workflows.subscribe", json!({})));
    }

    #[test]
    fn issues_read_like_the_listing_rows() {
        let reply = json!({"entries": [{
            "host": "github.com", "scope": "o/r", "key": "12", "displayKey": "#12", "title": "Crash on start",
            "url": "https://x/12", "author": {"login": "ada"}, "state": {"category": "open", "name": "Open"},
            "updatedAt": "2026-01-10T11:00:00Z", "commentCount": 3, "labels": [{"name": "bug"}], "projectTitle": "T3"
        }]});
        let rows = parse_issues(&reply, parse_iso_ms("2026-01-10T12:00:00Z").unwrap());
        assert_eq!(rows[0].title, "Crash on start");
        assert_eq!(rows[0].meta, "#12 \u{b7} T3 \u{b7} ada \u{b7} 3 comments \u{b7} bug \u{b7} updated 1h ago");
        assert_eq!(rows[0].badge.as_deref(), Some("Open"));
    }

    #[test]
    fn pull_requests_read_state_checks_and_review() {
        let reply = json!({"entries": [{
            "number": 7, "repository": "o/r", "title": "Fix it", "url": "https://x/7", "state": "open", "isDraft": true,
            "headBranch": "fix", "baseBranch": "main", "additions": 4, "deletions": 1, "author": {"login": "bob"},
            "updatedAt": "2026-01-10T11:55:00Z", "reviewDecision": "changes-requested", "checksState": "failing"
        }]});
        let rows = parse_pull_requests(&reply, parse_iso_ms("2026-01-10T12:00:00Z").unwrap());
        assert_eq!(rows[0].badge.as_deref(), Some("Draft"));
        assert_eq!(rows[0].meta, "o/r#7 \u{b7} fix \u{2192} main \u{b7} bob \u{b7} +4 \u{2212}1 \u{b7} Changes requested \u{b7} Checks failing \u{b7} updated 5m ago");
    }

    #[test]
    fn workflow_snapshots_list_runs() {
        let update = json!({"workflows": [], "questions": [], "runs": [
            {"runId": "r1", "workflow": "triage", "title": "", "status": "paused", "detail": "step failed", "startedAt": "2026-01-10T11:00:00Z"}
        ]});
        let rows = parse_workflow_runs(&update, parse_iso_ms("2026-01-10T12:00:00Z").unwrap()).unwrap();
        assert_eq!(rows[0].title, "triage");
        assert_eq!(rows[0].badge.as_deref(), Some("Paused"));
        assert_eq!(rows[0].meta, "triage \u{b7} step failed \u{b7} started 1h ago");
        assert!(parse_workflow_runs(&json!({"_tag": "WorkflowRunsChange"}), NOW).is_none());
    }

    #[test]
    fn usage_windows_cover_the_days_and_pad_both_ends() {
        let (tag, payload) = usage_request(7, parse_iso_ms("2026-01-10T12:00:00Z").unwrap(), "UTC");
        assert_eq!(tag, "server.getUsageSummary");
        assert_eq!(payload, json!({"sinceDay": "2026-01-03", "untilDay": "2026-01-11", "timeZone": "UTC"}));
        assert_eq!(day_string(0), "1970-01-01");
        assert_eq!(day_string(parse_iso_ms("2024-02-29T23:59:59Z").unwrap()), "2024-02-29");
    }

    #[test]
    fn usage_totals_group_by_model_and_day() {
        let bucket = |day: &str, model: &str, cached: u64, cost: f64, source: &str| {
            json!({"day": day, "provider": "claude", "model": model, "costUsd": cost, "cacheSavingsUsd": 0.5, "costSource": source,
                "totals": {"uncachedInputTokens": 100, "cachedInputTokens": cached, "cacheCreationTokens": 50, "outputTokens": 10, "reasoningTokens": 2}})
        };
        let summary = json!({"buckets": [
            bucket("2026-01-09", "opus", 1000, 2.0, "modelPriced"),
            bucket("2026-01-10", "opus", 0, 1.0, "modelPriced"),
            bucket("2026-01-10", "haiku", 10, 0.0, "unpriced"),
        ]});
        let totals = summarize_usage(&summary);
        assert_eq!(totals.tokens, 1160 + 160 + 170);
        assert_eq!(totals.cached_input, 1010);
        assert_eq!(totals.uncached_input, 450);
        assert_eq!(totals.savings, 1.5);
        assert_eq!(totals.models[0].model, "opus");
        assert_eq!(totals.models[0].cost, 3.0);
        assert!(totals.models[1].unpriced);
        assert_eq!(totals.days[0].0, "2026-01-10");
    }

    #[test]
    fn number_formats_follow_usage_format() {
        assert_eq!(format_usd(1234.567), "$1,234.57");
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1234), "1.23K");
        assert_eq!(format_tokens(12_345), "12.3K");
        assert_eq!(format_tokens(999_999), "1M");
        assert_eq!(format_tokens(1_500_000), "1.50M");
        assert_eq!(format_percent(0.5), "50%");
        assert_eq!(format_percent(0.00001), "<0.1%");
        assert_eq!(format_percent(0.9999), ">99.9%");
        assert_eq!(format_percent(0.1234), "12.3%");
    }
}
