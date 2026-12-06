//! The browser-preview family: `preview.*`, `subscribePreviewEvents`,
//! `subscribeHtmlPreviewTheme` and `subscribeDiscoveredLocalServers` of the
//! original WebSocket API.
//!
//! [`PreviewServices`] holds what every connection to one state directory
//! shares: the preview session registry and its event stream
//! (`preview/Manager.ts`), the reported browser-profile catalog
//! (`preview/ServerBrowser.ts`), the per-thread HTML preview palettes
//! (`orchestration-v2/ThreadViewers.ts`), and local dev-server discovery
//! (`preview/PortScanner.ts`). The free [`dispatch`] keeps one per state
//! directory for the life of the process, so every connection's subscriptions
//! hear every other connection's changes.
//!
//! Where the original drives an Electron webview or the server's headless
//! Chromium, this port keeps the server-side state and events exactly and
//! leaves the page work to a client: `preview.adjust`'s hard reload and cache
//! clear travel in the `resized` event's `request`, and `preview.clearProfile`
//! removes the profile's partition directory without closing a live context.

#[path = "preview/decode.rs"]
mod decode;
#[path = "preview/discovery.rs"]
mod discovery;
#[path = "preview/input.rs"]
mod input;
#[path = "preview/listeners.rs"]
mod listeners;
#[path = "preview/probe.rs"]
mod probe;
#[path = "preview/profiles.rs"]
mod profiles;
#[path = "preview/sessions.rs"]
mod sessions;
#[path = "preview/theme.rs"]
mod theme;
#[path = "preview/url.rs"]
mod url;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use decode::Invalid;

pub use discovery::{AgentTracker, Discovery, DiscoveryOptions};
pub use listeners::AGENT_THREAD_ENV;
pub use profiles::{Catalog, PROFILES_FILE};
pub use sessions::{SessionError, Sessions};
pub use theme::Themes;

const OPERATE: &str = "preview:operate";
const READ: &str = "orchestration:read";
const TERMINAL_OPERATE: &str = "terminal:operate";

/// Each owned method and the scope the original's `RpcAuthorization` requires.
const METHODS: &[(&str, &str)] = &[
    ("preview.open", OPERATE),
    ("preview.resize", OPERATE),
    ("preview.adjust", OPERATE),
    ("preview.close", OPERATE),
    ("preview.list", READ),
    ("preview.clearProfile", OPERATE),
    ("preview.reportProfiles", OPERATE),
    ("preview.reportStatus", OPERATE),
    ("preview.stopLocalServer", TERMINAL_OPERATE),
    ("subscribePreviewEvents", READ),
    ("subscribeHtmlPreviewTheme", READ),
    ("subscribeDiscoveredLocalServers", READ),
];

/// The connection a request came in on, for the state the original keeps per
/// client. The lane does not pass one yet, so [`dispatch`] uses this.
const DEFAULT_VIEWER: &str = "default";

/// One state directory's preview services, shared by every connection to it.
pub struct PreviewServices {
    sessions: Sessions,
    profiles: profiles::Profiles,
    themes: Arc<Themes>,
    discovery: Arc<Discovery>,
}

/// The original rejects a payload that fails its schema in the RPC layer,
/// before any handler runs; the lane turns this tag into that defect.
fn invalid_payload(message: &str) -> Dispatch {
    Dispatch::Failure(json!({"_tag": "PreviewInvalidPayload", "message": message}))
}

impl PreviewServices {
    pub fn new(state_dir: &Path, options: DiscoveryOptions) -> Self {
        Self {
            sessions: Sessions::new(),
            profiles: profiles::Profiles::open(state_dir),
            themes: Arc::new(Themes::default()),
            discovery: Arc::new(Discovery::new(options)),
        }
    }

    /// The session registry, for the server browser host that drives a
    /// server-runtime tab.
    pub fn sessions(&self) -> &Sessions {
        &self.sessions
    }

    /// The palette registry, which the HTML renderer reads per thread.
    pub fn themes(&self) -> &Arc<Themes> {
        &self.themes
    }

    /// Local dev-server discovery, which the terminal family registers its
    /// processes with and an agent runner tracks its runs with.
    pub fn discovery(&self) -> &Arc<Discovery> {
        &self.discovery
    }

    /// The browser-profile catalog an agent or a scheduled task opens a
    /// profile from.
    pub fn profile_catalog(&self) -> Catalog {
        self.profiles.catalog()
    }

    /// The frame rate an agent recording encodes at. The last report outlives
    /// the client that sent it, so an agent can record while none is
    /// connected.
    pub fn recording_frame_rate(&self) -> f64 {
        self.profiles.recording_frame_rate()
    }

    /// Drops a connection's profile report, as the original does when the
    /// client's scope closes.
    pub fn forget_viewer(&self, viewer: &str) {
        self.profiles.forget(viewer);
    }

