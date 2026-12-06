//! Relaying a linked environment's thread to a client of this environment,
//! over the link this environment already holds (`peer/PeerThreadRelay.ts`).
//! The stream is the linked environment's own thread subscription, passed on
//! item by item; nothing is held here once the client stops listening.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use super::super::Dispatch;
use super::decode::ThreadInput;
use super::http::{self, Request};
use super::links::{self, LINKED_ENVIRONMENTS_OFF, thread_read_error};
use super::peer::{self, LinkFailure};
use super::{PeerLinks, clock};

/// The linked environment sends a heartbeat every 20 seconds, so a stream
/// this quiet has lost its connection without closing it.
const SILENT_STREAM_TIMEOUT: Duration = Duration::from_secs(75);

/// The header a peer renews a link's session with each time it is used.
const LINK_EXPIRES_AT_HEADER: &str = "t3-link-expires-at";

fn unreachable(label: &str) -> Value {
    thread_read_error(
        "unreachable",
        Some(label),
        &format!("{label} did not answer."),
    )
}

/// A link that cannot be used, as the client that asked hears it.
fn from_link_error(failure: &LinkFailure, label: &str) -> Value {
    let reason = match failure.reason {
        reason @ ("unknown_link" | "expired" | "incompatible") => reason,
        _ => "unreachable",
    };
    thread_read_error(reason, Some(label), &failure.message)
}

/// The linked environment's refusal, as the client that asked hears it.
fn from_status(status: u16, code: Option<&str>, label: &str) -> Value {
    if status == 404 && code == Some("thread_not_found") {
        return thread_read_error(
            "thread_not_found",
            Some(label),
            &format!("That thread is no longer on {label}."),
        );
    }
    // An address that stopped serving the route, as after a downgrade there.
    if status == 404 {
        return thread_read_error(
            "incompatible",
            Some(label),
            &format!(
                "{label} runs a T3 Code version that does not share its threads over a link. Update it to read its threads from here."
            ),
        );
    }
    if status == 401 || status == 403 {
        let message = if code == Some("linked_environments_off") {
            format!(
                "{label} has Linked environments turned off. Turn it on in its Settings → Labs."
            )
        } else {
            format!(
                "{label} refused the read. Its link may have been revoked there; link it again."
            )
        };
        return thread_read_error("rejected", Some(label), &message);
    }
    unreachable(label)
}

/// The reason of a `PeerLinkThreadReadError` this module built.
fn reason_of(error: &Value) -> &str {
    error.get("reason").and_then(Value::as_str).unwrap_or("")
}

fn message_of(error: &Value) -> &str {
    error.get("message").and_then(Value::as_str).unwrap_or("")
}

/// An open answer from the linked environment, with the label the client
/// knows it by and how long the peer may take over the rest.
struct Opened {
    label: String,
    body: http::Body,
    timeout: Duration,
}

