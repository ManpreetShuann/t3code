//! Parsing and projection for local dev-server discovery, from the original
//! `apps/server/src/preview/PortScanner.ts`. Every function here is pure, so
//! the scan's rules can be checked without touching the host.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use url::Url;

use super::input::{CONFIGURED_URLS_MAX_ITEMS, URL_MAX_LENGTH};

/// Who a listener belongs to: a thread's terminal, a thread's agent, or
/// nobody. Only an owned listener is listed without a successful web probe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Owner {
    pub terminal: Option<TerminalOwner>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalOwner {
    pub thread_id: String,
    pub terminal_id: String,
}

/// One listening port, in the shape of the contract's `DiscoveredLocalServer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub url: String,
    pub process_name: Option<String>,
    pub pid: Option<u32>,
    pub owner: Owner,
    /// A server built only from a configured URL has no `agent` key at all,
    /// which the contract's `optionalKey` allows and older servers rely on.
    pub agent_key: bool,
}

impl Server {
    fn listener(port: u16, pid: Option<u32>, process_name: Option<String>, owner: Owner) -> Self {
        Self {
            host: "localhost".to_owned(),
            port,
            url: format!("http://localhost:{port}"),
            process_name,
            pid,
            owner,
            agent_key: true,
        }
    }

    pub fn is_owned(&self) -> bool {
        self.owner.terminal.is_some() || self.owner.agent.is_some()
    }

    pub fn to_json(&self) -> Value {
        let mut server = Map::new();
        server.insert("host".into(), json!(self.host));
        server.insert("port".into(), json!(self.port));
        server.insert("url".into(), json!(self.url));
        server.insert("processName".into(), json!(self.process_name));
        server.insert("pid".into(), json!(self.pid));
        server.insert(
            "terminal".into(),
            match &self.owner.terminal {
                Some(terminal) => json!({
                    "threadId": terminal.thread_id,
                    "terminalId": terminal.terminal_id,
                }),
                None => Value::Null,
            },
        );
        if self.agent_key {
            server.insert(
                "agent".into(),
                match &self.owner.agent {
                    Some(thread_id) => json!({"threadId": thread_id}),
                    None => Value::Null,
                },
            );
        }
        Value::Object(server)
    }
}

/// `isLoopbackHost`: the hosts whose listeners a `localhost` client reaches.
pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host,
        "localhost" | "127.0.0.1" | "0.0.0.0" | "::1" | "[::1]"
    )
}

/// `LSOF_LOCAL_HOST_TOKENS`: the bind addresses `lsof` prints for a listener a
/// `localhost` client can reach.
fn is_local_lsof_host(token: &str) -> bool {
    is_loopback_host(token) || matches!(token, "*" | "[::]")
}

/// Servers on the same host and port are one server, whichever URL named it.
pub fn local_server_key(host: &str, port: u16) -> String {
    if is_loopback_host(host) {
        format!("loopback:{port}")
    } else {
        format!("{}:{port}", host.to_lowercase())
    }
}

fn url_port(url: &Url) -> u16 {
    url.port_or_known_default()
        .unwrap_or(if url.scheme() == "http" { 80 } else { 443 })
}

/// The cache key a configured URL is probed under: its href without a fragment.
pub fn web_probe_cache_key(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut url) => {
            url.set_fragment(None);
            url.to_string()
        }
        Err(_) => raw.to_owned(),
    }
}

/// `parseConfiguredUrl`: an http(s) URL on a loopback host, or nothing.
fn parse_configured_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    is_loopback_host(url.host_str()?).then_some(url)
}

/// `normalizeConfiguredUrls`: at most 32 loopback http(s) URLs within the
/// length bound, deduplicated, with the wildcard host rewritten to localhost
/// so a configured `0.0.0.0` URL is actually reachable.
pub fn normalize_configured_urls(urls: &[String]) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for raw in urls.iter().take(CONFIGURED_URLS_MAX_ITEMS) {
        if raw.encode_utf16().count() > URL_MAX_LENGTH {
            continue;
        }
        let Some(mut url) = parse_configured_url(raw) else {
            continue;
        };
        if url.to_string().encode_utf16().count() > URL_MAX_LENGTH {
            continue;
        }
        if url.host_str() == Some("0.0.0.0") && url.set_host(Some("localhost")).is_err() {
            continue;
        }
        let href = url.to_string();
        if href.encode_utf16().count() > URL_MAX_LENGTH || normalized.contains(&href) {
            continue;
        }
        normalized.push(href);
    }
    normalized
}

