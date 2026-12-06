//! `server.prepareTriage`, as apps/server/src/triage/TriageService.ts and
//! triageSession.ts serve it: write `context.md` and the playbook prompt into a
//! fresh `<state_dir>/triage/<time>` folder, and answer with the composer text
//! that links the prompt file.
//!
//! The playbook beside this module is the original's `TRIAGE_PLAYBOOK`, which
//! is byte-identical to .github/triage/PLAYBOOK.md.
//!
//! The original also starts a shallow clone of its own source in the
//! background and names it in a `## Source` section. That takes a network
//! `git ls-remote` and a clone that outlives the request, so this lane writes
//! the context without that section, which is what `buildTriageContext` does
//! for a caller that passes no clone.

use std::{fs, path::PathBuf};

use serde_json::{Value, json};

use super::{ServiceContext, host, wire};

const PLAYBOOK: &str = include_str!("assets/triage-playbook.md");
/// `TRIAGE_PROMPT_FILE_NAME`.
const PROMPT_FILE_NAME: &str = "triage-playbook.md";

pub struct Input {
    /// `describeClient(input.client)`.
    pub client: String,
}

/// `ServerPrepareTriageInput`: `AuthClientPresentationMetadata`, whose keys are
/// all optional, and whose strings are trimmed and non-empty.
pub fn decode(payload: &Value) -> Result<Input, String> {
    let fields = wire::object(payload, "payload")?;
    let client = wire::object(fields.get("client").unwrap_or(&Value::Null), "client")?;
    let label = wire::optional_trimmed_non_empty(client.get("label"), "client.label")?;
    wire::optional_literal(
        client.get("deviceType"),
        &["desktop", "mobile", "tablet", "bot", "unknown"],
        "client.deviceType",
    )?;
    let os = wire::optional_trimmed_non_empty(client.get("os"), "client.os")?;
    wire::optional_integer(client.get("osMajorVersion"), "client.osMajorVersion")?;
    wire::optional_trimmed_non_empty(client.get("deviceModel"), "client.deviceModel")?;
    wire::optional_literal(
        client.get("surface"),
        &["web", "desktop", "mobile", "cli"],
        "client.surface",
    )?;
    let web_deployment = wire::optional_literal(
        client.get("webDeployment"),
        &["hosted", "server"],
        "client.webDeployment",
    )?;
    let browser = wire::optional_trimmed_non_empty(client.get("browser"), "client.browser")?;
    let app_version =
        wire::optional_trimmed_non_empty(client.get("appVersion"), "client.appVersion")?;
    Ok(Input {
        client: describe_client(
            label.as_deref(),
            app_version.as_deref(),
            os.as_deref(),
            browser.as_deref(),
            web_deployment.as_deref(),
        ),
    })
}

/// `describeClient`.
fn describe_client(
    label: Option<&str>,
    app_version: Option<&str>,
    os: Option<&str>,
    browser: Option<&str>,
    web_deployment: Option<&str>,
) -> String {
    let mut parts = vec![label.unwrap_or("an unknown client").to_owned()];
    if let Some(version) = app_version {
        parts.push(format!("version {version}"));
    }
    if let Some(os) = os {
        parts.push(format!("on {os}"));
    }
    if let Some(browser) = browser {
        parts.push(format!("in {browser}"));
    }
    if web_deployment == Some("hosted") {
        parts.push("(app.t3.codes)".to_owned());
    }
    parts.join(" ")
}

pub fn prepare(ctx: &ServiceContext, input: &Input) -> Result<Value, Value> {
    let generated_at = wire::iso_millis(wire::now_millis());
    // `DateTime.formatIso(now).replaceAll(":", "-").replace(".", "-")`.
    let folder = generated_at.replace(':', "-").replacen('.', "-", 1);
    let session_dir = ctx.state_dir.join("triage").join(folder);
    let write = |path: &PathBuf, contents: String| {
        fs::write(path, contents).map_err(|error| {
            json!({
                "_tag": "ServerPrepareTriageError",
                "cause": { "name": "Error", "message": error.to_string() },
            })
        })
    };
    fs::create_dir_all(&session_dir).map_err(|error| {
        json!({
            "_tag": "ServerPrepareTriageError",
            "cause": { "name": "Error", "message": error.to_string() },
        })
    })?;
    let context_path = session_dir.join("context.md");
    write(&context_path, context(ctx, input, &generated_at))?;
    let prompt_path = session_dir.join(PROMPT_FILE_NAME);
    write(&prompt_path, seed_prompt(&context_path.to_string_lossy()))?;
    Ok(json!({
        "prompt": format!(
            "Read {} and follow it. ",
            composer_file_link(&prompt_path.to_string_lossy())
        ),
    }))
}

