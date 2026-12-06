# settings-voice

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.voice.tsx` (7) → `VoiceSettingsPanel`
- `apps/web/src/components/settings/VoiceSettingsPanel.tsx` (1926)
- `MicrophoneOrderList`, `MicrophoneTest`, `SpeechLanguageSelect`,
  `SpeechModelBrowser`, `DictionaryEditor`, `CleanupModelRow`,
  `AdvancedSpeechSettings` (all in or beside that file)
- `apps/web/src/components/settings/AdvancedSettings.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (16 rows)

Route path: `/settings/voice`. Nav label "Voice".

## Layout

```
SettingsPageContainer  searchTargetFallbacks={…}
├ SettingsSection id="voice-input"        title "Input"
│   ├ Microphone               (voice-microphone)   + MicrophoneOrderList
│   ├ MicrophoneTest           (microphone-test)
│   └ Dictation shortcut       (dictation-shortcut-mode)
├ SettingsSection id="voice-transcription" title "Transcription"
│   ├ Transcribe with          (voice-transcription-destination)
│   ├ Language                 (speech-language)
│   ├ Translate to English
│   ├ Silence filtering        (speech-silence-filtering)
│   ├ Remove filler words      (remove-filler-words)
│   ├ Models                   (speech-models)      SpeechModelBrowser
│   └ AdvancedSettings → Streaming transcription (speech-streaming),
│                        Hardware (speech-hardware), Unload model
├ SettingsSection id="voice-dictionary"   title "Dictionary"
│   ├ Your dictionary          (speech-dictionary)
│   └ Project / Shared dictionary (speech-project-dictionary)
└ SettingsSection id=<speech-post-processing> title "Cleanup"
    ├ Clean up transcripts     (speech-post-processing)
    ├ Instructions                      (while cleanup is on)
    ├ CleanupModelRow          (speech-post-processing-model, scope needed)
    └ Correction cue           (speech-correction-word)
```

**Search-target fallbacks.** This page is the only one that passes
`searchTargetFallbacks` to the container: jumping to a row that is not currently
rendered lands on a row that is. The map, exactly:

| requested row | falls back to | when |
| --- | --- | --- |
| `speech-language` | `voice-transcription-destination` | no model and no cloud/device destination |
| `speech-models` | `voice-transcription-destination` | no prepared environment |
| `speech-hardware` | `voice-transcription-destination` | not prepared, or no model |
| `speech-streaming` | `voice-transcription-destination` | not prepared, or no model |
| `transcription-test` | `voice-transcription-destination` | not prepared |
| `transcription-test` | `speech-models` | prepared but no model, or the model is missing |
| `speech-post-processing-model` | `speech-post-processing` | cleanup off or no scope |
| `speech-correction-word` | `speech-post-processing` | cleanup off |

## Input section

### Microphone — `voice-microphone`
Title **"Microphone"**, description "Voice input uses the first connected
microphone in this list." Control: an `outline icon-sm` refresh button,
`aria-label` and tooltip **"Refresh microphones"**. Below the row, with 12px
top and 8px bottom padding, the `MicrophoneOrderList` — a draggable priority
list of the detected devices.

### Test microphone — `microphone-test`
The `MicrophoneTest` block, keyed on the selected microphone; granting access
re-runs the device scan.

### Dictation shortcut — `dictation-shortcut-mode`
Title **"Dictation shortcut"**. The description is the chosen mode's hint with a
full stop appended. Control: a small `Select`, `aria-label` "Dictation shortcut
mode"; each option shows the label with its hint below in 12px
`--muted-foreground`.

| mode | label | hint |
| --- | --- | --- |
| `auto` | Auto | Tap to toggle, hold to talk |
| `hold` | Hold | Record while held |
| `toggle` | Toggle | Tap to start, tap to stop |

