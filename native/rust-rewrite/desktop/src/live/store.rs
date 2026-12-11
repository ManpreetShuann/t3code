//! The GPUI entity that owns the live connection.
//!
//! One supervisor task connects (starting the local server first in
//! spawn-local mode), runs the shell stream into `ShellModel`, and on any end
//! of the connection waits out `reconnect_delay` and connects again, so a
//! restarted server comes back without the window being reopened. The thread
//! stream for the selected thread runs in its own task, and dropping that
//! task interrupts the stream on the server. Every model change calls
//! `cx.notify()`, which repaints whatever observes this entity.
//!
//! The logic that decides what the models contain lives in `shell.rs` and
//! `thread.rs` and is tested headless against a real server; this file is the
//! thin GPUI glue around it.

use std::sync::{Arc, Mutex};

use gpui::{AsyncApp, Context, Task, WeakEntity};
use serde_json::Value;

use crate::rpc::{Client, Endpoint, RpcError, StreamEvent};

use super::{
    Actions, SHELL_STREAM, THREAD_STREAM,
    commands::{DEFAULT_THREAD_TITLE, ThreadAction},
    config::ConfigStore,
    connect::{ConnectError, Connected, DEVICE_LABEL, connect, parse_pairing_link},
    local_server::{LocalServer, LocalServerSpec},
    reconnect_delay,
    shell::{ShellModel, ShellUpdate},
    shell_payload,
    thread::{ThreadModel, ThreadUpdate},
    thread_payload,
};

#[derive(Clone)]
pub(crate) enum Mode {
    /// Talk to a server somebody else runs.
    Remote(Endpoint),
    /// Start `t3-native-server` as a child of this process.
    Spawn(LocalServerSpec),
}

#[derive(Clone)]
pub(crate) struct LaunchPlan {
    pub(crate) mode: Mode,
    pub(crate) config: ConfigStore,
    /// A pairing code supplied on the command line; used once, then the saved
    /// bearer takes over.
    pub(crate) pairing_code: Option<String>,
}

/// What the command line asked for.
#[derive(Default)]
pub(crate) struct LaunchRequest {
    pub(crate) address: Option<std::net::SocketAddr>,
    pub(crate) server_url: Option<String>,
    pub(crate) pairing_link: Option<String>,
    pub(crate) spawn_binary: Option<std::path::PathBuf>,
    pub(crate) state_dir: Option<std::path::PathBuf>,
    pub(crate) workspace_dir: Option<std::path::PathBuf>,
}

pub(crate) const DEFAULT_ADDRESS: &str = "127.0.0.1:43831";

