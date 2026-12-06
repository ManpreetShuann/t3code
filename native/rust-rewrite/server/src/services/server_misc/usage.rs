//! `server.getUsageSummary` and `server.refreshUsageRates`, as
//! apps/server/src/usage/UsageService.ts serve them: the window checks, the
//! LiteLLM rate table of usagePricing.ts and its on-disk cache.
//!
//! This lane holds no provider instances, so no transcript directory is known
//! to scan: a summary answers with no buckets and no sources, and the pricing
//! block is the real one.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};

use serde_json::{Map, Value, json};

use super::{http, wire};

const LITELLM_RATES_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const LITELLM_RATES_API_URL: &str = "https://api.github.com/repos/BerriAI/litellm/contents/model_prices_and_context_window.json?ref=main";
const RATES_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const RATES_REFRESH_FLOOR_MS: i64 = 60 * 1000;
const MAX_HOURLY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// `USAGE_CONTRACT_VERSION`.
const CONTRACT_VERSION: i64 = 6;

/// The rate-table URLs a test points this at, honoured only with the test-hook
/// flag set, so a stray variable cannot redirect a real server's fetch.
fn rate_urls() -> (String, String) {
    if std::env::var("T3_NATIVE_SERVER_TEST_HOOKS").as_deref() == Ok("1")
        && let Ok(url) = std::env::var("T3_NATIVE_SERVER_TEST_RATES_URL")
    {
        return (url.clone(), url);
    }
    (
        LITELLM_RATES_URL.to_owned(),
        LITELLM_RATES_API_URL.to_owned(),
    )
}

// ── The rate table ───────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
struct TokenRates {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_creation: f64,
    cache_creation_1h: f64,
}

#[derive(Clone, Copy, PartialEq)]
struct SpeedRates {
    standard: TokenRates,
    fast: Option<TokenRates>,
    ultrafast: Option<TokenRates>,
}

#[derive(Clone, Copy, PartialEq)]
struct ContextTier {
    threshold_tokens: i64,
    rate: SpeedRates,
}

#[derive(Clone, PartialEq)]
struct ModelRate {
    speeds: SpeedRates,
    context_tiers: Vec<ContextTier>,
}

/// LiteLLM prefixes for the model makers' own APIs.
const FIRST_PARTY_PROVIDERS: [&str; 7] = [
    "anthropic",
    "deepseek",
    "gemini",
    "meta",
    "mistral",
    "openai",
    "xai",
];

fn finite(entry: &Map<String, Value>, key: &str) -> Option<f64> {
    entry
        .get(key)
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// `readTokenRates`: a missing cache rate falls back to input pricing, and a
/// missing one-hour write rate to the five-minute one.
fn read_token_rates(
    entry: &Map<String, Value>,
    suffix: &str,
    standard: Option<&TokenRates>,
    output_fallback: Option<f64>,
) -> Option<TokenRates> {
    let input = finite(entry, &format!("input_cost_per_token{suffix}"))?;
    let output = finite(entry, &format!("output_cost_per_token{suffix}")).or(output_fallback)?;
    let cache_rate = |name: &str, of: fn(&TokenRates) -> f64, fallback: f64| -> f64 {
        finite(entry, &format!("{name}{suffix}")).unwrap_or_else(|| match standard {
            Some(standard) if standard.input > 0.0 => (of(standard) / standard.input) * input,
            _ => fallback,
        })
    };
    let cache_creation = cache_rate(
        "cache_creation_input_token_cost",
        |rates| rates.cache_creation,
        input,
    );
    Some(TokenRates {
        input,
        output,
        cache_read: cache_rate(
            "cache_read_input_token_cost",
            |rates| rates.cache_read,
            input,
        ),
        cache_creation,
        cache_creation_1h: cache_rate(
            "cache_creation_input_token_cost_above_1hr",
            |rates| rates.cache_creation_1h,
            cache_creation,
        ),
    })
}

fn scale(rates: &TokenRates, multiple: f64) -> TokenRates {
    TokenRates {
        input: rates.input * multiple,
        output: rates.output * multiple,
        cache_read: rates.cache_read * multiple,
        cache_creation: rates.cache_creation * multiple,
        cache_creation_1h: rates.cache_creation_1h * multiple,
    }
}

fn fast_multiplier(entry: &Map<String, Value>) -> Option<f64> {
    entry
        .get("provider_specific_entry")?
        .as_object()?
        .get("fast")
        .and_then(Value::as_f64)
        .filter(|fast| fast.is_finite() && *fast > 0.0)
}

fn read_speed_rates(entry: &Map<String, Value>, standard: TokenRates, suffix: &str) -> SpeedRates {
    SpeedRates {
        standard,
        fast: match fast_multiplier(entry) {
            Some(multiple) => Some(scale(&standard, multiple)),
            None => read_token_rates(entry, &format!("{suffix}_priority"), Some(&standard), None),
        },
        ultrafast: read_token_rates(entry, &format!("{suffix}_ultrafast"), Some(&standard), None),
    }
}

/// `^input_cost_per_token_above_(\d{1,7})k_tokens(?:_priority|_ultrafast)?$`.
fn context_threshold(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("input_cost_per_token_above_")?;
    let rest = rest
        .strip_suffix("_priority")
        .or_else(|| rest.strip_suffix("_ultrafast"))
        .unwrap_or(rest);
    let digits = rest.strip_suffix("k_tokens")?;
    (!digits.is_empty() && digits.len() <= 7 && digits.chars().all(|c| c.is_ascii_digit()))
        .then_some(digits)
}

fn read_context_tiers(entry: &Map<String, Value>, base: TokenRates) -> Vec<ContextTier> {
    let mut order: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for key in entry.keys() {
        if let Some(threshold) = context_threshold(key)
            && seen.insert(threshold.to_owned())
        {
            order.push(threshold.to_owned());
        }
    }
    let mut tiers: Vec<ContextTier> = order
        .iter()
        .map(|threshold| {
            let suffix = format!("_above_{threshold}k_tokens");
            let standard =
                read_token_rates(entry, &suffix, Some(&base), Some(base.output)).unwrap_or(base);
            ContextTier {
                threshold_tokens: threshold.parse::<i64>().unwrap_or(0) * 1_000,
                rate: read_speed_rates(entry, standard, &suffix),
            }
        })
        .collect();
    tiers.sort_by_key(|tier| std::cmp::Reverse(tier.threshold_tokens));
    tiers
}

fn same_token_rates(left: Option<&TokenRates>, right: Option<&TokenRates>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right,
        (None, None) => true,
        _ => false,
    }
}