/// `buildTriageContext` for an in-app entry with no source clone.
fn context(ctx: &ServiceContext, input: &Input, generated_at: &str) -> String {
    let state_dir = ctx.state_dir.display().to_string();
    let base_dir = super::base_dir(ctx).display().to_string();
    let logs = ctx.state_dir.join("logs");
    let logs_dir = logs.display().to_string();
    let path = |parts: &[&str]| {
        let mut joined = ctx.state_dir.clone();
        for part in parts {
            joined.push(part);
        }
        joined.display().to_string()
    };
    let caches = format!("{base_dir}/caches");
    let source = format!("{base_dir}/source");
    format!(
        "# T3 Code triage context\n\nGenerated by the T3 Code app at {generated_at}.\n\n\
- Started from: {client} (the client the user pressed \"Triage an issue\" in; the bug may have happened on another device)\n\
- OS: {platform} {arch} ({release})\n\
- Node: {node}\n\
- Server process: running (pid {pid}, version {version}); this session runs inside it\n\
- Repo: https://github.com/pingdotgg/t3code\n\
{in_app}\n\
## Paths\n\n\
- State dir: {state_dir}\n\
- Database (SQLite; write only with the user's explicit permission): {database}\n\
- Settings: {settings}\n\
- Logs dir: {logs_dir}\n\
- Service log (systemd/launchd service installs only): {service_log}\n\
- Desktop backend logs (glob; one file per backend plus rotated copies; written only when a backend crashes or fails to start): {desktop_logs}\n\
- T3 Connect tunnel log (ndjson; what the server logged about its cloudflared connector, with rotated copies `.1` and `.2`): {relay_log}\n\
- Server trace (ndjson): {trace}\n\
- Provider event log: {provider_events}\n\
- Terminal logs: {terminals}\n\
- Provider status cache: {caches}\n\
- Secrets dir (NEVER read this): {secrets}\n\
- Source cache dir (clone the repo here): {source}\n",
        client = input.client,
        platform = host::platform(),
        arch = host::arch(),
        release = host::os_release(),
        // The original writes `process.version` here; this server is not a Node runtime.
        node = "not a Node runtime (native server)",
        pid = std::process::id(),
        version = env!("CARGO_PKG_VERSION"),
        in_app = IN_APP_SECTION,
        database = path(&["statev2.sqlite"]),
        settings = path(&["settings.json"]),
        service_log = logs.join("boot-service.log").display(),
        desktop_logs = logs.join("server-child*.log*").display(),
        relay_log = logs.join("relay-client.ndjson").display(),
        trace = logs.join("server.trace.ndjson").display(),
        provider_events = logs.join("provider").join("events.log").display(),
        terminals = logs.join("terminals").display(),
        caches = caches,
        secrets = path(&["secrets"]),
        source = source,
    )
}

/// `IN_APP_SECTION`.
const IN_APP_SECTION: &str = "\n## This session runs inside T3 Code\n\n\
You are a thread inside the T3 Code server described above. Stopping,\n\
restarting, or killing that server, its service, or the desktop app ends this\n\
session. When a fix needs one of those, give the user the exact steps and let\n\
them do it. The database is in use by that server: read it, never lock it.\n";

/// `buildTriageSeedPrompt` for an in-app entry.
fn seed_prompt(context_file_path: &str) -> String {
    format!(
        "A T3 Code user is having a problem with their install and started this \
session from the T3 Code app.\n\n\
Machine facts (versions, OS, paths, server liveness) are in the triage context file:\n\n\
    {context_file_path}\n\n\
Follow the playbook below. The message that sent you here may already describe what went wrong; if it does not, start by asking.\n\n\
---\n\n{PLAYBOOK}"
    )
}

/// `serializeComposerFileLink` for the absolute path of the prompt file, which
/// never needs the `./` prefix a relative path would take.
fn composer_file_link(path: &str) -> String {
    let basename = path.rsplit_once(['/', '\\']).map_or(path, |(_, name)| name);
    let mut label = String::with_capacity(basename.len());
    for character in basename.chars() {
        match character {
            '[' => label.push_str("&#91;"),
            ']' => label.push_str("&#93;"),
            '\\' | '*' | '_' | '~' | '&' | '`' | '<' => {
                label.push('\\');
                label.push(character);
            }
            other => label.push(other),
        }
    }
    format!("[{label}]({})", encode_link_destination(path))
}

/// `encodeMarkdownLinkDestination`: `encodeURI`, then the characters a
/// markdown destination cannot hold bare.
fn encode_link_destination(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b';' | b','
                    | b'/'
                    | b':'
                    | b'@'
                    | b'='
                    | b'+'
                    | b'$'
                    | b'-'
                    | b'_'
                    | b'.'
                    | b'!'
                    | b'~'
                    | b'*'
                    | b'\''
            );
        if keep {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}
