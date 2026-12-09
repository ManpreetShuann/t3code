//! What each vendor is sent and how its answers decode, from
//! apps/server/src/speech/CloudSpeech.ts: `endpoints`, `authorize`,
//! `audioBody`, `elevenLabsAudioBody`, `openRouterBody`, the catalog decoders
//! and each synthesis backend's `request`.

use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::audio::{Options, wave};
use super::text::{js_length, js_space_split_count, js_trim, recognition_words};
use super::transport::{FormPart, VendorRequest};
use super::{Provider, SynthesisProvider};

pub const OPENROUTER_CATALOG_URL: &str =
    "https://openrouter.ai/api/v1/models?output_modalities=transcription&zdr=true";
pub const OPENROUTER_SPEECH_CATALOG_URL: &str =
    "https://openrouter.ai/api/v1/models?output_modalities=speech";
pub const XAI_VOICES_URL: &str = "https://api.x.ai/v1/tts/voices";
const ELEVENLABS_API: &str = "https://api.elevenlabs.io";
pub const ELEVENLABS_MODELS_URL: &str = "https://api.elevenlabs.io/v1/models";
pub const ELEVENLABS_VOICES_URL: &str = "https://api.elevenlabs.io/v2/voices?page_size=100";
pub const ELEVENLABS_DEFAULT_MODEL: &str = "eleven_multilingual_v2";
const ELEVENLABS_DEFAULT_VOICE: &str = "JBFqnCBsd6RMkjVDRZzb";
pub const OPENROUTER_DEFAULT_SYNTHESIS_MODEL: &str = "qwen/qwen-audio-3.0-tts-flash";
const XAI_SPEECH_RATE: u32 = 24_000;

/// `authorize`: ElevenLabs takes its own header, the rest a bearer token.
pub fn authorize(request: VendorRequest, provider: Provider, key: &str) -> VendorRequest {
    match provider {
        Provider::ElevenLabs => request.header("xi-api-key", key),
        _ => request.header("authorization", format!("Bearer {key}")),
    }
}

fn text(name: &str, value: impl Into<String>) -> FormPart {
    FormPart::Text {
        name: name.to_owned(),
        value: value.into(),
    }
}

fn wav_file(samples: &[f32]) -> FormPart {
    FormPart::File {
        name: "file".into(),
        filename: "dictation.wav".into(),
        content_type: "audio/wav".into(),
        bytes: wave(samples),
    }
}

/// The unauthorized transcription request for `provider`. `model` is only
/// read for OpenRouter, which the caller has checked.
pub fn transcription_request(
    provider: Provider,
    samples: &[f32],
    language: &str,
    options: &Options,
    model: &str,
) -> VendorRequest {
    let words = recognition_words(
        options.speech_hints.as_deref(),
        &options.speech_custom_words,
    );
    match provider {
        Provider::OpenAi | Provider::Xai => {
            let openai = provider == Provider::OpenAi;
            let url = if openai {
                "https://api.openai.com/v1/audio/transcriptions"
            } else {
                "https://api.x.ai/v1/stt"
            };
            let model = if openai {
                "gpt-transcribe"
            } else {
                "grok-voice-transcribe-2.0"
            };
            let mut parts = vec![text("model", model)];
            if language != "auto" {
                parts.push(text(
                    if openai { "languages[]" } else { "language" },
                    language,
                ));
            }
            for term in words {
                if openai && term.contains(['<', '>', '\r', '\n']) {
                    continue;
                }
                parts.push(text(if openai { "keywords[]" } else { "keyterm" }, term));
            }
            if !openai {
                if language != "auto" {
                    parts.push(text("format", "true"));
                }
                let keep_fillers =
                    !options.speech_remove_filler_words || options.speech_correction_word.is_some();
                parts.push(text("filler_words", keep_fillers.to_string()));
                if !options.speech_silence_filtering {
                    parts.push(text("vad_threshold", "0"));
                }
            }
            // xAI ignores options that follow the file part.
            parts.push(wav_file(samples));
            VendorRequest::post_form(url, parts)
        }
        Provider::ElevenLabs => {
            let mut parts = vec![text("model_id", "scribe_v3")];
            if language != "auto" {
                parts.push(text("language_code", language));
            }
            for term in words {
                if js_length(&term) <= 50 && js_space_split_count(&term) <= 5 {
                    parts.push(text("keyterms", term));
                }
            }
            parts.push(text("tag_audio_events", "false"));
            parts.push(wav_file(samples));
            VendorRequest::post_form("https://api.elevenlabs.io/v1/speech-to-text", parts)
        }
        Provider::OpenRouter => {
            let mut body = Map::new();
            body.insert("model".into(), json!(model));
            body.insert(
                "input_audio".into(),
                json!({
                    "data": base64::engine::general_purpose::STANDARD.encode(wave(samples)),
                    "format": "wav",
                }),
            );
            if language != "auto" {
                body.insert("language".into(), json!(language));
            }
            body.insert("provider".into(), json!({"zdr": true}));
            VendorRequest::post_json(
                "https://openrouter.ai/api/v1/audio/transcriptions",
                Value::Object(body),
            )
        }
    }
}

