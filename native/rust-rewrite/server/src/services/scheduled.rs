//! The scheduled-task and workflow methods: `scheduledTasks.*` and
//! `workflows.*` of the original WebSocket API.
//!
//! [`ScheduledServices`] holds what every connection of one state directory
//! shares: the task store, the change broadcaster that feeds open
//! subscriptions, the run reservations and the workflow definitions. The free
//! [`dispatch`] keeps one per state directory for the life of the process; an
//! integrator that builds its own (with a real [`RunHost`]) calls
//! [`ScheduledServices::dispatch`] on it instead.

mod decode;
mod host;
mod input;
pub(crate) mod schedule;
pub(crate) mod store;
mod tasks;
mod time;
pub(crate) mod webhook_signature;
mod webhook_template;
mod workflows;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use jiff::tz::TimeZone;
use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use decode::Invalid;
use tasks::{ScheduledTasks, TaskError};
pub use tasks::{WebhookOutcome, WebhookTrigger};
use workflows::Workflows;

pub use host::{
    HostFuture, LaunchRequest, NO_ORCHESTRATION, NoOrchestration, RunHost, SECRET_REF_UNAVAILABLE,
    SendFailure, SendRequest, ThreadShell,
};
pub use store::{STORE_FILE, WEBHOOK_ROUTE_PREFIX};
pub use time::{Clock, SystemClock};
pub use workflows::{DEFINITIONS_DIR, NO_ENGINE, OFF as WORKFLOWS_OFF, SETTINGS_FILE};

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const FILESYSTEM_READ: &str = "filesystem:read";
const TERMINAL_OPERATE: &str = "terminal:operate";

/// Each owned method and the scope the original requires for it.
const METHODS: &[(&str, &str)] = &[
    ("scheduledTasks.subscribe", READ),
    ("scheduledTasks.upsert", OPERATE),
    ("scheduledTasks.setEnabled", OPERATE),
    ("scheduledTasks.delete", OPERATE),
    ("scheduledTasks.runNow", OPERATE),
    ("scheduledTasks.rotateWebhookToken", OPERATE),
    ("scheduledTasks.listWebhookDeliveries", OPERATE),
    ("scheduledTasks.getWebhookDelivery", OPERATE),
    ("workflows.subscribe", READ),
    ("workflows.counts", READ),
    ("workflows.get", READ),
    ("workflows.about", READ),
    ("workflows.getDefinition", FILESYSTEM_READ),
    ("workflows.saveDefinition", TERMINAL_OPERATE),
    ("workflows.deleteDefinition", TERMINAL_OPERATE),
];

/// What the service depends on outside its state directory, for an
/// integrator or a test.
pub struct ScheduledOptions {
    pub clock: Arc<dyn Clock>,
    /// The server's local zone, which wall-clock schedules run in.
    pub time_zone: TimeZone,
    pub host: Arc<dyn RunHost>,
}

impl Default for ScheduledOptions {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            time_zone: TimeZone::system(),
            host: Arc::new(NoOrchestration),
        }
    }
}

/// One state directory's scheduled tasks and workflows, shared by every
/// connection to it.
pub struct ScheduledServices {
    state_dir: PathBuf,
    options: ScheduledOptions,
    /// Opened on first use and kept; a failed open is tried again next time.
    tasks: Mutex<Option<Arc<ScheduledTasks>>>,
    workflows: Arc<Workflows>,
}

fn task_failure(error: &TaskError) -> Dispatch {
    Dispatch::Failure(error.to_json())
}

fn workflow_failure(message: &str) -> Dispatch {
    Dispatch::Failure(json!({"_tag": "WorkflowRequestError", "message": message}))
}

fn done(result: Result<Value, TaskError>) -> Dispatch {
    match result {
        Ok(value) => Dispatch::Success(value),
        Err(error) => task_failure(&error),
    }
}

