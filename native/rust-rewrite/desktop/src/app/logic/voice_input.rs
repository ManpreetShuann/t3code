//! Voice dictation: the state machine, the request framing and the
//! transcription call. Microphone capture is not here.
//!
//! Follows `voice-input/controller.ts` (phases and the recording limit) and
//! `encodeSpeechPcmRequest` in packages/shared/src/speech.ts: a four-byte
//! little-endian options length, the options as JSON, then 16 kHz mono f32
//! samples. `POST /api/voice/transcribe` answers `{ "text": ... }`.
//!
//! No audio capture crate is in the offline registry, so a capture backend
//! implements [`Capture`] and the composer drives [`State`] around it.

use std::time::Duration;

use serde_json::{Value, json};

pub(crate) const SAMPLE_RATE: u32 = 16_000;
pub(crate) const RECORDING_LIMIT_SECONDS: u32 = 5 * 60;
pub(crate) const MAX_OPTIONS_BYTES: usize = 300_000;
pub(crate) const TRANSCRIBE_PATH: &str = "/api/voice/transcribe";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Idle,
    Preparing,
    Recording,
    Transcribing,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct State {
    pub(crate) phase: Phase,
    pub(crate) error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self { phase: Phase::Idle, error: None }
    }
}

impl State {
    /// `voiceInputBlocksSubmission`.
    pub(crate) fn blocks_submission(&self) -> bool {
        matches!(self.phase, Phase::Preparing | Phase::Recording | Phase::Transcribing)
    }

    /// Start from idle or after an error; a second start while busy is refused.
    pub(crate) fn start(&mut self) -> Result<(), &'static str> {
        match self.phase {
            Phase::Idle | Phase::Error => {
                *self = Self { phase: Phase::Preparing, error: None };
                Ok(())
            }
            Phase::Recording => Err("Already recording."),
            Phase::Preparing | Phase::Transcribing => Err("Still transcribing the last recording."),
        }
    }

    pub(crate) fn recording(&mut self) {
        if self.phase == Phase::Preparing {
            self.phase = Phase::Recording;
        }
    }

    /// Stop recording and hand the audio to the server.
    pub(crate) fn stop(&mut self) -> bool {
        if self.phase == Phase::Recording {
            self.phase = Phase::Transcribing;
            return true;
        }
        false
    }

    /// Abandon a recording or a pending result without an error.
    pub(crate) fn cancel(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn finished(&mut self) {
        if self.phase == Phase::Transcribing {
            *self = Self::default();
        }
    }

    pub(crate) fn fail(&mut self, message: impl Into<String>) {
        *self = Self { phase: Phase::Error, error: Some(message.into()) };
    }

    /// The recording runs out at the limit.
    pub(crate) fn limit_reached(samples: usize) -> bool {
        samples >= (SAMPLE_RATE * RECORDING_LIMIT_SECONDS) as usize
    }
}

/// What a capture backend provides: 16 kHz mono f32 samples until stopped.
pub(crate) trait Capture {
    fn start(&mut self) -> Result<(), String>;
    /// The samples recorded so far, drained.
    fn take(&mut self) -> Vec<f32>;
    fn stop(&mut self) -> Vec<f32>;
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Options {
    pub(crate) language: String,
    pub(crate) translate_to_english: bool,
    pub(crate) remove_filler_words: bool,
    pub(crate) silence_filtering: bool,
}

impl Default for Options {
    /// `DEFAULT_SPEECH_TRANSCRIPTION_OPTIONS`.
    fn default() -> Self {
        Self { language: "auto".into(), translate_to_english: false, remove_filler_words: true, silence_filtering: true }
    }
}

impl Options {
    /// The recognition preferences in the device's client settings.
    pub(crate) fn from_settings(settings: &Value) -> Self {
        let defaults = Self::default();
        let flag = |key: &str, default: bool| settings.get(key).and_then(Value::as_bool).unwrap_or(default);
        Self {
            language: settings.get("speechLanguage").and_then(Value::as_str).filter(|language| !language.is_empty()).map_or(defaults.language, str::to_owned),
            translate_to_english: flag("speechTranslateToEnglish", defaults.translate_to_english),
            remove_filler_words: flag("speechRemoveFillerWords", defaults.remove_filler_words),
            silence_filtering: flag("speechSilenceFiltering", defaults.silence_filtering),
        }
    }

