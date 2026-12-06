//! Local dev-server discovery and `preview.stopLocalServer`, from the original
//! `apps/server/src/preview/PortScanner.ts`.
//!
//! A scan reads this host's listening ports, attributes each to the terminal
//! or the agent whose process holds it, probes each configured preview URL
//! once, and reports the union. A subscription polls every three seconds while
//! any subscriber is open and sends a list only when it changed.

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::listeners::{
    self, Owner, ProcessRow, Server, Snapshot, TerminalOwner, agent_thread_from_environ,
    is_devtools_command, local_server_key, normalize_configured_urls, parse_proc_stat_parent,
    stoppable_process_group, web_probe_cache_key,
};
use super::probe;
use super::sessions::now_iso;

/// `POLL_INTERVAL`.
const POLL: Duration = Duration::from_secs(3);
/// `WEB_PROBE_CACHE_TTL_MS`.
const PROBE_TTL: Duration = Duration::from_secs(15);
/// `PROC_FD_WALK_LIMIT`.
const FD_WALK_LIMIT: usize = 50_000;
/// `SOCKET_OWNER_ATTEMPTS`.
const OWNER_ATTEMPTS: u32 = 3;
/// `STOP_GRACE_MS`.
const STOP_GRACE: Duration = Duration::from_millis(3_000);
/// `STOP_POLL_INTERVAL`.
const STOP_POLL: Duration = Duration::from_millis(250);
/// `PS_TIMEOUT_MS`.
const PS_TIMEOUT: Duration = Duration::from_millis(5_000);
/// `LSOF_TIMEOUT_MS`.
const LSOF_TIMEOUT: Duration = Duration::from_millis(5_000);
/// `PORT_DISCOVERY_ENV`: `0` turns listener discovery off; configured preview
/// URLs are still probed.
const PORT_DISCOVERY_ENV: &str = "T3CODE_PORT_DISCOVERY";

/// `PreviewStopLocalServerError`.
pub fn stop_error(reason: &str, cause: Option<String>) -> Value {
    let mut error = json!({"_tag": "PreviewStopLocalServerError", "reason": reason});
    if let Some(cause) = cause {
        error["cause"] = json!(cause);
    }
    error
}

struct Subscription {
    configured_urls: Vec<String>,
    last: Vec<Server>,
    send: mpsc::UnboundedSender<Value>,
}

/// Each listening pid's agent thread, or `None` without one. A process keeps
/// its launch environment, so a pid is read once while it listens.
#[derive(Clone)]
struct AgentListener {
    thread_id: String,
    /// An agent CLI carries the thread too, but its own ports are not servers
    /// it started.
    is_agent_cli: bool,
}

#[derive(Default)]
struct Caches {
    /// Configured-URL probe results by cache key: the pid that answered, the
    /// verdict, and when it goes stale.
    probes: HashMap<String, (Option<u32>, bool, Instant)>,
    /// Each listening socket's inode and the process holding it.
    socket_owners: HashMap<String, (u32, Option<String>)>,
    /// How many walks failed to find an inode's holder.
    socket_misses: HashMap<String, u32>,
    agent_threads: HashMap<u32, Option<AgentListener>>,
    lsof_missing: bool,
}

#[derive(Default)]
struct State {
    subscriptions: Vec<(u64, Subscription)>,
    terminals: Vec<(String, TerminalOwner, Vec<u32>)>,
    retained: usize,
}

/// What the scan needs from the host, so a test can pin it.
pub struct DiscoveryOptions {
    /// This server's own pid, which a stop never signals.
    pub server_pid: u32,
    /// The Linux process launcher's pid, whose direct children are agent CLIs
    /// and terminal shells. `None` when no launcher runs.
    pub launcher_pid: Option<u32>,
    /// Off, a scan reads no listening ports and only probes configured URLs.
    pub listener_discovery: bool,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            server_pid: std::process::id(),
            launcher_pid: None,
            listener_discovery: std::env::var(PORT_DISCOVERY_ENV).as_deref() != Ok("0"),
        }
    }
}