impl ScheduledServices {
    pub fn new(state_dir: &Path, options: ScheduledOptions) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            options,
            tasks: Mutex::new(None),
            workflows: Arc::new(Workflows::new(state_dir)),
        }
    }

    fn tasks(&self) -> Result<Arc<ScheduledTasks>, TaskError> {
        let mut slot = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tasks) = slot.as_ref() {
            return Ok(Arc::clone(tasks));
        }
        let store = store::Store::open(&self.state_dir).map_err(|_| TaskError {
            message: "Could not open the schedule task store.".to_owned(),
            task_id: None,
        })?;
        let tasks = Arc::new(ScheduledTasks::new(
            store,
            Arc::clone(&self.options.clock),
            self.options.time_zone.clone(),
            Arc::clone(&self.options.host),
        ));
        *slot = Some(Arc::clone(&tasks));
        Ok(tasks)
    }

    /// `None` for a tag this family does not own. A payload is decoded
    /// before the scope is checked, as the original's RPC server does.
    pub async fn dispatch(
        &self,
        ctx: &ServiceContext,
        tag: &str,
        payload: &Value,
    ) -> Option<Dispatch> {
        let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
        Some(match tag.split_once('.')? {
            ("workflows", method) => self.workflow(ctx, scope, method, payload),
            (_, method) => self.task(ctx, scope, method, payload).await,
        })
    }

    async fn task(
        &self,
        ctx: &ServiceContext,
        scope: &str,
        method: &str,
        payload: &Value,
    ) -> Dispatch {
        macro_rules! decoded {
            ($decode:expr) => {
                match $decode {
                    Ok(value) => value,
                    Err(Invalid(message)) => {
                        return task_failure(&TaskError {
                            message,
                            task_id: None,
                        });
                    }
                }
            };
        }
        macro_rules! authorized {
            () => {{
                if !ctx.has_scope(scope) {
                    return missing_scope(scope);
                }
                match self.tasks() {
                    Ok(tasks) => tasks,
                    Err(error) => return task_failure(&error),
                }
            }};
        }
        match method {
            "subscribe" => {
                decoded!(input::empty(payload));
                let tasks = authorized!();
                // Webhook URLs start agents: only an operate session sees them.
                match tasks.subscribe(ctx.has_scope(OPERATE)) {
                    Ok(stream) => stream,
                    Err(error) => task_failure(&error),
                }
            }
            "upsert" => {
                let input = decoded!(input::upsert(payload));
                done(authorized!().upsert(input).await)
            }
            "setEnabled" => {
                let (id, enabled) = decoded!(input::set_enabled(payload));
                done(authorized!().set_enabled(&id, enabled))
            }
            "delete" => {
                let id = decoded!(input::task_id(payload));
                done(authorized!().delete(&id))
            }
            "runNow" => {
                let id = decoded!(input::task_id(payload));
                done(authorized!().run_now(&id).await)
            }
            "rotateWebhookToken" => {
                let id = decoded!(input::task_id(payload));
                done(authorized!().rotate_webhook_token(&id))
            }
            "listWebhookDeliveries" => {
                let (id, _, any) = decoded!(input::deliveries(payload, false));
                done(authorized!().list_deliveries(&id, any))
            }
            _ => {
                let (id, delivery, any) = decoded!(input::deliveries(payload, true));
                let delivery = delivery.unwrap_or_default();
                done(authorized!().get_delivery(&id, &delivery, any))
            }
        }
    }

    fn workflow(
        &self,
        ctx: &ServiceContext,
        scope: &str,
        method: &str,
        payload: &Value,
    ) -> Dispatch {
        // The run id or the file name a method names, and a save's source.
        let decoded = match method {
            "subscribe" | "counts" => input::changes(payload).map(|_| (None, None)),
            "get" => input::run_id(payload).map(|id| (Some(id), None)),
            "about" => input::about(payload).map(|_| (None, None)),
            "getDefinition" => input::empty(payload).map(|()| (None, None)),
            "saveDefinition" => {
                input::definition(payload, true).map(|(name, source)| (Some(name), source))
            }
            _ => input::definition(payload, false).map(|(name, _)| (Some(name), None)),
        };
        let (subject, source) = match decoded {
            Ok(fields) => fields,
            Err(Invalid(message)) => return workflow_failure(&message),
        };
        if !ctx.has_scope(scope) {
            return missing_scope(scope);
        }
        let subject = subject.unwrap_or_default();
        let workflows = &self.workflows;
        let answer = |result: Result<Value, String>| match result {
            Ok(value) => Dispatch::Success(value),
            Err(message) => workflow_failure(&message),
        };
        match method {
            "subscribe" => workflows.subscribe(),
            "counts" => workflows.counts(),
            "get" => answer(workflows.get(&subject)),
            "about" => answer(workflows.about()),
            "getDefinition" => Dispatch::Success(workflows.read()),
            "saveDefinition" => {
                Dispatch::Success(workflows.save(&subject, &source.unwrap_or_default()))
            }
            _ => Dispatch::Success(workflows.remove(&subject)),
        }
    }
}

/// One service per state directory for the life of the process, so every
/// connection's subscriptions hear every other connection's changes.
fn shared(state_dir: &Path) -> Arc<ScheduledServices> {
    type Registry = Mutex<HashMap<PathBuf, Arc<ScheduledServices>>>;
    static SERVICES: OnceLock<Registry> = OnceLock::new();
    let mut services = SERVICES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let service = services.entry(state_dir.to_path_buf()).or_insert_with(|| {
        Arc::new(ScheduledServices::new(
            state_dir,
            ScheduledOptions::default(),
        ))
    });
    Arc::clone(service)
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if !METHODS.iter().any(|(method, _)| *method == tag) {
        return None;
    }
    shared(&ctx.state_dir).dispatch(ctx, tag, payload).await
}

/// A request to a webhook task's URL; see `ScheduledTasks::trigger_webhook`.
/// Needs a Tokio runtime for the run it starts.
pub fn trigger_webhook(state_dir: &Path, trigger: WebhookTrigger) -> WebhookOutcome {
    match shared(state_dir).tasks() {
        Ok(tasks) => tasks.trigger_webhook(trigger),
        Err(_) => WebhookOutcome::Error,
    }
}