/// What one scan found: the owned listeners, and the configured URLs that
/// answered as a web page.
pub struct Snapshot {
    pub discovered: Vec<Server>,
    /// Keyed by [`web_probe_cache_key`].
    pub configured: Vec<(String, Server)>,
}

/// `projectWebProbeSnapshot`: one scan, as one subscriber's configured URLs
/// see it. A configured URL that answered wins the host and port; an owned
/// listener whose configured check failed still opens at the URL this
/// subscriber configured.
pub fn project(snapshot: &Snapshot, configured_urls: &[String]) -> Vec<Server> {
    let mut visible: Vec<(String, Server)> = Vec::new();
    let mut first_configured: HashMap<String, String> = HashMap::new();
    for raw in normalize_configured_urls(configured_urls) {
        let Some(url) = Url::parse(&raw).ok() else {
            continue;
        };
        let key = local_server_key(url.host_str().unwrap_or_default(), url_port(&url));
        first_configured.entry(key.clone()).or_insert(raw.clone());
        if visible.iter().any(|(seen, _)| *seen == key) {
            continue;
        }
        let cache_key = web_probe_cache_key(&raw);
        if let Some((_, server)) = snapshot
            .configured
            .iter()
            .find(|(probed, _)| *probed == cache_key)
        {
            let mut server = server.clone();
            server.url = raw;
            visible.push((key, server));
        }
    }
    for server in &snapshot.discovered {
        let key = local_server_key(&server.host, server.port);
        if visible.iter().any(|(seen, _)| *seen == key) {
            continue;
        }
        let mut server = server.clone();
        if let Some(configured) = first_configured.get(&key) {
            server.url = configured.clone();
        }
        visible.push((key, server));
    }
    let mut servers: Vec<Server> = visible.into_iter().map(|(_, server)| server).collect();
    servers.sort_by_key(|server| server.port);
    servers
}

/// `/proc/net/tcp`'s state column for a listening socket.
const PROC_TCP_LISTEN: &str = "0A";

/// Whether a `/proc/net/tcp` local address is one a `localhost` client
/// reaches: the wildcard or loopback address, in IPv4, IPv6, or IPv4-mapped
/// IPv6 form. Each 32-bit word of the hex address is little-endian.
fn proc_local_address(hex: &str) -> bool {
    if hex.len() == 8 {
        return hex == "00000000" || hex == "0100007F";
    }
    if hex.len() != 32 {
        return false;
    }
    if hex == "0".repeat(32) || hex == format!("{}01000000", "0".repeat(24)) {
        return true;
    }
    hex.starts_with(&format!("{}FFFF0000", "0".repeat(16))) && proc_local_address(&hex[24..])
}

/// `parseProcNetTcp`: each listening local socket's port and inode.
pub fn parse_proc_net_tcp(raw: &str) -> Vec<(u16, String)> {
    let mut listeners = Vec::new();
    for line in raw.split('\n').skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some((address, port_hex)) = fields.get(1).and_then(|local| local.split_once(':'))
        else {
            continue;
        };
        if fields.get(3) != Some(&PROC_TCP_LISTEN) || address.is_empty() || port_hex.is_empty() {
            continue;
        }
        if !proc_local_address(&address.to_uppercase()) {
            continue;
        }
        let Ok(port) = u32::from_str_radix(port_hex, 16) else {
            continue;
        };
        let Some(inode) = fields.get(9) else {
            continue;
        };
        if port == 0 || port >= 65_536 || inode.is_empty() {
            continue;
        }
        listeners.push((port as u16, (*inode).to_owned()));
    }
    listeners
}

/// Whether a `/proc/net/tcp` table is the one this port knows how to read.
pub fn is_proc_net_tcp(table: &str) -> bool {
    let header = table.split('\n').next().unwrap_or_default();
    let fields: Vec<&str> = header.split_whitespace().collect();
    fields.len() >= 4
        && fields[0] == "sl"
        && fields[1] == "local_address"
        && (fields[2] == "rem_address" || fields[2] == "remote_address")
        && fields[3] == "st"
}

