//! The forge family: `server.discoverSourceControl`, `sourceControl.*`,
//! `issueTrackers.*` and `issues.*`.
//!
//! Hosts are discovered from the tools on PATH and the repository's own git
//! remotes, exactly as apps/server/src/sourceControl/ does. GitHub is the
//! source-control and issue driver, reached through the GitHub CLI; a
//! standalone tracker (Linear, Jira) is reached over HTTP with the credential
//! saved for it. Payloads are decoded field for field against the pinned
//! Effect schemas; a payload that does not decode fails with `RpcInvalidPayload`,
//! which the RPC layer maps onto its own rejection.

// The Bitbucket drivers: each of this family's modules picks its driver by provider.
#[path = "source_control/bitbucket.rs"]
mod bitbucket;
#[path = "source_control/discovery.rs"]
mod discovery;
#[path = "source_control/github.rs"]
mod github;
// Driver choice by provider: the GitLab driver of this family, and of `pull_requests`.
#[path = "source_control/gitlab.rs"]
pub mod gitlab;
#[path = "source_control/hosts.rs"]
mod hosts;
#[path = "source_control/issue_json.rs"]
mod issue_json;
#[path = "source_control/issues.rs"]
mod issues;
#[path = "source_control/jira.rs"]
mod jira;
#[path = "source_control/linear.rs"]
mod linear;
#[path = "source_control/remotes.rs"]
mod remotes;
#[path = "source_control/repository.rs"]
mod repository;
#[path = "source_control/signin.rs"]
mod signin;
#[path = "source_control/standalone.rs"]
mod standalone;
#[path = "source_control/trackers.rs"]
mod trackers;
#[path = "source_control/transport.rs"]
mod transport;

use serde_json::{Map, Value, json};

use super::{Dispatch, ServiceContext, missing_scope};

pub const READ: &str = "orchestration:read";
pub const WRITE: &str = "source-control:write";
pub const SETTINGS: &str = "settings:write";

/// Which scope each owned method needs, from the original's
/// `RPC_REQUIRED_SCOPES` and `CLIENT_GUARDED_RPC_SCOPES`.
fn scope(tag: &str) -> Option<&'static str> {
    let scope = match tag {
        "server.discoverSourceControl"
        | "sourceControl.lookupRepository"
        | "sourceControl.appAccess"
        | "sourceControl.starred"
        | "issueTrackers.list"
        | "issues.list"
        | "issues.detail"
        | "issues.comments"
        | "issues.templates"
        | "issues.candidates"
        | "issues.linkedThreads" => READ,
        "sourceControl.cloneRepository"
        | "sourceControl.publishRepository"
        | "sourceControl.star"
        | "issues.create"
        | "issues.comment"
        | "issues.update"
        | "issues.setState"
        | "issues.react" => WRITE,
        "sourceControl.signInStart"
        | "sourceControl.signInWait"
        | "sourceControl.signInCancel"
        | "issueTrackers.connect"
        | "issueTrackers.bindProject" => SETTINGS,
        _ => return None,
    };
    Some(scope)
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let scope = scope(tag)?;
    if !ctx.has_scope(scope) {
        return Some(missing_scope(scope));
    }
    let reply = match tag {
        "server.discoverSourceControl" => match empty_struct(tag, payload) {
            Err(rejected) => rejected,
            Ok(()) => Dispatch::Success(discovery::discover(ctx).await),
        },
        "sourceControl.lookupRepository"
        | "sourceControl.cloneRepository"
        | "sourceControl.publishRepository"
        | "sourceControl.appAccess"
        | "sourceControl.starred"
        | "sourceControl.star" => repository::dispatch(ctx, tag, payload).await,
        "sourceControl.signInStart" | "sourceControl.signInWait" | "sourceControl.signInCancel" => {
            signin::dispatch(ctx, tag, payload).await
        }
        "issueTrackers.list" | "issueTrackers.connect" | "issueTrackers.bindProject" => {
            trackers::dispatch(ctx, tag, payload).await
        }
        _ => issues::dispatch(ctx, tag, payload).await,
    };
    Some(reply)
}

pub fn invalid_payload(tag: &str, message: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "RpcInvalidPayload",
        "reason": "InvalidPayload",
        "method": tag,
        "message": message.into(),
    }))
}

/// `Schema.Struct({})`: any object, extra keys ignored.
fn empty_struct(tag: &str, payload: &Value) -> Result<(), Dispatch> {
    if payload.is_object() {
        Ok(())
    } else {
        Err(invalid_payload(tag, "Expected an object"))
    }
}

pub type Decoded<T> = Result<T, String>;

/// One payload object; each accessor applies the matching Effect schema. Unknown
/// keys are ignored, as Effect's default `onExcessProperty: "ignore"` does.
pub struct Payload<'a> {
    tag: &'a str,
    fields: &'a Map<String, Value>,
}

impl<'a> Payload<'a> {
    pub fn new(tag: &'a str, payload: &'a Value) -> Decoded<Self> {
        payload
            .as_object()
            .map(|fields| Self { tag, fields })
            .ok_or_else(|| format!("Invalid {tag} payload: expected an object."))
    }

