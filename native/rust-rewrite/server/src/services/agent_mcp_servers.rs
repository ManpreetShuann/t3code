//! `tools.agentMcpServers`: the MCP servers the agents load from their own
//! config files, so Settings -> Tools can offer to add them. A port of
//! apps/server/src/mcp/AgentMcpServers.ts. Read-only: nothing here writes an
//! agent's config.
//!
//! The original also asks each HTTP server's site for a favicon and attaches
//! it as `icon`; this server makes no such request, so every entry lists
//! without one, as it does when the lookup finds nothing.

mod value;

use std::path::Path;

use regex::Regex;
use serde_json::{Value as Json, json};

use self::value::{Value, parse_jsonc, parse_toml};
use super::orchestration::decode::js_trim;
use super::server_misc::invalid_payload;
use super::{Dispatch, ServiceContext, missing_scope};

/// `AuthProvidersManageScope`, from apps/server/src/auth/RpcAuthorization.ts.
const SCOPE: &str = "providers:manage";

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Json) -> Option<Dispatch> {
    match tag {
        "tools.agentMcpServers" => {
            if !ctx.has_scope(SCOPE) {
                return Some(missing_scope(SCOPE));
            }
            if !payload.is_object() {
                return Some(invalid_payload(tag, "Expected an object"));
            }
            let listed = tokio::task::spawn_blocking(|| list(&Host::process())).await;
            Some(Dispatch::Success(
                listed.unwrap_or_else(|_| json!({"servers": []})),
            ))
        }
        _ => None,
    }
}

/// The listing for a home directory and environment, which the RPC takes from
/// the process.
pub fn list_for(home: &str, env: impl Fn(&str) -> Option<String> + Send + 'static) -> Json {
    list(&Host {
        home: home.to_owned(),
        env: Box::new(env),
    })
}

/// `HostProcess.HomeDirectory` and `HostProcess.Environment`.
struct Host {
    home: String,
    env: Box<dyn Fn(&str) -> Option<String> + Send>,
}

impl Host {
    fn process() -> Host {
        let home = ["HOME", "USERPROFILE"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        Host {
            home,
            env: Box::new(|name| std::env::var(name).ok()),
        }
    }
}

/// Node's posix `path.join`: the parts joined and normalized.
fn join(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        return ".".to_owned();
    }
    let absolute = joined.starts_with('/');
    let trailing = joined.ends_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "" | "." => {}
            ".." => match kept.last() {
                Some(last) if *last != ".." => {
                    kept.pop();
                }
                _ if absolute => {}
                _ => kept.push(".."),
            },
            other => kept.push(other),
        }
    }
    let mut path = kept.join("/");
    if path.is_empty() && !absolute {
        path.push('.');
    }
    if trailing && !path.is_empty() && path != "." {
        path.push('/');
    }
    if absolute { format!("/{path}") } else { path }
}

#[derive(Clone, Copy, PartialEq)]
enum Syntax {
    ClaudeJson,
    CodexToml,
    McpServersJson,
}

struct ConfigFile {
    agent: &'static str,
    driver: &'static str,
    path: String,
    syntax: Syntax,
}

fn config_files(host: &Host) -> Vec<ConfigFile> {
    let home = host.home.as_str();
    let dir = |variable: &str, fallback: &str| match (host.env)(variable)
        .map(|value| js_trim(&value).to_owned())
        .filter(|value| !value.is_empty())
    {
        Some(value) => value,
        None => join(&[home, fallback]),
    };
    vec![
        ConfigFile {
            agent: "Claude",
            driver: "claudeAgent",
            path: join(&[&dir("CLAUDE_CONFIG_DIR", ""), ".claude.json"]),
            syntax: Syntax::ClaudeJson,
        },
        ConfigFile {
            agent: "Codex",
            driver: "codex",
            path: join(&[&dir("CODEX_HOME", ".codex"), "config.toml"]),
            syntax: Syntax::CodexToml,
        },
        ConfigFile {
            agent: "Grok Build",
            driver: "cursor",
            path: join(&[&dir("CURSOR_CONFIG_DIR", ".cursor"), "mcp.json"]),
            syntax: Syntax::McpServersJson,
        },
        ConfigFile {
            agent: "Kiro",
            driver: "kiro",
            path: join(&[home, ".kiro", "settings", "mcp.json"]),
            syntax: Syntax::McpServersJson,
        },
        ConfigFile {
            agent: "Antigravity",
            driver: "antigravity",
            path: join(&[home, ".gemini", "antigravity", "mcp_config.json"]),
            syntax: Syntax::McpServersJson,
        },
        ConfigFile {
            agent: "fx",
            driver: "fx",
            path: join(&[&dir("FX_HOME", ".fx"), "mcp.json"]),
            syntax: Syntax::McpServersJson,
        },
    ]
}