/// `scanProcListeners`'s per-port rules: the first socket on a port wins, but
/// a port two processes listen on is unowned, because another app's listener
/// could hide behind an owned one.
pub fn servers_from_proc(
    listeners: &[(u16, String)],
    socket_owners: &HashMap<String, (u32, Option<String>)>,
    server_owners: &HashMap<u32, Owner>,
) -> Vec<Server> {
    let mut seen: Vec<(u16, Server)> = Vec::new();
    for (port, inode) in listeners {
        let socket_owner = socket_owners.get(inode);
        let owner = socket_owner.and_then(|(pid, _)| server_owners.get(pid));
        let existing = seen.iter().position(|(seen, _)| seen == port);
        if let Some(index) = existing {
            let holds_pid = seen[index].1.pid.is_some();
            if holds_pid || socket_owner.is_none() {
                if owner.is_none() {
                    seen[index].1.owner = Owner::default();
                }
                continue;
            }
        }
        let server = Server::listener(
            *port,
            socket_owner.map(|(pid, _)| *pid),
            socket_owner.and_then(|(_, name)| name.clone()),
            if existing.is_some() {
                Owner::default()
            } else {
                owner.cloned().unwrap_or_default()
            },
        );
        match existing {
            Some(index) => seen[index] = (*port, server),
            None => seen.push((*port, server)),
        }
    }
    let mut servers: Vec<Server> = seen.into_iter().map(|(_, server)| server).collect();
    servers.sort_by_key(|server| server.port);
    servers
}

/// `parsePortFromLsofName`: the port of a loopback or wildcard bind address.
fn port_from_lsof_name(name: &str) -> Option<u16> {
    let trimmed = name.split(' ').next().unwrap_or_default().trim();
    let (host, port) = trimmed.rsplit_once(':')?;
    if !is_local_lsof_host(host) {
        return None;
    }
    let port: u32 = port.parse().ok()?;
    (port > 0 && port < 65_536).then_some(port as u16)
}

/// `parseLsofOutput` of `lsof -iTCP -sTCP:LISTEN -P -n -F pcn`.
pub fn parse_lsof_output(raw: &str, owners: &HashMap<u32, Owner>) -> Vec<Server> {
    let mut seen: Vec<(u16, Server)> = Vec::new();
    let mut pid: Option<u32> = None;
    let mut process_name: Option<String> = None;
    for line in raw.split('\n') {
        let Some(tag) = line.chars().next() else {
            continue;
        };
        let value = &line[tag.len_utf8()..];
        match tag {
            'p' => {
                pid = value.parse::<u32>().ok().filter(|parsed| *parsed > 0);
                process_name = None;
            }
            'c' => {
                process_name = Some(value.trim().to_owned()).filter(|name| !name.is_empty());
            }
            'n' => {
                let Some(port) = port_from_lsof_name(value) else {
                    continue;
                };
                let owner = pid.and_then(|pid| owners.get(&pid));
                if let Some(index) = seen.iter().position(|(seen, _)| *seen == port) {
                    if owner.is_none() {
                        seen[index].1.owner = Owner::default();
                    }
                    continue;
                }
                seen.push((
                    port,
                    Server::listener(
                        port,
                        pid,
                        process_name.clone(),
                        owner.cloned().unwrap_or_default(),
                    ),
                ));
            }
            _ => {}
        }
    }
    let mut servers: Vec<Server> = seen.into_iter().map(|(_, server)| server).collect();
    servers.sort_by_key(|server| server.port);
    servers
}

/// `lsofProcessIds`: the processes holding a loopback or wildcard listener.
pub fn lsof_process_ids(raw: &str) -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();
    let mut pid: Option<u32> = None;
    for line in raw.split('\n') {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse::<u32>().ok().filter(|parsed| *parsed > 0);
        } else if let Some(value) = line.strip_prefix('n')
            && let Some(pid) = pid
            && port_from_lsof_name(value).is_some()
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    pids
}

/// One `ps -A -o pid=,ppid=,pgid=` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
}