pub struct Discovery {
    options: DiscoveryOptions,
    state: Mutex<State>,
    caches: Mutex<Caches>,
    /// One scan at a time, as the original's single-permit semaphore does.
    scanning: tokio::sync::Mutex<()>,
    running_agents: AtomicU64,
    /// An agent that exited, or a cleared cache with a marked listener, owes
    /// one listener read: the servers it left may still run. So does startup,
    /// for agents that ran before a restart.
    agent_scan_pending: AtomicBool,
    next_subscription: AtomicU64,
    polling: AtomicBool,
}

/// Removes a subscription and releases its retention when its stream ends.
struct Guard {
    discovery: Arc<Discovery>,
    id: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = self.discovery.locked();
        state.subscriptions.retain(|(id, _)| *id != self.id);
        state.retained = state.retained.saturating_sub(1);
        let idle = state.retained == 0;
        drop(state);
        if idle {
            self.discovery.forget_scanned_pids();
        }
    }
}

impl Default for Discovery {
    fn default() -> Self {
        Self::new(DiscoveryOptions::default())
    }
}

impl Discovery {
    pub fn new(options: DiscoveryOptions) -> Self {
        Self {
            options,
            state: Mutex::default(),
            caches: Mutex::default(),
            scanning: tokio::sync::Mutex::new(()),
            running_agents: AtomicU64::new(0),
            agent_scan_pending: AtomicBool::new(true),
            next_subscription: AtomicU64::new(0),
            polling: AtomicBool::new(false),
        }
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cached(&self) -> std::sync::MutexGuard<'_, Caches> {
        self.caches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers the processes a terminal is running, so a dev server started
    /// in it is attributed to that terminal's thread. An empty list clears the
    /// registration, as the original's `registerTerminalProcesses` does.
    pub fn register_terminal_processes(
        &self,
        thread_id: &str,
        terminal_id: &str,
        process_ids: &[u32],
    ) {
        let owner = TerminalOwner {
            thread_id: thread_id.to_owned(),
            terminal_id: terminal_id.to_owned(),
        };
        let key = format!("{thread_id}\0{terminal_id}");
        let mut pids: Vec<u32> = Vec::new();
        for pid in process_ids.iter().filter(|pid| **pid > 0) {
            if !pids.contains(pid) {
                pids.push(*pid);
            }
        }
        let mut state = self.locked();
        state.terminals.retain(|(seen, _, _)| *seen != key);
        if !pids.is_empty() {
            state.terminals.push((key, owner, pids));
        }
    }

    pub fn unregister_terminal(&self, thread_id: &str, terminal_id: &str) {
        let key = format!("{thread_id}\0{terminal_id}");
        self.locked().terminals.retain(|(seen, _, _)| *seen != key);
    }

    /// Counts a running agent until the returned guard drops. While one runs,
    /// any listener may be a server it started.
    pub fn track_agent(self: &Arc<Self>) -> AgentTracker {
        self.running_agents.fetch_add(1, Ordering::SeqCst);
        AgentTracker {
            discovery: Arc::clone(self),
        }
    }

    /// Unscanned pids can be reused, so a cleared cache forgets who held each
    /// socket and whether a listener belonged to an agent.
    fn forget_scanned_pids(&self) {
        let mut caches = self.cached();
        caches.socket_owners.clear();
        caches.socket_misses.clear();
        let threads = std::mem::take(&mut caches.agent_threads);
        if threads.values().any(Option::is_some) {
            self.agent_scan_pending.store(true, Ordering::SeqCst);
        }
    }

    /// `subscribeDiscoveredLocalServers`: the current list, then a new list
    /// whenever it changes, until the subscriber goes away.
    pub async fn subscribe(
        discovery: &Arc<Self>,
        configured_urls: Vec<String>,
    ) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let normalized = normalize_configured_urls(&configured_urls);
        discovery.locked().retained += 1;
        let initial = discovery.scan(&normalized).await;
        let id = discovery.next_subscription.fetch_add(1, Ordering::SeqCst);
        let (send, mut queued) = mpsc::unbounded_channel();
        discovery.locked().subscriptions.push((
            id,
            Subscription {
                configured_urls: normalized,
                last: initial.clone(),
                send,
            },
        ));
        discovery.start_polling();
        let guard = Guard {
            discovery: Arc::clone(discovery),
            id,
        };
        let (batches, receiver) = mpsc::channel(8);
        tokio::spawn(async move {
            // Holds the subscription until the subscriber's queue is dropped.
            let _guard = guard;
            loop {
                tokio::select! {
                    () = batches.closed() => return,
                    next = queued.recv() => match next {
                        Some(list) => {
                            if batches.send(vec![list]).await.is_err() {
                                return;
                            }
                        }
                        None => return,
                    },
                }
            }
        });
        (vec![list_json(&initial)], receiver)
    }

