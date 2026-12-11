//! Data for the Tools settings page: the environment's MCP servers and the
//! ones agents load from their own configs.
//!
//! Shapes are `McpServerConfig` and `AgentMcpServer`
//! (packages/contracts/src/agentTools.ts). Patches go out through
//! `server.updateSettings`; a `null` entry removes a server.

use serde_json::{Value, json};

pub(crate) const AGENT_SERVERS: &str = "tools.agentMcpServers";

pub(crate) fn agent_servers_request() -> (&'static str, Value) {
    (AGENT_SERVERS, json!({}))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Server {
    pub(crate) name: String,
    pub(crate) enabled: bool,
    pub(crate) summary: String,
}

fn summary(transport: &Value) -> String {
    match transport.get("type").and_then(Value::as_str) {
        Some("http") => transport.get("url").and_then(Value::as_str).unwrap_or("").to_owned(),
        Some("stdio") => {
            let args = transport.get("args").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
            std::iter::once(transport.get("command").and_then(Value::as_str).unwrap_or("")).chain(args).collect::<Vec<_>>().join(" ")
        }
        _ => String::new(),
    }
}

/// The settings' `mcpServers` record, in name order.
pub(crate) fn servers(settings: &Value) -> Vec<Server> {
    let mut found: Vec<Server> = settings
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|record| {
            record
                .iter()
                .map(|(name, config)| Server {
                    name: name.clone(),
                    enabled: config.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    summary: config.get("transport").map(summary).unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

pub(crate) fn enabled_patch(name: &str, enabled: bool) -> Value {
    json!({"mcpServers": {name: {"enabled": enabled}}})
}

pub(crate) fn remove_patch(name: &str) -> Value {
    json!({"mcpServers": {name: null}})
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentServer {
    pub(crate) name: String,
    pub(crate) transport: Option<Value>,
    pub(crate) sse: bool,
    pub(crate) values_to_enter: Vec<String>,
    /// `Claude (~/.claude.json)` for each place it was found.
    pub(crate) sources: Vec<String>,
    pub(crate) agents: Vec<String>,
}

impl AgentServer {
    pub(crate) fn summary(&self) -> String {
        self.transport.as_ref().map(summary).unwrap_or_default()
    }

    /// Why Add is off: already added, an unsupported transport, or values only the user knows.
    pub(crate) fn blocked(&self, existing: &[Server]) -> Option<&'static str> {
        if existing.iter().any(|server| server.name == self.name) {
            Some("Already in T3 Code.")
        } else if self.sse || self.transport.is_none() {
            Some("Uses SSE, which T3 Code doesn't support.")
        } else if !self.values_to_enter.is_empty() {
            Some("Needs values only you can enter.")
        } else {
            None
        }
    }

    pub(crate) fn add_patch(&self) -> Option<Value> {
        let transport = self.transport.clone()?;
        Some(json!({"mcpServers": {self.name.as_str(): {"enabled": true, "transport": transport}}}))
    }
}

pub(crate) fn parse_agent_servers(reply: &Value) -> Vec<AgentServer> {
    let strings = |value: Option<&Value>| -> Vec<String> {
        value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
    };
    reply
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|server| {
            let sources: Vec<&Value> = server.get("sources").and_then(Value::as_array).into_iter().flatten().collect();
            let text = |source: &Value, key: &str| source.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
            AgentServer {
                name: server.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
                transport: server.get("transport").cloned(),
                sse: server.get("unsupported").and_then(Value::as_str) == Some("sse"),
                values_to_enter: strings(server.get("valuesToEnter")),
                sources: sources.iter().map(|source| format!("{} ({})", text(source, "agent"), text(source, "file"))).collect(),
                agents: sources.iter().map(|source| text(source, "agent")).collect(),
            }
        })
        .collect()
}

/// The agents named across servers, for the "Show servers from" filter.
pub(crate) fn agent_names(servers: &[AgentServer]) -> Vec<String> {
    let mut names: Vec<String> = servers.iter().flat_map(|server| server.agents.clone()).collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_servers_list_by_name_with_their_transport() {
        let settings = json!({"mcpServers": {
            "zed": {"enabled": false, "transport": {"type": "http", "url": "https://z.example/mcp", "headers": []}},
            "alpha": {"transport": {"type": "stdio", "command": "npx", "args": ["-y", "pkg"], "env": []}},
        }});
        assert_eq!(
            servers(&settings),
            [
                Server { name: "alpha".into(), enabled: true, summary: "npx -y pkg".into() },
                Server { name: "zed".into(), enabled: false, summary: "https://z.example/mcp".into() },
            ]
        );
        assert_eq!(enabled_patch("a", false), json!({"mcpServers": {"a": {"enabled": false}}}));
        assert_eq!(remove_patch("a"), json!({"mcpServers": {"a": null}}));
    }

    #[test]
    fn agent_servers_add_only_when_t3_can_run_them_as_they_are() {
        let reply = json!({"servers": [
            {"name": "ok", "transport": {"type": "http", "url": "https://x/mcp", "headers": []}, "valuesToEnter": [], "dropped": [],
             "sources": [{"agent": "Claude", "driver": "claudeAgent", "file": "~/.claude.json"}]},
            {"name": "old", "unsupported": "sse", "valuesToEnter": [], "dropped": [], "sources": [{"agent": "Codex", "driver": "codex", "file": "~/.codex/config.toml"}]},
            {"name": "keyed", "transport": {"type": "stdio", "command": "x", "args": [], "env": []}, "valuesToEnter": ["TOKEN"], "dropped": [], "sources": []},
        ]});
        let found = parse_agent_servers(&reply);
        let existing = [Server { name: "dup".into(), enabled: true, summary: String::new() }];
        assert_eq!(found[0].blocked(&existing), None);
        assert_eq!(found[0].sources, ["Claude (~/.claude.json)"]);
        assert_eq!(found[1].blocked(&existing), Some("Uses SSE, which T3 Code doesn't support."));
        assert_eq!(found[2].blocked(&existing), Some("Needs values only you can enter."));
        assert_eq!(
            found[0].add_patch(),
            Some(json!({"mcpServers": {"ok": {"enabled": true, "transport": {"type": "http", "url": "https://x/mcp", "headers": []}}}}))
        );
        let dup = AgentServer { name: "dup".into(), ..found[0].clone() };
        assert_eq!(dup.blocked(&existing), Some("Already in T3 Code."));
        assert_eq!(agent_names(&found), ["Claude", "Codex"]);
        assert_eq!(agent_servers_request().0, "tools.agentMcpServers");
    }
}