pub fn parse_process_table(raw: &str) -> HashMap<u32, ProcessRow> {
    let mut rows = HashMap::new();
    for line in raw.split('\n') {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let parsed: Option<Vec<u32>> = fields[..3].iter().map(|field| field.parse().ok()).collect();
        if let Some(values) = parsed {
            rows.insert(
                values[0],
                ProcessRow {
                    pid: values[0],
                    ppid: values[1],
                    pgid: values[2],
                },
            );
        }
    }
    rows
}

/// `isServerSpawnedChild`: a direct child of this server or its process
/// launcher, which is how an agent CLI and a terminal shell are started.
fn is_server_spawned_child(parent: u32, server_pid: u32, launcher_pid: Option<u32>) -> bool {
    parent == server_pid || launcher_pid == Some(parent)
}

/// `stoppableProcessGroup`: the group a stop may signal. Shells with job
/// control and agent tool shells give every job its own group, so the group is
/// the job. `None` when the group also holds this server, a direct child of
/// it or of its process launcher, or one of its own ancestors.
pub fn stoppable_process_group(
    table: &HashMap<u32, ProcessRow>,
    pid: u32,
    server_pid: u32,
    launcher_pid: Option<u32>,
) -> Option<u32> {
    let group = table.get(&pid)?.pgid;
    if group <= 1 {
        return None;
    }
    let mut guarded = vec![server_pid];
    if let Some(launcher) = launcher_pid {
        guarded.push(launcher);
    }
    let mut parent = table.get(&server_pid).map(|row| row.ppid);
    while let Some(current) = parent {
        if current <= 1 || guarded.contains(&current) {
            break;
        }
        guarded.push(current);
        parent = table.get(&current).map(|row| row.ppid);
    }
    for row in table.values() {
        if row.pgid == group
            && (guarded.contains(&row.pid)
                || is_server_spawned_child(row.ppid, server_pid, launcher_pid))
        {
            return None;
        }
    }
    Some(group)
}

/// `AGENT_THREAD_ENV`. An agent launches with this set to its thread, and
/// every job it starts inherits it, so a dev server stays attributed after
/// its launching shell exits.
pub const AGENT_THREAD_ENV: &str = "T3CODE_THREAD_ID";

