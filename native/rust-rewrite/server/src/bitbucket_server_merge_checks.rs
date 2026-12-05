//! Read-only Bitbucket Data Center merge-check projection from the pinned
//! fork's `bitbucketServerPullRequestJson.ts`. No client, auth, credentials,
//! host identity, URL, or merge action belongs to this module.

use std::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};

pub const MAX_MERGE_CHECK_BYTES: usize = 64 * 1024;
pub const MAX_MERGE_VETOES: usize = 64;
const MAX_MESSAGE_BYTES: usize = 2 * 1024;
const MAX_DISPLAYED_APPROVALS: u16 = 999;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

/// A reason to withhold the immediate Merge control, not a permission grant.
/// PR state, viewer capabilities, supported strategies, and other checks are
/// deliberately not inputs here. No hint can authorize a write.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeHint {
    ResolveConflicts,
    RequiredChecksPending,
    HostNotConfirmed,
    NoBlockerReported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlockerKind {
    Approvals,
    Build,
    HostRequirement,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockerStatus {
    Pending,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBlocker {
    pub kind: BlockerKind,
    pub name: String,
    pub status: BlockerStatus,
    pub description: Option<String>,
    pub url: Option<&'static str>,
    pub required: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BitbucketMergeChecks {
    pub mergeability: Mergeability,
    pub blockers: Vec<MergeBlocker>,
    pub merge_hint: MergeHint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MergeCheckError {
    MalformedResponse,
    LimitExceeded,
    ConflictingState,
}

impl fmt::Display for MergeCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MalformedResponse => "Invalid Bitbucket Data Center merge check.",
            Self::LimitExceeded => "Bitbucket Data Center merge check exceeded its limits.",
            Self::ConflictingState => "Bitbucket Data Center returned conflicting merge checks.",
        })
    }
}

impl std::error::Error for MergeCheckError {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMergeCheck {
    #[serde(default, deserialize_with = "present_bool")]
    can_merge: Option<bool>,
    #[serde(default, deserialize_with = "present_bool")]
    conflicted: Option<bool>,
    vetoes: Option<Vec<VetoObject>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawVeto {
    summary_message: Option<String>,
    detailed_message: Option<String>,
}

// Derive alone also accepts JSON sequences for a struct. The reference
// requires objects at both positions, and the map-derived decoding retains
// duplicate known-field detection without copying unrelated wire fields.
#[derive(Deserialize)]
struct CheckObject(#[serde(deserialize_with = "object_only")] RawMergeCheck);

#[derive(Deserialize)]
struct VetoObject(#[serde(deserialize_with = "object_only")] RawVeto);

fn object_only<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ObjectVisitor<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a merge-check object")
        }

        fn visit_map<M: MapAccess<'de>>(self, fields: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(fields))
        }
    }

    de.deserialize_map(ObjectVisitor(PhantomData))
}

fn present_bool<'de, D: Deserializer<'de>>(de: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(de).map(Some)
}

/// Decode the bounded body of the pinned read-only GET merge check. Ignore
/// unknown fields (the original ignores `outcome` too). Never return received
/// strings: only self-generated safe copy and counts from exact known shapes.
pub fn decode_merge_checks(raw: &[u8]) -> Result<BitbucketMergeChecks, MergeCheckError> {
    if raw.len() > MAX_MERGE_CHECK_BYTES {
        return Err(MergeCheckError::LimitExceeded);
    }
    let CheckObject(raw) =
        serde_json::from_slice(raw).map_err(|_| MergeCheckError::MalformedResponse)?;
    let vetoes = raw.vetoes.unwrap_or_default();
    if vetoes.len() > MAX_MERGE_VETOES
        || vetoes.iter().any(|VetoObject(veto)| {
            [&veto.summary_message, &veto.detailed_message]
                .into_iter()
                .flatten()
                .any(|message| message.len() > MAX_MESSAGE_BYTES)
        })
    {
        return Err(MergeCheckError::LimitExceeded);
    }
    if raw.can_merge == Some(true) && (raw.conflicted == Some(true) || !vetoes.is_empty()) {
        // Do not let contradictory host data accidentally enable a control.
        return Err(MergeCheckError::ConflictingState);
    }
    let mergeability = match (raw.conflicted, raw.can_merge) {
        (Some(true), _) => Mergeability::Conflicting,
        (_, Some(true)) => Mergeability::Mergeable,
        _ => Mergeability::Unknown,
    };
    let blockers = vetoes
        .iter()
        .filter_map(|VetoObject(veto)| project_veto(veto).transpose())
        .collect::<Result<Vec<_>, _>>()?;
    let merge_hint = match mergeability {
        Mergeability::Conflicting => MergeHint::ResolveConflicts,
        Mergeability::Mergeable => MergeHint::NoBlockerReported,
        Mergeability::Unknown if !blockers.is_empty() => MergeHint::RequiredChecksPending,
        Mergeability::Unknown => MergeHint::HostNotConfirmed,
    };
    Ok(BitbucketMergeChecks {
        mergeability,
        blockers,
        merge_hint,
    })
}