    /// One background poll per process, which does nothing while no
    /// subscriber is open.
    fn start_polling(self: &Arc<Self>) {
        if self.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        let discovery = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                discovery.poll().await;
            }
        });
    }

    /// `pollTick`: one scan for every subscriber, each told only when its own
    /// projection changed.
    async fn poll(&self) {
        let configured_urls = {
            let state = self.locked();
            if state.retained == 0 {
                return;
            }
            let mut union: Vec<String> = Vec::new();
            for (_, subscription) in &state.subscriptions {
                for url in &subscription.configured_urls {
                    if !union.contains(url) {
                        union.push(url.clone());
                    }
                }
            }
            union
        };
        let snapshot = self.scan_snapshot(&configured_urls).await;
        let mut state = self.locked();
        let mut dropped = Vec::new();
        for (id, subscription) in &mut state.subscriptions {
            let next = listeners::project(&snapshot, &subscription.configured_urls);
            if next == subscription.last {
                continue;
            }
            subscription.last = next.clone();
            if subscription.send.send(list_json(&next)).is_err() {
                dropped.push(*id);
            }
        }
        state.subscriptions.retain(|(id, _)| !dropped.contains(id));
    }

    /// `scan`: this host's listening servers as one caller's configured URLs
    /// see them.
    pub async fn scan(&self, configured_urls: &[String]) -> Vec<Server> {
        let normalized = normalize_configured_urls(configured_urls);
        let snapshot = self.scan_snapshot(&normalized).await;
        listeners::project(&snapshot, &normalized)
    }

    async fn scan_snapshot(&self, configured_urls: &[String]) -> Snapshot {
        let _scanning = self.scanning.lock().await;
        if !self.options.listener_discovery {
            return self.probe_web_servers(Vec::new(), configured_urls).await;
        }
        let terminal_owners = self.terminal_owners();
        // A server an agent started can outlive the agent, so listeners are
        // read while the last scan still found one.
        let agents_possible = self.running_agents.load(Ordering::SeqCst) > 0
            || self.agent_scan_pending.load(Ordering::SeqCst)
            || self.cached().agent_threads.values().any(Option::is_some);
        if terminal_owners.is_empty() && configured_urls.is_empty() && !agents_possible {
            return Snapshot {
                discovered: Vec::new(),
                configured: Vec::new(),
            };
        }
        if let Some(from_proc) = self
            .scan_proc_listeners(&terminal_owners, agents_possible)
            .await
        {
            return self.probe_web_servers(from_proc, configured_urls).await;
        }
        if self.cached().lsof_missing {
            return self.probe_web_servers(Vec::new(), configured_urls).await;
        }
        match self.scan_lsof(&terminal_owners, agents_possible).await {
            Some(servers) => self.probe_web_servers(servers, configured_urls).await,
            // A missing lsof makes the bounded, partial /proc walk the only
            // discovery left.
            None => {
                let without_lsof = if self.cached().lsof_missing {
                    self.scan_proc_listeners(&terminal_owners, agents_possible)
                        .await
                } else {
                    None
                };
                self.probe_web_servers(without_lsof.unwrap_or_default(), configured_urls)
                    .await
            }
        }
    }

    fn terminal_owners(&self) -> HashMap<u32, Owner> {
        let mut owners = HashMap::new();
        for (_, owner, pids) in &self.locked().terminals {
            for pid in pids {
                owners.insert(
                    *pid,
                    Owner {
                        terminal: Some(owner.clone()),
                        agent: None,
                    },
                );
            }
        }
        owners
    }

    /// `scanProcListeners`. `None` when a table or an owner walk could hide a
    /// listener, so the caller falls back to `lsof`.
    async fn scan_proc_listeners(
        &self,
        terminal_owners: &HashMap<u32, Owner>,
        agents_possible: bool,
    ) -> Option<Vec<Server>> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let mut readable = Vec::new();
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            match fs::read_to_string(path) {
                Ok(table) => readable.push(table),
                // Kernels without IPv6 omit tcp6; a denied table could hide a
                // listener on a shared port.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        if readable.is_empty()
            || !readable
                .iter()
                .all(|table| listeners::is_proc_net_tcp(table))
        {
            return None;
        }
        let found: Vec<(u16, String)> = readable
            .iter()
            .flat_map(|table| listeners::parse_proc_net_tcp(table))
            .collect();
        let inodes: Vec<String> = found.iter().map(|(_, inode)| inode.clone()).collect();
        let (known, unseen) = {
            let caches = self.cached();
            let known = caches.socket_owners.clone();
            let unseen: Vec<String> = inodes
                .iter()
                .filter(|inode| {
                    !known.contains_key(*inode)
                        && caches.socket_misses.get(*inode).copied().unwrap_or(0) < OWNER_ATTEMPTS
                })
                .cloned()
                .collect();
            (known, unseen)
        };
        let walked = if unseen.is_empty() {
            Some(HashMap::new())
        } else {
            find_socket_owners(&unseen, self.cached().lsof_missing)
        };
        let walked = walked?;
        let owners = {
            let mut caches = self.cached();
            let mut owners: HashMap<String, (u32, Option<String>)> = known;
            owners.extend(walked.clone());
            owners.retain(|inode, _| inodes.contains(inode));
            caches
                .socket_misses
                .retain(|inode, _| inodes.contains(inode));
            for inode in &unseen {
                if !walked.contains_key(inode) {
                    *caches.socket_misses.entry(inode.clone()).or_insert(0) += 1;
                }
            }
            caches.socket_owners = owners.clone();
            owners
        };
        let mut pids: Vec<u32> = Vec::new();
        for (pid, _) in owners.values() {
            if !pids.contains(pid) {
                pids.push(*pid);
            }
        }
        let server_owners = self
            .resolve_owners(terminal_owners, &pids, agents_possible)
            .await;
        Some(listeners::servers_from_proc(
            &found,
            &owners,
            &server_owners,
        ))
    }

    /// `lsof -iTCP -sTCP:LISTEN -P -n -F pcn`, the fallback where `/proc` has
    /// no socket tables. `None` when `lsof` could not run.
    async fn scan_lsof(
        &self,
        terminal_owners: &HashMap<u32, Owner>,
        agents_possible: bool,
    ) -> Option<Vec<Server>> {
        let output = run(
            "lsof",
            &["-iTCP", "-sTCP:LISTEN", "-P", "-n", "-F", "pcn"],
            LSOF_TIMEOUT,
        )
        .await;
        let stdout = match output {
            Ok(stdout) => stdout,
            Err(RunError::NotFound) => {
                self.cached().lsof_missing = true;
                return None;
            }
            Err(_) => return None,
        };
        let pids = listeners::lsof_process_ids(&stdout);
        let owners = self
            .resolve_owners(terminal_owners, &pids, agents_possible)
            .await;
        Some(listeners::parse_lsof_output(&stdout, &owners))
    }

    /// `withAgentOwners`: a listener whose process carries an agent's thread
    /// belongs to that thread, unless the process is the agent CLI itself.
    async fn resolve_owners(
        &self,
        terminal_owners: &HashMap<u32, Owner>,
        pids: &[u32],
        agents_possible: bool,
    ) -> HashMap<u32, Owner> {
        if !agents_possible {
            return terminal_owners.clone();
        }
        // Runs only once a listener snapshot exists, so a failed read leaves
        // the scan pending.
        self.agent_scan_pending.store(false, Ordering::SeqCst);
        let unowned: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !terminal_owners.contains_key(pid))
            .collect();
        let threads = self.read_agent_threads(&unowned);
        let mut owners = terminal_owners.clone();
        for (pid, listener) in threads {
            if let Some(listener) = listener
                && !listener.is_agent_cli
            {
                owners.insert(
                    pid,
                    Owner {
                        terminal: None,
                        agent: Some(listener.thread_id),
                    },
                );
            }
        }
        owners
    }

    /// `readAgentThreads` on Linux: each unread pid's launch environment, kept
    /// for as long as that pid keeps listening.
    fn read_agent_threads(&self, pids: &[u32]) -> HashMap<u32, Option<AgentListener>> {
        let cached = self.cached().agent_threads.clone();
        let mut next = HashMap::new();
        for pid in pids {
            let listener = match cached.get(pid) {
                Some(listener) => listener.clone(),
                None => self.read_agent_listener(*pid),
            };
            next.insert(*pid, listener);
        }
        self.cached().agent_threads = next.clone();
        next
    }

    fn read_agent_listener(&self, pid: u32) -> Option<AgentListener> {
        let environ = fs::read_to_string(format!("/proc/{pid}/environ")).unwrap_or_default();
        let thread_id = agent_thread_from_environ(&environ)?;
        let cmdline = fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        if is_devtools_command(&cmdline) {
            return None;
        }
        let parent = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| parse_proc_stat_parent(&stat));
        Some(AgentListener {
            thread_id,
            is_agent_cli: parent.is_some_and(|parent| {
                parent == self.options.server_pid || self.options.launcher_pid == Some(parent)
            }),
        })
    }

    /// `probeWebServers`: each configured URL requested once, with a short
    /// cached verdict so a poll does not request it every three seconds.
    async fn probe_web_servers(
        &self,
        servers: Vec<Server>,
        configured_urls: &[String],
    ) -> Snapshot {
        let groups = web_probe_groups(&servers, configured_urls);
        let cached = self.cached().probes.clone();
        let now = Instant::now();
        let mut results = Vec::new();
        for (cache_key, url, server) in groups {
            let reusable = cached
                .get(&cache_key)
                .filter(|(pid, _, expires)| *pid == server.pid && *expires > now)
                .map(|(_, is_web, expires)| (*is_web, *expires));
            match reusable {
                Some((is_web, expires)) => results.push((cache_key, url, server, is_web, expires)),
                None => {
                    let is_web = probe::is_web(&url).await;
                    results.push((cache_key, url, server, is_web, Instant::now() + PROBE_TTL));
                }
            }
        }
        let completed = Instant::now();
        let mut next_cache: HashMap<String, (Option<u32>, bool, Instant)> = cached
            .into_iter()
            .filter(|(_, (_, _, expires))| *expires > completed)
            .collect();
        let mut configured = Vec::new();
        for (cache_key, url, server, is_web, expires) in results {
            next_cache.insert(cache_key.clone(), (server.pid, is_web, expires));
            if is_web {
                configured.push((
                    cache_key,
                    Server {
                        url,
                        ..server.clone()
                    },
                ));
            }
        }
        self.cached().probes = next_cache;
        Snapshot {
            discovered: servers.into_iter().filter(Server::is_owned).collect(),
            configured,
        }
    }

    /// `preview.stopLocalServer`: signals the listed server's own process
    /// group, never this server, an agent CLI, or a terminal shell.
    pub async fn stop_server(self: &Arc<Self>, pid: u32, port: u16) -> Result<(), Value> {
        if !cfg!(unix) {
            return Err(stop_error("unsupported", None));
        }
        // A socket can outlive its cached owner. Wait for any in-flight scan
        // before invalidating that owner, so the walk confirms who holds it
        // before a signal is sent.
        {
            let _scanning = self.scanning.lock().await;
            let mut caches = self.cached();
            caches.socket_owners.retain(|_, (owner, _)| *owner != pid);
            caches.agent_threads.remove(&pid);
        }
        self.agent_scan_pending.store(true, Ordering::SeqCst);
        // The pid comes from a client, so only a server this scan attributes
        // to a thread is signalled.
        let listed = self
            .scan(&[])
            .await
            .into_iter()
            .any(|server| server.pid == Some(pid) && server.port == port && server.is_owned());
        if !listed {
            return Err(stop_error("not-found", None));
        }
        let table = read_process_table().await?;
        // It exited after the scan, so there is nothing left to stop.
        if !table.contains_key(&pid) {
            return Ok(());
        }
        let Some(group) = stoppable_process_group(
            &table,
            pid,
            self.options.server_pid,
            self.options.launcher_pid,
        ) else {
            return Err(stop_error("shared-group", None));
        };
        if !signal_group(group, Signal::Term)? {
            // The whole group already exited.
            return Ok(());
        }
        // While one of the group's original members is still in it, the group
        // has not been reused, so SIGKILL goes only to the job that ignored
        // SIGTERM.
        let members: Vec<u32> = table
            .values()
            .filter(|row| row.pgid == group)
            .map(|row| row.pid)
            .collect();
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            tokio::time::sleep(STOP_POLL).await;
            let still_running = read_process_table().await.is_ok_and(|current| {
                members
                    .iter()
                    .any(|pid| current.get(pid).map(|row| row.pgid) == Some(group))
            });
            if !still_running {
                self.poll().await;
                return Ok(());
            }
        }
        signal_group(group, Signal::Kill)?;
        // Subscribers see the server leave now rather than on the next poll.
        self.poll().await;
        Ok(())
    }
}

