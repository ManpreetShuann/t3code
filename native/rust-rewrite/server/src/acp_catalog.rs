//! Offline ACP Registry search over already-decoded index metadata.
//!
//! Mirrors `searchRank` and `AcpRegistryCatalog.search` from the pinned
//! AcpRegistrySupport.ts. The caller supplies platform and package-manager
//! availability; these are not detected here. No I/O or executable metadata.

use serde::Serialize;
use std::collections::BTreeMap;

pub const MAX_AGENTS: usize = 512;
pub const MAX_QUERY_LEN: usize = 120;
const DEFAULT_LIMIT: usize = 20;

#[derive(Clone, Debug)]
pub struct CatalogAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub authors: Vec<String>,
    pub license: Option<String>,
    pub website: Option<String>,
    pub repository: Option<String>,
    pub icon: Option<String>,
    /// Keys are canonical platform targets; boolean means the validated
    /// artifact metadata includes a SHA-256 digest.
    pub binaries: BTreeMap<String, bool>,
    pub npx: bool,
    pub uvx: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CatalogHost<'a> {
    pub target: Option<&'a str>,
    pub npm: bool,
    pub uv: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Distribution {
    Binary,
    Npx,
    Uvx,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Integrity {
    Sha256,
    Registry,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct SearchAgent<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub description: &'a str,
    pub authors: &'a [String],
    pub license: Option<&'a str>,
    pub website: Option<&'a str>,
    pub repository: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub distribution: Distribution,
    pub integrity: Integrity,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct SearchResult<'a> {
    pub agents: Vec<SearchAgent<'a>>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum SearchError {
    QueryLimit,
    ResultLimit,
    CatalogLimit,
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn score(agent: &CatalogAgent, normalized: &str, terms: &[&str]) -> Option<u8> {
    if normalized.is_empty() {
        return Some(100);
    }
    let id = agent.id.to_lowercase();
    let name = agent.name.to_lowercase();
    if id == normalized || name == normalized {
        return Some(0);
    }
    if id.starts_with(normalized) || name.starts_with(normalized) {
        return Some(10);
    }
    let tokens = [id.as_str(), name.as_str()]
        .into_iter()
        .flat_map(|part| part.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    if terms
        .iter()
        .all(|term| tokens.iter().any(|token| token.starts_with(term)))
    {
        return Some(20);
    }
    if terms
        .iter()
        .all(|term| id.contains(term) || name.contains(term))
    {
        return Some(30);
    }
    let authors = agent.authors.join(" ").to_lowercase();
    if terms.iter().all(|term| authors.contains(term)) {
        return Some(40);
    }
    let all = format!("{id} {name} {authors} {}", agent.description.to_lowercase());
    terms.iter().all(|term| all.contains(term)).then_some(50)
}

fn distribution(agent: &CatalogAgent, host: CatalogHost<'_>) -> Option<(Distribution, Integrity)> {
    let binary = host.target.and_then(|target| {
        agent.binaries.get(target).or_else(|| {
            if target == "windows-aarch64" {
                agent.binaries.get("windows-x86_64")
            } else {
                None
            }
        })
    });
    if let Some(has_digest) = binary {
        return Some((
            Distribution::Binary,
            if *has_digest {
                Integrity::Sha256
            } else {
                Integrity::Registry
            },
        ));
    }
    // The original resolves the first declared package distribution before
    // checking manager availability; missing npm does not fall back to uvx.
    if agent.npx {
        return host.npm.then_some((Distribution::Npx, Integrity::Registry));
    }
    (agent.uvx && host.uv).then_some((Distribution::Uvx, Integrity::Registry))
}

pub fn search_catalog<'a>(
    agents: &'a [CatalogAgent],
    query: &str,
    limit: Option<usize>,
    host: CatalogHost<'_>,
) -> Result<SearchResult<'a>, SearchError> {
    let query = query.trim_matches(js_whitespace);
    if query.encode_utf16().take(MAX_QUERY_LEN + 1).count() > MAX_QUERY_LEN {
        return Err(SearchError::QueryLimit);
    }
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_AGENTS).contains(&limit) {
        return Err(SearchError::ResultLimit);
    }
    if agents.len() > MAX_AGENTS {
        return Err(SearchError::CatalogLimit);
    }
    let normalized = query.to_lowercase();
    let terms = normalized
        .split(js_whitespace)
        .filter(|term| !term.is_empty())
        .collect::<Vec<_>>();
    let mut ranked = agents
        .iter()
        .filter_map(|agent| {
            let rank = score(agent, &normalized, &terms)?;
            let (kind, integrity) = distribution(agent, host)?;
            let sort_name = agent.name.to_lowercase().encode_utf16().collect::<Vec<_>>();
            Some((
                rank,
                sort_name,
                SearchAgent {
                    id: &agent.id,
                    name: &agent.name,
                    version: &agent.version,
                    description: &agent.description,
                    authors: &agent.authors,
                    license: agent.license.as_deref(),
                    website: agent.website.as_deref(),
                    repository: agent.repository.as_deref(),
                    icon: agent.icon.as_deref(),
                    distribution: kind,
                    integrity,
                },
            ))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.id.cmp(b.2.id))
    });
    Ok(SearchResult {
        agents: ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, agent)| agent)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, name: &str, author: &str, description: &str) -> CatalogAgent {
        CatalogAgent {
            id: id.into(),
            name: name.into(),
            version: "1.0.0".into(),
            description: description.into(),
            authors: vec![author.into()],
            license: None,
            website: None,
            repository: None,
            icon: None,
            binaries: BTreeMap::new(),
            npx: false,
            uvx: true,
        }
    }

    #[test]
    fn ranks_exact_prefix_tokens_substring_author_and_combined() {
        let agents = [
            agent("zed", "Nothing", "Other", "code helper"),
            agent("duet", "Pair", "Code Helper Co", ""),
            agent("sub", "Decode Gohelper", "Other", ""),
            agent("a", "Code-alpha helper", "Other", ""),
            agent("code-helper-pro", "Code Helper Pro", "", ""),
            agent("exact", "Code Helper", "", ""),
            agent("ignored", "Ignore", "", ""),
        ];
        let host = CatalogHost {
            uv: true,
            ..Default::default()
        };
        let result = search_catalog(&agents, "  CODE HELPER  ", None, host).unwrap();
        assert_eq!(
            result.agents.iter().map(|a| a.id).collect::<Vec<_>>(),
            ["exact", "code-helper-pro", "a", "sub", "duet", "zed"]
        );
        let result = search_catalog(&agents, "", Some(2), host).unwrap();
        assert_eq!(
            result.agents.iter().map(|a| a.id).collect::<Vec<_>>(),
            ["exact", "code-helper-pro"]
        );
    }

    #[test]
    fn picks_native_then_windows_emulation_then_package_support() {
        let mut a = agent("one", "One", "", "");
        a.npx = true;
        a.binaries.insert("windows-x86_64".into(), true);
        let agents = [a];
        let host = CatalogHost {
            target: Some("windows-aarch64"),
            ..Default::default()
        };
        let result = search_catalog(&agents, "", None, host).unwrap();
        assert_eq!(result.agents[0].distribution, Distribution::Binary);
        assert_eq!(result.agents[0].integrity, Integrity::Sha256);
        let host = CatalogHost {
            uv: true,
            ..Default::default()
        };
        assert!(
            search_catalog(&agents, "", None, host)
                .unwrap()
                .agents
                .is_empty()
        );
        let host = CatalogHost {
            npm: true,
            ..Default::default()
        };
        let result = search_catalog(&agents, "", None, host).unwrap();
        assert_eq!(
            serde_json::to_value(&result.agents[0]).unwrap(),
            serde_json::json!({
                "id":"one","name":"One","version":"1.0.0","description":"","authors":[""],
                "license":null,"website":null,"repository":null,"icon":null,"distribution":"npx","integrity":"registry"
            })
        );
    }

    #[test]
    fn bounds_query_index_and_default_page() {
        let agents = (0..MAX_AGENTS)
            .map(|i| agent(&format!("a{i}"), "Same", "", ""))
            .collect::<Vec<_>>();
        let host = CatalogHost {
            uv: true,
            ..Default::default()
        };
        assert_eq!(
            search_catalog(&agents, "", None, host)
                .unwrap()
                .agents
                .len(),
            20
        );
        assert_eq!(
            search_catalog(&agents, "", Some(0), host),
            Err(SearchError::ResultLimit)
        );
        assert_eq!(
            search_catalog(&agents, &"𐐀".repeat(61), None, host),
            Err(SearchError::QueryLimit)
        );
        let oversized = [agents.clone(), vec![agents[0].clone()]].concat();
        assert_eq!(
            search_catalog(&oversized, "", None, host),
            Err(SearchError::CatalogLimit)
        );
    }
}
