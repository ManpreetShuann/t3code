//! An offline index of registry identifiers referenced by the pinned fork.
//! Not the upstream registry snapshot and not evidence of availability.

use axum::{
    Extension, Json,
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Semaphore;

use super::{auth_error, authorized, no_store};
use crate::acp_catalog::MAX_QUERY_LEN;

const LIMIT: usize = 16;
const MAX_FORM_BYTES: usize = MAX_QUERY_LEN * 9 + 2;

#[derive(Clone, Copy, Serialize)]
struct Reference {
    id: &'static str,
    name: &'static str,
    version: &'static str,
    description: &'static str,
}

const fn entry(id: &'static str, name: &'static str, description: &'static str) -> Reference {
    Reference {
        id,
        name,
        version: "Not checked",
        description,
    }
}

// Pinned 02d727552763da9f5440b9c96271f8152dae2454:
// adapter.ts and copilotAcp.ts reference these integration IDs, AcpRegistrySupport.ts
// references Antigravity packaging, and AcpRegistrySupport.test.ts includes Gemini.
// Do not infer versions, package names, runtime capabilities or distribution from this.
const REFERENCES: &[Reference] = &[
    entry(
        "antigravity-acp",
        "Antigravity",
        "An ACP package identifier referenced by the original fork.",
    ),
    entry(
        "claude-acp",
        "Claude Agent",
        "The original fork has Claude-specific ACP handling.",
    ),
    entry(
        "devin",
        "Devin",
        "The original fork has Devin-specific ACP handling.",
    ),
    entry(
        "factory-droid",
        "Factory Droid",
        "The original fork has Droid-specific ACP handling.",
    ),
    entry(
        "gemini",
        "Gemini CLI",
        "The original fork includes Gemini as an ACP test case.",
    ),
    entry(
        "github-copilot-cli",
        "GitHub Copilot CLI",
        "The original fork has Copilot-specific ACP handling.",
    ),
    entry(
        "glm-acp-agent",
        "GLM ACP Agent",
        "The original fork has GLM-specific ACP handling.",
    ),
    entry(
        "kimi-code",
        "Kimi Code",
        "The original fork has Kimi-specific ACP handling.",
    ),
    entry(
        "mistral-vibe",
        "Mistral Vibe",
        "The original fork has Vibe-specific ACP handling.",
    ),
    entry(
        "opencode",
        "OpenCode",
        "The original fork recognizes this ACP integration identifier.",
    ),
    entry(
        "opencode-v2",
        "OpenCode v2",
        "An alternate OpenCode ACP identifier recognized by the original fork.",
    ),
];

pub(super) async fn get(
    State(auth): State<super::BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    if let Err(status) = authorized(&auth, request.headers()) {
        return auth_error(status);
    }
    let Ok(_permit) = slots.try_acquire() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let Some(query) = parse_query(request.uri().query()) else {
        return no_store((
            StatusCode::BAD_REQUEST,
            Json(json!({"code":"invalid_registry_query"})),
        ));
    };
    no_store(Json(json!({"agents": search(&query)})))
}

fn hex(nibble: u8) -> Option<u8> {
    match nibble {
        b'0'..=b'9' => Some(nibble - b'0'),
        b'a'..=b'f' => Some(nibble - b'a' + 10),
        b'A'..=b'F' => Some(nibble - b'A' + 10),
        _ => None,
    }
}

fn parse_query(value: Option<&str>) -> Option<String> {
    let Some(encoded) = value else {
        return Some(String::new());
    };
    if encoded.len() > MAX_FORM_BYTES {
        return None;
    }
    let mut raw = encoded.strip_prefix("q=")?.bytes();
    let mut output = Vec::with_capacity(raw.len());
    while let Some(byte) = raw.next() {
        output.push(match byte {
            b'%' => hex(raw.next()?)? * 16 + hex(raw.next()?)?,
            b'+' => b' ',
            b'&' | b'=' => return None, // One exact recognized parameter.
            value => value,
        });
    }
    let text = String::from_utf8(output).ok()?;
    if text.encode_utf16().count() > MAX_QUERY_LEN || text.chars().any(char::is_control) {
        return None;
    }
    Some(text)
}

fn search(query: &str) -> Vec<Reference> {
    let normalized = query.trim().to_lowercase();
    let terms: Vec<&str> = normalized.split_whitespace().collect();
    let mut ranked: Vec<_> = REFERENCES
        .iter()
        .filter_map(|row| {
            let id = row.id;
            let name = row.name.to_lowercase();
            let description = row.description.to_lowercase();
            let rank = if normalized.is_empty() {
                100
            } else if id == normalized || name == normalized {
                0
            } else if id.starts_with(&normalized) || name.starts_with(&normalized) {
                10
            } else if terms.iter().all(|term| {
                [id, name.as_str()].into_iter().any(|value| {
                    value
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|word| word.starts_with(term))
                })
            }) {
                20
            } else if terms
                .iter()
                .all(|term| id.contains(term) || name.contains(term) || description.contains(term))
            {
                30
            } else {
                return None;
            };
            Some((rank, name, id, *row))
        })
        .collect();
    ranked.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    ranked
        .into_iter()
        .take(LIMIT)
        .map(|(_, _, _, row)| row)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_single_bounded_utf8_query() {
        assert_eq!(parse_query(None).as_deref(), Some(""));
        assert_eq!(parse_query(Some("q=")).as_deref(), Some(""));
        assert_eq!(
            parse_query(Some("q=OpenCode+v2")).as_deref(),
            Some("OpenCode v2")
        );
        assert_eq!(
            parse_query(Some("q=%E6%BC%A2%26%2b%3D")).as_deref(),
            Some("漢&+=")
        );
        assert!(parse_query(Some(&format!("q={}", "a".repeat(120)))).is_some());
        assert!(parse_query(Some(&format!("q={}", "%F0%9F%A6%80".repeat(60)))).is_some());
        for bad in [
            "",
            "query=devin",
            "q=x&q=y",
            "q=x&limit=1",
            "q=%f",
            "q=%ZZ",
            "q=%FF",
            "q=%0a",
            "q=%00",
            "q=%C2%85",
        ] {
            assert!(parse_query(Some(bad)).is_none(), "{bad:?}");
        }
        assert!(parse_query(Some(&format!("q={}", "a".repeat(121)))).is_none());
        assert!(parse_query(Some(&format!("q={}", "%F0%9F%A6%80".repeat(61)))).is_none());
    }

    #[test]
    fn reference_index_is_sorted_bounded_and_description_only() {
        let browse = search("  ");
        assert_eq!(browse.len(), REFERENCES.len());
        assert!(browse.len() <= LIMIT);
        assert!(
            browse
                .windows(2)
                .all(|window| window[0].name.to_lowercase() <= window[1].name.to_lowercase())
        );
        let copilot = search("  GITHUB    COP ");
        assert_eq!(copilot.len(), 1);
        assert_eq!(copilot[0].id, "github-copilot-cli");
        assert_eq!(search("opencode")[0].id, "opencode");
        assert_eq!(search("OpenCode v2")[0].id, "opencode-v2");
        assert!(search("there-is-no-such-reference").is_empty());
        assert_eq!(
            serde_json::to_value(copilot[0]).unwrap(),
            json!({
                "id":"github-copilot-cli", "name":"GitHub Copilot CLI",
                "version":"Not checked", "description":"The original fork has Copilot-specific ACP handling."
            })
        );
    }
}