(The labels carry translator contexts "dictation shortcut mode", "…: record
while the key is held", "…: tap to start and stop".)

## Transcription section

### Transcribe with — `voice-transcription-destination`
Title **"Transcribe with"**. Description: "Where your speech is turned into
text." — or, when the chosen environment cannot transcribe locally, `<label>
can’t transcribe audio locally. Choose another destination.` (curly
apostrophe). Control: a 6px-gap row that is full width stacked and auto width
from the 512px row container query (`@min-[32rem]/settings-row:w-auto`), holding
a `Select` whose options are: **off**, the **device** (on-device transcription),
each connected environment, and each cloud provider. Picking a cloud provider
stages a pending choice (it needs confirming before it is used).

### Language — `speech-language`
Title **"Language"**. While the model's language list is loading the row shows
the description "Checking which languages the model supports…" and a skeleton
control (32px tall, 160px wide; 28px from 640px up). Once known, the description
is one of:
- "Automatic uses your Mac’s language. The first use of a language downloads
  it." (Apple Speech)
- "The provider detects your language automatically." (a cloud provider)
- `<model> detects the language automatically.`
- `<model> uses one fixed language.`
- "This model uses one fixed language."

Control: `SpeechLanguageSelect`.

### Translate to English
Title **"Translate to English"**, description "Speak any language and get
English text.", `Switch` with the same `aria-label`. Shown only for models that
support it.

### Silence filtering — `speech-silence-filtering`
Title **"Silence filtering"**. Description: "Apple Speech handles silence
itself." · "OpenAI handles silence itself." · "Skip silence and background noise
before transcribing." `Switch`, `aria-label` "Silence filtering".

### Remove filler words — `remove-filler-words`
Title **"Remove filler words"**. Description: "Not available with Apple
Speech." or "Drop “um” and “uh” from transcripts." (curly quotes). `Switch`,
`aria-label` "Remove filler words".

### Models — `speech-models`
Title **"Models"**. When the environment cannot transcribe: `This environment
can’t transcribe audio: <reason>.` Otherwise the description is `Grades and
seconds per 30 s use Handy’s reference <CPU|GPU>, not your hardware. Select
languages for balanced recommendations.`

The body is the `SpeechModelBrowser`: a search `InputGroup` (inputs 36px tall,
32px from 640px up) with a leading magnifier, a language filter whose default
reads **"All languages"**, and a sort control with the labels
**"Recommended"**, **"Smallest"**, **"Most accurate"**, **"Fastest"**. Each
model is a card with download / select / cancel / delete actions and a
recommendation and benchmark tier.

### Advanced

Behind the shared Advanced disclosure (target ids `speech-streaming` and
`speech-hardware`):

- **Streaming transcription** — `speech-streaming`. Description: "Transcribe
  while recording. Turn off to transcribe after stopping, which may help when
  live transcription falls behind." or "This model doesn’t support native
  streaming." `Switch`, `aria-label` "Streaming transcription".
- **Hardware** — `speech-hardware`, title **"Hardware"**, description "Auto uses
  the environment’s GPU when it has one." Control: a small `Select` capped at
  288px (`max-w-72`), `aria-label` "Transcription hardware", reading **"Auto"**,
  **"CPU"**, the GPU's own name, or **"Selected GPU"**. Failure: the run wrapper
  reports "Could not change transcription hardware".
- **Unload model** — title **"Unload model"**, description "Release the model’s
  memory on the environment after it sits idle." Control: a small `Select`
  capped at 288px, `aria-label` "Unload model". Options: **"Never"** (context
  "unload the speech model"), **"Immediately"**, **"After 2 minutes"**, "After 5
  minutes", "After 10 minutes", "After 15 minutes", **"After 1 hour"**.
  Failure: "Could not change when the model unloads".

## Dictionary section

- **Your dictionary** — `speech-dictionary`, title **"Your dictionary"**,
  description "Names and terms to spell your way, saved on this device.", body a
  `DictionaryEditor`. Terms are normalised (whitespace collapsed, NFC) and
  compared case-insensitively against their aliases.
- **Project / shared dictionary** — `speech-project-dictionary`. Title
  **"Project dictionary"** in a project scope, else **"Shared dictionary"**.
  Description `Used by everyone who dictates in <project>.` or "Used by everyone
  who dictates on this environment." Its editor is labelled "project dictionary"
  / "shared dictionary".

## Cleanup section

Section id = the `speech-post-processing` row's id, title **"Cleanup"**.

- **Clean up transcripts** — title **"Clean up transcripts"**, description "Off
  by default. Sends the transcript and nearby draft text, never audio, to the
  cleanup model." `Switch`, `aria-label` "Clean up transcripts".
- **Instructions** (while on) — title **"Instructions"**, description "Your own
  instructions for cleanup." when custom, else "Fix punctuation, numbers, lists,
  and spoken corrections." Control: a small `Select`, `aria-label` "Cleanup
  instructions", with **"Built-in"** and **"Custom"**; choosing Custom reveals a
  `Textarea`, `aria-label` "Custom cleanup instructions".
- **Cleanup model** — `speech-post-processing-model`, the `CleanupModelRow`,
  rendered only while cleanup is on and a settings scope exists.
- **Correction cue** — `speech-correction-word`, title **"Correction cue"**,
  description "The phrase you say to fix a mistake, like “scratch that”."
  Control: an `Input`, `aria-label` "Correction cue", placeholder `sorry`.

## States

- Microphones: none / several / permission not yet granted (the test block asks
  and re-scans).
- Destination: off / device / an environment / a cloud provider pending
  confirmation / an environment that cannot transcribe (its own description).
- Language: loading (skeleton) / automatic / fixed / provider-detected.
- Models: unavailable (reason) / none downloaded / downloading (cancel) /
  selected / missing.
- Advanced collapsed vs expanded; streaming unsupported.
- Dictionary empty vs populated, project vs shared.
- Cleanup off (only the first row) / on / custom instructions.
- Jumping from settings search to a hidden row lands on its fallback row.

## Data

Client/device settings: `voiceShortcutMode`, the microphone order, the local
dictionary, the correction cue. Scoped/environment settings: the transcription
destination, language, translate-to-English, silence filtering, filler-word
removal, streaming, hardware, model unload timeout, the shared/project
dictionary, the cleanup toggle, instruction mode and text, and the cleanup
model selection. Environment calls drive the model catalogue (list, download,
cancel, delete, select), the hardware and unload writes, the microphone scan and
the microphone/transcription tests.

## Gaps

`SpeechModelBrowser` (model cards, benchmark grades, download progress),
`MicrophoneOrderList`, `MicrophoneTest` and `DictionaryEditor` are each
sizeable. This spec fixes their place, purpose and visible strings; their
internal layouts need a second pass over `VoiceSettingsPanel.tsx`.

## Checklist

1. Four sections: Input, Transcription, Dictionary, Cleanup.
2. The microphone row has a refresh icon button and a draggable priority list
   below it.
3. The shortcut row's description is the selected mode's hint plus a full stop,
   and each option shows its hint underneath.
4. "Transcribe with" lists off, this device, each environment and each cloud
   provider; a provider needs confirming.
5. The language row shows a skeleton control while the model's languages load.
6. Silence filtering and filler words each have three/two alternative
   descriptions depending on the provider.
7. The models row's description names the reference CPU or GPU tier.
8. Streaming, Hardware and Unload model sit behind the Advanced disclosure.
9. Hardware and Unload selects are capped at 288px.
10. The dictionary section's second row is titled "Project dictionary" only in a
    project scope.
11. Cleanup off shows only the first row; on reveals Instructions, the model row
    and the correction cue.
12. The correction-cue input's placeholder is "sorry".
13. Settings search never lands on a hidden row: it falls back per the table
    above.
