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

pub(crate) const RESERVED_NAMES: [&str; 2] = ["t3-code", "t3-code-direct"];
const NAME_MAX_CHARS: usize = 48;

/// `McpServerName`: lowercase letters, digits, `-` and `_`, starting with a letter.
pub(crate) fn validate_name(name: &str, existing: &[Server]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a name for the server.".into());
    }
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !valid || name.chars().count() > NAME_MAX_CHARS {
        return Err("Use lowercase letters, digits, - and _, starting with a letter, up to 48 characters.".into());
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(format!("\"{name}\" is reserved for T3 Code."));
    }
    if existing.iter().any(|server| server.name == name) {
        return Err("A server with that name already exists.".into());
    }
    Ok(())
}

/// The patch that adds an HTTP server at `url`, or a command with its arguments.
pub(crate) fn add_patch(name: &str, http: bool, target: &str, existing: &[Server]) -> Result<Value, String> {
    validate_name(name, existing)?;
    let target = target.trim();
    let transport = if http {
        if !(target.starts_with("http://") || target.starts_with("https://")) || target.contains(char::is_whitespace) {
            return Err("Enter an address that starts with http:// or https://.".into());
        }
        json!({"type": "http", "url": target, "headers": []})
    } else {
        let mut parts = target.split_whitespace();
        let Some(command) = parts.next() else { return Err("Enter the command that starts the server.".into()) };
        json!({"type": "stdio", "command": command, "args": parts.collect::<Vec<_>>(), "env": []})
    };
    Ok(json!({"mcpServers": {name.trim(): {"enabled": true, "transport": transport}}}))
}

pub(crate) const GATEWAY_SERVERS: &str = "mcpGateway.servers";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GatewayServer {
    pub(crate) name: String,
    pub(crate) unavailable: Option<String>,
    pub(crate) sign_in: String,
}

pub(crate) fn parse_gateway(reply: &Value) -> Vec<GatewayServer> {
    reply
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|server| GatewayServer {
            name: server.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
            unavailable: server.get("unavailable").and_then(Value::as_str).map(str::to_owned),
            sign_in: server.get("signIn").and_then(Value::as_str).unwrap_or("").to_owned(),
        })
        .collect()
}

impl GatewayServer {
    /// `labs-off` is stated once for the section, so it never changes a row.
    fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref().filter(|reason| *reason != "labs-off")
    }

    pub(crate) fn needs_sign_in(&self) -> bool {
        self.sign_in == "signed-out" && self.unavailable().is_none()
    }

    pub(crate) fn signed_in(&self) -> bool {
        self.sign_in == "signed-in"
    }

    /// `mcpServerNote` and `mcpServerNoteCopy`: the short label and its explanation.
    pub(crate) fn note(&self, has_headers: bool) -> Option<(&'static str, &'static str)> {
        if self.signed_in() {
            return match self.unavailable.as_deref() {
                Some("turned-off") => Some(("Turned off", "Turned off in settings. T3 Code still holds its sign-in.")),
                Some("runs-locally") => Some(("Local", "Runs on this machine. T3 Code still holds its sign-in.")),
                Some("insecure-address") => Some(("Plain HTTP", "Plain HTTP to another machine; T3 Code won't send it a sign-in. T3 Code still holds its sign-in.")),
                _ => None,
            };
        }
        if self.needs_sign_in() {
            return None;
        }
        match self.unavailable.as_deref() {
            Some("turned-off") => Some(("Turned off", "Turned off in settings.")),
            Some("runs-locally") => Some(("Local", "Runs on this machine; agents start it themselves.")),
            Some("insecure-address") => Some(("Plain HTTP", "Plain HTTP to another machine; T3 Code won't send it a sign-in.")),
            _ => match self.sign_in.as_str() {
                "unreachable" => Some(("Unreachable", "Couldn't reach it to check for a sign-in.")),
                "no-sign-in" if has_headers => Some(("Uses headers", "Uses the headers set here. Every agent gets it.")),
                "no-sign-in" => Some(("No sign-in", "Needs no sign-in. Every agent gets it.")),
                _ => None,
            },
        }
    }
}