    /// `None` for a tag this family does not own. A payload is decoded before
    /// the scope is checked, as the original's RPC server does.
    pub async fn dispatch(
        &self,
        ctx: &ServiceContext,
        viewer: &str,
        tag: &str,
        payload: &Value,
    ) -> Option<Dispatch> {
        let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
        Some(self.run(ctx, viewer, scope, tag, payload).await)
    }

    async fn run(
        &self,
        ctx: &ServiceContext,
        viewer: &str,
        scope: &str,
        tag: &str,
        payload: &Value,
    ) -> Dispatch {
        macro_rules! decoded {
            ($decode:expr) => {
                match $decode {
                    Ok(value) => value,
                    Err(Invalid(message)) => return invalid_payload(&message),
                }
            };
        }
        macro_rules! authorized {
            () => {
                if !ctx.has_scope(scope) {
                    return missing_scope(scope);
                }
            };
        }
        let session_reply = |result: Result<Value, SessionError>| match result {
            Ok(value) => Dispatch::Success(value),
            Err(error) => Dispatch::Failure(error.to_json()),
        };
        match tag {
            "preview.open" => {
                let input = decoded!(input::open(payload));
                authorized!();
                match self.sessions.open(&input) {
                    Ok(snapshot) => Dispatch::Success(snapshot),
                    Err(invalid) => Dispatch::Failure(invalid.to_json()),
                }
            }
            "preview.resize" => {
                let input = decoded!(input::resize(payload));
                authorized!();
                session_reply(self.sessions.resize(&input))
            }
            "preview.adjust" => {
                let input = decoded!(input::adjust(payload));
                authorized!();
                session_reply(self.sessions.adjust(&input))
            }
            "preview.close" => {
                let input = decoded!(input::close(payload));
                authorized!();
                self.sessions
                    .close(&input.thread_id, input.tab_id.as_deref());
                Dispatch::Success(Value::Null)
            }
            "preview.list" => {
                let thread_id = decoded!(input::list(payload));
                authorized!();
                Dispatch::Success(self.sessions.list(&thread_id))
            }
            "preview.reportStatus" => {
                let input = decoded!(input::report_status(payload));
                authorized!();
                // A client never drives a server-runtime tab, so a report for
                // one is refused; the server browser reports in process.
                session_reply(
                    self.sessions
                        .report_status(&input, false)
                        .map(|()| Value::Null),
                )
            }
            "preview.reportProfiles" => {
                let input = decoded!(input::report_profiles(payload));
                authorized!();
                self.profiles.report(viewer, input);
                Dispatch::Success(Value::Null)
            }
            "preview.clearProfile" => {
                let profile_id = decoded!(input::clear_profile(payload));
                authorized!();
                match self.profiles.clear(&profile_id) {
                    Ok(()) => Dispatch::Success(Value::Null),
                    Err(error) => Dispatch::Failure(error),
                }
            }
            "preview.stopLocalServer" => {
                let input = decoded!(input::stop_local_server(payload));
                authorized!();
                let port = u16::try_from(input.port).unwrap_or_default();
                let pid = u32::try_from(input.pid).unwrap_or(u32::MAX);
                match self.discovery.stop_server(pid, port).await {
                    Ok(()) => Dispatch::Success(Value::Null),
                    Err(error) => Dispatch::Failure(error),
                }
            }
            "subscribePreviewEvents" => {
                decoded!(input::empty(payload));
                authorized!();
                let (initial, updates) = self.sessions.subscribe();
                Dispatch::Stream { initial, updates }
            }
            "subscribeHtmlPreviewTheme" => {
                let input = decoded!(input::html_theme(payload));
                authorized!();
                let (initial, updates) = Themes::watch(&self.themes, &input.thread_id, input.theme);
                Dispatch::Stream { initial, updates }
            }
            _ => {
                let configured_urls = decoded!(input::configured_urls(payload));
                authorized!();
                let (initial, updates) =
                    Discovery::subscribe(&self.discovery, configured_urls).await;
                Dispatch::Stream { initial, updates }
            }
        }
    }
}

/// One service per state directory for the life of the process, so a tab one
/// connection opened is listed and streamed to every other connection.
fn shared(state_dir: &Path) -> Arc<PreviewServices> {
    type Registry = Mutex<HashMap<PathBuf, Arc<PreviewServices>>>;
    static SERVICES: OnceLock<Registry> = OnceLock::new();
    let mut services = SERVICES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let service = services
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| Arc::new(PreviewServices::new(state_dir, DiscoveryOptions::default())));
    Arc::clone(service)
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    dispatch_for_viewer(ctx, DEFAULT_VIEWER, tag, payload).await
}

/// Like [`dispatch`], for a caller that knows which connection is asking. The
/// original keys each client's reported browser profiles by connection.
pub async fn dispatch_for_viewer(
    ctx: &ServiceContext,
    viewer: &str,
    tag: &str,
    payload: &Value,
) -> Option<Dispatch> {
    if !METHODS.iter().any(|(method, _)| *method == tag) {
        return None;
    }
    shared(&ctx.state_dir)
        .dispatch(ctx, viewer, tag, payload)
        .await
}