fn normalized_text(field: Option<&str>) -> Option<&str> {
    field
        .map(|value| value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}'))
        .filter(|value| !value.is_empty())
}

fn project_veto(raw: &RawVeto) -> Result<Option<MergeBlocker>, MergeCheckError> {
    let summary = normalized_text(raw.summary_message.as_deref());
    let detail = normalized_text(raw.detailed_message.as_deref());
    if summary.is_none() && detail.is_none() {
        return Ok(None);
    }
    let summary_copy = summary.and_then(KnownCopy::parse);
    let detail_copy = detail.and_then(KnownCopy::parse);
    if let (Some(summary), Some(detail)) = (summary_copy, detail_copy)
        && !summary.consistent_with(detail)
    {
        return Err(MergeCheckError::ConflictingState);
    }
    let (kind, name) = summary_copy.or(detail_copy).map_or_else(
        || {
            (
                BlockerKind::HostRequirement,
                "Bitbucket merge requirement".to_owned(),
            )
        },
        |known| (known.kind(), known.display()),
    );
    Ok(Some(MergeBlocker {
        kind,
        name,
        status: BlockerStatus::Pending,
        description: detail_copy.map(KnownCopy::display),
        url: None,
        required: true,
    }))
}

#[derive(Clone, Copy)]
enum ApprovalPhrase {
    MoreNeeded,
    Required,
    RequiredBeforeMerge,
}

#[derive(Clone, Copy)]
enum KnownCopy {
    Approval { count: u16, phrase: ApprovalPhrase },
    Build,
}

impl KnownCopy {
    fn parse(value: &str) -> Option<Self> {
        if value == "Build must pass." {
            return Some(Self::Build);
        }
        if let Some(remaining) = value.strip_prefix("You need ") {
            let (count, rest) = remaining.split_once(" more ")?;
            let count = approval_count(count)?;
            return (rest.strip_suffix('.')? == approval_noun(count)).then_some(Self::Approval {
                count,
                phrase: ApprovalPhrase::MoreNeeded,
            });
        }
        let (count, required) = value.strip_prefix("Requires ")?.split_once(' ')?;
        let count = approval_count(count)?;
        let noun = approval_noun(count);
        let phrase = if required == noun {
            ApprovalPhrase::Required
        } else if required.strip_suffix(" before merging.") == Some(noun) {
            ApprovalPhrase::RequiredBeforeMerge
        } else {
            return None;
        };
        Some(Self::Approval { count, phrase })
    }

    const fn kind(self) -> BlockerKind {
        match self {
            Self::Approval { .. } => BlockerKind::Approvals,
            Self::Build => BlockerKind::Build,
        }
    }

    fn display(self) -> String {
        match self {
            Self::Build => "Build must pass.".into(),
            Self::Approval { count, phrase } => {
                let noun = approval_noun(count);
                match phrase {
                    ApprovalPhrase::MoreNeeded => format!("You need {count} more {noun}."),
                    ApprovalPhrase::Required => format!("Requires {count} {noun}"),
                    ApprovalPhrase::RequiredBeforeMerge => {
                        format!("Requires {count} {noun} before merging.")
                    }
                }
            }
        }
    }

    fn consistent_with(self, other: Self) -> bool {
        match (self, other) {
            (Self::Build, Self::Build) => true,
            (
                Self::Approval {
                    count: left,
                    phrase: left_phrase,
                },
                Self::Approval {
                    count: right,
                    phrase: right_phrase,
                },
            ) => match (
                matches!(left_phrase, ApprovalPhrase::MoreNeeded),
                matches!(right_phrase, ApprovalPhrase::MoreNeeded),
            ) {
                // "need more" is a deficit, "requires" is a threshold.
                (true, false) => left <= right,
                (false, true) => right <= left,
                _ => left == right,
            },
            _ => false,
        }
    }
}

const fn approval_noun(count: u16) -> &'static str {
    if count == 1 { "approval" } else { "approvals" }
}