#[derive(Debug, Clone, PartialEq)]
struct Variable {
    name: String,
    value: String,
    sensitive: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<Variable>,
    },
    Http {
        url: String,
        headers: Vec<Variable>,
    },
}

/// One server as one config file states it (`FoundMcpServer`).
#[derive(Debug, Clone, PartialEq)]
struct Found {
    name: String,
    transport: Option<Transport>,
    unsupported_sse: bool,
    values_to_enter: Vec<String>,
    dropped: Vec<String>,
    disabled: bool,
    project: Option<String>,
}

/// Only a plain reference, alone or after an auth scheme: a fallback
/// (`${TOKEN:-sk-...}`) or other text beside it can hold the secret itself.
fn is_reference(value: &str) -> bool {
    static REFERENCE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    REFERENCE
        .get_or_init(|| {
            Regex::new(r"^(?:(?:Bearer|Basic|Token) )?\$\{(?:env:)?[A-Za-z_][A-Za-z0-9_]*\}$")
                .expect("a valid pattern")
        })
        .is_match(value)
}

/// `variables`: written values stay behind for the user to enter again; a
/// plain reference comes along.
fn variables(
    record: Option<&Value>,
    values_to_enter: &mut Vec<String>,
    label: impl Fn(&str) -> String,
) -> Vec<Variable> {
    let Some(entries) = record.and_then(Value::as_record) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, value) in entries {
        let Some(text) = value.as_str() else { continue };
        if is_reference(text) {
            out.push(Variable {
                name: name.clone(),
                value: text.to_owned(),
                sensitive: false,
            });
        } else {
            values_to_enter.push(label(name));
            out.push(Variable {
                name: name.clone(),
                value: String::new(),
                sensitive: true,
            });
        }
    }
    out
}

/// `McpServerTransport` decoding: trimmed, non-blank command, address and
/// variable names. A transport that fails drops the whole server.
fn decode_transport(transport: Transport) -> Option<Transport> {
    let trimmed = |text: &str| {
        let text = js_trim(text);
        (!text.is_empty()).then(|| text.to_owned())
    };
    let variables = |list: Vec<Variable>| {
        list.into_iter()
            .map(|variable| trimmed(&variable.name).map(|name| Variable { name, ..variable }))
            .collect::<Option<Vec<_>>>()
    };
    match transport {
        Transport::Stdio { command, args, env } => Some(Transport::Stdio {
            command: trimmed(&command)?,
            args,
            env: variables(env)?,
        }),
        Transport::Http { url, headers } => Some(Transport::Http {
            url: trimmed(&url)?,
            headers: variables(headers)?,
        }),
    }
}

struct Common {
    values_to_enter: Vec<String>,
    dropped: Vec<String>,
    disabled: bool,
    project: Option<String>,
}

fn found(name: &str, transport: Option<Transport>, sse: bool, rest: Common) -> Option<Found> {
    let transport = match (sse, transport) {
        (true, _) => None,
        (false, Some(transport)) => Some(decode_transport(transport)?),
        (false, None) => return None,
    };
    Some(Found {
        name: name.to_owned(),
        transport,
        unsupported_sse: sse,
        values_to_enter: rest.values_to_enter,
        dropped: rest.dropped,
        disabled: rest.disabled,
        project: rest.project,
    })
}

