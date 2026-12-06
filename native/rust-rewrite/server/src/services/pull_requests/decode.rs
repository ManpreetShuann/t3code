//! Strict payload decoding for the `pullRequests.*` family.
//!
//! Each accessor applies the matching Effect schema from
//! `packages/contracts/src/pullRequest.ts`. Unknown keys are ignored, as Effect's default
//! `onExcessProperty: "ignore"` does; a key that is present but of the wrong shape fails, so a
//! client cannot smuggle a wrong type past a read.

use serde_json::{Map, Value};

pub type Decoded<T> = Result<T, String>;

/// JavaScript's `String.prototype.trim` set: ECMAScript WhiteSpace and LineTerminator.
/// Rust's `char::is_whitespace` also holds U+0085, which JavaScript keeps.
fn js_whitespace(ch: char) -> bool {
    matches!(ch, '\u{feff}') || (ch.is_whitespace() && ch != '\u{85}')
}

/// `TrimmedString`: what `Schema.decodeTo` applies before any check runs.
pub fn trim_js(value: &str) -> &str {
    value.trim_matches(js_whitespace)
}

/// `GitRefName`: trims ASCII whitespace only, because Git allows U+00A0 inside a ref name.
pub fn trim_ascii(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_ascii_whitespace())
}

/// The largest integer JSON carries exactly, which is what `Schema.Int` accepts.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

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

    fn string(&self, key: &str, expected: &str) -> Decoded<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(self.invalid(key, expected)),
        }
    }

    /// `TrimmedNonEmptyString` and every brand over it, such as `ProjectId`.
    pub fn trimmed(&self, key: &str) -> Decoded<String> {
        self.optional_trimmed(key)?
            .ok_or_else(|| self.invalid(key, "a non-blank string"))
    }

    pub fn optional_trimmed(&self, key: &str) -> Decoded<Option<String>> {
        match self.string(key, "a non-blank string")? {
            None => Ok(None),
            Some(text) => {
                let trimmed = trim_js(text);
                if trimmed.is_empty() {
                    Err(self.invalid(key, "a non-blank string"))
                } else {
                    Ok(Some(trimmed.to_owned()))
                }
            }
        }
    }

    /// `TrimmedNonEmptyString.check(isMaxLength(max))`; the length is the trimmed one.
    pub fn optional_trimmed_max(&self, key: &str, max: usize) -> Decoded<Option<String>> {
        match self.optional_trimmed(key)? {
            Some(text) if text.chars().count() > max => {
                Err(self.invalid(key, &format!("at most {max} characters")))
            }
            other => Ok(other),
        }
    }

    /// `Schema.String`, any string including an empty one.
    pub fn plain_string(&self, key: &str) -> Decoded<Option<String>> {
        Ok(self.string(key, "a string")?.map(str::to_owned))
    }

    /// `Schema.String.check(isMaxLength(max))`, a required key.
    pub fn required_body(&self, key: &str, max: usize) -> Decoded<String> {
        match self.plain_string(key)? {
            None => Err(self.invalid(key, "a string")),
            Some(text) if text.chars().count() > max => {
                Err(self.invalid(key, &format!("at most {max} characters")))
            }
            Some(text) => Ok(text),
        }
    }

    /// `CommentBody`: a non-empty string of at most 65 536 characters, whitespace kept.
    pub fn comment_body(&self, key: &str) -> Decoded<String> {
        let body = self.required_body(key, 65_536)?;
        if body.is_empty() {
            Err(self.invalid(key, "a non-empty string"))
        } else {
            Ok(body)
        }
    }

    /// `Schema.String.check(isNonEmpty(), isMaxLength(4096))`, the viewed-file path shape.
    pub fn file_path(&self, key: &str) -> Decoded<String> {
        match self.plain_string(key)? {
            Some(text) if !text.is_empty() && text.chars().count() <= 4096 => Ok(text),
            _ => Err(self.invalid(key, "a non-empty path of at most 4096 characters")),
        }
    }

    /// `Schema.NonEmptyString`: no trimming, refuses only an empty string.
    pub fn non_empty(&self, key: &str) -> Decoded<String> {
        match self.plain_string(key)? {
            Some(text) if !text.is_empty() => Ok(text),
            _ => Err(self.invalid(key, "a non-empty string")),
        }
    }

    pub fn flag(&self, key: &str) -> Decoded<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(self.invalid(key, "a boolean")),
        }
    }

    pub fn required_flag(&self, key: &str) -> Decoded<bool> {
        self.flag(key)?
            .ok_or_else(|| self.invalid(key, "a boolean"))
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
    pub fn integer(&self, key: &str, min: u64, max: u64) -> Decoded<Option<u64>> {
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        let expected = format!("an integer between {min} and {max}");
        value
            .as_u64()
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|number| {
                        number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(number)
                    })
                    .map(|number| number as u64)
            })
            .filter(|number| (min..=max).contains(number))
            .map(Some)
            .ok_or_else(|| self.invalid(key, &expected))
    }

    pub fn required_integer(&self, key: &str, min: u64, max: u64) -> Decoded<u64> {
        self.integer(key, min, max)?
            .ok_or_else(|| self.invalid(key, &format!("an integer between {min} and {max}")))
    }

    pub fn array(&self, key: &str) -> Decoded<Option<&'a Vec<Value>>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Array(items)) => Ok(Some(items)),
            Some(_) => Err(self.invalid(key, "an array")),
        }
    }

    pub fn object(&self, key: &str) -> Decoded<Option<Payload<'a>>> {
        match self.get(key) {
            None => Ok(None),
            Some(value @ Value::Object(_)) => Payload::new(self.tag, value).map(Some),
            Some(_) => Err(self.invalid(key, "an object")),
        }
    }

    /// Each element of `Schema.Array(Schema.Struct(..))`, with the parent's tag for messages.
    pub fn items(&self, key: &str, min: usize, max: usize) -> Decoded<Vec<Payload<'a>>> {
        let items = self
            .array(key)?
            .ok_or_else(|| self.invalid(key, "an array"))?;
        if items.len() < min || items.len() > max {
            return Err(self.invalid(key, &format!("between {min} and {max} entries")));
        }
        items
            .iter()
            .map(|item| Payload::new(self.tag, item))
            .collect()
    }

    /// `Schema.Array(TrimmedNonEmptyString)` with a length check.
    pub fn trimmed_list(&self, key: &str, min: usize, max: usize) -> Decoded<Vec<String>> {
        let items = self
            .array(key)?
            .ok_or_else(|| self.invalid(key, "an array"))?;
        if items.len() < min || items.len() > max {
            return Err(self.invalid(key, &format!("between {min} and {max} entries")));
        }
        items
            .iter()
            .map(|item| match item.as_str().map(trim_js) {
                Some(text) if !text.is_empty() => Ok(text.to_owned()),
                _ => Err(self.invalid(key, "an array of non-blank strings")),
            })
            .collect()
    }
}

