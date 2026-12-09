//! The dictation request body and its audio: `decodeSpeechPcmRequest` and the
//! `SpeechTranscriptionOptions` codec (packages/shared/src/speech.ts,
//! packages/contracts/src/speech.ts), `decodeSpeechPcm`
//! (apps/server/src/speech/SpeechService.ts) and `wave`
//! (speech/CloudSpeech.ts).

use serde_json::{Map, Value, json};

use super::text::{js_length, js_trim};

/// `SPEECH_MAX_OPTIONS_BYTES`.
pub const MAX_OPTIONS_BYTES: usize = 300_000;
/// `MAX_SPEECH_BYTES`: five minutes of 16 kHz mono Float32 PCM.
pub const MAX_SPEECH_BYTES: usize = 16_000 * 4 * 5 * 60;
/// `MAX_TRANSCRIBE_BODY_BYTES` in speech/http.ts.
pub const MAX_TRANSCRIBE_BODY_BYTES: usize = MAX_SPEECH_BYTES + MAX_OPTIONS_BYTES + 4;

#[derive(Clone, Debug, PartialEq)]
pub struct CustomWord {
    pub term: String,
    pub aliases: Vec<String>,
}

/// `SpeechTranscriptionOptions`, decoded.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub speech_language: String,
    pub speech_translate_to_english: bool,
    pub speech_custom_words: Vec<CustomWord>,
    pub speech_hints: Option<Vec<String>>,
    pub speech_remove_filler_words: bool,
    pub speech_correction_word: Option<String>,
    pub speech_silence_filtering: bool,
}

impl Options {
    /// The encoded form, as `Schema.encodeSync(SpeechTranscriptionOptions)`.
    pub fn to_wire(&self) -> Value {
        let mut out = Map::new();
        out.insert("speechLanguage".into(), json!(self.speech_language));
        out.insert(
            "speechTranslateToEnglish".into(),
            json!(self.speech_translate_to_english),
        );
        out.insert(
            "speechCustomWords".into(),
            Value::Array(
                self.speech_custom_words
                    .iter()
                    .map(|word| json!({"term": word.term, "aliases": word.aliases}))
                    .collect(),
            ),
        );
        if let Some(hints) = &self.speech_hints {
            out.insert("speechHints".into(), json!(hints));
        }
        out.insert(
            "speechRemoveFillerWords".into(),
            json!(self.speech_remove_filler_words),
        );
        if let Some(cue) = &self.speech_correction_word {
            out.insert("speechCorrectionWord".into(), json!(cue));
        }
        out.insert(
            "speechSilenceFiltering".into(),
            json!(self.speech_silence_filtering),
        );
        Value::Object(out)
    }
}

fn bounded_string(value: Option<&Value>, min: usize, max: usize) -> Option<String> {
    let text = value?.as_str()?;
    let length = js_length(text);
    (min..=max).contains(&length).then(|| text.to_owned())
}

fn word_list(value: &Value, max_items: usize) -> Option<Vec<String>> {
    let items = value.as_array()?;
    if items.len() > max_items {
        return None;
    }
    items
        .iter()
        .map(|item| bounded_string(Some(item), 1, 50))
        .collect()
}

/// `SpeechCustomWords`. Keys are compared after trimming and lowercasing; the
/// original's `normalize("NFC")` is not applied (no normalizer here).
fn custom_words(value: Option<&Value>) -> Option<Vec<CustomWord>> {
    let items = value?.as_array()?;
    if items.len() > 100 {
        return None;
    }
    let words: Vec<CustomWord> = items
        .iter()
        .map(|item| {
            let item = item.as_object()?;
            Some(CustomWord {
                term: bounded_string(item.get("term"), 1, 50)?,
                aliases: word_list(item.get("aliases")?, 8)?,
            })
        })
        .collect::<Option<_>>()?;
    let mut seen = std::collections::HashSet::new();
    for spelling in words
        .iter()
        .flat_map(|word| std::iter::once(&word.term).chain(&word.aliases))
    {
        let key = js_trim(spelling).to_lowercase();
        if key.is_empty() || !seen.insert(key) {
            return None;
        }
    }
    Some(words)
}

fn boolean(value: Option<&Value>) -> Option<bool> {
    value?.as_bool()
}

/// Decodes `SpeechTranscriptionOptions`; unknown keys are ignored.
pub fn decode_options(value: &Value) -> Option<Options> {
    let fields = value.as_object()?;
    let optional = |key: &str| fields.get(key);
    Some(Options {
        speech_language: bounded_string(fields.get("speechLanguage"), 2, 16)?,
        speech_translate_to_english: boolean(fields.get("speechTranslateToEnglish"))?,
        speech_custom_words: custom_words(fields.get("speechCustomWords"))?,
        speech_hints: match optional("speechHints") {
            None => None,
            Some(hints) => Some(word_list(hints, 8)?),
        },
        speech_remove_filler_words: boolean(fields.get("speechRemoveFillerWords"))?,
        speech_correction_word: match optional("speechCorrectionWord") {
            None => None,
            Some(cue) => Some(bounded_string(Some(cue), 0, 50)?),
        },
        speech_silence_filtering: match optional("speechSilenceFiltering") {
            None => true,
            Some(value) => value.as_bool()?,
        },
    })
}

/// `decodeSpeechPcmRequest`: a four-byte little-endian options length, UTF-8
/// options JSON, then at least one byte of PCM. `None` is `invalid_audio`.
pub fn decode_request(body: &[u8]) -> Option<(Options, &[u8])> {
    let length = u32::from_le_bytes(body.get(..4)?.try_into().ok()?) as usize;
    if length > MAX_OPTIONS_BYTES || 4 + length >= body.len() {
        return None;
    }
    let text = std::str::from_utf8(&body[4..4 + length]).ok()?;
    // `TextDecoder` drops a leading byte order mark.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let value: Value = serde_json::from_str(text).ok()?;
    Some((decode_options(&value)?, &body[4 + length..]))
}

/// `decodeSpeechPcm`: whole Float32 samples within [-1, 1], at most five minutes.
pub fn decode_pcm(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || bytes.len() > MAX_SPEECH_BYTES || bytes.len() % 4 != 0 {
        return None;
    }
    bytes
        .chunks_exact(4)
        .map(|chunk| {
            let sample = f32::from_le_bytes(chunk.try_into().expect("four bytes"));
            (sample.is_finite() && (-1.0..=1.0).contains(&sample)).then_some(sample)
        })
        .collect()
}

/// `Math.round`: halves round toward positive infinity.
fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// `wave`: 16 kHz mono 16-bit PCM in a RIFF container.
pub fn wave(samples: &[f32]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for &sample in samples {
        let sample = f64::from(sample);
        let scale = if sample < 0.0 { 32768.0 } else { 32767.0 };
        out.extend_from_slice(&(js_round(sample * scale) as i16).to_le_bytes());
    }
    out
}