fn string_args(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// The `mcpServers` shape Claude, Cursor (Grok Build), Kiro, Antigravity and
/// fx share.
const JSON_ENTRY_KEYS: &[&str] = &[
    "type",
    "command",
    "args",
    "env",
    "url",
    "serverUrl",
    "httpUrl",
    "headers",
    "disabled",
    "enabled",
];

fn json_entry(name: &str, entry: &Value, project: Option<&str>) -> Option<Found> {
    let keys = entry.as_record()?;
    let mut values_to_enter = Vec::new();
    let dropped = keys
        .iter()
        .filter(|(key, _)| !JSON_ENTRY_KEYS.contains(&key.as_str()))
        .map(|(key, _)| key.clone())
        .collect();
    let disabled = entry.get("disabled") == Some(&Value::Bool(true))
        || entry.get("enabled") == Some(&Value::Bool(false));
    let command = entry.get("command").and_then(Value::as_str);
    let transport = if let Some(command) = command {
        let args = string_args(entry.get("args"));
        let env = variables(entry.get("env"), &mut values_to_enter, str::to_owned);
        Some(Transport::Stdio {
            command: command.to_owned(),
            args,
            env,
        })
    } else {
        None
    };
    let common = |values_to_enter| Common {
        values_to_enter,
        dropped,
        disabled,
        project: project.map(str::to_owned),
    };
    if let Some(transport) = transport {
        return found(name, Some(transport), false, common(values_to_enter));
    }
    let url = ["url", "serverUrl", "httpUrl"]
        .iter()
        .find_map(|key| entry.get(key).and_then(Value::as_str))?;
    if entry.get("type").and_then(Value::as_str) == Some("sse") {
        return found(name, None, true, common(values_to_enter));
    }
    let headers = variables(entry.get("headers"), &mut values_to_enter, |header| {
        format!("{header} header")
    });
    found(
        name,
        Some(Transport::Http {
            url: url.to_owned(),
            headers,
        }),
        false,
        common(values_to_enter),
    )
}

fn json_servers(servers: Option<&Value>, project: Option<&str>) -> Vec<Found> {
    let Some(entries) = servers.and_then(Value::as_record) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(name, entry)| json_entry(name, entry, project))
        .collect()
}

/// A JSON (or JSONC) file with a top-level `mcpServers`.
fn parse_mcp_servers_json(text: &str) -> Vec<Found> {
    match parse_jsonc(text) {
        Some(file) if file.as_record().is_some() => json_servers(file.get("mcpServers"), None),
        _ => Vec::new(),
    }
}

/// Claude's `.claude.json`: user servers, then each project's own.
fn parse_claude_json(text: &str) -> Vec<Found> {
    let Some(file) = parse_jsonc(text).filter(|file| file.as_record().is_some()) else {
        return Vec::new();
    };
    let mut servers = json_servers(file.get("mcpServers"), None);
    if let Some(projects) = file.get("projects").and_then(Value::as_record) {
        for (folder, project) in projects {
            if project.as_record().is_some() {
                servers.extend(json_servers(project.get("mcpServers"), Some(folder)));
            }
        }
    }
    servers
}

const CODEX_ENTRY_KEYS: &[&str] = &[
    "command",
    "args",
    "env",
    "env_vars",
    "url",
    "bearer_token_env_var",
    "http_headers",
    "env_http_headers",
    "enabled",
];

/// One entry per name, the first winning: a value written out beats one passed
/// through.
fn first_by_name(entries: Vec<Variable>, key: impl Fn(&str) -> String) -> Vec<Variable> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|entry| seen.insert(key(&entry.name)))
        .collect()
}