/// Decrements the running-agent count once, as the original's returned
/// release function does.
pub struct AgentTracker {
    discovery: Arc<Discovery>,
}

impl Drop for AgentTracker {
    fn drop(&mut self) {
        self.discovery.running_agents.fetch_sub(1, Ordering::SeqCst);
        self.discovery
            .agent_scan_pending
            .store(true, Ordering::SeqCst);
    }
}

/// `DiscoveredLocalServerList`.
fn list_json(servers: &[Server]) -> Value {
    json!({
        "servers": servers.iter().map(Server::to_json).collect::<Vec<Value>>(),
        "scannedAt": now_iso(),
        "configuredUrlProbing": true,
    })
}

/// `makeWebProbeGroups`: one group per distinct configured resource, carrying
/// the listener on that host and port when the scan found one.
fn web_probe_groups(
    servers: &[Server],
    configured_urls: &[String],
) -> Vec<(String, String, Server)> {
    let mut groups = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in configured_urls {
        let Ok(url) = url::Url::parse(raw) else {
            continue;
        };
        let host = url.host_str().unwrap_or_default().to_owned();
        let Some(port) = url.port_or_known_default() else {
            continue;
        };
        let key = local_server_key(&host, port);
        let cache_key = web_probe_cache_key(raw);
        if seen.contains(&cache_key) {
            continue;
        }
        seen.push(cache_key.clone());
        let server = servers
            .iter()
            .find(|server| local_server_key(&server.host, server.port) == key)
            .cloned()
            .unwrap_or_else(|| Server {
                host,
                port,
                url: raw.clone(),
                process_name: None,
                pid: None,
                owner: Owner::default(),
                agent_key: false,
            });
        groups.push((cache_key, raw.clone(), server));
    }
    groups
}

