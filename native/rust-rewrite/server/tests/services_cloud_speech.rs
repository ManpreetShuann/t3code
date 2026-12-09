//! Cloud speech against server/fixtures/cloud-speech-wire.json, which
//! tools/verify-cloud-speech-wire.mjs captures from the original's own
//! CloudSpeech and OpenRouterSignIn services through a recording fake fetch.
//! No test here reaches a vendor: every request goes to [`Fake`].

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{Body as HttpBody, to_bytes},
    http::{Request, StatusCode, header},
};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use t3_native_server::{
    auth::{BrowserAuth, routes},
    services::{
        Lane, ServiceContext,
        cloud_speech::{
            self, Body, CloudSpeech, CustomWord, FormPart, Provider, RouteFailure,
            SynthesisFailure, SynthesisInput, SynthesisProvider, TranscribeFailure, Transport,
            TransportError, VendorRequest, VendorResponse, apply_speech_aliases, decode_options,
            decode_request, remove_speech_filler_words,
        },
    },
};
use tower::ServiceExt;
use uuid::Uuid;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/cloud-speech-wire.json")).unwrap()
}

fn base64(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

/// Answers each request with the next queued reply and records it.
#[derive(Clone, Default)]
struct Fake {
    replies: Arc<Mutex<VecDeque<VendorResponse>>>,
    sent: Arc<Mutex<Vec<VendorRequest>>>,
    resolved: Option<String>,
    /// Runs while a secret reference resolves, as a vault lookup could outlive a key.
    on_resolve: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Fake {
    fn new(replies: &Value, resolved: Option<String>) -> Self {
        let replies = replies
            .as_array()
            .unwrap()
            .iter()
            .map(|reply| VendorResponse {
                status: reply["status"].as_u64().unwrap() as u16,
                body: reply["body"].as_str().unwrap().as_bytes().to_vec(),
            })
            .collect();
        Self {
            replies: Arc::new(Mutex::new(replies)),
            resolved,
            ..Self::default()
        }
    }

    fn recorded(&self) -> Value {
        Value::Array(self.sent.lock().unwrap().iter().map(recorded).collect())
    }
}

impl Transport for Fake {
    async fn send(
        &self,
        request: VendorRequest,
        _timeout: Duration,
    ) -> Result<VendorResponse, TransportError> {
        self.sent.lock().unwrap().push(request);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(TransportError)
    }

    async fn resolve_secret(&self, _provider: &str, _reference: &str) -> Option<String> {
        if let Some(hook) = &self.on_resolve {
            hook();
        }
        self.resolved.clone()
    }
}

/// A request in the fixture's shape: sorted headers, form parts with file digests.
fn recorded(request: &VendorRequest) -> Value {
    let mut headers = request.headers.clone();
    headers.sort();
    let body = match &request.body {
        Body::Empty => Value::Null,
        Body::Json(value) => json!({"json": value}),
        Body::Form(parts) => json!({"form": parts.iter().map(|part| match part {
            FormPart::Text { name, value } => json!([name, value]),
            FormPart::File { name, filename, content_type, bytes } => json!([name, {
                "file": filename, "type": content_type, "size": bytes.len(),
                "sha256": hex::encode(Sha256::digest(bytes)),
            }]),
        }).collect::<Vec<_>>()}),
    };
    json!({
        "method": request.method, "url": request.url,
        "headers": headers.iter().map(|(name, value)| json!([name, value])).collect::<Vec<_>>(),
        "body": body, "redirect": "error",
    })
}

/// A state directory whose settings hold these cloud speech credentials;
/// typed keys move to the secret store on first load, as in the original.
fn state_with(credentials: &Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        json!({"cloudSpeechCredentials": credentials}).to_string(),
    )
    .unwrap();
    dir
}

fn context(dir: &Path, scopes: &[&str]) -> ServiceContext {
    Lane {
        state_dir: dir.to_path_buf(),
        workspace_root: dir.to_path_buf(),
    }
    .context(scopes)
}

fn transcribe_outcome(result: Result<String, TranscribeFailure>) -> Value {
    match result {
        Ok(text) => json!({"ok": text}),
        Err(TranscribeFailure::Cloud(error)) => json!({"error": error.to_wire()}),
        Err(TranscribeFailure::InvalidAudio) => {
            json!({"error": {"_tag": "SpeechInvalidAudioError"}})
        }
        Err(TranscribeFailure::Settings(_)) => panic!("settings failed"),
    }
}

#[tokio::test]
async fn transcription_matches_the_original_requests_and_results() {
    for case in fixture()["transcribe"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = state_with(&case["credentials"]);
        let fake = Fake::new(
            &case["replies"],
            case["resolved"].as_str().map(str::to_owned),
        );
        let speech = CloudSpeech::new(fake.clone());
        let options = decode_options(&case["options"]).expect(name);
        let provider = Provider::parse(case["provider"].as_str().unwrap()).unwrap();
        let result = speech
            .transcribe(
                dir.path(),
                provider,
                &base64(case["pcmBase64"].as_str().unwrap()),
                &options,
                case["model"].as_str(),
            )
            .await;
        assert_eq!(transcribe_outcome(result), case["result"], "{name}");
        assert_eq!(fake.recorded(), case["requests"], "{name}");
    }
}

#[tokio::test]
async fn a_key_that_changes_while_it_resolves_is_not_sent() {
    let reference = json!({"provider": "work", "reference": "op://Work/Voice/key"});
    let dir = state_with(&json!({"xai": reference}));
    let settings = dir.path().join("settings.json");
    let mut fake = Fake::new(&json!([]), Some("resolved-fixture".into()));
    let changed: PathBuf = settings.clone();
    fake.on_resolve = Some(Arc::new(move || {
        std::fs::write(
            &changed,
            json!({"cloudSpeechCredentials": {"xai": {"provider": "work", "reference": "op://Other/key"}}})
                .to_string(),
        )
        .unwrap();
    }));
    let speech = CloudSpeech::new(fake.clone());
    let options = decode_options(&json!({
        "speechLanguage": "en", "speechTranslateToEnglish": false,
        "speechCustomWords": [], "speechRemoveFillerWords": true,
    }))
    .unwrap();
    let pcm = 0.25f32.to_le_bytes();
    let result = speech
        .transcribe(dir.path(), Provider::Xai, &pcm, &options, None)
        .await;
    assert_eq!(
        transcribe_outcome(result),
        json!({"error": {"_tag": "CloudSpeechError", "provider": "xai", "reason": "key-changed"}})
    );
    assert_eq!(fake.recorded(), json!([]));
}

#[tokio::test]
async fn openrouter_catalog_matches_the_original() {
    for case in fixture()["catalog"].as_array().unwrap() {
        let fake = Fake::new(&case["replies"], None);
        let speech = CloudSpeech::new(fake.clone());
        let result = match speech.models().await {
            Ok(models) => json!({"ok": models}),
            Err(error) => json!({"error": error.to_wire()}),
        };
        assert_eq!(result, case["result"], "{}", case["name"]);
        assert_eq!(fake.recorded(), case["requests"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn a_read_catalog_is_kept_and_a_failed_one_is_not() {
    let catalog = json!({"status": 200, "body": json!({"data": [{"id": "a/b"}]}).to_string()});
    let fake = Fake::new(&json!([{"status": 500, "body": ""}, catalog]), None);
    let speech = CloudSpeech::new(fake.clone());
    assert!(speech.models().await.is_err());
    assert_eq!(speech.models().await.unwrap().len(), 1);
    assert_eq!(speech.models().await.unwrap().len(), 1);
    assert_eq!(fake.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn synthesis_catalogs_match_the_original() {
    for case in fixture()["synthesisCatalogs"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = state_with(&case["credentials"]);
        let fake = Fake::new(&case["replies"], None);
        let speech = CloudSpeech::new(fake.clone());
        let provider = SynthesisProvider::parse(case["provider"].as_str().unwrap()).unwrap();
        let catalog = match speech.synthesis_models(dir.path(), provider).await {
            Ok(catalog) => catalog,
            Err(_) => panic!("{name}: settings failed"),
        };
        assert_eq!(json!({"ok": catalog}), case["result"], "{name}");
        assert_eq!(fake.recorded(), case["requests"], "{name}");
    }
}

#[tokio::test]
async fn synthesis_requests_match_the_original() {
    for case in fixture()["synthesisRequests"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = state_with(&case["credentials"]);
        let fake = Fake::new(&case["replies"], None);
        let speech = CloudSpeech::new(fake.clone());
        let provider = SynthesisProvider::parse(case["provider"].as_str().unwrap()).unwrap();
        let input = &case["input"];
        let input = SynthesisInput {
            text: input["text"].as_str().unwrap().into(),
            model: input["model"].as_str().unwrap().into(),
            voice: input["voice"].as_str().unwrap().into(),
            speed: input["speed"].as_f64().unwrap(),
            language: input["language"].as_str().unwrap().into(),
        };
        let error = match speech.synthesis_piece(dir.path(), provider, &input).await {
            Err(SynthesisFailure::Synthesis(error)) => error.to_wire(),
            _ => panic!("{name}: every fixture piece fails"),
        };
        let mut expected = case["result"]["error"].clone();
        expected.as_object_mut().unwrap().remove("cause");
        assert_eq!(error, expected, "{name}");
        assert_eq!(fake.recorded(), case["requests"], "{name}");
    }
}

/// The original fixture's `SecureRandom`: byte `i` of `size` is `(7i + size) % 256`.
fn fixture_random(size: usize) -> Vec<u8> {
    (0..size)
        .map(|index| ((index * 7 + size) % 256) as u8)
        .collect()
}

#[tokio::test]
async fn openrouter_sign_in_matches_the_original() {
    for case in fixture()["signIns"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::new(&case["replies"], None);
        let speech = CloudSpeech::with_random(fake.clone(), fixture_random);
        let (url, state) =
            speech.start_sign_in(case["callbackUrl"].as_str(), "T3 Code (Fixture Mac)");
        let started = json!({"authorizationUrl": url, "state": state});
        let pending = speech.sign_in_status(&state);
        let state = case["state"].as_str().map_or(state, str::to_owned);
        let error = |result: Result<(), cloud_speech::SignInError>| {
            result.err().map_or(Value::Null, |error| error.to_wire())
        };
        let finished = error(
            speech
                .finish_sign_in(dir.path(), &state, "code-fixture")
                .await,
        );
        let replay = error(
            speech
                .finish_sign_in(dir.path(), &state, "code-fixture")
                .await,
        );
        let configured = std::fs::read_to_string(
            dir.path()
                .join("secrets")
                .join("voice-cloud-openrouter.bin"),
        )
        .is_ok_and(|key| key == "or-created");
        let result = json!({"ok": {
            "started": started,
            "pending": pending, "finished": finished, "replay": replay,
            "status": speech.sign_in_status(&state), "configured": configured,
        }});
        assert_eq!(result, case["result"], "{name}");
        assert_eq!(fake.recorded(), case["requests"], "{name}");
    }
}

#[test]
fn request_bodies_decode_as_the_original() {
    for case in fixture()["bodies"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let body = base64(case["bodyBase64"].as_str().unwrap());
        match decode_request(&body) {
            None => assert_eq!(case["valid"], false, "{name}"),
            Some((options, pcm)) => {
                assert_eq!(case["valid"], true, "{name}");
                assert_eq!(options.to_wire(), case["options"], "{name}");
                assert_eq!(pcm, base64(case["pcmBase64"].as_str().unwrap()), "{name}");
            }
        }
    }
}

#[test]
fn transcript_cleanup_matches_the_original() {
    let fixture = fixture();
    for case in fixture["text"]["aliases"].as_array().unwrap() {
        let words: Vec<CustomWord> = case["words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|word| CustomWord {
                term: word["term"].as_str().unwrap().into(),
                aliases: serde_json::from_value(word["aliases"].clone()).unwrap(),
            })
            .collect();
        let text = case["text"].as_str().unwrap();
        assert_eq!(apply_speech_aliases(text, &words), case["out"], "{text}");
    }
    for case in fixture["text"]["fillers"].as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let out = remove_speech_filler_words(text, case["language"].as_str(), case["cue"].as_str());
        assert_eq!(out, case["out"], "{text}");
    }
}

#[test]
fn errors_encode_as_the_original() {
    let fixture = fixture();
    let errors = &fixture["errors"];
    let failure = |error: RouteFailure| error.body("trace").unwrap();
    assert_eq!(
        failure(RouteFailure::Tagged(errors["cloudSpeechError"].clone())),
        errors["cloudSpeechError"]
    );
    assert_eq!(
        failure(RouteFailure::Scope("settings:write")),
        json!({
            "_tag": "EnvironmentScopeRequiredError", "code": "insufficient_scope",
            "requiredScope": "orchestration:operate", "requiredPermission": "settings:write",
            "traceId": "trace",
        })
    );
    assert_eq!(RouteFailure::Decode.body("trace"), None);
}

fn options_body(options: &Value, pcm: &[u8]) -> Vec<u8> {
    let options = options.to_string().into_bytes();
    let mut body = (options.len() as u32).to_le_bytes().to_vec();
    body.extend_from_slice(&options);
    body.extend_from_slice(pcm);
    body
}

const DEFAULT_OPTIONS: &str = r#"{"speechLanguage":"auto","speechTranslateToEnglish":false,"speechCustomWords":[],"speechRemoveFillerWords":true}"#;

#[tokio::test]
async fn routes_decode_then_check_scope_then_answer() {
    let dir = state_with(&json!({}));
    let speech = CloudSpeech::new(Fake::default());
    let reader = context(dir.path(), &["orchestration:read"]);
    let operator = context(dir.path(), &["orchestration:operate"]);
    let writer = context(dir.path(), &["settings:write"]);

    // A bad provider or model is a decode failure before any scope check.
    assert_eq!(
        cloud_speech::route_transcribe(&speech, &reader, "whisper", None, b"").await,
        Err(RouteFailure::Decode)
    );
    assert_eq!(
        cloud_speech::route_transcribe(
            &speech,
            &reader,
            "openrouter",
            Some("model=openrouter/auto"),
            b""
        )
        .await,
        Err(RouteFailure::Decode)
    );
    assert_eq!(
        cloud_speech::route_transcribe(&speech, &reader, "openai", None, b"").await,
        Err(RouteFailure::Scope("orchestration:operate"))
    );
    assert_eq!(
        cloud_speech::route_transcribe(&speech, &operator, "openai", None, b"abc").await,
        Err(RouteFailure::Invalid("invalid_audio"))
    );
    let options: Value = serde_json::from_str(DEFAULT_OPTIONS).unwrap();
    assert_eq!(
        cloud_speech::route_transcribe(
            &speech,
            &operator,
            "openai",
            None,
            &options_body(&options, &[0; 4])
        )
        .await,
        Err(RouteFailure::Tagged(
            json!({"_tag": "CloudSpeechError", "provider": "openai", "reason": "missing-key"})
        ))
    );

    assert_eq!(
        cloud_speech::route_set_key(&operator, "elevenlabs", br#"{"key":"el-fixture"}"#).await,
        Err(RouteFailure::Scope("settings:write"))
    );
    assert_eq!(
        cloud_speech::route_set_key(&writer, "elevenlabs", br#"{"key":"https://x.invalid"}"#).await,
        Err(RouteFailure::Decode)
    );
    assert_eq!(
        cloud_speech::route_set_key(
            &writer,
            "elevenlabs",
            br#"{"key":{"provider":"work","reference":"op://a/b/c"}}"#
        )
        .await,
        Err(RouteFailure::Scope("providers:manage"))
    );
    assert_eq!(
        cloud_speech::route_set_key(&writer, "elevenlabs", br#"{"key":"  el-fixture  "}"#).await,
        Ok(())
    );
    let secret = dir
        .path()
        .join("secrets")
        .join("voice-cloud-elevenlabs.bin");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "el-fixture");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap())
            .unwrap();
    assert_ne!(saved["cloudSpeechCredentials"]["elevenlabs"], "el-fixture");
    assert_eq!(
        cloud_speech::route_set_key(&writer, "elevenlabs", br#"{"key":null}"#).await,
        Ok(())
    );
    assert!(!secret.exists());

    assert!(
        cloud_speech::route_synthesis_models(&speech, &operator, "local")
            .await
            .is_none()
    );
    assert_eq!(
        cloud_speech::route_synthesis_models(&speech, &reader, "xai").await,
        Some(Err(RouteFailure::Scope("orchestration:operate")))
    );
    assert_eq!(
        cloud_speech::route_cloud_models(&speech, &reader).await,
        Err(RouteFailure::Scope("orchestration:operate"))
    );
}

const HOST: &str = "127.0.0.1:48161";
const ORIGIN: &str = "http://127.0.0.1:48161";

async fn signed_in(dir: &Path) -> (axum::Router, String) {
    let nonce = Uuid::new_v4().simple().to_string().repeat(2);
    let router = routes(
        BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(&nonce))
            .unwrap()
            .with_workspace_services(Lane {
                state_dir: dir.to_path_buf(),
                workspace_root: dir.to_path_buf(),
            })
            .unwrap(),
    );
    let bootstrap = router
        .clone()
        .oneshot(
            Request::post(t3_native_protocol::AUTH_BROWSER_SESSION_PATH)
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(HttpBody::from(json!({"credential": nonce}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bootstrap.status(), StatusCode::OK);
    let cookie = bootstrap.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    (router, cookie)
}

async fn call(
    router: &axum::Router,
    cookie: Option<&str>,
    method: &str,
    path: &str,
    body: Vec<u8>,
    length: Option<&str>,
) -> (StatusCode, Option<Value>) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if let Some(length) = length {
        request = request.header(header::CONTENT_LENGTH, length);
    }
    let response = router
        .clone()
        .oneshot(request.body(HttpBody::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).ok())
}

/// Only paths that stop before any vendor request: the routes' real transport
/// is never reached from a test.
#[tokio::test]
async fn http_routes_answer_on_the_workspace_lane() {
    let dir = tempfile::tempdir().unwrap();
    let (router, cookie) = signed_in(dir.path()).await;
    let cookie = Some(cookie.as_str());

    let (status, _) = call(
        &router,
        None,
        "POST",
        "/api/voice/cloud/xai/key",
        b"{}".to_vec(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let key = br#"{"key":"el-fixture"}"#.to_vec();
    let (status, body) = call(
        &router,
        cookie,
        "POST",
        "/api/voice/cloud/elevenlabs/key",
        key,
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::NO_CONTENT, None));
    let (status, body) = call(
        &router,
        cookie,
        "GET",
        "/api/voice/cloud/keys",
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body.unwrap(),
        json!({"openai": false, "xai": false, "openrouter": false, "elevenlabs": true})
    );

    let (status, body) = call(
        &router,
        cookie,
        "POST",
        "/api/voice/cloud/nope/key",
        b"{}".to_vec(),
        None,
    )
    .await;
    assert_eq!((status, body), (StatusCode::BAD_REQUEST, None));

    let (status, body) = call(
        &router,
        cookie,
        "POST",
        "/api/voice/cloud/openai/transcribe",
        Vec::new(),
        Some("19500005"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["reason"], "invalid_audio");

    let options: Value = serde_json::from_str(DEFAULT_OPTIONS).unwrap();
    let (status, body) = call(
        &router,
        cookie,
        "POST",
        "/api/voice/cloud/openai/transcribe",
        options_body(&options, &[0; 4]),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body.unwrap(),
        json!({"_tag": "CloudSpeechError", "provider": "openai", "reason": "missing-key"})
    );

    let (status, body) = call(
        &router,
        cookie,
        "GET",
        "/api/voice/synthesis/xai/models",
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body.unwrap()["error"],
        "Add your Grok TTS API key in Settings → Voice."
    );

    let (status, _) = call(
        &router,
        cookie,
        "GET",
        "/api/voice/synthesis/local/models",
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn a_form_serializes_as_multipart() {
    let parts = vec![
        FormPart::Text {
            name: "model".into(),
            value: "a\nb".into(),
        },
        FormPart::File {
            name: "file".into(),
            filename: "dictation.wav".into(),
            content_type: "audio/wav".into(),
            bytes: vec![1, 2],
        },
    ];
    let mut expected = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\na\r\nb\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n".to_vec();
    expected.extend_from_slice(&[1, 2]);
    expected.extend_from_slice(b"\r\n--B--\r\n");
    assert_eq!(cloud_speech::multipart(&parts, "B"), expected);
}
