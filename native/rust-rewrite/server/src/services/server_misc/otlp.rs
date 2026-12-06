//! `server.checkOtlpEndpoint`, as apps/server/src/observability/OtlpEndpointCheck.ts
//! checks it: post an empty export for the signal and report whether the
//! collector took it.
//!
//! The original sends the running signal's configured headers only when the
//! URL being checked is the one it already exports to. This lane configures no
//! OTLP endpoint, so no header — and so no credential — is ever sent.

use std::time::Duration;

use serde_json::{Value, json};

use super::{http, wire};

const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Check {
    pub signal: String,
    pub url: String,
}

pub fn decode(payload: &Value) -> Result<Check, String> {
    let fields = wire::object(payload, "payload")?;
    let signal = wire::literal(
        fields.get("signal"),
        &["traces", "metrics", "logs"],
        "signal",
    )?;
    let url = wire::trimmed_non_empty(fields.get("url"), "url")?;
    let lowered = url.to_ascii_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) || url.len() < 8 {
        return Err("url must be an http or https address".to_owned());
    }
    Ok(Check { signal, url })
}

/// The `http/json` empty export for each signal, which is the default protocol
/// of `DEFAULT_SIGNAL_EXPORT`.
fn empty_export(signal: &str) -> Vec<u8> {
    let body = match signal {
        "metrics" => json!({ "resourceMetrics": [] }),
        "logs" => json!({ "resourceLogs": [] }),
        _ => json!({ "resourceSpans": [] }),
    };
    body.to_string().into_bytes()
}

pub async fn check(input: &Check) -> Value {
    let started = std::time::Instant::now();
    let response = http::send(http::Request {
        method: "POST",
        url: &input.url,
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: Some(empty_export(&input.signal)),
        timeout: CHECK_TIMEOUT,
    })
    .await;
    match response {
        Err(http::Failure::TimedOut) => json!({ "_tag": "Unreachable", "timedOut": true }),
        Err(http::Failure::Unreachable) => {
            json!({ "_tag": "Unreachable", "timedOut": false })
        }
        Ok(response) if !(200..300).contains(&response.status) => {
            json!({ "_tag": "Rejected", "status": response.status })
        }
        Ok(_) => json!({
            "_tag": "Accepted",
            "latencyMs": started.elapsed().as_millis() as u64,
        }),
    }
}