fn merge_speed_rates(left: &SpeedRates, right: &SpeedRates) -> Option<SpeedRates> {
    let fast = left.fast.or(right.fast);
    let ultrafast = left.ultrafast.or(right.ultrafast);
    if !same_token_rates(Some(&left.standard), Some(&right.standard))
        || !same_token_rates(fast.as_ref(), right.fast.or(fast).as_ref())
        || !same_token_rates(ultrafast.as_ref(), right.ultrafast.or(ultrafast).as_ref())
    {
        return None;
    }
    Some(SpeedRates {
        standard: left.standard,
        fast,
        ultrafast,
    })
}

fn merge_context_tiers(left: &[ContextTier], right: &[ContextTier]) -> Option<Vec<ContextTier>> {
    if left.is_empty() {
        return Some(right.to_vec());
    }
    if right.is_empty() {
        return Some(left.to_vec());
    }
    if left.len() != right.len() {
        return None;
    }
    let mut merged = Vec::with_capacity(left.len());
    for (tier, other) in left.iter().zip(right) {
        let rate = merge_speed_rates(&tier.rate, &other.rate)?;
        if tier.threshold_tokens != other.threshold_tokens {
            return None;
        }
        merged.push(ContextTier {
            threshold_tokens: tier.threshold_tokens,
            rate,
        });
    }
    Some(merged)
}

fn merge_alias_rate(left: &ModelRate, right: &ModelRate) -> Option<ModelRate> {
    Some(ModelRate {
        speeds: merge_speed_rates(&left.speeds, &right.speeds)?,
        context_tiers: merge_context_tiers(&left.context_tiers, &right.context_tiers)?,
    })
}