/// Codex's `config.toml` `[mcp_servers.<name>]` tables.
fn parse_codex_toml(text: &str) -> Vec<Found> {
    let Some(file) = parse_toml(text) else {
        return Vec::new();
    };
    let Some(servers) = file.get("mcp_servers").and_then(Value::as_record) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, entry) in servers {
        let Some(keys) = entry.as_record() else {
            continue;
        };
        let mut values_to_enter = Vec::new();
        let dropped = keys
            .iter()
            .filter(|(key, _)| !CODEX_ENTRY_KEYS.contains(&key.as_str()))
            .map(|(key, _)| key.clone())
            .collect();
        let disabled = entry.get("enabled") == Some(&Value::Bool(false));
        // Names Codex passes through from its own environment, skipping unset
        // ones: an empty default keeps T3 from leaving the whole server out
        // over one.
        let passed_through: Vec<Variable> = match entry.get("env_vars") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(|variable| Variable {
                    name: variable.to_owned(),
                    value: format!("${{{variable}:-}}"),
                    sensitive: false,
                })
                .collect(),
            _ => Vec::new(),
        };
        let common = |values_to_enter| Common {
            values_to_enter,
            dropped,
            disabled,
            project: None,
        };
        if let Some(command) = entry.get("command").and_then(Value::as_str) {
            let args = string_args(entry.get("args"));
            let mut env = variables(entry.get("env"), &mut values_to_enter, str::to_owned);
            env.extend(passed_through);
            let env = first_by_name(env, str::to_owned);
            out.extend(found(
                name,
                Some(Transport::Stdio {
                    command: command.to_owned(),
                    args,
                    env,
                }),
                false,
                common(values_to_enter),
            ));
            continue;
        }
        let Some(url) = entry.get("url").and_then(Value::as_str) else {
            continue;
        };
        let mut headers = variables(entry.get("http_headers"), &mut values_to_enter, |header| {
            format!("{header} header")
        });
        if let Some(bearer) = entry.get("bearer_token_env_var").and_then(Value::as_str) {
            headers.push(Variable {
                name: "Authorization".to_owned(),
                value: format!("Bearer ${{{bearer}}}"),
                sensitive: false,
            });
        }
        if let Some(from_env) = entry.get("env_http_headers").and_then(Value::as_record) {
            for (header, variable) in from_env {
                if let Some(variable) = variable.as_str() {
                    headers.push(Variable {
                        name: header.clone(),
                        value: format!("${{{variable}:-}}"),
                        sensitive: false,
                    });
                }
            }
        }
        let headers = first_by_name(headers, |header| header.to_lowercase());
        out.extend(found(
            name,
            Some(Transport::Http {
                url: url.to_owned(),
                headers,
            }),
            false,
            common(values_to_enter),
        ));
    }
    out
}

fn parse(syntax: Syntax, text: &str) -> Vec<Found> {
    match syntax {
        Syntax::ClaudeJson => parse_claude_json(text),
        Syntax::CodexToml => parse_codex_toml(text),
        Syntax::McpServersJson => parse_mcp_servers_json(text),
    }
}

/// Two files name the same server when everything T3 would save matches
/// (`sameServerKey`).
fn same_server_key(server: &Found) -> String {
    let exact = |text: &str| format!("{}:{text}", text.encode_utf16().count());
    let Some(transport) = &server.transport else {
        return format!(
            "{}\n{}",
            server.name,
            if server.unsupported_sse { "sse" } else { "" }
        );
    };
    let (kind, head, values): (&str, Vec<&str>, &[Variable]) = match transport {
        Transport::Stdio { command, args, env } => (
            "stdio",
            std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .collect(),
            env,
        ),
        Transport::Http { url, headers } => ("http", vec![url.as_str()], headers),
    };
    std::iter::once(server.name.as_str())
        .chain(std::iter::once(kind))
        .chain(head)
        .chain(
            values
                .iter()
                .flat_map(|variable| [variable.name.as_str(), variable.value.as_str()]),
        )
        .map(exact)
        .collect()
}

fn variable_json(variable: &Variable) -> Json {
    json!({"name": variable.name, "value": variable.value, "sensitive": variable.sensitive})
}

fn transport_json(transport: &Transport) -> Json {
    match transport {
        Transport::Stdio { command, args, env } => json!({
            "type": "stdio",
            "command": command,
            "args": args,
            "env": env.iter().map(variable_json).collect::<Vec<_>>(),
        }),
        Transport::Http { url, headers } => json!({
            "type": "http",
            "url": url,
            "headers": headers.iter().map(variable_json).collect::<Vec<_>>(),
        }),
    }
}