fn approval_count(raw: &str) -> Option<u16> {
    if raw.is_empty()
        || raw.len() > 3
        || raw.starts_with('0')
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    raw.parse()
        .ok()
        .filter(|count| (1..=MAX_DISPLAYED_APPROVALS).contains(count))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn mirrors_the_pinned_clean_conflict_and_unknown_states() {
        for (wire, mergeability, merge_hint) in [
            (
                r#"{"canMerge":true,"conflicted":false,"outcome":"CLEAN","vetoes":[]}"#,
                Mergeability::Mergeable,
                MergeHint::NoBlockerReported,
            ),
            (
                r#"{"canMerge":false,"conflicted":true,"outcome":"CONFLICTED","vetoes":[]}"#,
                Mergeability::Conflicting,
                MergeHint::ResolveConflicts,
            ),
            (
                r#"{"canMerge":false,"conflicted":false,"vetoes":null}"#,
                Mergeability::Unknown,
                MergeHint::HostNotConfirmed,
            ),
            (
                r#"{"outcome":"CLEAN"}"#,
                Mergeability::Unknown,
                MergeHint::HostNotConfirmed,
            ),
        ] {
            let actual = decode_merge_checks(wire.as_bytes()).unwrap();
            assert_eq!(actual.mergeability, mergeability);
            assert_eq!(actual.merge_hint, merge_hint);
            assert!(actual.blockers.is_empty());
        }
    }

    #[test]
    fn pinned_approval_and_build_vetoes_are_pending_and_required() {
        let document = r#"{
            "canMerge":false,"conflicted":false,"outcome":"UNKNOWN","vetoes":[
                {"summaryMessage":"You need 2 more approvals.","detailedMessage":"Requires 2 approvals before merging."},
                {"summaryMessage":null,"detailedMessage":"Build must pass."},
                {"summaryMessage":null,"detailedMessage":null}
            ]
        }"#;
        let checks = decode_merge_checks(document.as_bytes()).unwrap();
        assert_eq!(
            serde_json::to_value(checks).unwrap(),
            json!({
                "mergeability":"unknown",
                "mergeHint":"required-checks-pending",
                "blockers":[
                    {"kind":"approvals","name":"You need 2 more approvals.","status":"pending",
                     "description":"Requires 2 approvals before merging.","url":null,"required":true},
                    {"kind":"build","name":"Build must pass.","status":"pending",
                     "description":"Build must pass.","url":null,"required":true},
                ]
            })
        );
    }

    #[test]
    fn generic_veto_reports_pending_without_echoing_any_host_content() {
        let wire = br#"{
            "conflicted":true,"url":"https://hidden.invalid/access",
            "vetoes":[
                {"summaryMessage":"secret_if_logged","detailedMessage":"requires user:token@hidden.invalid"},
                {"summaryMessage":"Requires 1 approval","detailedMessage":"https://hidden.invalid/secret"}
            ]
        }"#;
        let checks = decode_merge_checks(wire).unwrap();
        assert_eq!(checks.merge_hint, MergeHint::ResolveConflicts);
        assert_eq!(checks.blockers[0].kind, BlockerKind::HostRequirement);
        assert_eq!(checks.blockers[1].kind, BlockerKind::Approvals);
        assert!(checks.blockers.iter().all(|blocker| blocker.required
            && blocker.url.is_none()
            && blocker.description.is_none()));
        let public = serde_json::to_string(&checks).unwrap();
        for private in ["hidden.invalid", "secret", "token"] {
            assert!(!public.contains(private));
        }
    }

    #[test]
    fn rejects_contradictory_flags_and_conflicting_approval_numbers() {
        for wire in [
            r#"{"canMerge":true,"conflicted":true}"#,
            r#"{"canMerge":true,"vetoes":[{}]}"#,
            r#"{"vetoes":[{"summaryMessage":"You need 3 more approvals.","detailedMessage":"Requires 2 approvals before merging."}]}"#,
            r#"{"vetoes":[{"summaryMessage":"Build must pass.","detailedMessage":"Requires 1 approval"}]}"#,
        ] {
            assert_eq!(
                decode_merge_checks(wire.as_bytes()),
                Err(MergeCheckError::ConflictingState)
            );
        }
        let valid = br#"{"vetoes":[{"summaryMessage":"You need 1 more approval.","detailedMessage":"Requires 2 approvals before merging."}]}"#;
        assert_eq!(
            decode_merge_checks(valid).unwrap().blockers[0].name,
            "You need 1 more approval."
        );
    }

    #[test]
    fn bounds_bytes_veto_count_and_individual_strings_and_rejects_wrong_shapes() {
        for wire in [
            "null",
            "true",
            "[]",
            "[true,false,[]]",
            "{}{}",
            r#"{"canMerge":"true"}"#,
            r#"{"canMerge":null}"#,
            r#"{"canMerge":false,"canMerge":true}"#,
            r#"{"conflicted":0}"#,
            r#"{"vetoes":[null]}"#,
            r#"{"vetoes":[[]]}"#,
            r#"{"vetoes":[["Build must pass.",null]]}"#,
            r#"{"vetoes":[{"summaryMessage":null,"summaryMessage":"Build must pass."}]}"#,
            r#"{"vetoes":{"summaryMessage":"String"}}"#,
            r#"{"vetoes":[{"detailedMessage":3}]}"#,
        ] {
            assert_eq!(
                decode_merge_checks(wire.as_bytes()),
                Err(MergeCheckError::MalformedResponse)
            );
        }
        assert_eq!(
            decode_merge_checks(&vec![b' '; MAX_MERGE_CHECK_BYTES + 1]),
            Err(MergeCheckError::LimitExceeded)
        );
        for large in [
            json!({"vetoes":vec![json!({}); MAX_MERGE_VETOES + 1]}),
            json!({"vetoes":[{"detailedMessage":"x".repeat(MAX_MESSAGE_BYTES + 1)}]}),
        ] {
            assert_eq!(
                decode_merge_checks(&serde_json::to_vec(&large).unwrap()),
                Err(MergeCheckError::LimitExceeded)
            );
        }
    }
}
