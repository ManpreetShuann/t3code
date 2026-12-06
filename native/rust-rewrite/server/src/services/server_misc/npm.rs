//! `server.getNpmRelease`, as apps/server/src/cloud/npmRelease.ts reads it:
//! `npm view` when npm resolves, otherwise the public registry, with a
//! one-minute cache and the original's exact refusal reasons.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use serde_json::{Value, json};

use super::{http, wire};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
const CACHE_TTL_MS: i64 = 60_000;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const PUBLIC_REGISTRY: &str = "https://registry.npmjs.org";

/// The registry a test points this at. Honoured only when the test-hook flag is
/// set too, so a stray variable cannot redirect a real server's lookup.
fn registry_base_url() -> String {
    if std::env::var("T3_NATIVE_SERVER_TEST_HOOKS").as_deref() == Ok("1")
        && let Ok(url) = std::env::var("T3_NATIVE_SERVER_TEST_NPM_REGISTRY_URL")
    {
        return url;
    }
    PUBLIC_REGISTRY.to_owned()
}

pub fn decode_spec(payload: &Value) -> Result<String, String> {
    let fields = wire::object(payload, "payload")?;
    let spec = wire::trimmed_non_empty(fields.get("spec"), "spec")?;
    wire::max_length(&spec, 64, "spec")?;
    if is_spec(&spec) {
        Ok(spec)
    } else {
        Err("spec must be \"latest\", \"nightly\" or an exact version".to_owned())
    }
}

fn is_spec(spec: &str) -> bool {
    spec == "latest" || spec == "nightly" || is_version(spec)
}

/// `^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$`.
fn is_version(text: &str) -> bool {
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let numbers = parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let prerelease = pre.is_none_or(|pre| {
        !pre.is_empty()
            && pre
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    });
    numbers && prerelease
}

pub fn error(reason: &str) -> Value {
    json!({ "_tag": "ServerNpmReleaseError", "reason": reason })
}

/// `Ok(None)` is the original's `null`: the registry knows no such release.
pub type Release = Result<Option<Value>, Value>;

struct Cached {
    at_ms: i64,
    release: Release,
}

static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached(spec: &str, now_ms: i64) -> Option<Release> {
    let cache = CACHE.lock().expect("npm release cache");
    cache
        .get(spec)
        .filter(|entry| now_ms - entry.at_ms < CACHE_TTL_MS)
        .map(|entry| entry.release.clone())
}

pub async fn get(spec: &str) -> Release {
    let now_ms = wire::now_millis();
    if let Some(release) = cached(spec, now_ms) {
        return release;
    }
    let release = match resolve_npm(spec).await {
        Some(npm) => lookup_with_npm(&npm, spec).await,
        None => lookup_public(spec).await,
    };
    CACHE.lock().expect("npm release cache").insert(
        spec.to_owned(),
        Cached {
            at_ms: now_ms,
            release: release.clone(),
        },
    );
    release
}

/// The npm a test points this at, honoured only with the test-hook flag set,
/// so a stray variable cannot redirect a real server's lookup. A test names in
/// `…_NPM_MISSING_SPEC` the one spec for which npm is reported missing, so the
/// public-registry fallback is covered beside the npm path without either test
/// rewriting the other's environment mid-run.
async fn resolve_npm(spec: &str) -> Option<String> {
    if std::env::var("T3_NATIVE_SERVER_TEST_HOOKS").as_deref() == Ok("1") {
        if std::env::var("T3_NATIVE_SERVER_TEST_NPM_MISSING_SPEC").as_deref() == Ok(spec) {
            return None;
        }
        if let Ok(path) = std::env::var("T3_NATIVE_SERVER_TEST_NPM_PATH") {
            return Some(path);
        }
    }
    let output = tokio::process::Command::new("sh")
        .arg("-c")
        .arg("command -v npm")
        .output()
        .await
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !path.is_empty()).then_some(path)
}

async fn lookup_with_npm(npm: &str, spec: &str) -> Release {
    let run = tokio::process::Command::new(npm)
        .arg("view")
        .arg("--global")
        .arg("--json")
        .arg(format!("t3@{spec}"))
        .arg("version")
        .arg("t3code")
        .output();
    let output = match tokio::time::timeout(LOOKUP_TIMEOUT, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err(error("npm could not complete the lookup.")),
        Err(_) => return Err(error("npm returned an incomplete response.")),
    };
    if output.stdout.len() > MAX_OUTPUT_BYTES || String::from_utf8(output.stdout.clone()).is_err() {
        return Err(error("npm returned an incomplete response."));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        let code = serde_json::from_str::<Value>(&stdout)
            .ok()
            .and_then(|value| value["error"]["code"].as_str().map(str::to_owned));
        if code.as_deref() == Some("E404") {
            return Ok(None);
        }
        return Err(error("npm could not read release metadata."));
    }
    to_release(spec, &stdout)
}

async fn lookup_public(spec: &str) -> Release {
    let unreachable =
        error("npm is not installed and the public npm registry could not be reached.");
    let response = http::send(http::Request {
        method: "GET",
        url: &format!("{}/t3/{spec}", registry_base_url()),
        headers: Vec::new(),
        body: None,
        timeout: LOOKUP_TIMEOUT,
    })
    .await;
    match response {
        Ok(response) if response.status == 404 => Ok(None),
        Ok(response) if (200..300).contains(&response.status) => to_release(spec, &response.body),
        _ => Err(unreachable),
    }
}

/// `toRelease`: a manifest object, a one-element array of one, or npm's bare
/// version string.
fn to_release(spec: &str, json_text: &str) -> Release {
    let invalid = || Err(error("npm returned invalid release metadata."));
    let Ok(decoded) = serde_json::from_str::<Value>(json_text) else {
        return invalid();
    };
    let manifest = match &decoded {
        Value::String(version) if is_version(version) => json!({ "version": version }),
        Value::Object(fields) if fields.contains_key("version") => decoded.clone(),
        Value::Array(entries) if entries.len() == 1 && entries[0].is_object() => entries[0].clone(),
        _ => return invalid(),
    };
    let Some(version) = manifest["version"].as_str().filter(|v| is_version(v)) else {
        return invalid();
    };
    if spec != "latest" && spec != "nightly" && version != spec {
        return invalid();
    }
    let mut release = json!({ "version": version });
    if let Some(migration) = manifest["t3code"]["databaseMigration"].as_i64() {
        release["databaseMigration"] = json!(migration);
    }
    Ok(Some(release))
}