/// `findSocketOwners`: which process holds each listening socket, by walking
/// every process's open file descriptors. `None` when the walk ran out of
/// budget with sockets unaccounted for, since another app's listener could
/// hide behind an owned one.
fn find_socket_owners(
    inodes: &[String],
    lsof_missing: bool,
) -> Option<HashMap<String, (u32, Option<String>)>> {
    let mut owners: HashMap<String, (u32, Option<String>)> = HashMap::new();
    let entries = fs::read_dir("/proc").ok()?;
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .collect();
    pids.sort_unstable();
    let mut budget = FD_WALK_LIMIT;
    for pid in pids {
        if owners.len() == inodes.len() || budget == 0 {
            break;
        }
        let descriptors: Vec<std::path::PathBuf> = fs::read_dir(format!("/proc/{pid}/fd"))
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        let walked = &descriptors[..descriptors.len().min(budget)];
        budget -= walked.len();
        let mut matched = Vec::new();
        for descriptor in walked {
            let Ok(target) = fs::read_link(descriptor) else {
                continue;
            };
            let Some(inode) = target
                .to_str()
                .and_then(|link| link.strip_prefix("socket:["))
                .and_then(|rest| rest.strip_suffix(']'))
            else {
                continue;
            };
            if inodes.iter().any(|wanted| wanted == inode) && !owners.contains_key(inode) {
                matched.push(inode.to_owned());
            }
        }
        if matched.is_empty() {
            continue;
        }
        let name = fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        for inode in matched {
            owners.insert(inode, (pid, name.clone()));
        }
    }
    if budget == 0 && owners.len() < inodes.len() && !lsof_missing {
        return None;
    }
    Some(owners)
}

