//! Cloud speech: dictation (speech-to-text) and the hosted read-aloud
//! catalogs through OpenAI, xAI, OpenRouter and ElevenLabs, as
//! apps/server/src/speech/CloudSpeech.ts, speech/OpenRouterSignIn.ts and the
//! cloud routes of speech/http.ts serve them.
//!
//! Keys come from `cloudSpeechCredentials` in settings, never from the
//! environment. Every vendor call crosses [`Transport`]; the real one is
//! [`CurlTransport`]. Not ported: streaming synthesis (its MP3 encoding, word
//! alignment and token-served audio), the local word-timing model a catalog
//! may offer, and resolving secret references, which read as unreadable.

mod audio;
mod sign_in;
mod text;
mod transport;
mod vendor;

use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use super::settings::{
    SECRET_REDACTED, set_cloud_speech_credential,
    store::{self as settings_store, SettingsError},
};
use super::{Dispatch, ServiceContext, missing_scope};

pub use audio::{
    CustomWord, MAX_TRANSCRIBE_BODY_BYTES, Options, decode_options, decode_request, wave,
};
pub use sign_in::Outcome as SignInOutcome;
pub use text::{apply_speech_aliases, remove_speech_filler_words};
pub use transport::{
    Body, CurlTransport, FormPart, Transport, TransportError, VendorRequest, VendorResponse,
    multipart,
};
pub use vendor::{SynthesisInput, is_model_id};

const ORCHESTRATION_OPERATE: &str = "orchestration:operate";
const SETTINGS_WRITE: &str = "settings:write";
const PROVIDERS_MANAGE: &str = "providers:manage";
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const CATALOG_TTL: Duration = Duration::from_secs(10 * 60);
/// `readSynthesisBody`'s limit for a synthesis catalog.
const MAX_CATALOG_BYTES: usize = 1024 * 1024;

/// `CloudSpeechProvider`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    OpenAi,
    Xai,
    OpenRouter,
    ElevenLabs,
}

impl Provider {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "openai" => Self::OpenAi,
            "xai" => Self::Xai,
            "openrouter" => Self::OpenRouter,
            "elevenlabs" => Self::ElevenLabs,
            _ => return None,
        })
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Xai => "xai",
            Self::OpenRouter => "openrouter",
            Self::ElevenLabs => "elevenlabs",
        }
    }
}

/// `CloudSpeechSynthesisProvider`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthesisProvider {
    Xai,
    OpenRouter,
    ElevenLabs,
}

impl SynthesisProvider {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "xai" => Self::Xai,
            "openrouter" => Self::OpenRouter,
            "elevenlabs" => Self::ElevenLabs,
            _ => return None,
        })
    }

    pub fn id(self) -> &'static str {
        self.key_provider().id()
    }

    fn key_provider(self) -> Provider {
        match self {
            Self::Xai => Provider::Xai,
            Self::OpenRouter => Provider::OpenRouter,
            Self::ElevenLabs => Provider::ElevenLabs,
        }
    }

    /// `READ_ALOUD_LABELS`.
    fn label(self) -> &'static str {
        match self {
            Self::Xai => "Grok TTS",
            Self::OpenRouter => "OpenRouter",
            Self::ElevenLabs => "ElevenLabs",
        }
    }

    /// The catalog fields a backend declares before its models are known.
    fn catalog(self) -> Value {
        match self {
            Self::Xai => json!({
                "defaultModel": "grok-tts", "apiKeyProvider": "xai",
                "supportsModelSelection": true, "supportsVoiceSelection": true,
                "speedAppliedByProvider": true,
            }),
            Self::OpenRouter => json!({
                "defaultModel": "", "apiKeyProvider": "openrouter",
                "supportsModelSelection": true, "supportsVoiceSelection": true,
                "speedAppliedByProvider": false,
            }),
            Self::ElevenLabs => json!({
                "defaultModel": vendor::ELEVENLABS_DEFAULT_MODEL, "apiKeyProvider": "elevenlabs",
                "supportsModelSelection": true, "supportsVoiceSelection": true,
                "speedAppliedByProvider": false, "wordTimings": "provider",
            }),
        }
    }
}

/// `CloudSpeechError`; its cause never reaches the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloudSpeechError {
    pub provider: Provider,
    pub reason: &'static str,
}

impl CloudSpeechError {
    fn new(provider: Provider, reason: &'static str) -> Self {
        Self { provider, reason }
    }