/// `PullRequestRef`, the key every single-change-request method takes.
#[derive(Clone, Debug)]
pub struct Reference {
    pub project_id: String,
    pub host: Option<String>,
    pub expected_account_id: Option<String>,
    /// `allowStale`: the original answers a cached read with it. This port caches no read, so it
    /// is decoded strictly and then has nothing to relax.
    #[allow(
        dead_code,
        reason = "decoded for parity; this port holds no read cache to relax"
    )]
    pub allow_stale: bool,
    pub repository: String,
    pub number: u64,
}

impl Reference {
    pub fn decode(fields: &Payload<'_>) -> Decoded<Self> {
        Ok(Self {
            project_id: fields.trimmed("projectId")?,
            host: fields.optional_trimmed("host")?,
            expected_account_id: fields.optional_trimmed("expectedAccountId")?,
            allow_stale: fields.flag("allowStale")?.unwrap_or(false),
            repository: fields.trimmed("repository")?,
            number: fields.required_integer("number", 1, u64::MAX)?,
        })
    }
}

/// `PullRequestListFilters`.
#[derive(Clone, Debug, Default)]
pub struct ListFilters {
    pub draft: Option<&'static str>,
    pub review: Option<&'static str>,
    pub checks: Option<&'static str>,
    pub labels: Vec<Vec<String>>,
    pub excluded_labels: Vec<String>,
    pub author: Option<String>,
}