pub(crate) fn gateway_request() -> (&'static str, Value) {
    (GATEWAY_SERVERS, json!({}))
}

pub(crate) fn sign_in_start_request(name: &str) -> (&'static str, Value) {
    ("mcpGateway.signIn.start", json!({"server": name}))
}

pub(crate) fn sign_in_complete_request(name: &str, callback_url: &str) -> (&'static str, Value) {
    ("mcpGateway.signIn.complete", json!({"server": name, "callbackUrl": callback_url.trim()}))
}

pub(crate) fn sign_out_request(name: &str) -> (&'static str, Value) {
    ("mcpGateway.signOut", json!({"server": name}))
}

pub(crate) fn authorization_url(reply: &Value) -> Option<&str> {
    reply.get("authorizationUrl").and_then(Value::as_str)
}

pub(crate) fn has_headers(settings: &Value, name: &str) -> bool {
    settings["mcpServers"][name]["transport"]["headers"].as_array().is_some_and(|headers| !headers.is_empty())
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
    fn new_servers_are_named_and_addressed_like_the_contract() {
        let existing = [Server { name: "dup".into(), enabled: true, summary: String::new() }];
        for bad in ["", "Upper", "1abc", "has space", "t3-code", "dup"] {
            assert!(validate_name(bad, &existing).is_err(), "{bad}");
        }
        assert!(validate_name("good-name_2", &existing).is_ok());
        assert_eq!(
            add_patch("docs", true, " https://x.example/mcp ", &existing).unwrap(),
            json!({"mcpServers": {"docs": {"enabled": true, "transport": {"type": "http", "url": "https://x.example/mcp", "headers": []}}}})
        );
        assert_eq!(
            add_patch("local", false, "npx -y @scope/pkg", &existing).unwrap()["mcpServers"]["local"]["transport"],
            json!({"type": "stdio", "command": "npx", "args": ["-y", "@scope/pkg"], "env": []})
        );
        assert!(add_patch("docs", true, "ftp://x", &existing).is_err());
        assert!(add_patch("docs", false, "  ", &existing).is_err());
    }

    #[test]
    fn gateway_status_reads_like_the_original_notes() {
        let reply = json!({"enabled": true, "servers": [
            {"name": "a", "summary": "s", "signIn": "signed-out"},
            {"name": "b", "summary": "s", "signIn": "signed-in", "unavailable": "turned-off"},
            {"name": "c", "summary": "s", "signIn": "no-sign-in"},
            {"name": "d", "summary": "s", "signIn": "unreachable", "unavailable": "labs-off"},
            {"name": "e", "summary": "s", "signIn": "no-sign-in", "unavailable": "runs-locally"},
        ]});
        let servers = parse_gateway(&reply);
        assert!(servers[0].needs_sign_in() && servers[0].note(false).is_none());
        assert_eq!(servers[1].note(false), Some(("Turned off", "Turned off in settings. T3 Code still holds its sign-in.")));
        assert_eq!(servers[2].note(false), Some(("No sign-in", "Needs no sign-in. Every agent gets it.")));
        assert_eq!(servers[2].note(true).unwrap().0, "Uses headers");
        assert_eq!(servers[3].note(false).unwrap().0, "Unreachable");
        assert_eq!(servers[4].note(false).unwrap().0, "Local");
        assert_eq!(sign_in_complete_request("a", " http://localhost:1/cb?code=x ").1, json!({"server": "a", "callbackUrl": "http://localhost:1/cb?code=x"}));
        assert_eq!(authorization_url(&json!({"authorizationUrl": "https://auth"})), Some("https://auth"));
        assert!(has_headers(&json!({"mcpServers": {"a": {"transport": {"type": "http", "headers": [{"name": "X"}]}}}}), "a"));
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
