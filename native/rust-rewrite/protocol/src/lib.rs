pub mod copied_bundle;
pub mod persisted_navigation;
mod retained_preview_transcript;
pub use retained_preview_transcript::{
    RETAINED_PREVIEW_MAX_JSON_BYTES, RetainedPreviewTranscript, RetainedPreviewTranscriptV2,
    RetainedPreviewTurn,
};
pub mod scripted_engine_fixture;

use serde::{Deserialize, Serialize};

pub const ENVIRONMENT_PATH: &str = "/.well-known/t3/environment";
pub const DESKTOP_READINESS_PATH: &str = "/.well-known/t3/desktop-readiness";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentDescriptor {
    pub environment_id: String,
    pub label: String,
    pub platform: Platform,
    pub server_version: String,
    pub capabilities: Capabilities,
    /// Advertised only for the isolated, explicitly enabled browser fixture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestration_protocol_version: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub arch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    #[serde(default)]
    pub repository_identity: bool,
}

impl Platform {
    pub fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "linux" => "linux",
            "windows" => "windows",
            _ => "unknown",
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => "other",
        };
        Self {
            os: os.into(),
            arch: arch.into(),
        }
    }
}

pub const AUTH_SESSION_PATH: &str = "/api/auth/session";
pub const AUTH_BROWSER_SESSION_PATH: &str = "/api/auth/browser-session";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthDescriptor {
    pub policy: &'static str,
    pub bootstrap_methods: &'static [&'static str],
    pub session_methods: &'static [&'static str],
    pub session_cookie_name: String,
}

#[derive(Debug, Deserialize)]
pub struct BrowserSessionRequest {
    pub credential: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSession {
    pub authenticated: bool,
    pub scopes: &'static [&'static str],
    pub permissions: &'static [&'static str],
    pub session_method: &'static str,
    pub expires_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    pub auth: AuthDescriptor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(flatten)]
    pub session: SessionStatus,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SessionStatus {
    SignedOut { authenticated: bool },
    SignedIn(BrowserSession),
}
