//! apps/server/src/device/SimlockDeviceHost.ts (alpha): devices leased from a
//! Simlock gateway the user runs. Opening a device takes a lease through the
//! gateway's agent-device front, so agents drive it with the same session;
//! closing it returns the device to the pool. T3 never installs Simlock: the
//! gateway and its workers are the user's own.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::decode::SecretValue;
use super::errors;
use super::http::{self, Request};
use super::hub::HostDevice;
use super::run::{Options, Runner};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// The gateway queues a lease request for up to five minutes when every device
/// is busy.
const OPEN_TIMEOUT_MS: u64 = 6 * 60 * 1000;
const CATALOG_TTL: Duration = Duration::from_secs(30);
const AGENT_DEVICE_PATH: &str = "/v1/agent-device";

/// A phone in any other state (absent, quarantined, deleted) cannot be leased
/// right now.
const LEASABLE_PHONE_STATES: &[&str] = &["ready", "leased", "reclaiming"];

/// Where a resolved token came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Settings,
    Env,
}

/// Two URLs that name the same origin, as `sameOrigin` compares them.
fn same_origin(left: &str, right: &str) -> bool {
    match (url::Url::parse(left), url::Url::parse(right)) {
        (Ok(left), Ok(right)) => left.origin() == right.origin(),
        _ => false,
    }
}

/// `machineSimlockToken`: the gateway and token this machine's agent-device
/// uses, from agent-device's own remote-daemon variables, which Simlock tells
/// its clients to set. None unless they point at a Simlock gateway.
pub fn machine_token(base_url: Option<&str>, auth_token: Option<&str>) -> Option<(String, String)> {
    let base = base_url?.trim().trim_end_matches('/').to_owned();
    let token = auth_token?.trim();
    if token.is_empty() || !base.ends_with(AGENT_DEVICE_PATH) {
        return None;
    }
    let gateway = base[..base.len() - AGENT_DEVICE_PATH.len()].to_owned();
    url::Url::parse(&gateway)
        .ok()
        .map(|_| (gateway, token.to_owned()))
}

fn machine_token_from_env() -> Option<(String, String)> {
    let base = std::env::var("AGENT_DEVICE_DAEMON_BASE_URL").ok();
    let token = std::env::var("AGENT_DEVICE_DAEMON_AUTH_TOKEN").ok();
    machine_token(base.as_deref(), token.as_deref())
}

/// `resolveSimlockToken`: the saved token, else this machine's agent-device
/// token; each only for the gateway it belongs to, so a URL being edited never
/// receives either. A saved secret reference that cannot be read fails instead
/// of falling back to this machine's token.
pub fn resolve_token(
    gateway_url: &str,
    saved: Option<(&str, &SecretValue)>,
) -> Result<Option<(String, Source)>, Value> {
    if let Some((saved_gateway, token)) = saved
        && same_origin(saved_gateway, gateway_url)
    {
        return match token {
            SecretValue::Reference { provider, .. } => Err(json!({
                "_tag": "SettingsSecretUnresolvedError",
                "provider": provider,
                "message": errors::secret_unresolved_message(provider),
            })),
            SecretValue::Literal(literal) if !literal.is_empty() => {
                Ok(Some((literal.clone(), Source::Settings)))
            }
            SecretValue::Literal(_) => Ok(from_machine(gateway_url)),
        };
    }
    Ok(from_machine(gateway_url))
}

fn from_machine(gateway_url: &str) -> Option<(String, Source)> {
    machine_token_from_env().and_then(|(gateway, token)| {
        same_origin(&gateway, gateway_url).then_some((token, Source::Env))
    })
}

/// Why a gateway call failed, without the gateway's own text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Failure {
    TimedOut,
    Transport,
    Status(u16),
    Unreadable,
}