const QUALIFIER_MAX: usize = 200;

impl ListFilters {
    pub fn decode(fields: &Payload<'_>) -> Decoded<Self> {
        let labels = match fields.array("labels")? {
            None => Vec::new(),
            Some(groups) if groups.len() > 10 => {
                return Err(fields.invalid("labels", "at most 10 groups"));
            }
            Some(groups) => groups
                .iter()
                .map(|group| {
                    let items = group
                        .as_array()
                        .ok_or_else(|| fields.invalid("labels", "an array of arrays"))?;
                    if items.len() > 10 {
                        return Err(fields.invalid("labels", "at most 10 names in a group"));
                    }
                    items
                        .iter()
                        .map(|item| qualifier(fields, "labels", item))
                        .collect()
                })
                .collect::<Decoded<Vec<Vec<String>>>>()?,
        };
        let excluded_labels = match fields.array("excludedLabels")? {
            None => Vec::new(),
            Some(items) if items.len() > 10 => {
                return Err(fields.invalid("excludedLabels", "at most 10 names"));
            }
            Some(items) => items
                .iter()
                .map(|item| qualifier(fields, "excludedLabels", item))
                .collect::<Decoded<Vec<String>>>()?,
        };
        Ok(Self {
            draft: fields.literal("draft", &["only", "hide"])?,
            review: fields.literal(
                "review",
                &["approved", "changes-requested", "review-required", "none"],
            )?,
            checks: fields.literal("checks", &["passing", "failing"])?,
            labels,
            excluded_labels,
            author: fields.optional_trimmed_max("author", QUALIFIER_MAX)?,
        })
    }
}

fn qualifier(fields: &Payload<'_>, key: &str, item: &Value) -> Decoded<String> {
    match item.as_str().map(trim_js) {
        Some(text) if !text.is_empty() && text.chars().count() <= QUALIFIER_MAX => {
            Ok(text.to_owned())
        }
        _ => Err(fields.invalid(key, "non-blank strings of at most 200 characters")),
    }
}

/// `PullRequestListInput`.
#[derive(Clone, Debug)]
pub struct ListInput {
    pub state: &'static str,
    pub involvement: &'static str,
    pub filters: Option<ListFilters>,
    pub project_ids: Vec<String>,
    pub host: Option<String>,
    pub limit: u64,
    pub cursors: Vec<(String, String)>,
    pub query: Option<String>,
}

pub const PULL_REQUEST_LIST_PROJECT_LIMIT: usize = 100;
/// `PullRequestService` asks each repository for this many rows when the client names none.
pub const DEFAULT_LIST_LIMIT: u64 = 50;