fn tilde(home: &str, file: &str) -> String {
    match file.strip_prefix(home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => file.to_owned(),
    }
}

struct Merged {
    server: Found,
    sources: Vec<Json>,
    dropped: Vec<String>,
}

/// `listFrom`: every server the agents' config files name. The same server in
/// several files is listed once, with each file it came from; a missing or
/// unreadable file names none.
fn list(host: &Host) -> Json {
    let mut order: Vec<String> = Vec::new();
    let mut merged: std::collections::HashMap<String, Merged> = std::collections::HashMap::new();
    for config in config_files(host) {
        let Ok(bytes) = std::fs::read(Path::new(&config.path)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let servers = parse(config.syntax, &text);
        for server in servers {
            let mut source = json!({
                "agent": config.agent,
                "driver": config.driver,
                "file": tilde(&host.home, &config.path),
            });
            if let Some(project) = &server.project {
                source["project"] = json!(tilde(&host.home, project));
            }
            if server.disabled {
                source["disabled"] = json!(true);
            }
            let key = same_server_key(&server);
            match merged.get_mut(&key) {
                Some(existing) => {
                    existing.sources.push(source);
                    for setting in &server.dropped {
                        if !existing.dropped.contains(setting) {
                            existing.dropped.push(setting.clone());
                        }
                    }
                }
                None => {
                    order.push(key.clone());
                    merged.insert(
                        key,
                        Merged {
                            dropped: server.dropped.clone(),
                            sources: vec![source],
                            server,
                        },
                    );
                }
            }
        }
    }
    let servers: Vec<Json> = order
        .iter()
        .map(|key| {
            let entry = &merged[key];
            let mut server = json!({
                "name": entry.server.name,
                "valuesToEnter": entry.server.values_to_enter,
                "dropped": entry.dropped,
                "sources": entry.sources,
            });
            if let Some(transport) = &entry.server.transport {
                server["transport"] = transport_json(transport);
            }
            if entry.server.unsupported_sse {
                server["unsupported"] = json!("sse");
            }
            server
        })
        .collect();
    json!({ "servers": servers })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found_json(text: &str) -> Vec<Found> {
        parse_claude_json(text)
    }

    #[test]
    fn join_normalizes_like_node() {
        assert_eq!(join(&["/home/u", ""]), "/home/u");
        assert_eq!(join(&["/home/u", ".codex"]), "/home/u/.codex");
        assert_eq!(join(&["/a/b/", "../c", "d.json"]), "/a/c/d.json");
        assert_eq!(join(&["", ""]), ".");
    }

    #[test]
    fn a_written_secret_is_left_for_the_user_and_a_reference_comes_along() {
        let servers = found_json(
            r#"{"mcpServers":{"tracker":{"type":"http","url":"https://tracker.example/mcp",
            "headers":{"Authorization":"Bearer sk-live-123","X-Team":"${TEAM_ID}","X-Key":"${KEY:-sk-live-456}"}}}}"#,
        );
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].transport,
            Some(Transport::Http {
                url: "https://tracker.example/mcp".into(),
                headers: vec![
                    Variable {
                        name: "Authorization".into(),
                        value: String::new(),
                        sensitive: true
                    },
                    Variable {
                        name: "X-Team".into(),
                        value: "${TEAM_ID}".into(),
                        sensitive: false
                    },
                    Variable {
                        name: "X-Key".into(),
                        value: String::new(),
                        sensitive: true
                    },
                ],
            })
        );
        assert_eq!(
            servers[0].values_to_enter,
            vec!["Authorization header", "X-Key header"]
        );
    }

    #[test]
    fn integer_like_names_list_first() {
        let servers = found_json(
            r#"{"mcpServers":{"b":{"command":"x"},"2":{"command":"y"},"1":{"command":"z"}}}"#,
        );
        let names: Vec<_> = servers.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, ["1", "2", "b"]);
    }
}