/// Asks the linked environment for `route` of the thread. The answer stays
/// open until its body is dropped, which is what ends a stream the client
/// stopped listening to.
async fn open(
    service: &PeerLinks,
    state_dir: &Path,
    input: &ThreadInput,
    route: &str,
    extra: Option<(&str, &str)>,
) -> Result<Opened, Value> {
    if !service.enabled(state_dir) {
        return Err(thread_read_error("disabled", None, LINKED_ENVIRONMENTS_OFF));
    }
    let stored = links::find(state_dir, &input.environment_id).map_err(|error| {
        eprintln!("Peer link storage failed: {}", error.0);
        thread_read_error(
            "unreachable",
            None,
            "This environment could not read its links.",
        )
    })?;
    let Some(stored) = stored else {
        return Err(thread_read_error(
            "unknown_link",
            None,
            "This environment is no longer linked to the one this thread is on.",
        ));
    };
    let label = stored.label.clone();
    let resolved = service
        .resolve(state_dir, &input.environment_id)
        .await
        .map_err(|failure| from_link_error(&failure, &label))?;
    if !resolved.peer.link_thread_stream {
        return Err(from_status(404, None, &label));
    }
    let timeout = peer::probe_timeout(&resolved.url);
    let mut query = format!("thread={}", http::encode_component(&input.thread_id));
    if let Some((name, value)) = extra {
        query.push_str(&format!("&{name}={}", http::encode_component(value)));
    }
    let url = format!("{}{route}?{query}", resolved.url);
    // Bounds the headers only: an open stream stays quiet for as long as the
    // thread does.
    let opened = http::open(Request::get(&url, timeout).bearer(&resolved.token))
        .await
        // Not recorded: listing checks again whether the peer answers.
        .map_err(|_| unreachable(&label))?;
    if opened.status != 200 {
        // A refusal whose body never arrives is still the refusal its status
        // names.
        let mut body = opened.body;
        let refusal = match tokio::time::timeout(timeout, body.read_line()).await {
            Ok(Some(line)) => serde_json::from_str::<Value>(&line).ok().and_then(|value| {
                value
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
            _ => None,
        };
        let failure = from_status(opened.status, refusal.as_deref(), &label);
        // A refusal is still an answer: the link reached the peer, except
        // where it was turned away.
        let recorded = if reason_of(&failure) == "thread_not_found" {
            None
        } else {
            Some(message_of(&failure).to_owned())
        };
        links::record_outcome(
            state_dir,
            &input.environment_id,
            recorded.as_deref(),
            &clock::now(),
        );
        return Err(failure);
    }
    links::record_outcome(state_dir, &input.environment_id, None, &clock::now());
    // A peer renews a link each time it is used, and says when it now ends.
    if let Some(renewed) = opened
        .header(LINK_EXPIRES_AT_HEADER)
        .and_then(clock::parse)
        .map(clock::format)
    {
        links::record_expiry(state_dir, &input.environment_id, &renewed);
    }
    Ok(Opened {
        label,
        body: opened.body,
        timeout,
    })
}

/// Reads the whole JSON answer, bounded so that a peer that sends headers and
/// then stalls does not leave the read waiting.
async fn read_json(mut opened: Opened, required: &[&str]) -> Result<Value, Value> {
    let read = async {
        let mut body = String::new();
        while let Some(line) = opened.body.read_line().await {
            body.push_str(&line);
        }
        body
    };
    let body = tokio::time::timeout(opened.timeout, read)
        .await
        .map_err(|_| unreachable(&opened.label))?;
    let value: Value = serde_json::from_str(&body).map_err(|_| unreachable(&opened.label))?;
    // The original decodes the answer with the owner's own schema; this port
    // passes the peer's JSON through and checks the shape it must have, so a
    // body that is not that answer is a failed read rather than a reply.
    if !required.iter().all(|field| value.get(*field).is_some()) {
        return Err(unreachable(&opened.label));
    }
    Ok(value)
}

/// The turns before a snapshot's window, as the owner's client pages them.
pub async fn history_page(service: &PeerLinks, state_dir: &Path, input: &ThreadInput) -> Dispatch {
    let cursor = input.extra.clone().unwrap_or_default();
    let opened = open(
        service,
        state_dir,
        input,
        peer::THREAD_HISTORY_ROUTE,
        Some(("cursor", &cursor)),
    )
    .await;
    match opened {
        Err(failure) => Dispatch::Failure(failure),
        Ok(opened) => {
            match read_json(
                opened,
                &["snapshotSequence", "items", "nextCursor", "hasMoreHistory"],
            )
            .await
            {
                Ok(page) => Dispatch::Success(page),
                Err(failure) => Dispatch::Failure(failure),
            }
        }
    }
}

/// One item in full, for a row the reader opens.
pub async fn item(service: &PeerLinks, state_dir: &Path, input: &ThreadInput) -> Dispatch {
    let item_id = input.extra.clone().unwrap_or_default();
    let opened = open(
        service,
        state_dir,
        input,
        peer::THREAD_ITEM_ROUTE,
        Some(("item", &item_id)),
    )
    .await;
    match opened {
        Err(failure) => Dispatch::Failure(failure),
        Ok(opened) => match read_json(opened, &["item"]).await {
            Ok(item) => Dispatch::Success(item),
            Err(failure) => Dispatch::Failure(failure),
        },
    }
}

/// A snapshot of the thread, then its live items, until the client or the peer
/// ends it.
///
/// The seam carries no mid-stream failure, so a stream the peer closes or
/// leaves silent ends its chunks here, where the original ends the stream with
/// an `unreachable` failure. A client reconnects on either.
pub async fn subscribe(service: &PeerLinks, state_dir: &Path, input: &ThreadInput) -> Dispatch {
    let opened = match open(service, state_dir, input, peer::THREAD_STREAM_ROUTE, None).await {
        Ok(opened) => opened,
        Err(failure) => return Dispatch::Failure(failure),
    };
    let (sender, updates) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut body = opened.body;
        let mut data = String::new();
        loop {
            let line = match tokio::time::timeout(SILENT_STREAM_TIMEOUT, body.read_line()).await {
                Ok(Some(line)) => line,
                // The peer closed the stream, or went quiet past its
                // heartbeat: the client hears the close and asks again.
                _ => break,
            };
            if line.is_empty() {
                let frame = std::mem::take(&mut data);
                if frame.is_empty() {
                    continue;
                }
                // An item this version cannot read is skipped, as the owner's
                // own client skips it. That includes an event kind from a
                // newer peer.
                let Ok(item) = serde_json::from_str::<Value>(&frame) else {
                    continue;
                };
                let kind = item.get("kind").and_then(Value::as_str);
                if kind.is_none() || kind == Some("unknown-event") {
                    continue;
                }
                if sender.send(vec![item]).await.is_err() {
                    // Nothing is held here once the client stops listening.
                    break;
                }
                continue;
            }
            if let Some(field) = line.strip_prefix("data:") {
                data.push_str(field.strip_prefix(' ').unwrap_or(field));
            }
            // A comment line, which is how the peer's heartbeat arrives, and
            // any other field are ignored.
        }
        drop(sender);
    });
    Dispatch::Stream {
        initial: Vec::new(),
        updates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_becomes_the_reason_the_client_branches_on() {
        assert_eq!(
            reason_of(&from_status(404, Some("thread_not_found"), "Attic")),
            "thread_not_found"
        );
        assert_eq!(reason_of(&from_status(404, None, "Attic")), "incompatible");
        assert_eq!(reason_of(&from_status(401, None, "Attic")), "rejected");
        let off = from_status(403, Some("linked_environments_off"), "Attic");
        assert!(message_of(&off).contains("Settings → Labs"), "{off}");
        assert_eq!(reason_of(&from_status(500, None, "Attic")), "unreachable");
    }

    #[test]
    fn a_link_failure_keeps_only_the_reasons_the_read_shares() {
        for (reason, expected) in [
            ("unknown_link", "unknown_link"),
            ("expired", "expired"),
            ("incompatible", "incompatible"),
            ("storage", "unreachable"),
            ("pairing_rejected", "unreachable"),
            ("unreachable", "unreachable"),
        ] {
            let failure = LinkFailure::new(reason, "why");
            let read = from_link_error(&failure, "Attic");
            assert_eq!(reason_of(&read), expected);
            assert_eq!(message_of(&read), "why");
            assert_eq!(read.get("label").and_then(Value::as_str), Some("Attic"));
        }
    }
}