    pub fn invalid(&self, key: &str, expected: &str) -> String {
        format!("Invalid {} payload: `{key}` must be {expected}.", self.tag)
    }

    /// `Schema.optional` accepts an absent key, never `null`.
    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.fields.get(key)
    }

    pub fn string(&self, key: &str, expected: &str) -> Decoded<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(self.invalid(key, expected)),
        }
    }

    /// `TrimmedNonEmptyString`: trimmed, and never blank.
    pub fn trimmed(&self, key: &str) -> Decoded<String> {
        self.optional_trimmed(key)?
            .ok_or_else(|| self.invalid(key, "a non-blank string"))
    }

    pub fn optional_trimmed(&self, key: &str) -> Decoded<Option<String>> {
        match self.string(key, "a non-blank string")? {
            None => Ok(None),
            Some(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
            Some(_) => Err(self.invalid(key, "a non-blank string")),
        }
    }

    /// `Schema.NullOr(TrimmedNonEmptyString)`, a required key.
    pub fn nullable_trimmed(&self, key: &str) -> Decoded<Option<String>> {
        match self.get(key) {
            Some(Value::Null) => Ok(None),
            Some(_) => self.trimmed(key).map(Some),
            None => Err(self.invalid(key, "a non-blank string or null")),
        }
    }

    /// `Schema.String` with a maximum length; whitespace is kept, as a body's is.
    pub fn text(&self, key: &str, max: usize) -> Decoded<Option<String>> {
        match self.string(key, "a string")? {
            None => Ok(None),
            Some(text) if text.chars().count() <= max => Ok(Some(text.to_owned())),
            Some(_) => Err(self.invalid(key, &format!("a string of at most {max} characters"))),
        }
    }

    pub fn flag(&self, key: &str) -> Decoded<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(self.invalid(key, "a boolean")),
        }
    }

    pub fn literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<Option<&'static str>> {
        let expected = format!("one of {}", allowed.join(", "));
        match self.string(key, &expected)? {
            None => Ok(None),
            Some(text) => allowed
                .iter()
                .find(|candidate| **candidate == text)
                .map(|found| Some(*found))
                .ok_or_else(|| self.invalid(key, &expected)),
        }
    }

    pub fn required_literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<&'static str> {
        self.literal(key, allowed)?
            .ok_or_else(|| self.invalid(key, &format!("one of {}", allowed.join(", "))))
    }

    /// An integer within `min..=max`; JSON `2.0` is the integer 2, as in JavaScript.
    pub fn integer(&self, key: &str, min: i64, max: i64) -> Decoded<Option<i64>> {
        let expected = format!("an integer between {min} and {max}");
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        value
            .as_i64()
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|number| number.fract() == 0.0)
                    .map(|number| number as i64)
            })
            .filter(|number| (min..=max).contains(number))
            .map(Some)
            .ok_or_else(|| self.invalid(key, &expected))
    }

    /// An array of `TrimmedNonEmptyString`, bounded in length and item length.
    pub fn trimmed_list(
        &self,
        key: &str,
        max_items: usize,
        max_length: usize,
    ) -> Decoded<Option<Vec<String>>> {
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        let expected = format!("an array of at most {max_items} non-blank strings");
        let items = value
            .as_array()
            .ok_or_else(|| self.invalid(key, &expected))?;
        if items.len() > max_items {
            return Err(self.invalid(key, &expected));
        }
        let mut list = Vec::with_capacity(items.len());
        for item in items {
            let text = item
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.chars().count() <= max_length)
                .ok_or_else(|| self.invalid(key, &expected))?;
            list.push(text.to_owned());
        }
        Ok(Some(list))
    }

    /// `Schema.Record(TrimmedNonEmptyString, TrimmedNonEmptyString)` with a value bound.
    pub fn record(&self, key: &str, max_length: usize) -> Decoded<Option<Vec<(String, String)>>> {
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        let expected = "an object of non-blank strings";
        let entries = value
            .as_object()
            .ok_or_else(|| self.invalid(key, expected))?;
        let mut record = Vec::with_capacity(entries.len());
        for (name, item) in entries {
            let text = item
                .as_str()
                .filter(|text| !text.trim().is_empty() && text.chars().count() <= max_length)
                .ok_or_else(|| self.invalid(key, expected))?;
            if name.trim().is_empty() {
                return Err(self.invalid(key, expected));
            }
            record.push((name.trim().to_owned(), text.trim().to_owned()));
        }
        Ok(Some(record))
    }

    pub fn object(&self, key: &str) -> Decoded<Option<Payload<'a>>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Object(fields)) => Ok(Some(Payload {
                tag: self.tag,
                fields,
            })),
            Some(_) => Err(self.invalid(key, "an object")),
        }
    }
}

/// `SourceControlProviderKind` and `IssueTrackerKind` share one shape: lower
/// case, at most 64 characters, starting with a letter.
pub fn is_kind(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.starts_with(|first: char| first.is_ascii_lowercase())
        && value
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-')
}