fn parse(body: &[u8]) -> Option<Value> {
    serde_json::from_slice(body).ok()
}

fn optional_string<'a>(item: &'a Map<String, Value>, key: &str) -> Option<Option<&'a str>> {
    match item.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(Some),
    }
}

/// `EnvironmentSpeechTranscriptionResult`: `{ text: string }`.
pub fn transcription_text(body: &[u8]) -> Option<String> {
    Some(parse(body)?.as_object()?.get("text")?.as_str()?.to_owned())
}

/// `CloudSpeechModelId`: an exact `author/model` slug, never `openrouter/...`.
pub fn is_model_id(id: &str) -> bool {
    let length = js_length(id);
    if !(3..=160).contains(&length) {
        return false;
    }
    if id
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("openrouter/"))
    {
        return false;
    }
    let Some((author, model)) = id.split_once('/') else {
        return false;
    };
    let alnum = |c: char| c.is_ascii_alphanumeric();
    let mut author_chars = author.chars();
    let mut model_chars = model.chars();
    author_chars.next().is_some_and(alnum)
        && author_chars.all(|c| alnum(c) || c == '.' || c == '-')
        && model_chars.next().is_some_and(alnum)
        && model_chars.all(|c| alnum(c) || matches!(c, '.' | '_' | '-'))
}

/// `fetchCatalog`'s decode: `{ data: [{ id, name? }] }`, keeping model slugs.
pub fn transcription_catalog(body: &[u8]) -> Option<Vec<Value>> {
    let data = parse(body)?.as_object()?.get("data")?.as_array()?.clone();
    let mut models = Vec::new();
    for item in &data {
        let item = item.as_object()?;
        let id = item.get("id")?.as_str()?;
        let name = optional_string(item, "name")?;
        if is_model_id(id) {
            let name = name
                .map(js_trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            models.push(json!({"id": id, "name": name}));
        }
    }
    Some(models)
}

/// `decodeXaiSynthesisCatalog`, as the single Grok TTS model.
pub fn xai_synthesis_models(body: &[u8]) -> Option<Vec<Value>> {
    let voices = parse(body)?.as_object()?.get("voices")?.as_array()?.clone();
    let voices: Vec<&str> = voices
        .iter()
        .map(|voice| voice.as_object()?.get("voice_id")?.as_str())
        .collect::<Option<_>>()?;
    Some(vec![
        json!({"id": "grok-tts", "name": "Grok TTS", "voices": voices}),
    ])
}

/// One entry of `decodeElevenLabsModels`.
pub struct ElevenLabsModel {
    id: String,
    name: Option<String>,
    speaks: bool,
}

/// `decodeElevenLabsModels`: `[{ model_id, name?, can_do_text_to_speech? }]`.
pub fn elevenlabs_models(body: &[u8]) -> Option<Vec<ElevenLabsModel>> {
    parse(body)?
        .as_array()?
        .iter()
        .map(|model| {
            let model = model.as_object()?;
            Some(ElevenLabsModel {
                id: model.get("model_id")?.as_str()?.to_owned(),
                name: optional_string(model, "name")?.map(str::to_owned),
                speaks: match model.get("can_do_text_to_speech") {
                    None => true,
                    Some(value) => value.as_bool()?,
                },
            })
        })
        .collect()
}

/// `decodeElevenLabsVoices`, joined with the models as the original's
/// catalog: every text-to-speech model offers every voice.
pub fn elevenlabs_synthesis_models(
    models: Vec<ElevenLabsModel>,
    voices: &[u8],
) -> Option<Vec<Value>> {
    let voices = parse(voices)?;
    let voices = voices.as_object()?.get("voices")?.as_array()?;
    let mut ids = Vec::new();
    let mut names = Map::new();
    for voice in voices {
        let voice = voice.as_object()?;
        let id = voice.get("voice_id")?.as_str()?;
        let name = voice.get("name")?.as_str()?;
        ids.push(json!(id));
        names.insert(id.to_owned(), json!(name));
    }
    Some(
        models
            .into_iter()
            .filter(|model| model.speaks)
            .map(|model| {
                let name = model
                    .name
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| model.id.clone());
                json!({"id": model.id, "name": name, "voices": ids, "voiceNames": names})
            })
            .collect(),
    )
}