/// `parseRateTable`. Only the number of keys reaches the wire, as
/// `UsagePricing.knownModels`.
fn parse_rate_table(document: &Value) -> HashMap<String, ModelRate> {
    let mut table: HashMap<String, ModelRate> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let Some(entries) = document.as_object() else {
        return table;
    };
    for (name, raw) in entries {
        let Some(entry) = raw.as_object() else {
            continue;
        };
        let Some(standard) = read_token_rates(entry, "", None, None) else {
            continue;
        };
        let key = name.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        if table
            .insert(
                key.clone(),
                ModelRate {
                    speeds: read_speed_rates(entry, standard, ""),
                    context_tiers: read_context_tiers(entry, standard),
                },
            )
            .is_none()
        {
            order.push(key);
        }
    }

    struct Candidate {
        rate: Option<ModelRate>,
        first_party: bool,
    }
    let mut alias_order: Vec<String> = Vec::new();
    let mut candidates: HashMap<String, Candidate> = HashMap::new();
    for key in &order {
        let rate = table.get(key).expect("a listed key").clone();
        let slash = key.find('/');
        let alias = match slash {
            None => key
                .strip_prefix("anthropic.")
                .unwrap_or(key.as_str())
                .to_owned(),
            Some(_) => key
                .rsplit_once('/')
                .map(|(_, bare)| bare.to_owned())
                .unwrap_or_else(|| key.clone()),
        };
        if alias.is_empty() || alias == *key || table.contains_key(&alias) {
            continue;
        }
        let first_party = slash.is_some_and(|index| FIRST_PARTY_PROVIDERS.contains(&&key[..index]));
        match candidates.get_mut(&alias) {
            None => {
                alias_order.push(alias.clone());
                candidates.insert(
                    alias,
                    Candidate {
                        rate: Some(rate),
                        first_party,
                    },
                );
            }
            Some(held) if first_party && !held.first_party => {
                held.rate = Some(rate);
                held.first_party = true;
            }
            Some(held) => {
                if let Some(existing) = &held.rate
                    && first_party == held.first_party
                {
                    held.rate = merge_alias_rate(existing, &rate);
                }
            }
        }
    }
    for alias in alias_order {
        if let Some(Candidate {
            rate: Some(rate), ..
        }) = candidates.remove(&alias)
        {
            table.insert(alias, rate);
        }
    }
    table
}

// ── The rates cache ──────────────────────────────────────────────────

struct Rates {
    known_models: usize,
    fetched_at_ms: Option<i64>,
    last_failed_at_ms: Option<i64>,
    status: &'static str,
    loaded_saved: bool,
}

static RATES: LazyLock<Mutex<Rates>> = LazyLock::new(|| {
    Mutex::new(Rates {
        known_models: 0,
        fetched_at_ms: None,
        last_failed_at_ms: None,
        status: "unavailable",
        loaded_saved: false,
    })
});
/// One fetch at a time, as `ratesLock` keeps it.
static RATES_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn rates_cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join("usage-model-rates.json")
}

fn pricing() -> Value {
    let rates = RATES.lock().expect("usage rates");
    json!({
        "status": rates.status,
        "source": LITELLM_RATES_URL,
        "fetchedAt": match rates.fetched_at_ms {
            Some(at) => Value::String(wire::iso_millis(at)),
            None => Value::Null,
        },
        "knownModels": rates.known_models,
    })
}