enum RunError {
    NotFound,
    Failed,
}

/// Runs a host tool with a deadline and no shell.
async fn run(command: &str, args: &[&str], timeout: Duration) -> Result<String, RunError> {
    let mut child = tokio::process::Command::new(command);
    child
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = match tokio::time::timeout(timeout, child.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(RunError::NotFound);
        }
        _ => return Err(RunError::Failed),
    };
    if !output.status.success() {
        return Err(RunError::Failed);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fails when `ps` does, so an empty table never reads as every process
/// having exited.
async fn read_process_table() -> Result<HashMap<u32, ProcessRow>, Value> {
    match run("ps", &["-A", "-o", "pid=,ppid=,pgid="], PS_TIMEOUT).await {
        Ok(stdout) => Ok(listeners::parse_process_table(&stdout)),
        Err(_) => Err(stop_error(
            "signal-failed",
            Some("ps could not read the process table.".to_owned()),
        )),
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

/// `signalProcessGroup`. `false` when the whole group already exited.
#[cfg(unix)]
fn signal_group(group: u32, signal: Signal) -> Result<bool, Value> {
    let Some(pid) = rustix::process::Pid::from_raw(group as i32) else {
        return Err(stop_error(
            "signal-failed",
            Some("The process group is not a signalable id.".to_owned()),
        ));
    };
    let signal = match signal {
        Signal::Term => rustix::process::Signal::TERM,
        Signal::Kill => rustix::process::Signal::KILL,
    };
    match rustix::process::kill_process_group(pid, signal) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::SRCH) => Ok(false),
        Err(error) => Err(stop_error("signal-failed", Some(error.to_string()))),
    }
}

#[cfg(not(unix))]
fn signal_group(_group: u32, _signal: Signal) -> Result<bool, Value> {
    Err(stop_error("unsupported", None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_url_without_a_listener_probes_a_bare_server() {
        let groups = web_probe_groups(
            &[],
            &[
                "http://localhost:5173/".to_owned(),
                "http://localhost:5173/#top".to_owned(),
            ],
        );
        // The fragment is not part of the resource, so both URLs are one probe.
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].2.pid, None);
        assert!(!groups[0].2.agent_key);
    }

    #[test]
    fn a_configured_url_reuses_the_listener_found_on_its_port() {
        let listener = Server {
            host: "127.0.0.1".to_owned(),
            port: 5173,
            url: "http://localhost:5173".to_owned(),
            process_name: Some("vite".to_owned()),
            pid: Some(99),
            owner: Owner::default(),
            agent_key: true,
        };
        let groups = web_probe_groups(&[listener], &["http://localhost:5173/app".to_owned()]);
        assert_eq!(groups[0].2.pid, Some(99));
        assert_eq!(groups[0].2.process_name.as_deref(), Some("vite"));
    }

    #[test]
    fn a_stop_error_carries_only_the_fields_the_contract_names() {
        assert_eq!(
            stop_error("not-found", None),
            json!({"_tag": "PreviewStopLocalServerError", "reason": "not-found"})
        );
    }
}