/// `describeGatewayFailure`.
pub fn describe_gateway_failure(failure: Failure, gateway_url: &str, token_owner: &str) -> String {
    match failure {
        Failure::TimedOut | Failure::Transport => {
            format!("Could not reach the Simlock gateway at {gateway_url}.")
        }
        Failure::Status(401) | Failure::Status(403) => {
            format!("The Simlock gateway refused the agent token for {token_owner}.")
        }
        Failure::Status(status) => {
            format!("The Simlock gateway at {gateway_url} answered HTTP {status}.")
        }
        Failure::Unreadable => {
            format!("The Simlock gateway at {gateway_url} sent an answer T3 could not read.")
        }
    }
}

/// `simlockIdentity`: who the gateway says a token is, via GET /v1/identity.
pub async fn identity(gateway_url: &str, agent_token: &str) -> Result<(String, String), Failure> {
    let url = format!("{}/v1/identity", gateway_url.trim_end_matches('/'));
    let response = http::send(
        Request::get(&url)
            .bearer(agent_token)
            .timeout(REQUEST_TIMEOUT),
    )
    .await
    .map_err(|failure| match failure {
        http::Failure::TimedOut => Failure::TimedOut,
        http::Failure::Transport => Failure::Transport,
    })?;
    if !response.is_ok() {
        return Err(Failure::Status(response.status));
    }
    let value: Value = serde_json::from_slice(&response.body).map_err(|_| Failure::Unreadable)?;
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or(Failure::Unreadable)?;
    let role = value
        .get("role")
        .and_then(Value::as_str)
        .ok_or(Failure::Unreadable)?;
    Ok((name.to_owned(), role.to_owned()))
}

/// An enrolled phone's id carries its OS version: two phones of one model can
/// run different ones.
pub fn catalog_id(platform: &str, model: &str, os_version: Option<&str>) -> String {
    match os_version {
        None => format!("simlock:{platform}:{model}"),
        Some(version) => format!("simlock:{platform}@{}:{model}", encode_component(version)),
    }
}

/// `parseCatalogId`: `/^simlock:(ios|android)(?:@([^:]*))?:(.+)$/`.
pub fn parse_catalog_id(id: &str) -> Option<(String, String, Option<String>)> {
    let rest = id.strip_prefix("simlock:")?;
    let (platform, rest) = match rest.strip_prefix("ios") {
        Some(rest) => ("ios", rest),
        None => ("android", rest.strip_prefix("android")?),
    };
    let (os_version, rest) = match rest.strip_prefix('@') {
        None => (None, rest),
        Some(after) => {
            // `([^:]*)` stops at the next colon.
            let end = after.find(':')?;
            (Some(decode_component(&after[..end])), &after[end..])
        }
    };
    let model = rest.strip_prefix(':')?;
    if model.is_empty() {
        return None;
    }
    Some((platform.to_owned(), model.to_owned(), os_version))
}

/// `platformVersion`.
fn platform_version(platform: &str, runtime: Option<&str>) -> String {
    let name = if platform == "ios" { "iOS" } else { "Android" };
    match runtime {
        None => name.to_owned(),
        Some(runtime) => format!("{name} {runtime}"),
    }
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(byte) {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn decode_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16)
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Where a Simlock session's agent-device CLI runs: the Node that runs it and
/// the pinned entry file it runs. Both travel together through every call.
#[derive(Clone, Copy)]
pub struct Cli<'a> {
    pub node: &'a Path,
    pub entry: &'a Path,
}

/// One lease this host holds.
#[derive(Clone, Debug)]
pub struct Lease {
    pub lease_id: String,
    pub platform: String,
    pub physical: bool,
    pub name: String,
    pub version: String,
    pub session: String,
    pub dir: PathBuf,
    pub config_path: PathBuf,
    pub install_directory: PathBuf,
    /// The token the lease was opened with; ending it must not depend on
    /// reading the secret again.
    pub token: String,
}

/// One configured Simlock host.
pub struct SimlockHost {
    pub id: String,
    pub label: String,
    pub gateway_url: String,
    pub max_leases: i64,
    pub max_lease_minutes: i64,
    state_dir: PathBuf,
    leases: Mutex<HashMap<String, Lease>>,
    catalog: Mutex<Option<(Instant, Vec<HostDevice>)>>,
}