/// `decodeOpenRouterSynthesisCatalog`.
pub fn openrouter_synthesis_models(body: &[u8]) -> Option<Vec<Value>> {
    let data = parse(body)?.as_object()?.get("data")?.as_array()?.clone();
    data.iter()
        .map(|model| {
            let model = model.as_object()?;
            let id = model.get("id")?.as_str()?;
            let name = optional_string(model, "name")?;
            let voices = match model.get("supported_voices") {
                None | Some(Value::Null) => Vec::new(),
                Some(voices) => voices
                    .as_array()?
                    .iter()
                    .map(|voice| voice.as_str().map(|voice| json!(voice)))
                    .collect::<Option<_>>()?,
            };
            Some(json!({
                "id": id,
                "name": name.filter(|name| !name.is_empty()).unwrap_or(id),
                "voices": voices,
            }))
        })
        .collect()
}

/// `ExchangedKey`: `{ key: string }`.
pub fn exchanged_key(body: &[u8]) -> Option<String> {
    Some(parse(body)?.as_object()?.get("key")?.as_str()?.to_owned())
}

/// One piece of `SpeechSynthesisRequest`.
#[derive(Clone, Debug, PartialEq)]
pub struct SynthesisInput {
    pub text: String,
    pub model: String,
    pub voice: String,
    pub speed: f64,
    pub language: String,
}

/// `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Each synthesis backend's unauthorized `request`. OpenRouter's voice falls
/// back to `catalog_voice`, the first voice its catalog lists for the model;
/// the caller has checked that a model is chosen.
pub fn synthesis_request(
    provider: SynthesisProvider,
    input: &SynthesisInput,
    catalog_voice: Option<&str>,
) -> VendorRequest {
    match provider {
        SynthesisProvider::Xai => VendorRequest::post_json(
            "https://api.x.ai/v1/tts",
            json!({
                "text": input.text,
                "voice_id": if input.voice.is_empty() { "eve" } else { input.voice.as_str() },
                "language": input.language,
                "speed": input.speed,
                "output_format": {"codec": "pcm", "sample_rate": XAI_SPEECH_RATE},
            }),
        ),
        SynthesisProvider::OpenRouter => {
            let voice = Some(input.voice.as_str())
                .filter(|voice| !voice.is_empty())
                .or(catalog_voice)
                .filter(|voice| !voice.is_empty());
            let mut body = Map::new();
            body.insert("input".into(), json!(input.text));
            body.insert("model".into(), json!(input.model));
            if let Some(voice) = voice {
                body.insert("voice".into(), json!(voice));
            }
            body.insert("response_format".into(), json!("pcm"));
            VendorRequest::post_json(
                "https://openrouter.ai/api/v1/audio/speech",
                Value::Object(body),
            )
        }
        SynthesisProvider::ElevenLabs => {
            let voice = if input.voice.is_empty() {
                ELEVENLABS_DEFAULT_VOICE
            } else {
                input.voice.as_str()
            };
            let model = if input.model.is_empty() {
                ELEVENLABS_DEFAULT_MODEL
            } else {
                input.model.as_str()
            };
            VendorRequest::post_json(
                format!(
                    "{ELEVENLABS_API}/v1/text-to-speech/{}/stream/with-timestamps?output_format=mp3_44100_64",
                    encode_uri_component(voice)
                ),
                json!({"text": input.text, "model_id": model}),
            )
        }
    }
}
