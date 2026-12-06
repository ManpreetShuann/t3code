//! Answering the card an agent raises to ask the user for a link
//! (`peer/PeerLinkRequests.ts`). The user picks the machine and access in the
//! card, and their client answers with its addresses and a pairing code that
//! goes straight to the link, never into the transcript or the agent's
//! context.
//!
//! The original keeps the card as a `link_request` turn item in the thread
//! store, which this port does not hold, so a card lives in
//! `state_dir/peer_links/requests/<turn item id>.json` and the notice the
//! agent is woken with is recorded on it. A thread with no such card answers
//! `not_found`, as the original does for a card that is gone.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};

use super::super::Dispatch;
use super::decode::{Answer, AnswerInput};
use super::links::{self, StoredLink};
use super::{PeerLinks, clock};

/// A card's file name, which is its turn item id with nothing that could
/// leave the directory.
fn card_path(state_dir: &Path, turn_item_id: &str) -> PathBuf {
    let safe: String = turn_item_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    links::directory(state_dir)
        .join("requests")
        .join(format!("{safe}.json"))
}

/// One answer per card at a time: two answers racing on one card must not
/// both link. Other cards go on while a slow peer holds one.
fn answer_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(locks.entry(path.to_path_buf()).or_default())
}

/// What a card update may change (`LinkRequestOutcome`).
struct Outcome {
    status: &'static str,
    linked: Option<StoredLink>,
    failure: Option<String>,
}

impl Outcome {
    fn declined() -> Self {
        Self {
            status: "declined",
            linked: None,
            failure: None,
        }
    }

    fn linked(link: StoredLink) -> Self {
        Self {
            status: "linked",
            linked: Some(link),
            failure: None,
        }
    }

    fn failed(failure: impl Into<String>) -> Self {
        Self {
            status: "failed",
            linked: None,
            failure: Some(failure.into()),
        }
    }

    fn write_onto(&self, card: &mut Map<String, Value>) {
        card.insert("linkStatus".into(), json!(self.status));
        for key in [
            "linkedEnvironmentId",
            "linkedLabel",
            "linkedAccess",
            "failure",
        ] {
            card.remove(key);
        }
        if let Some(link) = &self.linked {
            card.insert("linkedEnvironmentId".into(), json!(link.environment_id));
            card.insert("linkedLabel".into(), json!(link.label));
            card.insert("linkedAccess".into(), json!(link.access));
        }
        if let Some(failure) = &self.failure {
            card.insert("failure".into(), json!(failure));
        }
    }
}

/// What the agent's words call the target: its address, its id, or the user's
/// pick.
fn link_target(card: &Map<String, Value>) -> String {
    card.get("url")
        .or_else(|| card.get("environmentId"))
        .and_then(Value::as_str)
        .unwrap_or("a machine")
        .to_owned()
}

/// The notification an answer sends the agent: what the card says, and what to
/// do next. It carries the outcome only, never the pairing code.
fn outcome_notice(card: &Map<String, Value>, outcome: &Outcome) -> Value {
    let target = link_target(card);
    let (text, result, summary) = match (outcome.status, &outcome.linked) {
        ("linked", Some(link)) => (
            format!(
                "The user linked {} with {} access. Pass environmentId {} to act there.",
                link.label, link.access, link.environment_id
            ),
            "completed",
            format!("Linked {}", link.label),
        ),
        ("failed", _) => (
            format!(
                "Linking {target} failed: {}. Call t3_environment_link again if the user still wants it.",
                outcome
                    .failure
                    .clone()
                    .unwrap_or_else(|| "the other environment refused".into())
            ),
            "failed",
            format!("Could not link {target}"),
        ),
        _ => (
            format!("The user declined to link {target}."),
            "cancelled",
            format!("Declined to link {target}"),
        ),
    };
    json!({
        "messageId": format!(
            "message:link-request:{}",
            card.get("turnItemId").and_then(Value::as_str).unwrap_or_default()
        ),
        "text": text,
        "notification": {
            "source": {"kind": "background_task"},
            "outcome": result,
            "summary": summary,
        },
    })
}

/// The stored link to `environment_id`, or nothing once it has expired: an
/// expired link needs a new pairing code, which only the card asks for.
fn usable_link(state_dir: &Path, environment_id: &str) -> Result<Option<StoredLink>, String> {
    match links::find(state_dir, environment_id) {
        Err(error) => {
            eprintln!("Peer link storage failed: {}", error.0);
            Err(
                "Linked environments could not be read or saved here. The server log has details."
                    .into(),
            )
        }
        Ok(found) => {
            let now = clock::now();
            Ok(found.filter(|link| link.is_live(&now)))
        }
    }
}

/// Links the machine the user picked, or finds the link they chose to keep.
async fn answer_outcome(service: &PeerLinks, state_dir: &Path, answer: &Answer) -> Outcome {
    match answer {
        Answer::Decline => Outcome::declined(),
        Answer::UseExisting { environment_id } => match usable_link(state_dir, environment_id) {
            Err(message) => Outcome::failed(message),
            Ok(None) => Outcome::failed(
                "That environment is no longer linked here, or its link expired. Link it again.",
            ),
            Ok(Some(link)) => Outcome::linked(link),
        },
        Answer::Link {
            environment_id,
            label,
            urls,
            access,
            pairing_code,
        } => {
            let (url, alternate) = urls.split_first().expect("an answer carries one address");
            let input = super::decode::CreateInput {
                url: url.clone(),
                alternate_urls: alternate.to_vec(),
                pairing_code: pairing_code.clone(),
                access: access.clone(),
                expected_environment_id: environment_id.clone(),
                expected_label: label.clone(),
            };
            match service.link(state_dir, &input).await {
                Ok(link) => Outcome::linked(link),
                Err(error) => Outcome::failed(
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("The link could not be made."),
                ),
            }
        }
    }
}