impl ListInput {
    pub fn decode(fields: &Payload<'_>) -> Decoded<Self> {
        let mut project_ids = Vec::new();
        if let Some(one) = fields.optional_trimmed("projectId")? {
            project_ids.push(one);
        }
        if let Some(many) = fields.array("projectIds")? {
            if many.len() > PULL_REQUEST_LIST_PROJECT_LIMIT {
                return Err(fields.invalid(
                    "projectIds",
                    &format!("at most {PULL_REQUEST_LIST_PROJECT_LIMIT} entries"),
                ));
            }
            for item in many {
                match item.as_str().map(trim_js) {
                    Some(text) if !text.is_empty() => {
                        if !project_ids.iter().any(|seen| seen == text) {
                            project_ids.push(text.to_owned());
                        }
                    }
                    _ => return Err(fields.invalid("projectIds", "an array of non-blank strings")),
                }
            }
        }
        let cursors = match fields.object("cursors")? {
            None => Vec::new(),
            Some(record) => {
                let mut pairs = Vec::new();
                for (key, value) in record.fields {
                    let key = trim_js(key);
                    let text = value.as_str().map(trim_js).unwrap_or_default();
                    if key.is_empty() || text.is_empty() || text.chars().count() > 4096 {
                        return Err(
                            fields.invalid("cursors", "non-blank keys and values under 4096 bytes")
                        );
                    }
                    pairs.push((key.to_owned(), text.to_owned()));
                }
                pairs
            }
        };
        Ok(Self {
            state: fields.required_literal("state", &["all", "open", "closed", "merged"])?,
            involvement: fields
                .literal("involvement", &["all", "reviewing", "authored"])?
                .unwrap_or("all"),
            filters: match fields.object("filters")? {
                None => None,
                Some(nested) => Some(ListFilters::decode(&nested)?),
            },
            project_ids,
            host: fields.optional_trimmed("host")?,
            limit: fields
                .integer("limit", 1, 500)?
                .unwrap_or(DEFAULT_LIST_LIMIT),
            cursors,
            query: fields.optional_trimmed_max("query", 200)?,
        })
    }
}

/// `PullRequestFilterOptionsInput`.
pub struct FilterOptionsInput {
    pub kind: &'static str,
    pub project_ids: Vec<String>,
    pub host: Option<String>,
    pub query: Option<String>,
    pub sigil: Option<&'static str>,
}

impl FilterOptionsInput {
    pub fn decode(fields: &Payload<'_>) -> Decoded<Self> {
        let mut project_ids = Vec::new();
        if let Some(one) = fields.optional_trimmed("projectId")? {
            project_ids.push(one);
        }
        if let Some(many) = fields.array("projectIds")? {
            if many.len() > PULL_REQUEST_LIST_PROJECT_LIMIT {
                return Err(fields.invalid("projectIds", "at most 100 entries"));
            }
            for item in many {
                match item.as_str().map(trim_js) {
                    Some(text) if !text.is_empty() => {
                        if !project_ids.iter().any(|seen| seen == text) {
                            project_ids.push(text.to_owned());
                        }
                    }
                    _ => return Err(fields.invalid("projectIds", "an array of non-blank strings")),
                }
            }
        }
        Ok(Self {
            kind: fields.required_literal("kind", &["labels", "authors", "references"])?,
            project_ids,
            host: fields.optional_trimmed("host")?,
            query: fields.optional_trimmed_max("query", 100)?,
            sigil: fields.literal("sigil", &["#", "!"])?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reference_requires_a_positive_number() {
        let payload = json!({ "projectId": "p", "repository": "o/r", "number": 0 });
        let fields = Payload::new("pullRequests.detail", &payload).expect("object");
        assert!(Reference::decode(&fields).is_err());
    }

    #[test]
    fn reference_trims_as_the_schema_does() {
        let payload = json!({ "projectId": " p ", "repository": " o/r ", "number": 2.0 });
        let fields = Payload::new("pullRequests.detail", &payload).expect("object");
        let reference = Reference::decode(&fields).expect("decodes");
        assert_eq!(reference.project_id, "p");
        assert_eq!(reference.repository, "o/r");
        assert_eq!(reference.number, 2);
    }

    #[test]
    fn list_input_defaults_involvement_and_limit() {
        let payload = json!({ "state": "open" });
        let fields = Payload::new("pullRequests.list", &payload).expect("object");
        let input = ListInput::decode(&fields).expect("decodes");
        assert_eq!(input.involvement, "all");
        assert_eq!(input.limit, DEFAULT_LIST_LIMIT);
    }

    #[test]
    fn list_input_refuses_an_unknown_state() {
        let payload = json!({ "state": "stale" });
        let fields = Payload::new("pullRequests.list", &payload).expect("object");
        assert!(ListInput::decode(&fields).is_err());
    }

    #[test]
    fn comment_body_refuses_an_empty_string() {
        let payload = json!({ "body": "" });
        let fields = Payload::new("pullRequests.comment", &payload).expect("object");
        assert!(fields.comment_body("body").is_err());
    }
}