    fn json(&self) -> Value {
        json!({
            "speechLanguage": self.language,
            "speechTranslateToEnglish": self.translate_to_english,
            "speechCustomWords": [],
            "speechRemoveFillerWords": self.remove_filler_words,
            "speechSilenceFiltering": self.silence_filtering,
        })
    }
}

pub(crate) fn encode_request(samples: &[f32], options: &Options) -> Result<Vec<u8>, String> {
    if samples.is_empty() {
        return Err("No speech was recorded.".into());
    }
    let metadata = serde_json::to_vec(&options.json()).map_err(|error| error.to_string())?;
    if metadata.len() > MAX_OPTIONS_BYTES {
        return Err("Speech options are too large.".into());
    }
    let mut body = Vec::with_capacity(4 + metadata.len() + samples.len() * 4);
    body.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
    body.extend_from_slice(&metadata);
    for sample in samples {
        body.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(body)
}

pub(crate) fn parse_transcript(reply: &Value) -> Result<String, String> {
    reply.get("text").and_then(Value::as_str).map(|text| text.trim().to_owned()).ok_or_else(|| "The server's transcript was not text.".to_owned())
}

/// Blocking; call it from a background task.
pub(crate) fn transcribe(origin: &str, bearer: &str, body: &[u8]) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .post(format!("{origin}{TRANSCRIBE_PATH}"))
        .header("Origin", origin)
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Content-Type", "application/octet-stream")
        .send(body)
        .map_err(|error| format!("Could not reach the server to transcribe: {error}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(match status {
            404 => "This server does not transcribe speech.".to_owned(),
            401 | 403 => "The server refused the recording.".to_owned(),
            other => format!("The server answered {other} while transcribing."),
        });
    }
    let reply: Value = response.body_mut().read_json().map_err(|error| format!("The server's transcript was not JSON: {error}"))?;
    parse_transcript(&reply)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[test]
    fn a_recording_walks_idle_to_transcribing_and_back() {
        let mut state = State::default();
        assert!(!state.blocks_submission());
        state.start().unwrap();
        assert_eq!(state.phase, Phase::Preparing);
        assert!(state.blocks_submission());
        assert!(state.start().is_err());
        assert!(!state.stop(), "nothing to stop before recording begins");
        state.recording();
        assert_eq!(state.start(), Err("Already recording."));
        assert!(state.stop());
        assert_eq!(state.phase, Phase::Transcribing);
        assert!(state.blocks_submission());
        state.finished();
        assert_eq!(state, State::default());
    }

    #[test]
    fn failures_keep_their_sentence_until_the_next_start_or_cancel() {
        let mut state = State::default();
        state.start().unwrap();
        state.fail("Microphone access is required.");
        assert_eq!((state.phase, state.error.as_deref()), (Phase::Error, Some("Microphone access is required.")));
        assert!(!state.blocks_submission());
        state.start().unwrap();
        assert_eq!(state.error, None);
        state.recording();
        state.cancel();
        assert_eq!(state, State::default());
    }

    #[test]
    fn the_limit_is_five_minutes_of_samples() {
        assert!(!State::limit_reached(16_000 * 300 - 1));
        assert!(State::limit_reached(16_000 * 300));
    }

    #[test]
    fn options_come_from_client_settings_with_the_original_defaults() {
        assert_eq!(Options::from_settings(&json!({})), Options::default());
        let saved = json!({"speechLanguage": "de", "speechTranslateToEnglish": true, "speechRemoveFillerWords": false, "speechSilenceFiltering": false});
        assert_eq!(Options::from_settings(&saved), Options { language: "de".into(), translate_to_english: true, remove_filler_words: false, silence_filtering: false });
        assert_eq!(Options::from_settings(&json!({"speechLanguage": ""})).language, "auto");
    }

    #[test]
    fn requests_frame_options_then_float_samples() {
        let body = encode_request(&[0.25, -0.5], &Options::default()).unwrap();
        let length = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        let options: Value = serde_json::from_slice(&body[4..4 + length]).unwrap();
        assert_eq!(
            options,
            json!({"speechLanguage": "auto", "speechTranslateToEnglish": false, "speechCustomWords": [], "speechRemoveFillerWords": true, "speechSilenceFiltering": true})
        );
        let samples: Vec<f32> = body[4 + length..].chunks(4).map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap())).collect();
        assert_eq!(samples, [0.25, -0.5]);
        assert_eq!(encode_request(&[], &Options::default()), Err("No speech was recorded.".into()));
    }

    #[test]
    fn the_server_s_text_is_trimmed_and_posted_with_the_bearer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap();
            let body = r#"{"text":"  hello there \n"}"#;
            let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&buffer[..read]).into_owned().to_lowercase()
        });
        let body = encode_request(&[0.1], &Options::default()).unwrap();
        assert_eq!(transcribe(&origin, "secret", &body).unwrap(), "hello there");
        let request = server.join().unwrap();
        assert!(request.starts_with("post /api/voice/transcribe "));
        assert!(request.contains("authorization: bearer secret"));
        assert!(request.contains("content-type: application/octet-stream"));
        assert_eq!(parse_transcript(&json!({})), Err("The server's transcript was not text.".into()));
    }
}