/// Answers a pending card and records what the agent is told. Linking uses
/// the pairing code once; a link the other environment refuses closes the card
/// as failed, with its reason.
pub async fn answer(service: &PeerLinks, state_dir: &Path, input: &AnswerInput) -> Dispatch {
    let path = card_path(state_dir, &input.turn_item_id);
    let lock = answer_lock(&path);
    let _held = lock.lock().await;
    let raw = match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Dispatch::Failure(links::request_error("not_found"));
        }
        Err(error) => {
            eprintln!("Could not load the link request: {error}");
            return Dispatch::Failure(links::request_error("load_failed"));
        }
        Ok(raw) => raw,
    };
    let Some(mut card) = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|value| value.as_object().cloned())
    else {
        return Dispatch::Failure(links::request_error("load_failed"));
    };
    let present = |key: &str| card.get(key).is_some_and(|value| !value.is_null());
    // A card whose run is gone can no longer wake its agent.
    if card.get("threadId").and_then(Value::as_str) != Some(input.thread_id.as_str())
        || !present("runId")
        || !present("nodeId")
    {
        return Dispatch::Failure(links::request_error("not_found"));
    }
    // Any time while the card is open: the agent hears the answer as a
    // notification, whether or not its run is still going.
    if card.get("linkStatus").and_then(Value::as_str) != Some("pending") {
        return Dispatch::Failure(links::request_error("already_answered"));
    }
    // An id beside an address is what answered there, recorded by an older
    // server. Linking that machine could send its pairing code to the address.
    let from_before_an_update = present("url")
        && present("environmentId")
        && matches!(
            &input.answer,
            Answer::Link {
                environment_id: Some(_),
                ..
            }
        );
    let outcome = if from_before_an_update {
        Outcome::failed("This request is from before an update. Ask for the link again.")
    } else {
        answer_outcome(service, state_dir, &input.answer).await
    };
    let notice = outcome_notice(&card, &outcome);
    outcome.write_onto(&mut card);
    card.insert(
        "commandId".into(),
        json!(format!(
            "link-request:{}:{}",
            input.turn_item_id, outcome.status
        )),
    );
    card.insert("wake".into(), notice);
    card.insert("answeredAt".into(), json!(clock::now()));
    // If the card could not be written, nothing told the agent; the link
    // itself stands and the listing shows it.
    if write_card(&path, &card).is_err() {
        return Dispatch::Failure(links::request_error("record_failed"));
    }
    Dispatch::Success(Value::Null)
}

fn write_card(path: &Path, card: &Map<String, Value>) -> std::io::Result<()> {
    let parent = path.parent().expect("a card sits in a directory");
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".card.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temp, serde_json::to_vec_pretty(card)?)?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// Writes a pending card, as the original's `t3_environment_link` tool does
/// when an agent asks the user for a link. The MCP tool itself is not in this
/// family, so this is how a card reaches the store.
pub fn put_pending_card(
    state_dir: &Path,
    thread_id: &str,
    turn_item_id: &str,
    ask: Value,
) -> std::io::Result<()> {
    let mut card = ask.as_object().cloned().unwrap_or_default();
    card.insert("turnItemId".into(), json!(turn_item_id));
    card.insert("threadId".into(), json!(thread_id));
    card.insert("linkStatus".into(), json!("pending"));
    card.entry("runId").or_insert(json!("run:1"));
    card.entry("nodeId").or_insert(json!("node:1"));
    card.entry("reason").or_insert(json!(""));
    write_card(&card_path(state_dir, turn_item_id), &card)
}

/// The card as it stands, for a client or a test that reads what an answer
/// recorded.
pub fn read_card(state_dir: &Path, turn_item_id: &str) -> Option<Value> {
    let raw = std::fs::read_to_string(card_path(state_dir, turn_item_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_file_name_never_leaves_its_directory() {
        let path = card_path(Path::new("/state"), "../../etc/turn-item:1");
        assert_eq!(
            path,
            Path::new("/state/peer_links/requests/.._.._etc_turn-item_1.json")
        );
    }

    #[test]
    fn a_notice_names_the_outcome_and_never_the_pairing_code() {
        let mut card = Map::new();
        card.insert("turnItemId".into(), json!("turn-item:1"));
        card.insert("url".into(), json!("https://peer.ts.net"));
        let link = StoredLink {
            environment_id: "env:1".into(),
            secret_name: "peer-link-1".into(),
            label: "Attic".into(),
            urls: vec!["https://peer.ts.net".into()],
            access: "full-access".into(),
            linked_at: "2026-01-01T00:00:00.000Z".into(),
            expires_at: "2026-02-01T00:00:00.000Z".into(),
            last_reached_at: None,
            last_error: None,
            fenced: true,
        };
        let linked = outcome_notice(&card, &Outcome::linked(link));
        let text = linked
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            text.contains("linked Attic with full-access access"),
            "{text}"
        );
        assert!(text.contains("env:1"), "{text}");
        assert_eq!(
            linked
                .pointer("/notification/outcome")
                .and_then(Value::as_str),
            Some("completed")
        );
        let declined = outcome_notice(&card, &Outcome::declined());
        assert_eq!(
            declined.get("text").and_then(Value::as_str),
            Some("The user declined to link https://peer.ts.net.")
        );
        let failed = outcome_notice(&card, &Outcome::failed("the peer refused"));
        assert!(
            failed
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("the peer refused"),
            "{failed}"
        );
        assert_eq!(
            failed
                .pointer("/notification/summary")
                .and_then(Value::as_str),
            Some("Could not link https://peer.ts.net")
        );
    }
}