    pub fn to_wire(&self) -> Value {
        json!({"_tag": "CloudSpeechError", "provider": self.provider.id(), "reason": self.reason})
    }
}

/// `SpeechSynthesisError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SynthesisError {
    pub provider: SynthesisProvider,
    pub reason: &'static str,
}

impl SynthesisError {
    fn new(provider: SynthesisProvider, reason: &'static str) -> Self {
        Self { provider, reason }
    }

    pub fn to_wire(&self) -> Value {
        json!({"_tag": "SpeechSynthesisError", "provider": self.provider.id(), "reason": self.reason})
    }

    /// `SpeechSynthesisError.message`.
    pub fn message(&self) -> String {
        let name = self.provider.label();
        match self.reason {
            "missing-key" => format!("Add your {name} API key in Settings → Voice."),
            "unreadable-key" => format!(
                "Unlock the API key vault on the selected environment. No text was sent to {name}."
            ),
            "key-changed" => format!("The {name} API key changed. Start reading again."),
            "rejected-key" => {
                format!("{name} rejected the API key. Check its permissions and billing.")
            }
            "rate-limit" => format!("{name} reached a usage limit. Try again later."),
            "model-unavailable" => {
                format!("Choose an available {name} speech model in Settings → Voice.")
            }
            "missing-model" => "Download a local speech model in Settings → Voice.".to_owned(),
            _ => format!("{name} could not generate speech. Try again later."),
        }
    }
}

/// Why `transcribe` gave no text.
pub enum TranscribeFailure {
    Cloud(CloudSpeechError),
    /// `SpeechInvalidAudioError`.
    InvalidAudio,
    Settings(SettingsError),
}

/// Why a synthesis piece could not be requested.
pub enum SynthesisFailure {
    Synthesis(SynthesisError),
    Settings(SettingsError),
}

/// `OpenRouterSignInError.reason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignInError {
    pub reason: &'static str,
}

impl SignInError {
    pub fn to_wire(&self) -> Value {
        json!({"_tag": "OpenRouterSignInError", "reason": self.reason})
    }
}

/// A saved credential: a key, or a reference to one in a secret provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    Key(String),
    Reference { provider: String, reference: String },
}

/// `credentials[provider]` as the original's settings service holds it, with
/// a stored key read back in place of the file's marker.
fn credential(state_dir: &Path, provider: Provider) -> Result<Option<Credential>, SettingsError> {
    let loaded = settings_store::load(state_dir)?;
    let value = &loaded.settings["cloudSpeechCredentials"][provider.id()];
    Ok(match value {
        Value::String(text) if text == SECRET_REDACTED => {
            settings_store::stored_voice_secret(state_dir, provider.id()).map(Credential::Key)
        }
        Value::String(text) if text.is_empty() => None,
        Value::String(text) => Some(Credential::Key(text.clone())),
        Value::Object(fields) => match (
            fields.get("provider").and_then(Value::as_str),
            fields.get("reference").and_then(Value::as_str),
        ) {
            (Some(provider), Some(reference)) => Some(Credential::Reference {
                provider: provider.to_owned(),
                reference: reference.to_owned(),
            }),
            _ => None,
        },
        _ => None,
    })
}

/// `CloudSpeechApiKey` as `Schema.is` checks it: printable ASCII without
/// spaces, at most 4096 characters, and not a URL.
fn is_api_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|byte| (b'!'..=b'~').contains(&byte))
    {
        return false;
    }
    let Some((scheme, _)) = key.split_once("://") else {
        return true;
    };
    let mut chars = scheme.chars();
    !(chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn random_bytes(size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).expect("the system random source is available");
    bytes
}

type Cached = Mutex<Option<(Instant, Vec<Value>)>>;

/// The `CloudSpeech` and `OpenRouterSignIn` services: their caches and
/// started sign-ins live as long as this value.
pub struct CloudSpeech<T: Transport> {
    transport: T,
    random: Box<dyn Fn(usize) -> Vec<u8> + Send + Sync>,
    transcription_models: Cached,
    speech_models: Cached,
    sign_ins: Mutex<sign_in::SignIns>,
}

impl<T: Transport> CloudSpeech<T> {
    pub fn new(transport: T) -> Self {
        Self::with_random(transport, random_bytes)
    }