/// Reads `/proc/<pid>/environ`, whose entries are NUL-separated.
pub fn agent_thread_from_environ(raw: &str) -> Option<String> {
    let prefix = format!("{AGENT_THREAD_ENV}=");
    let value = raw
        .split('\0')
        .find(|entry| entry.starts_with(&prefix))?
        .get(prefix.len()..)?
        .trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// A browser an agent's tool drives listens only for DevTools, which is not a
/// page to preview.
pub fn is_devtools_command(cmdline: &str) -> bool {
    cmdline
        .split(['\0', ' ', '\t', '\n', '\r'])
        .any(|argument| argument.starts_with("--remote-debugging-port="))
}

/// Reads the parent pid from `/proc/<pid>/stat`, whose command field can hold
/// spaces and parentheses.
pub fn parse_proc_stat_parent(raw: &str) -> Option<u32> {
    let after_command = &raw[raw.rfind(')').map_or(0, |index| index + 1)..];
    after_command.trim().split(' ').nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owners(entries: &[(u32, Owner)]) -> HashMap<u32, Owner> {
        entries.iter().cloned().collect()
    }

    fn terminal(thread: &str, id: &str) -> Owner {
        Owner {
            terminal: Some(TerminalOwner {
                thread_id: thread.to_owned(),
                terminal_id: id.to_owned(),
            }),
            agent: None,
        }
    }

    const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode";

    #[test]
    fn a_proc_table_lists_only_local_listening_sockets() {
        let table = format!(
            "{TCP_HEADER}\n\
             0: 0100007F:1F90 00000000:0000 0A 00:00 0 0 1000 0 54321 1\n\
             1: 0100007F:1F91 00000000:0000 01 00:00 0 0 1000 0 54322 1\n\
             2: 0A0A0A0A:1F92 00000000:0000 0A 00:00 0 0 1000 0 54323 1\n\
             3: 00000000:1F93 00000000:0000 0A 00:00 0 0 1000 0 54324 1\n"
        );
        assert!(is_proc_net_tcp(&table));
        let listeners = parse_proc_net_tcp(&table);
        assert_eq!(
            listeners,
            vec![(8080, "54321".to_owned()), (8083, "54324".to_owned())]
        );
    }

    #[test]
    fn an_ipv6_wildcard_and_a_mapped_loopback_count_as_local() {
        let table = format!(
            "{TCP_HEADER}\n\
             0: 00000000000000000000000000000000:14E9 00000000000000000000000000000000:0000 0A 00:00 0 0 1 0 90 1\n\
             1: 0000000000000000FFFF00000100007F:14EA 00000000000000000000000000000000:0000 0A 00:00 0 0 1 0 91 1\n\
             2: 0000000000000000000000000100000F:14EB 00000000000000000000000000000000:0000 0A 00:00 0 0 1 0 92 1\n"
        );
        let ports: Vec<u16> = parse_proc_net_tcp(&table)
            .into_iter()
            .map(|(port, _)| port)
            .collect();
        assert_eq!(ports, vec![5353, 5354]);
    }

    #[test]
    fn a_foreign_table_header_is_refused() {
        assert!(!is_proc_net_tcp("something else\n0: x"));
        assert!(is_proc_net_tcp(
            " sl local_address remote_address st tx_queue"
        ));
    }

    #[test]
    fn a_port_two_processes_listen_on_is_unowned() {
        let socket_owners: HashMap<String, (u32, Option<String>)> = [
            ("1".to_owned(), (10, Some("node".to_owned()))),
            ("2".to_owned(), (20, None)),
        ]
        .into_iter()
        .collect();
        let servers = servers_from_proc(
            &[(3000, "1".to_owned()), (3000, "2".to_owned())],
            &socket_owners,
            &owners(&[(10, terminal("thread-a", "term-1"))]),
        );
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].owner, Owner::default());
        assert_eq!(servers[0].pid, Some(10));
    }

    #[test]
    fn an_owned_listener_keeps_its_owner_and_process_name() {
        let socket_owners: HashMap<String, (u32, Option<String>)> =
            [("7".to_owned(), (42, Some("vite".to_owned())))]
                .into_iter()
                .collect();
        let servers = servers_from_proc(
            &[(5173, "7".to_owned())],
            &socket_owners,
            &owners(&[(42, terminal("thread-a", "term-1"))]),
        );
        assert_eq!(servers[0].process_name.as_deref(), Some("vite"));
        assert_eq!(servers[0].url, "http://localhost:5173");
        assert!(servers[0].is_owned());
    }

    #[test]
    fn lsof_output_lists_loopback_and_wildcard_binds_only() {
        let raw = "p100\ncnode\nn127.0.0.1:3000\nn192.168.1.5:9000\np200\ncpython\nn*:8000\n";
        let servers = parse_lsof_output(raw, &owners(&[(200, terminal("thread-a", "term-1"))]));
        let ports: Vec<u16> = servers.iter().map(|server| server.port).collect();
        assert_eq!(ports, vec![3000, 8000]);
        assert_eq!(servers[1].process_name.as_deref(), Some("python"));
        assert!(servers[1].is_owned());
        assert!(!servers[0].is_owned());
        assert_eq!(lsof_process_ids(raw), vec![100, 200]);
    }

    #[test]
    fn a_group_holding_this_server_is_not_stoppable() {
        let table = parse_process_table("1 0 1\n10 1 10\n11 10 10\n20 1 20\n21 20 20\n");
        // 20's group holds only 20 and 21, neither this server nor its child.
        assert_eq!(stoppable_process_group(&table, 21, 10, None), Some(20));
        // 10 is this server, so its own group is guarded.
        assert_eq!(stoppable_process_group(&table, 11, 10, None), None);
        // A group with a direct child of the launcher is guarded too.
        assert_eq!(stoppable_process_group(&table, 21, 10, Some(20)), None);
        // An ancestor of this server is guarded.
        let ancestors = parse_process_table("1 0 1\n5 1 7\n7 5 7\n10 7 7\n");
        assert_eq!(stoppable_process_group(&ancestors, 7, 10, None), None);
    }

    #[test]
    fn a_process_that_exited_has_no_group_to_stop() {
        let table = parse_process_table("1 0 1\n10 1 10\n");
        assert_eq!(stoppable_process_group(&table, 99, 10, None), None);
        // init's group is never signalled.
        assert_eq!(stoppable_process_group(&table, 1, 10, None), None);
    }

    #[test]
    fn configured_urls_are_bounded_deduplicated_and_loopback_only() {
        let urls = vec![
            "http://localhost:5173".to_owned(),
            "http://localhost:5173/".to_owned(),
            "http://example.com".to_owned(),
            "ws://localhost:5173".to_owned(),
            "http://0.0.0.0:3000/app".to_owned(),
            "not a url".to_owned(),
        ];
        assert_eq!(
            normalize_configured_urls(&urls),
            vec![
                "http://localhost:5173/".to_owned(),
                "http://localhost:3000/app".to_owned()
            ]
        );
        let many: Vec<String> = (0..40)
            .map(|n| format!("http://localhost:{n}00/"))
            .collect();
        assert_eq!(normalize_configured_urls(&many).len(), 32);
    }

    #[test]
    fn a_probed_configured_url_wins_over_the_bare_listener() {
        let listener = Server::listener(5173, Some(10), None, terminal("thread-a", "term-1"));
        let snapshot = Snapshot {
            discovered: vec![listener.clone()],
            configured: vec![(
                "http://localhost:5173/app".to_owned(),
                Server {
                    url: "http://localhost:5173/app".to_owned(),
                    ..listener.clone()
                },
            )],
        };
        let projected = project(&snapshot, &["http://localhost:5173/app".to_owned()]);
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].url, "http://localhost:5173/app");
    }

    #[test]
    fn an_owned_listener_whose_probe_failed_still_opens_at_the_configured_url() {
        let listener = Server::listener(5173, Some(10), None, terminal("thread-a", "term-1"));
        let snapshot = Snapshot {
            discovered: vec![listener],
            configured: Vec::new(),
        };
        let projected = project(&snapshot, &["http://localhost:5173/app".to_owned()]);
        assert_eq!(projected[0].url, "http://localhost:5173/app");
    }

    #[test]
    fn servers_are_listed_by_port() {
        let snapshot = Snapshot {
            discovered: vec![
                Server::listener(9000, None, None, terminal("t", "a")),
                Server::listener(3000, None, None, terminal("t", "b")),
            ],
            configured: Vec::new(),
        };
        let ports: Vec<u16> = project(&snapshot, &[])
            .iter()
            .map(|server| server.port)
            .collect();
        assert_eq!(ports, vec![3000, 9000]);
    }

    #[test]
    fn a_configured_only_server_leaves_the_agent_key_out() {
        let bare = Server {
            host: "localhost".to_owned(),
            port: 4321,
            url: "http://localhost:4321/".to_owned(),
            process_name: None,
            pid: None,
            owner: Owner::default(),
            agent_key: false,
        };
        let encoded = bare.to_json();
        assert!(encoded.get("agent").is_none());
        assert_eq!(encoded["terminal"], Value::Null);
        assert_eq!(encoded["pid"], Value::Null);
    }

    #[test]
    fn an_agent_thread_is_read_from_the_environment_block() {
        let environ = "PATH=/usr/bin\0T3CODE_THREAD_ID=thread-7\0HOME=/root\0";
        assert_eq!(
            agent_thread_from_environ(environ).as_deref(),
            Some("thread-7")
        );
        assert!(agent_thread_from_environ("PATH=/usr/bin\0").is_none());
        assert!(agent_thread_from_environ("T3CODE_THREAD_ID=\0").is_none());
    }

    #[test]
    fn a_devtools_browser_is_not_a_preview_server() {
        assert!(is_devtools_command(
            "/usr/bin/chrome\0--remote-debugging-port=9222\0"
        ));
        assert!(!is_devtools_command("/usr/bin/node\0server.js\0"));
    }

    #[test]
    fn the_parent_pid_survives_a_command_name_with_spaces() {
        let stat = "123 (my program (x)) S 456 123 0 0 -1 4194304 0";
        assert_eq!(parse_proc_stat_parent(stat), Some(456));
    }
}