impl LaunchPlan {
    pub(crate) fn from_request(
        request: LaunchRequest,
        config: ConfigStore,
    ) -> Result<Self, String> {
        let link = match request.pairing_link.as_deref() {
            Some(text) => Some(parse_pairing_link(text).ok_or(
                "The pairing link must be the pairingUrl the server printed, or its code.",
            )?),
            None => None,
        };
        let address = request
            .address
            .unwrap_or_else(|| DEFAULT_ADDRESS.parse().expect("a literal address"));
        let pairing_code = link.as_ref().map(|link| link.code.clone());
        let mode = match request.spawn_binary {
            Some(binary) => Mode::Spawn(LocalServerSpec {
                binary,
                state_dir: request
                    .state_dir
                    .unwrap_or_else(|| config.directory().join("server-state")),
                workspace_root: match request.workspace_dir {
                    Some(dir) => dir,
                    None => std::env::current_dir().map_err(|error| error.to_string())?,
                },
                listen: address,
            }),
            None => {
                let named = request
                    .server_url
                    .or_else(|| link.and_then(|link| link.server_url));
                Mode::Remote(match named {
                    Some(url) => Endpoint::parse(&url).map_err(|error| error.message())?,
                    None => Endpoint::from_address(address),
                })
            }
        };
        Ok(Self {
            mode,
            config,
            pairing_code,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Status {
    Starting,
    NeedsPairing(String),
    Connected,
    Reconnecting { attempt: u32, reason: String },
}

type ServerSlot = Arc<Mutex<Option<LocalServer>>>;

#[derive(Default)]
struct Navigation {
    back: Vec<String>,
    forward: Vec<String>,
}

impl Navigation {
    fn push(stack: &mut Vec<String>, id: String) {
        if stack.last() != Some(&id) {
            stack.push(id);
            if stack.len() > 64 { stack.remove(0); }
        }
    }

    fn target(&self, forward: bool, shell: &ShellModel, current: Option<&str>) -> Option<usize> {
        let stack = if forward { &self.forward } else { &self.back };
        stack.iter().rposition(|id| {
            Some(id.as_str()) != current && available(shell, id)
        })
    }
}

fn available(shell: &ShellModel, id: &str) -> bool {
    shell.thread(id).is_some_and(|thread| {
        thread.archived_at.is_none() && shell.project(&thread.project_id)
            .is_some_and(|project| project.archived_at.is_none())
    })
}

pub(crate) struct LiveStore {
    plan: LaunchPlan,
    server: ServerSlot,
    pub(crate) status: Status,
    pub(crate) origin: String,
    pub(crate) shell: ShellModel,
    pub(crate) thread: Option<ThreadModel>,
    pub(crate) selected: Option<String>,
    history: Navigation,
    restore_selection: bool,
    /// The last command's failure, shown until the next one succeeds.
    pub(crate) notice: Option<String>,
    client: Option<Client>,
    supervisor: Option<Task<()>>,
    thread_task: Option<Task<()>>,
}

fn connect_blocking(plan: &LaunchPlan, server: &ServerSlot) -> Result<Connected, ConnectError> {
    let (endpoint, code) = match &plan.mode {
        Mode::Remote(endpoint) => (endpoint.clone(), plan.pairing_code.clone()),
        Mode::Spawn(spec) => {
            let mut slot = server.lock().expect("the server slot is never poisoned");
            if slot.is_none() {
                *slot = Some(LocalServer::spawn(spec).map_err(ConnectError::Unreachable)?);
            }
            let running = slot.as_ref().expect("filled above");
            (
                running.endpoint().clone(),
                plan.pairing_code
                    .clone()
                    .or_else(|| running.pairing_code().map(str::to_owned)),
            )
        }
    };
    connect(&plan.config, &endpoint, code.as_deref(), DEVICE_LABEL)
}

impl LiveStore {
    pub(crate) fn start(plan: LaunchPlan, server: ServerSlot, cx: &mut Context<Self>) -> Self {
        let origin = match &plan.mode {
            Mode::Remote(endpoint) => endpoint.origin().to_owned(),
            Mode::Spawn(spec) => format!("http://{}", spec.listen),
        };
        let mut store = Self {
            plan,
            server,
            status: Status::Starting,
            origin,
            shell: ShellModel::default(),
            thread: None,
            selected: None,
            history: Navigation::default(),
            restore_selection: true,
            notice: None,
            client: None,
            supervisor: None,
            thread_task: None,
        };
        store.restart(cx);
        store
    }

    pub(crate) fn new_server_slot() -> ServerSlot {
        Arc::new(Mutex::new(None))
    }

    pub(crate) fn local_workspace(&self) -> Option<&std::path::Path> {
        match &self.plan.mode {
            Mode::Spawn(spec) => Some(&spec.workspace_root),
            Mode::Remote(_) => None,
        }
    }

    pub(crate) fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    /// The saved bearer for this server, for the plain HTTP routes the RPC socket does not carry.
    pub(crate) fn bearer(&self) -> Option<String> {
        self.plan.config.load(&self.origin).map(|session| session.bearer)
    }

    /// Fold an older page into the open thread, if it is still the one the page was read for.
    pub(crate) fn apply_history(
        &mut self,
        thread_id: &str,
        items: &[Value],
        cursor: Option<String>,
        has_more: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread) = self.thread.as_mut().filter(|thread| thread.thread_id == thread_id) {
            thread.prepend_history(items, cursor, has_more);
            cx.notify();
        }
    }

    pub(crate) fn actions(&self) -> Option<Actions> {
        let actions = Actions::new(self.client.clone()?);
        Some(match self.bearer() {
            Some(bearer) => actions.with_upload(self.origin.clone(), bearer),
            None => actions,
        })
    }

    pub(crate) fn restart(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Starting;
        let plan = self.plan.clone();
        let server = self.server.clone();
        self.supervisor = Some(cx.spawn(async move |this, cx| {
            supervise(this, cx.clone(), plan, server).await;
        }));
        cx.notify();
    }

    /// The pairing prompt's submit. A full `pairingUrl` also names the server.
    pub(crate) fn submit_pairing(&mut self, input: &str, cx: &mut Context<Self>) {
        let Some(link) = parse_pairing_link(input) else {
            self.status = Status::NeedsPairing(
                "Paste the pairing link the server printed, or just its code.".into(),
            );
            cx.notify();
            return;
        };
        if let (Mode::Remote(_), Some(url)) = (&self.plan.mode, link.server_url.as_deref()) {
            match Endpoint::parse(url) {
                Ok(endpoint) => {
                    if self.origin != endpoint.origin() {
                        self.thread_task = None;
                        self.thread = None;
                        self.selected = None;
                        self.history = Navigation::default();
                        self.restore_selection = true;
                        self.shell.reset();
                    }
                    self.origin = endpoint.origin().to_owned();
                    self.plan.mode = Mode::Remote(endpoint);
                }
                Err(error) => {
                    self.status = Status::NeedsPairing(error.message());
                    cx.notify();
                    return;
                }
            }
        }
        self.plan.pairing_code = Some(link.code);
        self.restart(cx);
    }

    fn connected(&mut self, client: Client, cx: &mut Context<Self>) {
        self.client = Some(client);
        self.status = Status::Connected;
        self.shell.reset();
        if let Some(id) = self.selected.clone() {
            self.subscribe_thread(id, cx);
        }
        cx.notify();
    }

    fn lost(&mut self, status: Status, cx: &mut Context<Self>) {
        self.client = None;
        self.thread_task = None;
        self.status = status;
        cx.notify();
    }

    fn apply_shell(&mut self, item: &Value, cx: &mut Context<Self>) -> bool {
        match self.shell.apply(item) {
            ShellUpdate::Changed => {
                if self.shell.synchronized && self.restore_selection {
                    self.restore_selection = false;
                    if self.selected.is_none()
                        && let Some(id) = self.plan.config.last_thread(&self.origin)
                        && available(&self.shell, &id)
                    {
                        self.selected = Some(id.clone());
                        self.subscribe_thread(id, cx);
                    }
                }
                cx.notify();
                false
            }
            ShellUpdate::Unchanged => false,
            ShellUpdate::Resubscribe => {
                self.shell.reset();
                cx.notify();
                true
            }
        }
    }

    fn apply_thread(&mut self, id: &str, item: &Value, cx: &mut Context<Self>) -> bool {
        let Some(model) = self.thread.as_mut().filter(|model| model.thread_id == id) else {
            return false;
        };
        match model.apply(item) {
            ThreadUpdate::Changed => {
                cx.notify();
                false
            }
            ThreadUpdate::Unchanged => false,
            ThreadUpdate::Resubscribe => {
                model.reset();
                cx.notify();
                true
            }
        }
    }

    pub(crate) fn select_thread(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id.as_str()) {
            return;
        }
        if let Some(previous) = self.selected.take() {
            Navigation::push(&mut self.history.back, previous);
        }
        self.history.forward.clear();
        self.activate(id, cx);
    }

    fn activate(&mut self, id: String, cx: &mut Context<Self>) {
        self.restore_selection = false;
        self.selected = Some(id.clone());
        self.plan.config.remember_thread(&self.origin, Some(&id));
        self.subscribe_thread(id, cx);
        cx.notify();
    }

    pub(crate) fn can_navigate(&self, forward: bool) -> bool {
        self.history.target(forward, &self.shell, self.selected.as_deref()).is_some()
    }

    pub(crate) fn navigate(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.history.target(forward, &self.shell, self.selected.as_deref()) else {
            return false;
        };
        let history = &mut self.history;
        let (source, destination) = if forward {
            (&mut history.forward, &mut history.back)
        } else {
            (&mut history.back, &mut history.forward)
        };
        let id = source[index].clone();
        source.truncate(index);
        if let Some(current) = self.selected.take() {
            Navigation::push(destination, current);
        }
        self.activate(id, cx);
        true
    }

    pub(crate) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(previous) = self.selected.take() {
            Navigation::push(&mut self.history.back, previous);
        }
        self.history.forward.clear();
        self.restore_selection = false;
        self.plan.config.remember_thread(&self.origin, None);
        self.thread = None;
        self.thread_task = None;
        cx.notify();
    }

    fn subscribe_thread(&mut self, id: String, cx: &mut Context<Self>) {
        self.thread = Some(ThreadModel::new(&id));
        self.thread_task = None;
        let Some(client) = self.client.clone() else {
            return;
        };
        self.thread_task = Some(cx.spawn(async move |this, cx| {
            let mut stream = client.stream(THREAD_STREAM, thread_payload(&id));
            loop {
                match stream.next().await {
                    StreamEvent::Chunk(item) => {
                        match this.update(cx, |store, cx| store.apply_thread(&id, &item, cx)) {
                            Ok(true) => stream = client.stream(THREAD_STREAM, thread_payload(&id)),
                            Ok(false) => {}
                            Err(_) => return,
                        }
                    }
                    StreamEvent::End(_) => return,
                }
            }
        }));
    }

    pub(crate) fn finish<T>(&mut self, result: &Result<T, String>, cx: &mut Context<Self>) {
        self.notice = result.as_ref().err().cloned();
        cx.notify();
    }

    fn not_connected() -> Task<Result<(), String>> {
        Task::ready(Err("The server is not connected.".to_owned()))
    }

    /// The composer's Send in the open thread.
    pub(crate) fn send_message(
        &mut self,
        text: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let (Some(actions), Some(thread_id)) = (self.actions(), self.selected.clone()) else {
            return Self::not_connected();
        };
        let first = self.thread.as_ref().is_none_or(|thread| {
            thread.rows().is_empty()
                && self
                    .shell
                    .thread(&thread_id)
                    .is_none_or(|row| row.title == DEFAULT_THREAD_TITLE)
        });
        cx.spawn(async move |this, cx| {
            let result = actions
                .send_message(&thread_id, &text, first)
                .await
                .map(|_| ());
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    /// New thread in a project, with its first message when there is one, and open it.
    pub(crate) fn new_thread(
        &mut self,
        project_id: String,
        first_message: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Self::not_connected();
        };
        let default = self
            .shell
            .project(&project_id)
            .and_then(|project| project.default_model_selection.clone());
        cx.spawn(async move |this, cx| {
            let created = match first_message
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                Some(text) => {
                    actions
                        .start_thread_with_message(&project_id, default.as_ref(), text)
                        .await
                }
                None => {
                    actions
                        .create_thread(&project_id, default.as_ref(), None)
                        .await
                }
            };
            let result = created.as_ref().map(|_| ()).map_err(Clone::clone);
            let _ = this.update(cx, |store, cx| {
                if let Ok(id) = created {
                    store.select_thread(id, cx);
                }
                store.finish(&result, cx);
            });
            result
        })
    }

    pub(crate) fn thread_action(
        &mut self,
        action: ThreadAction,
        thread_id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Self::not_connected();
        };
        cx.spawn(async move |this, cx| {
            let result = actions.thread_action(action, &thread_id).await.map(|_| ());
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    pub(crate) fn snooze_thread(
        &mut self,
        thread_id: String,
        snoozed_until: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Self::not_connected();
        };
        cx.spawn(async move |this, cx| {
            let result = actions
                .snooze_thread(&thread_id, snoozed_until.as_deref())
                .await
                .map(|_| ());
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    pub(crate) fn rename_thread(
        &mut self,
        thread_id: String,
        title: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Self::not_connected();
        };
        cx.spawn(async move |this, cx| {
            let result = actions.rename_thread(&thread_id, &title).await.map(|_| ());
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    pub(crate) fn delete_thread(
        &mut self,
        thread_id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Self::not_connected();
        };
        cx.spawn(async move |this, cx| {
            let result = actions.delete_thread(&thread_id).await.map(|_| ());
            let _ = this.update(cx, |store, cx| {
                if result.is_ok() && store.selected.as_deref() == Some(thread_id.as_str()) {
                    store.clear_selection(cx);
                }
                store.finish(&result, cx);
            });
            result
        })
    }
}

/// Connect, run the shell stream, and connect again whenever it ends, until
/// the entity is gone or the server needs a pairing.
async fn supervise(
    this: WeakEntity<LiveStore>,
    mut cx: AsyncApp,
    plan: LaunchPlan,
    server: ServerSlot,
) {
    let mut attempt = 0_u32;
    loop {
        let step_plan = plan.clone();
        let step_server = server.clone();
        let outcome = cx
            .background_executor()
            .spawn(async move { connect_blocking(&step_plan, &step_server) })
            .await;
        let connected = match outcome {
            Ok(connected) => connected,
            Err(ConnectError::NeedsPairing(reason)) => {
                let _ = this.update(&mut cx, |store, cx| {
                    store.lost(Status::NeedsPairing(reason), cx)
                });
                return;
            }
            Err(ConnectError::Unreachable(reason)) => {
                attempt += 1;
                let status = Status::Reconnecting {
                    attempt,
                    reason: reason.clone(),
                };
                if this
                    .update(&mut cx, |store, cx| store.lost(status, cx))
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(reconnect_delay(attempt - 1))
                    .await;
                continue;
            }
        };
        attempt = 0;
        let client = connected.client;
        if this
            .update(&mut cx, |store, cx| store.connected(client.clone(), cx))
            .is_err()
        {
            return;
        }
        let mut stream = client.stream(SHELL_STREAM, shell_payload());
        let reason = loop {
            match stream.next().await {
                StreamEvent::Chunk(item) => {
                    match this.update(&mut cx, |store, cx| store.apply_shell(&item, cx)) {
                        Ok(true) => stream = client.stream(SHELL_STREAM, shell_payload()),
                        Ok(false) => {}
                        Err(_) => return,
                    }
                }
                StreamEvent::End(end) => {
                    break end.err().unwrap_or(RpcError::Closed).message();
                }
            }
        };
        attempt += 1;
        let status = Status::Reconnecting { attempt, reason };
        if this
            .update(&mut cx, |store, cx| store.lost(status, cx))
            .is_err()
        {
            return;
        }
        cx.background_executor()
            .timer(reconnect_delay(attempt - 1))
            .await;
    }
}