    /// With a chosen source of random bytes for sign-in states and verifiers.
    pub fn with_random(
        transport: T,
        random: impl Fn(usize) -> Vec<u8> + Send + Sync + 'static,
    ) -> Self {
        Self {
            transport,
            random: Box::new(random),
            transcription_models: Mutex::new(None),
            speech_models: Mutex::new(None),
            sign_ins: Mutex::new(sign_in::SignIns::default()),
        }
    }

    fn cached(cache: &Cached) -> Option<Vec<Value>> {
        let cache = cache.lock().ok()?;
        cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() < CATALOG_TTL)
            .map(|(_, models)| models.clone())
    }

    fn remember(cache: &Cached, models: &[Value]) {
        if let Ok(mut cache) = cache.lock() {
            *cache = Some((Instant::now(), models.to_vec()));
        }
    }

    /// `models`: OpenRouter's public transcription catalog, kept ten minutes
    /// once read.
    pub async fn models(&self) -> Result<Vec<Value>, CloudSpeechError> {
        if let Some(models) = Self::cached(&self.transcription_models) {
            return Ok(models);
        }
        let unavailable = CloudSpeechError::new(Provider::OpenRouter, "unavailable");
        let response = self
            .transport
            .send(
                VendorRequest::get(vendor::OPENROUTER_CATALOG_URL),
                CATALOG_TIMEOUT,
            )
            .await
            .map_err(|_| unavailable)?;
        if !(200..300).contains(&response.status) {
            return Err(unavailable);
        }
        let models = vendor::transcription_catalog(&response.body).ok_or(unavailable)?;
        Self::remember(&self.transcription_models, &models);
        Ok(models)
    }

    /// `resolveKey`: the key a credential holds or names, if it is one.
    async fn resolve_key(&self, source: &Credential) -> Result<String, &'static str> {
        let key = match source {
            Credential::Key(key) => key.clone(),
            Credential::Reference {
                provider,
                reference,
            } => self
                .transport
                .resolve_secret(provider, reference)
                .await
                .filter(|secret| !text::js_trim(secret).is_empty())
                .ok_or("unreadable-key")?,
        };
        if is_api_key(&key) {
            Ok(key)
        } else {
            Err("unreadable-key")
        }
    }

    /// `transcribe`: the cleaned-up text of 16 kHz mono Float32 `pcm`.
    pub async fn transcribe(
        &self,
        state_dir: &Path,
        provider: Provider,
        pcm: &[u8],
        options: &Options,
        model: Option<&str>,
    ) -> Result<String, TranscribeFailure> {
        match tokio::time::timeout(
            TRANSCRIBE_TIMEOUT,
            self.transcribe_now(state_dir, provider, pcm, options, model),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(TranscribeFailure::Cloud(CloudSpeechError::new(
                provider,
                "unavailable",
            ))),
        }
    }

    async fn transcribe_now(
        &self,
        state_dir: &Path,
        provider: Provider,
        pcm: &[u8],
        options: &Options,
        model: Option<&str>,
    ) -> Result<String, TranscribeFailure> {
        let fail = |reason| TranscribeFailure::Cloud(CloudSpeechError::new(provider, reason));
        let source = credential(state_dir, provider).map_err(TranscribeFailure::Settings)?;
        let Some(source) = source else {
            return Err(fail("missing-key"));
        };
        let openrouter = provider == Provider::OpenRouter;
        let model = model.unwrap_or_default();
        if openrouter && !is_model_id(model) {
            return Err(fail("model-unavailable"));
        }
        let samples = audio::decode_pcm(pcm).ok_or(TranscribeFailure::InvalidAudio)?;
        let language = text::effective_language(&options.speech_language);
        if openrouter
            && !self
                .models()
                .await
                .map_err(TranscribeFailure::Cloud)?
                .iter()
                .any(|entry| entry["id"] == model)
        {
            return Err(fail("model-unavailable"));
        }
        let key = self.resolve_key(&source).await.map_err(fail)?;
        let request = vendor::authorize(
            vendor::transcription_request(provider, &samples, language, options, model),
            provider,
            &key,
        );
        // A catalog fetch or vault lookup may have outlived the credential it started with.
        match credential(state_dir, provider).map_err(TranscribeFailure::Settings)? {
            Some(current) if current == source => {}
            Some(_) => return Err(fail("key-changed")),
            None => return Err(fail("missing-key")),
        }
        let response = self
            .transport
            .send(request, TRANSCRIBE_TIMEOUT)
            .await
            .map_err(|_| fail("unavailable"))?;
        if !(200..300).contains(&response.status) {
            return Err(fail(match response.status {
                429 => "rate-limit",
                401..=403 => "rejected-key",
                404 if openrouter => "model-unavailable",
                _ => "unavailable",
            }));
        }
        let text = vendor::transcription_text(&response.body).ok_or_else(|| fail("unavailable"))?;
        let corrected = apply_speech_aliases(&text, &options.speech_custom_words);
        let cleaned = if options.speech_remove_filler_words {
            remove_speech_filler_words(
                &corrected,
                Some(language),
                options.speech_correction_word.as_deref(),
            )
        } else {
            corrected
        };
        Ok(text::js_trim(&cleaned).to_owned())
    }

    /// The saved key of a keyed synthesis provider, checked unchanged after
    /// it resolved.
    async fn synthesis_key(
        &self,
        state_dir: &Path,
        provider: SynthesisProvider,
        source: Option<Credential>,
    ) -> Result<String, SynthesisFailure> {
        let fail = |reason| SynthesisFailure::Synthesis(SynthesisError::new(provider, reason));
        let Some(source) = source else {
            return Err(fail("missing-key"));
        };
        let key = self.resolve_key(&source).await.map_err(fail)?;
        let current =
            credential(state_dir, provider.key_provider()).map_err(SynthesisFailure::Settings)?;
        if current.as_ref() != Some(&source) {
            return Err(fail("key-changed"));
        }
        Ok(key)
    }

    /// A catalog body, read only from a 200 within the 1 MiB limit.
    async fn catalog_body(
        &self,
        request: VendorRequest,
        provider: SynthesisProvider,
        on_status: impl Fn(u16) -> &'static str,
    ) -> Result<Vec<u8>, SynthesisError> {
        let response = self
            .transport
            .send(request, CATALOG_TIMEOUT)
            .await
            .map_err(|_| SynthesisError::new(provider, "unavailable"))?;
        if response.status != 200 {
            return Err(SynthesisError::new(provider, on_status(response.status)));
        }
        if response.body.len() > MAX_CATALOG_BYTES {
            return Err(SynthesisError::new(provider, "unavailable"));
        }
        Ok(response.body)
    }

    /// `loadSynthesisModels`.
    async fn load_synthesis_models(
        &self,
        state_dir: &Path,
        provider: SynthesisProvider,
    ) -> Result<Vec<Value>, SynthesisFailure> {
        let unavailable = SynthesisError::new(provider, "unavailable");
        let models = match provider {
            SynthesisProvider::Xai | SynthesisProvider::ElevenLabs => {
                let source = credential(state_dir, provider.key_provider())
                    .map_err(SynthesisFailure::Settings)?;
                let key = self.synthesis_key(state_dir, provider, source).await?;
                let get = |url: &str| {
                    vendor::authorize(VendorRequest::get(url), provider.key_provider(), &key)
                };
                if provider == SynthesisProvider::ElevenLabs {
                    let models = self
                        .catalog_body(get(vendor::ELEVENLABS_MODELS_URL), provider, |status| {
                            synthesis_error_reason(status)
                        })
                        .await
                        .map_err(SynthesisFailure::Synthesis)?;
                    let models = vendor::elevenlabs_models(&models)
                        .ok_or(SynthesisFailure::Synthesis(unavailable))?;
                    let voices = self
                        .catalog_body(get(vendor::ELEVENLABS_VOICES_URL), provider, |status| {
                            synthesis_error_reason(status)
                        })
                        .await
                        .map_err(SynthesisFailure::Synthesis)?;
                    vendor::elevenlabs_synthesis_models(models, &voices)
                } else {
                    let body = self
                        .catalog_body(get(vendor::XAI_VOICES_URL), provider, |_| "unavailable")
                        .await
                        .map_err(SynthesisFailure::Synthesis)?;
                    vendor::xai_synthesis_models(&body)
                }
            }
            SynthesisProvider::OpenRouter => {
                if let Some(models) = Self::cached(&self.speech_models) {
                    return Ok(models);
                }
                let body = self
                    .catalog_body(
                        VendorRequest::get(vendor::OPENROUTER_SPEECH_CATALOG_URL),
                        provider,
                        |_| "unavailable",
                    )
                    .await
                    .map_err(SynthesisFailure::Synthesis)?;
                let models = vendor::openrouter_synthesis_models(&body);
                if let Some(models) = &models {
                    Self::remember(&self.speech_models, models);
                }
                models
            }
        };
        models.ok_or(SynthesisFailure::Synthesis(unavailable))
    }

    /// `synthesisModels`: the catalog, with a failure carried in its `error`.
    pub async fn synthesis_models(
        &self,
        state_dir: &Path,
        provider: SynthesisProvider,
    ) -> Result<Value, SettingsError> {
        let loaded = tokio::time::timeout(
            CATALOG_TIMEOUT,
            self.load_synthesis_models(state_dir, provider),
        )
        .await
        .unwrap_or(Err(SynthesisFailure::Synthesis(SynthesisError::new(
            provider,
            "unavailable",
        ))));
        let mut catalog = provider.catalog();
        match loaded {
            Ok(models) => {
                let default = if provider == SynthesisProvider::OpenRouter
                    && models
                        .iter()
                        .any(|model| model["id"] == vendor::OPENROUTER_DEFAULT_SYNTHESIS_MODEL)
                {
                    json!(vendor::OPENROUTER_DEFAULT_SYNTHESIS_MODEL)
                } else if catalog["defaultModel"] != "" {
                    catalog["defaultModel"].clone()
                } else {
                    models
                        .first()
                        .map_or(json!(""), |model| model["id"].clone())
                };
                catalog["defaultModel"] = default;
                catalog["models"] = Value::Array(models);
            }
            Err(SynthesisFailure::Synthesis(error)) => {
                catalog["models"] = json!([]);
                catalog["error"] = json!(error.message());
            }
            Err(SynthesisFailure::Settings(error)) => return Err(error),
        }
        Ok(catalog)
    }

    /// The vendor request for one piece of read-aloud text and its reply, as
    /// `synthesizePiece` sends it, up to the audio: a 2xx reply comes back
    /// whole, since streaming, MP3 encoding and word timing are not ported.
    pub async fn synthesis_piece(
        &self,
        state_dir: &Path,
        provider: SynthesisProvider,
        input: &SynthesisInput,
    ) -> Result<VendorResponse, SynthesisFailure> {
        let fail = |reason| SynthesisFailure::Synthesis(SynthesisError::new(provider, reason));
        let source =
            credential(state_dir, provider.key_provider()).map_err(SynthesisFailure::Settings)?;
        let mut catalog_voice = None;
        if provider == SynthesisProvider::OpenRouter {
            if input.model.is_empty() {
                return Err(fail("model-unavailable"));
            }
            if input.voice.is_empty() {
                let models = self.load_synthesis_models(state_dir, provider).await?;
                catalog_voice = models
                    .iter()
                    .find(|model| model["id"] == input.model.as_str())
                    .and_then(|model| model["voices"][0].as_str().map(str::to_owned));
            }
        }
        let request = vendor::synthesis_request(provider, input, catalog_voice.as_deref());
        let key = self.synthesis_key(state_dir, provider, source).await?;
        let request = vendor::authorize(request, provider.key_provider(), &key);
        let response = self
            .transport
            .send(request, TRANSCRIBE_TIMEOUT)
            .await
            .map_err(|_| fail("unavailable"))?;
        if !(200..300).contains(&response.status) {
            return Err(fail(synthesis_error_reason(response.status)));
        }
        Ok(response)
    }

    /// `OpenRouterSignIn.start`.
    pub fn start_sign_in(&self, callback_url: Option<&str>, label: &str) -> (String, String) {
        let mut sign_ins = self
            .sign_ins
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        sign_ins.start(callback_url, label, now_ms(), &*self.random)
    }

    /// `OpenRouterSignIn.finish`: exchanges the code for a key and saves it.
    pub async fn finish_sign_in(
        &self,
        state_dir: &Path,
        state: &str,
        code: &str,
    ) -> Result<(), SignInError> {
        let (known, verifier) = self
            .sign_ins
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take(state, now_ms());
        let result = match verifier {
            None => Err("expired"),
            Some(verifier) => self.exchange(state_dir, code, &verifier).await,
        };
        if known {
            let outcome = match result {
                Ok(()) => SignInOutcome::SignedIn,
                Err("rejected") => SignInOutcome::Rejected,
                Err("expired") => SignInOutcome::Expired,
                Err(_) => SignInOutcome::Unavailable,
            };
            self.sign_ins
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .finish(state, outcome, now_ms());
        }
        result.map_err(|reason| SignInError { reason })
    }

    async fn exchange(
        &self,
        state_dir: &Path,
        code: &str,
        verifier: &str,
    ) -> Result<(), &'static str> {
        let request = VendorRequest::post_json(
            sign_in::EXCHANGE_URL,
            json!({"code": code, "code_verifier": verifier, "code_challenge_method": "S256"}),
        );
        let response = self
            .transport
            .send(request, TRANSCRIBE_TIMEOUT)
            .await
            .map_err(|_| "unavailable")?;
        if response.status == 400 || response.status == 403 {
            return Err("rejected");
        }
        if !(200..300).contains(&response.status) {
            return Err("unavailable");
        }
        let key = vendor::exchanged_key(&response.body).ok_or("unavailable")?;
        set_cloud_speech_credential(state_dir, "openrouter", json!(key))
            .await
            .map_err(|_| "unavailable")
    }

    /// `OpenRouterSignIn.status`.
    pub fn sign_in_status(&self, state: &str) -> &'static str {
        self.sign_ins
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .status(state, now_ms())
    }
}