impl SimlockHost {
    pub fn new(
        id: &str,
        label: &str,
        gateway_url: &str,
        max_leases: i64,
        max_lease_minutes: i64,
        state_dir: &Path,
    ) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            gateway_url: gateway_url.trim_end_matches('/').to_owned(),
            max_leases,
            max_lease_minutes,
            state_dir: state_dir.to_path_buf(),
            leases: Mutex::new(HashMap::new()),
            catalog: Mutex::new(None),
        }
    }

    fn unavailable(&self, reason: &str) -> Value {
        errors::host_unavailable(&self.id, Some(&self.label), reason)
    }

    fn host_dir(&self) -> PathBuf {
        self.state_dir.join("device").join("simlock").join(&self.id)
    }

    /// Simlock serves both platforms; a held lease keeps its platform
    /// available even when discovery no longer lists its device.
    pub fn summary(&self, platforms: &[&str]) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "kind": "simlock",
            "platforms": platforms
                .iter()
                .map(|platform| json!({"platform": platform, "available": true}))
                .collect::<Vec<_>>(),
            "hubInstalled": true,
            "agentDeviceInstalled": true,
        })
    }

    /// One gateway request with the agent token.
    async fn request(
        &self,
        agent_token: &str,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Failure> {
        let url = format!("{}{path}", self.gateway_url);
        let mut request = match method {
            "POST" => Request::post(&url),
            "DELETE" => Request::delete(&url),
            _ => Request::get(&url),
        };
        request = request.bearer(agent_token).timeout(REQUEST_TIMEOUT);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = http::send(request).await.map_err(|failure| match failure {
            http::Failure::TimedOut => Failure::TimedOut,
            http::Failure::Transport => Failure::Transport,
        })?;
        if !response.is_ok() {
            return Err(Failure::Status(response.status));
        }
        if response.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&response.body).map_err(|_| Failure::Unreadable)
    }

    /// `fetchPhones`: one entry per model and OS version of the enrolled
    /// phones and tablets a worker can lease now.
    pub async fn phones(&self, agent_token: &str) -> Result<Vec<HostDevice>, Failure> {
        let status = self.request(agent_token, "GET", "/v1/status", None).await?;
        let usable_workers: Vec<&str> = status
            .get("workers")
            .and_then(Value::as_array)
            .map(|workers| {
                workers
                    .iter()
                    .filter(|worker| {
                        worker.get("connection").and_then(Value::as_str) == Some("connected")
                            && worker.get("drained").and_then(Value::as_bool) != Some(true)
                    })
                    .filter_map(|worker| worker.get("id").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let mut phones: BTreeMap<String, HostDevice> = BTreeMap::new();
        for device in status
            .get("devices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let spec = device.get("spec").unwrap_or(&Value::Null);
            let (Some(platform), Some(model), Some(os_version)) = (
                spec.get("platform").and_then(Value::as_str),
                spec.get("model").and_then(Value::as_str),
                spec.get("osVersion").and_then(Value::as_str),
            ) else {
                continue;
            };
            if device.get("physical").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            if platform != "ios" && platform != "android" {
                continue;
            }
            if let Some(class) = device.get("class").and_then(Value::as_str)
                && class != "phone"
                && class != "tablet"
            {
                continue;
            }
            let state = device
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !LEASABLE_PHONE_STATES.contains(&state) {
                continue;
            }
            if let Some(worker) = device.get("workerId").and_then(Value::as_str)
                && !usable_workers.contains(&worker)
            {
                continue;
            }
            let id = catalog_id(platform, model, Some(os_version));
            phones.insert(
                id.clone(),
                HostDevice {
                    id,
                    platform: platform.to_owned(),
                    name: model.to_owned(),
                    version: platform_version(platform, Some(os_version)),
                    booted: false,
                    physical: true,
                },
            );
        }
        Ok(phones.into_values().collect())
    }

    /// `/v1/catalog` lists only the models a worker can create.
    pub fn virtual_devices(catalog: &Value) -> Vec<HostDevice> {
        let mut devices = Vec::new();
        for entry in catalog
            .get("platforms")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let Some(platform) = entry.get("platform").and_then(Value::as_str) else {
                continue;
            };
            if platform != "ios" && platform != "android" {
                continue;
            }
            // A phones-only platform offers no virtual models by design, so it
            // never looks incomplete.
            if entry.get("virtualDevices") == Some(&json!(false)) {
                continue;
            }
            let Some(runtimes) = entry.get("modelRuntimes").and_then(Value::as_object) else {
                continue;
            };
            for (model, versions) in runtimes {
                let versions: Vec<&str> = versions
                    .as_array()
                    .map(|items| items.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if versions.is_empty() {
                    continue;
                }
                let workers = entry
                    .get("modelWorkers")
                    .and_then(|workers| workers.get(model))
                    .and_then(Value::as_array);
                if workers.is_some_and(|workers| workers.is_empty()) {
                    continue;
                }
                if let Some(kind) = entry
                    .get("modelClasses")
                    .and_then(|classes| classes.get(model))
                    .and_then(Value::as_str)
                    && kind != "phone"
                    && kind != "tablet"
                {
                    continue;
                }
                devices.push(HostDevice {
                    id: catalog_id(platform, model, None),
                    platform: platform.to_owned(),
                    name: model.clone(),
                    version: platform_version(platform, versions.last().copied()),
                    booted: false,
                    physical: false,
                });
            }
        }
        devices
    }

    /// `fetchCatalog`: the virtual models and the enrolled phones, cached only
    /// when the listing looks complete. A platform with nothing to offer is
    /// usually its workers reconnecting; caching that would hide it for the
    /// TTL.
    pub async fn devices(&self, agent_token: &str) -> Result<Vec<HostDevice>, Value> {
        if let Some((at, devices)) = self.catalog.lock().expect("the catalog lock").as_ref()
            && at.elapsed() < CATALOG_TTL
        {
            return Ok(devices.clone());
        }
        let catalog = self
            .request(agent_token, "GET", "/v1/catalog", None)
            .await
            .map_err(|failure| {
                self.unavailable(&describe_gateway_failure(
                    failure,
                    &self.gateway_url,
                    &self.label,
                ))
            })?;
        let mut devices = Self::virtual_devices(&catalog);
        let phones = self.phones(agent_token).await;
        let listed_phones = phones.is_ok();
        if let Ok(phones) = phones {
            devices.extend(phones);
        }
        let platforms_covered = ["ios", "android"]
            .iter()
            .all(|platform| devices.iter().any(|device| device.platform == *platform));
        if listed_phones && !devices.is_empty() && platforms_covered {
            *self.catalog.lock().expect("the catalog lock") =
                Some((Instant::now(), devices.clone()));
        }
        Ok(devices)
    }

    /// `list`: the catalogue, plus one booted device per held lease.
    pub fn with_leases(&self, mut devices: Vec<HostDevice>) -> Vec<HostDevice> {
        let leases = self.leases.lock().expect("the lease lock");
        for lease in leases.values() {
            devices.push(HostDevice {
                id: lease.lease_id.clone(),
                platform: lease.platform.clone(),
                name: lease.name.clone(),
                version: lease.version.clone(),
                booted: true,
                physical: lease.physical,
            });
        }
        devices
    }

    pub fn lease_for(&self, device_id: &str) -> Option<Lease> {
        self.leases
            .lock()
            .expect("the lease lock")
            .get(device_id)
            .cloned()
    }

    /// The platforms a held lease keeps available whatever discovery says.
    /// Every lease this server still holds, for the renewal a listing runs.
    pub fn leases(&self) -> Vec<Lease> {
        self.leases
            .lock()
            .expect("the lease lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn leased_platforms(&self) -> Vec<String> {
        let leases = self.leases.lock().expect("the lease lock");
        let mut platforms: Vec<String> = leases
            .values()
            .map(|lease| lease.platform.clone())
            .collect();
        platforms.sort();
        platforms.dedup();
        platforms
    }

    fn reserve(&self) -> Result<(), Value> {
        let held = self.leases.lock().expect("the lease lock").len() as i64;
        if held < self.max_leases {
            return Ok(());
        }
        let leases = if self.max_leases == 1 {
            "lease"
        } else {
            "leases"
        };
        Err(self.unavailable(&format!(
            "{} is limited to {} open {leases}. Close one in the Device panel first.",
            self.label, self.max_leases
        )))
    }

    /// `writeAgentDeviceConfig`: what T3's own agent-device CLI reads to reach
    /// the gateway's agent-device front.
    fn write_config(&self, config_path: &Path, agent_token: &str) -> Result<(), Value> {
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|_| self.unavailable("Could not write the agent-device config."))?;
        }
        let config = json!({
            "daemon": {
                "baseUrl": format!("{}{AGENT_DEVICE_PATH}", self.gateway_url),
                "authToken": agent_token,
            },
            "stateDir": config_path.parent().map(|dir| dir.to_string_lossy().into_owned()),
        });
        std::fs::write(config_path, config.to_string())
            .map_err(|_| self.unavailable("Could not write the agent-device config."))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(config_path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// `agentDevice`: T3's own agent-device CLI against the lease's session;
    /// its failure message is the reason.
    async fn agent_device(
        &self,
        cli: Cli<'_>,
        session: &str,
        config_path: &Path,
        args: &[&str],
        working_directory: Option<&Path>,
        timeout_ms: u64,
    ) -> Result<String, Value> {
        let runner = Runner::local()
            .with_env("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1")
            .with_working_directory(working_directory.map(Path::to_path_buf));
        let entry = cli.entry.to_string_lossy().into_owned();
        let config = config_path.to_string_lossy().into_owned();
        let mut argv: Vec<&str> = vec![&entry];
        argv.extend(args.iter().copied());
        argv.extend(["--session", session, "--config", &config, "--json"]);
        let result = runner
            .run_with(
                &cli.node.to_string_lossy(),
                &argv,
                &Options::timeout(timeout_ms),
            )
            .await;
        if result.code == 0 {
            return Ok(result.stdout);
        }
        Err(self.unavailable(&describe_cli_failure(
            &result.stdout,
            args.first().copied().unwrap_or("run"),
            result.code,
        )))
    }

    /// `open`: write the session's config, connect the CLI to the gateway's
    /// agent-device front, open the device and read the lease the CLI
    /// recorded.
    pub async fn open(
        &self,
        cli: Cli<'_>,
        device: &HostDevice,
        agent_token: &str,
        workspace_root: Option<&Path>,
        suffix: &str,
    ) -> Result<String, Value> {
        if self.lease_for(&device.id).is_some() {
            return Ok(device.id.clone());
        }
        let Some((platform, model, os_version)) = parse_catalog_id(&device.id) else {
            let reason = "This Simlock device is no longer leased. Open it again from the list.";
            return Err(errors::boot_failed(
                &self.id,
                &device.id,
                errors::BootReason::LaunchFailed,
                Some(reason),
                json!(reason),
            ));
        };
        self.reserve()?;
        let session = format!("t3-{suffix}");
        let dir = self.host_dir().join(suffix);
        let config_path = dir.join("agent-device.json");
        self.write_config(&config_path, agent_token)?;
        // agent-device ties installs to the directory that opened the session.
        let install_directory = workspace_root
            .and_then(|root| std::fs::canonicalize(root).ok())
            .unwrap_or_else(|| dir.clone());
        let base_url = format!("{}{AGENT_DEVICE_PATH}", self.gateway_url);
        self.agent_device(
            cli,
            &session,
            &config_path,
            &["connect", "proxy", "--daemon-base-url", &base_url],
            None,
            REQUEST_TIMEOUT.as_millis() as u64,
        )
        .await?;
        let mut open_args: Vec<&str> = vec!["open", "--platform", &platform, "--device", &model];
        if let Some(version) = &os_version {
            open_args.extend(["--physical", "--os", version]);
        }
        let opened = self
            .agent_device(
                cli,
                &session,
                &config_path,
                &open_args,
                Some(&install_directory),
                OPEN_TIMEOUT_MS,
            )
            .await;
        if let Err(error) = opened {
            // A failed open may still hold a lease: close the session either
            // way.
            let _ = self
                .agent_device(
                    cli,
                    &session,
                    &config_path,
                    &["close"],
                    None,
                    REQUEST_TIMEOUT.as_millis() as u64,
                )
                .await;
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        let record = dir
            .join("remote-connections")
            .join(format!("{session}.json"));
        let lease_id = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| {
                value
                    .get("leaseId")?
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
            })
            .ok_or_else(|| self.unavailable("agent-device recorded no Simlock lease."))?;
        let lease = Lease {
            lease_id: lease_id.clone(),
            platform,
            physical: device.physical,
            name: model,
            version: device.version.clone(),
            session,
            dir,
            config_path,
            install_directory,
            token: agent_token.to_owned(),
        };
        self.leases
            .lock()
            .expect("the lease lock")
            .insert(lease_id.clone(), lease);
        Ok(lease_id)
    }

    /// `release`: end the lease through its session, or over HTTP when the
    /// session is gone.
    pub async fn close(&self, cli: Cli<'_>, device_id: &str) -> Result<(), Value> {
        let Some(lease) = self.lease_for(device_id) else {
            return Ok(());
        };
        let closed = self
            .agent_device(
                cli,
                &lease.session,
                &lease.config_path,
                &["close"],
                None,
                REQUEST_TIMEOUT.as_millis() as u64,
            )
            .await;
        if closed.is_err() {
            let _ = self
                .request(
                    &lease.token,
                    "DELETE",
                    &format!("/v1/leases/{}", encode_component(&lease.lease_id)),
                    None,
                )
                .await;
        }
        self.leases
            .lock()
            .expect("the lease lock")
            .remove(device_id);
        let _ = std::fs::remove_dir_all(&lease.dir);
        Ok(())
    }

    /// `renewLoop`'s one renewal. It sends no `ttlMs`: Simlock then keeps the
    /// lease's own length, while one above the gateway's `lease.maxTtlMs` is
    /// refused rather than shortened.
    pub async fn renew(&self, lease: &Lease) -> Result<bool, Failure> {
        let path = format!("/v1/leases/{}/renew", encode_component(&lease.lease_id));
        match self
            .request(&lease.token, "POST", &path, Some(&json!({})))
            .await
        {
            Ok(_) => Ok(true),
            // Simlock ended it (lease_lost, an agent's close, or its TTL):
            // stop listing it.
            Err(Failure::Status(404)) | Err(Failure::Status(409)) => {
                self.leases
                    .lock()
                    .expect("the lease lock")
                    .remove(&lease.lease_id);
                Ok(false)
            }
            Err(failure) => Err(failure),
        }
    }

    /// Simlock ends leases at their limits, so a device the host stops listing
    /// drops its session.
    pub fn ends_devices(&self) -> bool {
        true
    }
}

/// `describeCliFailure`: agent-device's own `--json` failure, or the exit code.
fn describe_cli_failure(stdout: &str, command: &str, code: i64) -> String {
    let failure = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|value| value.get("error").cloned());
    let Some(error) = failure else {
        return format!("agent-device {command} failed (exit code {code}).");
    };
    let Some(message) = error.get("message").and_then(Value::as_str) else {
        return format!("agent-device {command} failed (exit code {code}).");
    };
    let mut parts = vec![message.to_owned()];
    if let Some(hint) = error.get("hint").and_then(Value::as_str) {
        parts.push(hint.to_owned());
    }
    // `line` holds the daemon's raw response when agent-device could not parse
    // it.
    if let Some(line) = error
        .get("details")
        .and_then(|details| details.get("line"))
        .and_then(Value::as_str)
    {
        let truncated: String = line.chars().take(300).collect();
        parts.push(format!("The daemon answered: {truncated}"));
    }
    if let Some(log) = error.get("logPath").and_then(Value::as_str) {
        parts.push(format!("Log: {log}"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_token_needs_an_agent_device_base_url() {
        assert_eq!(
            machine_token(
                Some("https://gateway.example.ts.net:4700/v1/agent-device/"),
                Some("tok")
            ),
            Some((
                "https://gateway.example.ts.net:4700".to_owned(),
                "tok".to_owned()
            ))
        );
        // Another daemon's URL is not a Simlock gateway.
        assert_eq!(
            machine_token(Some("http://127.0.0.1:9000"), Some("tok")),
            None
        );
        assert_eq!(
            machine_token(Some("https://g/v1/agent-device"), Some("  ")),
            None
        );
        assert_eq!(machine_token(None, Some("tok")), None);
    }

    #[test]
    fn a_saved_token_serves_only_its_own_gateway() {
        let token = SecretValue::Literal("saved".to_owned());
        let resolved = resolve_token(
            "https://gateway.example.ts.net:4700",
            Some(("https://gateway.example.ts.net:4700/", &token)),
        )
        .expect("resolved");
        assert_eq!(resolved, Some(("saved".to_owned(), Source::Settings)));
        // A URL being edited never receives it.
        let other = resolve_token(
            "https://other.example:4700",
            Some(("https://gateway.example.ts.net:4700", &token)),
        )
        .expect("resolved");
        assert_eq!(other, None);
    }

    #[test]
    fn an_unreadable_saved_secret_fails_rather_than_falling_back() {
        let token = SecretValue::Reference {
            provider: "1password".to_owned(),
            reference: "op://x".to_owned(),
        };
        let error = resolve_token("https://g.example", Some(("https://g.example", &token)))
            .expect_err("unresolved");
        assert_eq!(error["_tag"], json!("SettingsSecretUnresolvedError"));
    }

    #[test]
    fn a_gateway_failure_never_quotes_the_gateways_own_text() {
        assert_eq!(
            describe_gateway_failure(Failure::TimedOut, "https://g", "Lab"),
            "Could not reach the Simlock gateway at https://g."
        );
        assert_eq!(
            describe_gateway_failure(Failure::Status(403), "https://g", "Lab"),
            "The Simlock gateway refused the agent token for Lab."
        );
        assert_eq!(
            describe_gateway_failure(Failure::Status(500), "https://g", "Lab"),
            "The Simlock gateway at https://g answered HTTP 500."
        );
        assert_eq!(
            describe_gateway_failure(Failure::Unreadable, "https://g", "Lab"),
            "The Simlock gateway at https://g sent an answer T3 could not read."
        );
    }

    #[test]
    fn a_catalogue_id_round_trips_its_os_version() {
        let virtual_id = catalog_id("ios", "iPhone 16 Pro", None);
        assert_eq!(virtual_id, "simlock:ios:iPhone 16 Pro");
        assert_eq!(
            parse_catalog_id(&virtual_id),
            Some(("ios".to_owned(), "iPhone 16 Pro".to_owned(), None))
        );
        let phone_id = catalog_id("android", "Pixel 8", Some("14"));
        assert_eq!(phone_id, "simlock:android@14:Pixel 8");
        assert_eq!(
            parse_catalog_id(&phone_id),
            Some((
                "android".to_owned(),
                "Pixel 8".to_owned(),
                Some("14".to_owned())
            ))
        );
        // A colon in the version is encoded, so the model still parses.
        let odd = catalog_id("ios", "iPad", Some("18.0:beta"));
        assert_eq!(
            parse_catalog_id(&odd),
            Some((
                "ios".to_owned(),
                "iPad".to_owned(),
                Some("18.0:beta".to_owned())
            ))
        );
        assert_eq!(parse_catalog_id("simlock:web:thing"), None);
        assert_eq!(parse_catalog_id("other:ios:thing"), None);
        assert_eq!(parse_catalog_id("simlock:ios:"), None);
    }

    #[test]
    fn a_platform_version_names_its_os() {
        assert_eq!(platform_version("ios", Some("18.0")), "iOS 18.0");
        assert_eq!(platform_version("android", None), "Android");
    }

    #[test]
    fn virtual_models_skip_what_no_worker_can_make() {
        let catalog = json!({"platforms": [
            {
                "platform": "ios",
                "modelRuntimes": {
                    "iPhone 16": ["17.0", "18.0"],
                    "No runtimes": [],
                    "No workers": ["18.0"],
                    "Watch": ["18.0"],
                },
                "modelClasses": {"Watch": "watch"},
                "modelWorkers": {"No workers": []},
            },
            {"platform": "android", "modelRuntimes": {"Pixel 8": ["14"]}, "virtualDevices": false},
            {"platform": "web", "modelRuntimes": {"Chrome": ["1"]}},
        ]});
        let devices = SimlockHost::virtual_devices(&catalog);
        let ids: Vec<&str> = devices.iter().map(|device| device.id.as_str()).collect();
        assert_eq!(ids, vec!["simlock:ios:iPhone 16"]);
        // The last runtime is the version shown.
        assert_eq!(devices[0].version, "iOS 18.0");
        assert!(!devices[0].physical);
    }

    #[test]
    fn a_cli_failure_reads_as_the_original_writes_it() {
        let json = r#"{"error":{"message":"No device free.","hint":"Try later.","logPath":"/tmp/a.log","details":{"line":"garbage"}}}"#;
        assert_eq!(
            describe_cli_failure(json, "open", 1),
            "No device free. Try later. The daemon answered: garbage Log: /tmp/a.log"
        );
        assert_eq!(
            describe_cli_failure("not json", "open", 7),
            "agent-device open failed (exit code 7)."
        );
    }

    fn host(state_dir: &Path) -> SimlockHost {
        SimlockHost::new("lab", "Lab", "https://g.example/", 1, 60, state_dir)
    }

    #[test]
    fn the_lease_limit_is_refused_with_what_to_do() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let host = host(directory.path());
        host.reserve().expect("the first lease");
        host.leases.lock().unwrap().insert(
            "lease-1".to_owned(),
            Lease {
                lease_id: "lease-1".to_owned(),
                platform: "ios".to_owned(),
                physical: true,
                name: "iPhone 16".to_owned(),
                version: "iOS 18.0".to_owned(),
                session: "t3-abc".to_owned(),
                dir: directory.path().join("abc"),
                config_path: directory.path().join("abc/agent-device.json"),
                install_directory: directory.path().to_path_buf(),
                token: "tok".to_owned(),
            },
        );
        let error = host.reserve().expect_err("over the limit");
        assert_eq!(
            error["message"],
            json!(
                "Lab is unavailable: Lab is limited to 1 open lease. Close one in the Device panel first."
            )
        );
        // A held lease is listed as booted and keeps its platform available.
        let devices = host.with_leases(Vec::new());
        assert_eq!(devices.len(), 1);
        assert!(devices[0].booted);
        assert_eq!(host.leased_platforms(), vec!["ios".to_owned()]);
    }

    #[test]
    fn the_gateway_url_loses_its_trailing_slash() {
        let directory = tempfile::tempdir().expect("a temp dir");
        assert_eq!(host(directory.path()).gateway_url, "https://g.example");
    }

    #[test]
    fn the_agent_device_config_holds_the_gateways_front_and_is_private() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let host = host(directory.path());
        let config_path = directory.path().join("abc").join("agent-device.json");
        host.write_config(&config_path, "tok").expect("written");
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).expect("read"))
                .expect("json");
        assert_eq!(
            written["daemon"]["baseUrl"],
            json!("https://g.example/v1/agent-device")
        );
        assert_eq!(written["daemon"]["authToken"], json!("tok"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&config_path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_simlock_host_reports_the_platforms_it_is_given() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let summary = host(directory.path()).summary(&["ios"]);
        assert_eq!(summary["kind"], json!("simlock"));
        assert_eq!(summary["platforms"].as_array().unwrap().len(), 1);
        assert_eq!(summary["platforms"][0]["platform"], json!("ios"));
    }

    #[tokio::test]
    async fn closing_a_device_that_holds_no_lease_does_nothing() {
        let directory = tempfile::tempdir().expect("a temp dir");
        host(directory.path())
            .close(
                Cli {
                    node: Path::new("node"),
                    entry: Path::new("cli.mjs"),
                },
                "lease-1",
            )
            .await
            .expect("a no-op");
    }
}