fn load_saved(state_dir: &Path) {
    {
        let rates = RATES.lock().expect("usage rates");
        if rates.loaded_saved {
            return;
        }
    }
    let parsed = std::fs::read_to_string(rates_cache_path(state_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|saved| {
            let fetched_at_ms = saved.get("fetchedAtMs")?.as_f64()? as i64;
            let table = parse_rate_table(saved.get("document")?);
            (!table.is_empty()).then_some((fetched_at_ms, table.len()))
        });
    let mut rates = RATES.lock().expect("usage rates");
    rates.loaded_saved = true;
    if let Some((fetched_at_ms, known_models)) = parsed {
        rates.known_models = known_models;
        rates.fetched_at_ms = Some(fetched_at_ms);
        rates.status = "cached";
    }
}

async fn fetch_rates(url: &str, accept: &str) -> Option<(Value, usize)> {
    let response = http::send(http::Request {
        method: "GET",
        url,
        headers: vec![("accept".to_owned(), accept.to_owned())],
        body: None,
        timeout: FETCH_TIMEOUT,
    })
    .await
    .ok()?;
    if !(200..300).contains(&response.status) {
        return None;
    }
    let document: Value = serde_json::from_str(&response.body).ok()?;
    let table = parse_rate_table(&document);
    (!table.is_empty()).then_some((document, table.len()))
}

/// `loadRates`.
async fn load_rates(state_dir: &Path, force: bool) {
    let now_ms = wire::now_millis();
    let max_age_ms = if force {
        RATES_REFRESH_FLOOR_MS
    } else {
        RATES_TTL_MS
    };
    load_saved(state_dir);
    {
        let rates = RATES.lock().expect("usage rates");
        if rates
            .fetched_at_ms
            .is_some_and(|at| now_ms - at < max_age_ms)
            || rates
                .last_failed_at_ms
                .is_some_and(|at| now_ms - at < RATES_REFRESH_FLOOR_MS)
        {
            return;
        }
    }
    let (raw_url, api_url) = rate_urls();
    let mut fetched = fetch_rates(&raw_url, "application/json").await;
    if fetched.is_none() {
        fetched = fetch_rates(&api_url, "application/vnd.github.raw+json").await;
    }
    let Some((document, known_models)) = fetched else {
        let mut rates = RATES.lock().expect("usage rates");
        rates.last_failed_at_ms = Some(wire::now_millis());
        if rates.known_models > 0 {
            rates.status = "cached";
        }
        return;
    };
    {
        let mut rates = RATES.lock().expect("usage rates");
        rates.known_models = known_models;
        rates.fetched_at_ms = Some(now_ms);
        rates.last_failed_at_ms = None;
        rates.status = "fresh";
    }
    let path = rates_cache_path(state_dir);
    let contents = json!({ "fetchedAtMs": now_ms, "document": document }).to_string();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temporary = path.with_extension(format!("json.{}", uuid::Uuid::new_v4()));
    if std::fs::write(&temporary, contents).is_ok() && std::fs::rename(&temporary, &path).is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
}

pub async fn refresh_rates(state_dir: &Path) -> Value {
    let _guard = RATES_LOCK.lock().await;
    load_rates(state_dir, true).await;
    pricing()
}

// ── The summary ──────────────────────────────────────────────────────

pub struct SummaryInput {
    pub since_day: String,
    pub until_day: String,
    pub time_zone: String,
    pub resolution: Option<String>,
    pub since_time: Option<String>,
    pub until_time: Option<String>,
    pub model_filter: Option<Value>,
}

fn is_day(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && parts
            .iter()
            .all(|part| part.chars().all(|c| c.is_ascii_digit()))
}

pub fn decode_summary(payload: &Value) -> Result<SummaryInput, String> {
    let fields = wire::object(payload, "payload")?;
    let since_day = wire::trimmed_non_empty(fields.get("sinceDay"), "sinceDay")?;
    let until_day = wire::trimmed_non_empty(fields.get("untilDay"), "untilDay")?;
    for (field, value) in [("sinceDay", &since_day), ("untilDay", &until_day)] {
        if !is_day(value) {
            return Err(format!("{field} must be a YYYY-MM-DD day"));
        }
    }
    let time_zone = wire::trimmed_non_empty(fields.get("timeZone"), "timeZone")?;
    let resolution = match fields.get("resolution") {
        None | Some(Value::Null) => None,
        Some(value) => Some(wire::literal(Some(value), &["day", "hour"], "resolution")?),
    };
    Ok(SummaryInput {
        since_day,
        until_day,
        time_zone,
        resolution,
        since_time: wire::optional_trimmed_non_empty(fields.get("sinceTime"), "sinceTime")?,
        until_time: wire::optional_trimmed_non_empty(fields.get("untilTime"), "untilTime")?,
        model_filter: fields.get("modelFilter").cloned().filter(|v| !v.is_null()),
    })
}

fn read_error(reason: &str, detail: String) -> Value {
    json!({ "_tag": "UsageReadError", "reason": reason, "detail": detail })
}

/// An ISO-8601 instant, which is all `DateTime.make` accepts for these fields.
fn instant_millis(text: &str) -> Option<i64> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|at| (at.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// `scanSummary`: the window checks, then the scan. No provider instance is
/// configured in this lane, so the scan finds no source to read.
pub async fn summary(state_dir: &Path, input: &SummaryInput) -> Result<Value, Value> {
    if input.since_day > input.until_day {
        return Err(read_error(
            "invalidWindow",
            format!(
                "sinceDay '{}' is after untilDay '{}'",
                input.since_day, input.until_day
            ),
        ));
    }
    if input.resolution.as_deref() == Some("hour") {
        let since = input.since_time.as_deref().and_then(instant_millis);
        let until = input.until_time.as_deref().and_then(instant_millis);
        let (Some(since), Some(until)) = (since, until) else {
            return Err(read_error(
                "invalidWindow",
                "Hourly usage requires valid sinceTime and untilTime instants".to_owned(),
            ));
        };
        let duration_ms = until - since;
        if duration_ms <= 0 || duration_ms > MAX_HOURLY_WINDOW_MS {
            return Err(read_error(
                "invalidWindow",
                "Hourly usage window must be greater than zero and at most 24 hours".to_owned(),
            ));
        }
    }
    let started_ms = wire::now_millis();
    {
        let _guard = RATES_LOCK.lock().await;
        load_rates(state_dir, false).await;
    }
    let read_at_ms = wire::now_millis();
    let mut summary = json!({
        "contractVersion": CONTRACT_VERSION,
        "readAt": wire::iso_millis(read_at_ms),
        "timeZone": input.time_zone,
        "sinceDay": input.since_day,
        "untilDay": input.until_day,
        "buckets": [],
        "sources": [],
        "pricing": pricing(),
        "scanDurationMs": (read_at_ms - started_ms).max(0),
        "accessRequests": [],
    });
    if let Some(filter) = &input.model_filter {
        summary["modelFilter"] = filter.clone();
    }
    Ok(summary)
}