/// `synthesisErrorReason`.
fn synthesis_error_reason(status: u16) -> &'static str {
    match status {
        401 | 403 => "rejected-key",
        429 => "rate-limit",
        _ => "unavailable",
    }
}

/// How a cloud speech route answers when it does not succeed, as the
/// original's HTTP API layer encodes each error.
#[derive(Clone, Debug, PartialEq)]
pub enum RouteFailure {
    /// `HttpApiSchemaError` for params, query or payload: an empty 400.
    Decode,
    /// `EnvironmentRequestInvalidError` with this reason: 400.
    Invalid(&'static str),
    /// `EnvironmentScopeRequiredError` for this permission: 403.
    Scope(&'static str),
    /// A tagged service error such as `CloudSpeechError`: 422.
    Tagged(Value),
    /// `EnvironmentInternalError` (`internal_error`): 500.
    Internal,
}

impl RouteFailure {
    pub fn status(&self) -> u16 {
        match self {
            Self::Decode | Self::Invalid(_) => 400,
            Self::Scope(_) => 403,
            Self::Tagged(_) => 422,
            Self::Internal => 500,
        }
    }

    /// The JSON body, or `None` for an empty one.
    pub fn body(&self, trace_id: &str) -> Option<Value> {
        match self {
            Self::Decode => None,
            Self::Invalid(reason) => Some(json!({
                "_tag": "EnvironmentRequestInvalidError", "code": "invalid_request",
                "reason": reason, "traceId": trace_id,
            })),
            Self::Scope(permission) => {
                let Dispatch::Failure(denied) = missing_scope(permission) else {
                    unreachable!("missing_scope is a failure");
                };
                Some(json!({
                    "_tag": "EnvironmentScopeRequiredError", "code": "insufficient_scope",
                    "requiredScope": denied["requiredScope"],
                    "requiredPermission": permission, "traceId": trace_id,
                }))
            }
            Self::Tagged(error) => Some(error.clone()),
            Self::Internal => Some(json!({
                "_tag": "EnvironmentInternalError", "code": "internal_error",
                "reason": "internal_error", "traceId": trace_id,
            })),
        }
    }
}

fn guard(ctx: &ServiceContext, scope: &'static str) -> Result<(), RouteFailure> {
    if ctx.has_scope(scope) {
        Ok(())
    } else {
        Err(RouteFailure::Scope(scope))
    }
}

/// `query.model` as `Schema.Struct({ model: optionalKey(CloudSpeechModelId) })`
/// decodes the parsed search parameters: a repeated key is an array and fails.
fn query_model(query: Option<&str>) -> Result<Option<String>, RouteFailure> {
    let models: Vec<String> = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == "model")
        .map(|(_, value)| value.into_owned())
        .collect();
    match models.as_slice() {
        [] => Ok(None),
        [model] if is_model_id(model) => Ok(Some(model.clone())),
        _ => Err(RouteFailure::Decode),
    }
}

/// The key `setCloudKey` was sent: `NullOr(Union([RedactedFromValue(CloudSpeechApiKey), SecretReference]))`.
fn decode_key(payload: &[u8]) -> Result<Value, RouteFailure> {
    let payload: Value = serde_json::from_slice(payload).map_err(|_| RouteFailure::Decode)?;
    let key = payload
        .as_object()
        .and_then(|fields| fields.get("key"))
        .ok_or(RouteFailure::Decode)?;
    match key {
        Value::Null => Ok(json!("")),
        Value::String(key) => {
            let key = text::js_trim(key);
            if is_api_key(key) {
                Ok(json!(key))
            } else {
                Err(RouteFailure::Decode)
            }
        }
        Value::Object(fields) => {
            let field = |name: &str, max: usize| {
                let value = text::js_trim(fields.get(name)?.as_str()?);
                (!value.is_empty() && text::js_length(value) <= max).then(|| value.to_owned())
            };
            let provider = field("provider", 64).filter(|provider| {
                provider.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && provider
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            });
            let reference =
                field("reference", 1024).filter(|reference| !reference.contains(['\r', '\n']));
            match (provider, reference) {
                (Some(provider), Some(reference)) => {
                    Ok(json!({"provider": provider, "reference": reference}))
                }
                _ => Err(RouteFailure::Decode),
            }
        }
        _ => Err(RouteFailure::Decode),
    }
}

/// `POST /api/voice/cloud/:provider/key` (`setCloudKey`): saving a key needs
/// what the same settings patch would, so a reference also needs
/// `providers:manage`.
pub async fn route_set_key(
    ctx: &ServiceContext,
    provider: &str,
    payload: &[u8],
) -> Result<(), RouteFailure> {
    let provider = Provider::parse(provider).ok_or(RouteFailure::Decode)?;
    let value = decode_key(payload)?;
    guard(ctx, SETTINGS_WRITE)?;
    if value.is_object() {
        guard(ctx, PROVIDERS_MANAGE)?;
    }
    set_cloud_speech_credential(&ctx.state_dir, provider.id(), value)
        .await
        .map_err(|_| RouteFailure::Internal)
}

/// `GET /api/voice/cloud/openrouter/models` (`cloudModels`).
pub async fn route_cloud_models<T: Transport>(
    speech: &CloudSpeech<T>,
    ctx: &ServiceContext,
) -> Result<Value, RouteFailure> {
    guard(ctx, ORCHESTRATION_OPERATE)?;
    let models = tokio::time::timeout(CATALOG_TIMEOUT, speech.models())
        .await
        .unwrap_or(Err(CloudSpeechError::new(
            Provider::OpenRouter,
            "unavailable",
        )))
        .map_err(|error| RouteFailure::Tagged(error.to_wire()))?;
    Ok(json!({"models": models}))
}

/// `POST /api/voice/cloud/:provider/transcribe` (`transcribeCloud`), once the
/// body limit has passed.
pub async fn route_transcribe<T: Transport>(
    speech: &CloudSpeech<T>,
    ctx: &ServiceContext,
    provider: &str,
    query: Option<&str>,
    body: &[u8],
) -> Result<Value, RouteFailure> {
    let provider = Provider::parse(provider).ok_or(RouteFailure::Decode)?;
    let model = query_model(query)?;
    guard(ctx, ORCHESTRATION_OPERATE)?;
    let (options, pcm) = decode_request(body).ok_or(RouteFailure::Invalid("invalid_audio"))?;
    match speech
        .transcribe(&ctx.state_dir, provider, pcm, &options, model.as_deref())
        .await
    {
        Ok(text) => Ok(json!({"text": text})),
        Err(TranscribeFailure::Cloud(error)) => Err(RouteFailure::Tagged(error.to_wire())),
        Err(TranscribeFailure::InvalidAudio) => Err(RouteFailure::Invalid("invalid_audio")),
        Err(TranscribeFailure::Settings(_)) => Err(RouteFailure::Internal),
    }
}

/// `GET /api/voice/synthesis/:provider/models` (`synthesisModels`) for the
/// hosted providers. `None` for `local`, whose models are not ported.
pub async fn route_synthesis_models<T: Transport>(
    speech: &CloudSpeech<T>,
    ctx: &ServiceContext,
    provider: &str,
) -> Option<Result<Value, RouteFailure>> {
    if provider == "local" {
        return None;
    }
    let Some(provider) = SynthesisProvider::parse(provider) else {
        return Some(Err(RouteFailure::Decode));
    };
    if let Err(denied) = guard(ctx, ORCHESTRATION_OPERATE) {
        return Some(Err(denied));
    }
    Some(
        speech
            .synthesis_models(&ctx.state_dir, provider)
            .await
            .map_err(|_| RouteFailure::Internal),
    )
}
