// Runs the original cloud speech services (apps/server/src/speech/CloudSpeech.ts and
// OpenRouterSignIn.ts) against a recording fake fetch, and checks
// server/fixtures/cloud-speech-wire.json against what they send and answer. With
// `--write`, rewrites the fixture instead. Run from the original's apps/server:
//   cd /home/user/t3code-original/apps/server && \
//   /opt/node22/bin/node <rust-rewrite>/tools/verify-cloud-speech-wire.mjs [--write]
import { createHash } from "node:crypto";
import { deepStrictEqual } from "node:assert";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const fixturePath = new URL("../server/fixtures/cloud-speech-wire.json", import.meta.url);
const require = createRequire(pathToFileURL(resolve(server, "package.json")));
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);
const src = (path) => import(pathToFileURL(resolve(server, path)).href);

const Effect = await pkg("effect/Effect");
const Layer = await pkg("effect/Layer");
const Redacted = await pkg("effect/Redacted");
const Schema = await pkg("effect/Schema");
const Stream = await pkg("effect/Stream");
const SecureRandom = await pkg("effect/crypto/SecureRandom");
const Digest = await pkg("effect/crypto/Digest");
const { FetchHttpClient } = await pkg("effect/http");
const NodeServices = await pkg("@effect/platform-node/NodeServices");
const C = await src("../../packages/contracts/src/index.ts");
const SecretResolver = await src("../../packages/secret-provider-core/src/server/SecretResolver.ts");
const SharedSpeech = await src("../../packages/shared/src/speech.ts");
const ServerSettings = await src("src/serverSettings.ts");
const CloudSpeech = await src("src/speech/CloudSpeech.ts");
const OpenRouterSignIn = await src("src/speech/OpenRouterSignIn.ts");
const { applySpeechAliases } = await src("src/speech/customWords.ts");
const { removeSpeechFillerWords } = await src("src/speech/fillerWords.ts");

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

async function recordBody(body) {
  if (body === undefined || body === null) return null;
  if (body instanceof FormData) {
    const form = [];
    for (const [name, value] of body.entries()) {
      if (typeof value === "string") form.push([name, value]);
      else {
        const bytes = new Uint8Array(await value.arrayBuffer());
        form.push([name, { file: value.name, type: value.type, size: bytes.byteLength, sha256: sha256(bytes) }]);
      }
    }
    return { form };
  }
  const text = typeof body === "string" ? body : new TextDecoder().decode(body);
  return { json: JSON.parse(text) };
}

// Replies in order; each is {status, body, contentType?}.
function fakeFetch(replies) {
  const sent = [];
  const fetch = async (url, init) => {
    sent.push({
      method: init?.method ?? "GET",
      url: String(url),
      headers: [...new Headers(init?.headers)].sort(([a], [b]) => (a < b ? -1 : 1)),
      body: await recordBody(init?.body),
      redirect: init?.redirect ?? null,
    });
    const reply = replies.shift();
    if (reply === undefined) throw new Error("No reply left for " + url);
    return new Response(reply.body, {
      status: reply.status,
      headers: { "content-type": reply.contentType ?? "application/json" },
    });
  };
  return { sent, fetch };
}

function services(credentials, resolved) {
  const randomBytes = (size) => Uint8Array.from({ length: size }, (_, index) => (index * 7 + size) % 256);
  const cloud = CloudSpeech.layer.pipe(
    Layer.provide(NodeServices.layer),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(ServerSettings.ServerSettingsService.layerTest({ cloudSpeechCredentials: credentials })),
    Layer.provide(
      Layer.mock(SecretResolver.SecretResolver)({
        read: (references) => Effect.succeed(references.map(() => resolved ?? undefined)),
        label: () => Effect.succeed("Work"),
        invalidate: () => Effect.void,
      }),
    ),
  );
  const signIn = OpenRouterSignIn.layer.pipe(
    Layer.provide(cloud),
    Layer.provide(FetchHttpClient.layer),
    Layer.provide(NodeServices.layer),
    Layer.provide(Layer.succeed(SecureRandom.SecureRandom, SecureRandom.make(randomBytes))),
    Layer.provide(Digest.layerWebCrypto),
  );
  return Layer.mergeAll(cloud, signIn);
}

const encodeFailure = (error) => {
  if (error._tag === "CloudSpeechError") return Schema.encodeSync(C.CloudSpeechError)(error);
  if (error._tag === "SpeechSynthesisError") return Schema.encodeSync(C.SpeechSynthesisError)(error);
  if (error._tag === "OpenRouterSignInError") return Schema.encodeSync(C.OpenRouterSignInError)(error);
  if (error._tag === "SpeechInvalidAudioError") return { _tag: "SpeechInvalidAudioError" };
  throw new Error(`Unexpected failure ${error._tag}`);
};

async function run(setup, replies, body) {
  const { sent, fetch } = fakeFetch([...replies]);
  const program = Effect.gen(function* () {
    return yield* body.pipe(Effect.provideService(FetchHttpClient.Fetch, fetch), Effect.result);
  }).pipe(Effect.provide(services(setup.credentials ?? {}, setup.resolved)));
  const result = await Effect.runPromise(program);
  return {
    requests: sent,
    result: result._tag === "Success" ? { ok: result.success } : { error: encodeFailure(result.failure) },
  };
}

const json = (value, status = 200) => ({ status, body: JSON.stringify(value) });
const floats = (samples) => [...new Uint8Array(new Float32Array(samples).buffer)];
const options = (overrides = {}) => ({ ...C.DEFAULT_SPEECH_TRANSCRIPTION_OPTIONS, ...overrides });
const words = (...terms) => terms.map((term) => (Array.isArray(term) ? { term: term[0], aliases: term[1] } : { term, aliases: [] }));
const orCatalog = json({
  data: [
    { id: "openai/whisper-large-v3-turbo", name: " Whisper Turbo " },
    { id: "mistral/voxtral-small" },
    { id: "openrouter/auto", name: "Auto" },
  ],
});

const transcribeCases = [
  {
    name: "openai_words_hints_and_cleanup",
    provider: "openai",
    credentials: { openai: "sk-openai-fixture" },
    pcm: [0, 0.5, -0.5, 1, -1],
    options: options({
      speechLanguage: "en",
      speechCustomWords: words(["T3 Code", ["tee three code"]], "a<b", "line\nbreak"),
      speechHints: ["Server"],
    }),
    replies: [json({ text: "  Um, tee three code is great uh.  Really   good  " })],
  },
  {
    name: "xai_auto_keeps_fillers_without_silence_filter",
    provider: "xai",
    credentials: { xai: "xai-fixture" },
    pcm: [0.25],
    options: options({ speechLanguage: "auto", speechRemoveFillerWords: false, speechSilenceFiltering: false, speechCustomWords: words("Grok") }),
    replies: [json({ text: "uh grock works um" })],
  },
  {
    name: "xai_german_with_correction_cue",
    provider: "xai",
    credentials: { xai: "xai-fixture" },
    pcm: [0.1, 0.2],
    options: options({ speechLanguage: "de", speechCorrectionWord: "sorry", speechHints: ["Äh"] }),
    replies: [json({ text: "Äh das ist, sorry, gut ähm. Hmm\n  neue   Zeile  " })],
  },
  {
    name: "elevenlabs_french_keyterm_limits",
    provider: "elevenlabs",
    credentials: { elevenlabs: "el-fixture" },
    pcm: [0],
    options: options({
      speechLanguage: "fr",
      speechCustomWords: words("one two three four five", "one two three four five six", "x".repeat(50), "\u{1F600}".repeat(25), " a  b "),
    }),
    replies: [json({ text: "euh bonjour" })],
  },
  {
    name: "openrouter_model_in_catalog",
    provider: "openrouter",
    model: "openai/whisper-large-v3-turbo",
    credentials: { openrouter: "or-fixture" },
    pcm: [0.5],
    options: options({ speechLanguage: "ja", speechCustomWords: words(["Claude", ["clawed"]]) }),
    replies: [orCatalog, json({ text: "clawed CLAWED Clawed's clawedx" })],
  },
  {
    name: "openrouter_model_not_in_catalog",
    provider: "openrouter",
    model: "mistral/voxtral-mini",
    credentials: { openrouter: "or-fixture" },
    pcm: [0.5],
    options: options(),
    replies: [orCatalog],
  },
  {
    name: "openrouter_catalog_unavailable",
    provider: "openrouter",
    model: "mistral/voxtral-small",
    credentials: { openrouter: "or-fixture" },
    pcm: [0.5],
    options: options(),
    replies: [{ status: 500, body: "down" }],
  },
  { name: "openrouter_without_model", provider: "openrouter", credentials: { openrouter: "or-fixture" }, pcm: [0], options: options(), replies: [] },
  { name: "openrouter_router_shortcut", provider: "openrouter", model: "openrouter/auto", credentials: { openrouter: "or-fixture" }, pcm: [0], options: options(), replies: [] },
  { name: "missing_key", provider: "openai", credentials: { xai: "xai-fixture" }, pcm: [0], options: options(), replies: [] },
  { name: "missing_key_before_bad_audio", provider: "elevenlabs", credentials: {}, pcmBytes: [1, 2, 3], options: options(), replies: [] },
  { name: "odd_byte_audio", provider: "openai", credentials: { openai: "sk-openai-fixture" }, pcmBytes: [1, 2, 3], options: options(), replies: [] },
  { name: "loud_sample", provider: "openai", credentials: { openai: "sk-openai-fixture" }, pcm: [0, 1.5], options: options(), replies: [] },
  { name: "nan_sample", provider: "xai", credentials: { xai: "xai-fixture" }, pcm: [Number.NaN], options: options(), replies: [] },
  { name: "key_with_space", provider: "openai", credentials: { openai: "has space" }, pcm: [0], options: options(), replies: [] },
  { name: "key_that_is_url", provider: "xai", credentials: { xai: "https://example.invalid/key" }, pcm: [0], options: options(), replies: [] },
  {
    name: "reference_resolves",
    provider: "elevenlabs",
    credentials: { elevenlabs: { provider: "work", reference: "op://Work/Voice/key" } },
    resolved: "resolved-fixture",
    pcm: [0],
    options: options({ speechLanguage: "xx" }),
    replies: [json({ text: "ok" })],
  },
  {
    name: "reference_unreadable",
    provider: "openai",
    credentials: { openai: { provider: "work", reference: "op://Work/Voice/key" } },
    resolved: null,
    pcm: [0],
    options: options(),
    replies: [],
  },
  ...[
    ["status_401", "openai", 401],
    ["status_402", "xai", 402],
    ["status_403", "elevenlabs", 403],
    ["status_429", "openai", 429],
    ["status_404_openai", "openai", 404],
    ["status_500", "xai", 500],
    ["status_302", "openai", 302],
  ].map(([name, provider, status]) => ({
    name,
    provider,
    credentials: { [provider]: "key-fixture" },
    pcm: [0],
    options: options(),
    replies: [{ status, body: "upstream detail" }],
  })),
  {
    name: "status_404_openrouter",
    provider: "openrouter",
    model: "openai/whisper-large-v3-turbo",
    credentials: { openrouter: "or-fixture" },
    pcm: [0],
    options: options(),
    replies: [orCatalog, { status: 404, body: "gone" }],
  },
  { name: "reply_without_text", provider: "openai", credentials: { openai: "k" }, pcm: [0], options: options(), replies: [json({ txt: "x" })] },
  { name: "reply_not_json", provider: "openai", credentials: { openai: "k" }, pcm: [0], options: options(), replies: [{ status: 200, body: "<html>" }] },
];

const transcribe = [];
for (const testCase of transcribeCases) {
  const pcmBytes = testCase.pcmBytes ?? floats(testCase.pcm);
  const decodedOptions = Schema.decodeUnknownSync(C.SpeechTranscriptionOptions)(testCase.options);
  const outcome = await run(
    testCase,
    testCase.replies,
    Effect.gen(function* () {
      const cloud = yield* CloudSpeech.CloudSpeech;
      return yield* cloud.transcribe(testCase.provider, Uint8Array.from(pcmBytes), decodedOptions, testCase.model);
    }),
  );
  transcribe.push({
    name: testCase.name,
    provider: testCase.provider,
    ...(testCase.model !== undefined ? { model: testCase.model } : {}),
    credentials: testCase.credentials,
    resolved: testCase.resolved ?? null,
    pcmBase64: Buffer.from(pcmBytes).toString("base64"),
    options: testCase.options,
    replies: testCase.replies,
    ...outcome,
  });
}

const catalogCases = [
  { name: "filters_and_names", replies: [orCatalog] },
  { name: "null_name_fails", replies: [json({ data: [{ id: "a/b", name: null }] })] },
  { name: "status_503", replies: [{ status: 503, body: "x" }] },
  { name: "empty", replies: [json({ data: [] })] },
];
const catalog = [];
for (const testCase of catalogCases) {
  const outcome = await run(
    {},
    testCase.replies,
    Effect.gen(function* () {
      return yield* (yield* CloudSpeech.CloudSpeech).models;
    }),
  );
  catalog.push({ name: testCase.name, replies: testCase.replies, ...outcome });
}

const elevenModels = json([
  { model_id: "eleven_multilingual_v2", name: "Multilingual v2" },
  { model_id: "eleven_v3", name: "" },
  { model_id: "scribe_v1", name: "Scribe", can_do_text_to_speech: false },
  { model_id: "eleven_flash", can_do_text_to_speech: true },
]);
const elevenVoices = json({ voices: [{ voice_id: "JBFqnCBsd6RMkjVDRZzb", name: "George" }, { voice_id: "v2", name: "Aria" }] });
const synthesisCatalogCases = [
  { name: "xai", provider: "xai", credentials: { xai: "xai-fixture" }, replies: [json({ voices: [{ voice_id: "eve" }, { voice_id: "ara" }] })] },
  { name: "xai_missing_key", provider: "xai", credentials: {}, replies: [] },
  { name: "xai_rejected", provider: "xai", credentials: { xai: "xai-fixture" }, replies: [{ status: 401, body: "no" }] },
  { name: "elevenlabs", provider: "elevenlabs", credentials: { elevenlabs: "el-fixture" }, replies: [elevenModels, elevenVoices] },
  { name: "elevenlabs_rejected", provider: "elevenlabs", credentials: { elevenlabs: "el-fixture" }, replies: [{ status: 403, body: "no" }] },
  { name: "elevenlabs_rate_limited_voices", provider: "elevenlabs", credentials: { elevenlabs: "el-fixture" }, replies: [elevenModels, { status: 429, body: "slow" }] },
  { name: "elevenlabs_unreadable", provider: "elevenlabs", credentials: { elevenlabs: "bad key" }, replies: [] },
  {
    name: "openrouter_default_present",
    provider: "openrouter",
    credentials: {},
    replies: [json({ data: [{ id: "x/tts", supported_voices: null }, { id: "qwen/qwen-audio-3.0-tts-flash", name: "Qwen", supported_voices: ["Cherry"] }] })],
  },
  { name: "openrouter_first_model", provider: "openrouter", credentials: {}, replies: [json({ data: [{ id: "x/tts", name: "", supported_voices: ["a", "b"] }] })] },
  { name: "openrouter_empty", provider: "openrouter", credentials: {}, replies: [json({ data: [] })] },
  { name: "openrouter_down", provider: "openrouter", credentials: {}, replies: [{ status: 500, body: "x" }] },
];
const synthesisCatalogs = [];
for (const testCase of synthesisCatalogCases) {
  const outcome = await run(
    testCase,
    testCase.replies,
    Effect.gen(function* () {
      return yield* (yield* CloudSpeech.CloudSpeech).synthesisModels(testCase.provider);
    }),
  );
  synthesisCatalogs.push({ name: testCase.name, provider: testCase.provider, credentials: testCase.credentials, replies: testCase.replies, ...outcome });
}

const synthesisInput = (overrides) => ({ text: "Read this.", model: "", voice: "", speed: 1.25, language: "en", ...overrides });
const synthesisRequestCases = [
  { name: "xai_default_voice", provider: "xai", credentials: { xai: "xai-fixture" }, input: synthesisInput({}), replies: [{ status: 500, body: "x" }] },
  { name: "xai_named_voice", provider: "xai", credentials: { xai: "xai-fixture" }, input: synthesisInput({ voice: "ara", language: "auto", speed: 0.7 }), replies: [{ status: 401, body: "x" }] },
  { name: "openrouter_without_model", provider: "openrouter", credentials: { openrouter: "or-fixture" }, input: synthesisInput({}), replies: [] },
  {
    name: "openrouter_catalog_voice",
    provider: "openrouter",
    credentials: { openrouter: "or-fixture" },
    input: synthesisInput({ model: "qwen/qwen-audio-3.0-tts-flash" }),
    replies: [json({ data: [{ id: "qwen/qwen-audio-3.0-tts-flash", supported_voices: ["Cherry", "Ethan"] }] }), { status: 429, body: "x" }],
  },
  {
    name: "openrouter_no_catalog_voice",
    provider: "openrouter",
    credentials: { openrouter: "or-fixture" },
    input: synthesisInput({ model: "x/tts" }),
    replies: [json({ data: [] }), { status: 500, body: "x" }],
  },
  { name: "openrouter_named_voice", provider: "openrouter", credentials: { openrouter: "or-fixture" }, input: synthesisInput({ model: "x/tts", voice: "Ethan" }), replies: [{ status: 403, body: "x" }] },
  { name: "elevenlabs_defaults", provider: "elevenlabs", credentials: { elevenlabs: "el-fixture" }, input: synthesisInput({}), replies: [{ status: 500, body: "x" }] },
  { name: "elevenlabs_encoded_voice", provider: "elevenlabs", credentials: { elevenlabs: "el-fixture" }, input: synthesisInput({ voice: "a b/c?ü", model: "eleven_v3" }), replies: [{ status: 500, body: "x" }] },
  { name: "elevenlabs_missing_key", provider: "elevenlabs", credentials: {}, input: synthesisInput({}), replies: [] },
];
const synthesisRequests = [];
for (const testCase of synthesisRequestCases) {
  const outcome = await run(
    testCase,
    testCase.replies,
    Effect.gen(function* () {
      const cloud = yield* CloudSpeech.CloudSpeech;
      return yield* Stream.runCollect(cloud.stream(testCase.provider, testCase.input));
    }),
  );
  synthesisRequests.push({ name: testCase.name, provider: testCase.provider, credentials: testCase.credentials, input: testCase.input, replies: testCase.replies, ...outcome });
}

// Sign-in: start, then finish with each kind of exchange reply, then read the status.
const signInCases = [
  { name: "callback_signed_in", callbackUrl: "https://example.invalid/api/voice/cloud/openrouter/callback", replies: [json({ key: "or-created" })] },
  { name: "pasted_code_rejected", callbackUrl: null, replies: [{ status: 403, body: "x" }] },
  { name: "bad_request_rejected", callbackUrl: null, replies: [{ status: 400, body: "x" }] },
  { name: "server_error", callbackUrl: null, replies: [{ status: 502, body: "x" }] },
  { name: "reply_without_key", callbackUrl: null, replies: [json({ token: "x" })] },
  { name: "unknown_state", callbackUrl: null, replies: [], state: "not-a-started-state" },
];
const signIns = [];
for (const testCase of signInCases) {
  const outcome = await run(
    {},
    testCase.replies,
    Effect.gen(function* () {
      const signIn = yield* OpenRouterSignIn.OpenRouterSignIn;
      const cloud = yield* CloudSpeech.CloudSpeech;
      const started = yield* signIn.start({ callbackUrl: testCase.callbackUrl, label: "T3 Code (Fixture Mac)" });
      const pending = yield* signIn.status(started.state);
      const state = testCase.state ?? started.state;
      const finished = yield* signIn.finish(state, "code-fixture").pipe(Effect.result);
      const replay = yield* signIn.finish(state, "code-fixture").pipe(Effect.result);
      return {
        started,
        pending,
        finished: finished._tag === "Success" ? null : encodeFailure(finished.failure),
        replay: replay._tag === "Success" ? null : encodeFailure(replay.failure),
        status: yield* signIn.status(state),
        configured: (yield* cloud.configured).openrouter,
      };
    }),
  );
  signIns.push({ name: testCase.name, callbackUrl: testCase.callbackUrl, state: testCase.state ?? null, replies: testCase.replies, ...outcome });
}

// Request bodies: a little-endian options length, UTF-8 options, then PCM.
const frame = (optionsBytes, pcm, length = optionsBytes.length) => {
  const body = new Uint8Array(4 + optionsBytes.length + pcm.length);
  new DataView(body.buffer).setUint32(0, length, true);
  body.set(optionsBytes, 4);
  body.set(pcm, 4 + optionsBytes.length);
  return body;
};
const utf8 = (value) => new TextEncoder().encode(typeof value === "string" ? value : JSON.stringify(value));
const base = { speechLanguage: "en", speechTranslateToEnglish: false, speechCustomWords: [], speechRemoveFillerWords: true };
const bodyCases = [
  ["empty", new Uint8Array(0)],
  ["three_bytes", new Uint8Array(3)],
  ["no_pcm", frame(utf8(base), [])],
  ["length_past_end", frame(utf8(base), [0, 0, 0, 0], 4000)],
  ["length_over_limit", frame(utf8(base), [0, 0, 0, 0], 300_001)],
  ["minimal_defaults_silence_filter", frame(utf8(base), [1, 2, 3, 4])],
  ["extra_keys_ignored", frame(utf8({ ...base, extra: 1, speechSilenceFiltering: false }), [1, 2, 3, 4, 5])],
  ["bad_utf8", frame(new Uint8Array([0xff, 0xfe]), [1])],
  ["not_json", frame(utf8("{"), [1])],
  ["short_language", frame(utf8({ ...base, speechLanguage: "e" }), [1])],
  ["long_language", frame(utf8({ ...base, speechLanguage: "x".repeat(17) }), [1])],
  ["missing_field", frame(utf8({ speechLanguage: "en" }), [1])],
  ["duplicate_words", frame(utf8({ ...base, speechCustomWords: [{ term: "Foo", aliases: [] }, { term: "bar", aliases: [" foo "] }] }), [1])],
  ["blank_word", frame(utf8({ ...base, speechCustomWords: [{ term: "  ", aliases: [] }] }), [1])],
  ["too_many_aliases", frame(utf8({ ...base, speechCustomWords: [{ term: "a", aliases: "bcdefghij".split("") }] }), [1])],
  ["long_term", frame(utf8({ ...base, speechCustomWords: [{ term: "x".repeat(51), aliases: [] }] }), [1])],
  ["too_many_hints", frame(utf8({ ...base, speechHints: "abcdefghi".split("") }), [1])],
  ["empty_hint", frame(utf8({ ...base, speechHints: [""] }), [1])],
  ["long_cue", frame(utf8({ ...base, speechCorrectionWord: "x".repeat(51) }), [1])],
  ["empty_cue", frame(utf8({ ...base, speechCorrectionWord: "", speechHints: ["Hint"] }), [1])],
  ["null_hints", frame(utf8({ ...base, speechHints: null }), [1])],
  ["full_vocabulary", frame(utf8({ ...base, speechCustomWords: Array.from({ length: 100 }, (_, index) => ({ term: `w${index}`, aliases: [] })) }), [1])],
  ["too_much_vocabulary", frame(utf8({ ...base, speechCustomWords: Array.from({ length: 101 }, (_, index) => ({ term: `w${index}`, aliases: [] })) }), [1])],
];
const bodies = bodyCases.map(([name, body]) => {
  let decoded;
  try {
    decoded = SharedSpeech.decodeSpeechPcmRequest(body);
  } catch {
    return { name, bodyBase64: Buffer.from(body).toString("base64"), valid: false };
  }
  return {
    name,
    bodyBase64: Buffer.from(body).toString("base64"),
    valid: true,
    options: Schema.encodeSync(C.SpeechTranscriptionOptions)(decoded.options),
    pcmBase64: Buffer.from(decoded.pcm).toString("base64"),
  };
});

const aliasCases = [
  ["hello tee three code and TEE THREE CODE", words(["T3 Code", ["tee three code"]])],
  ["Tee three coder tee three code_x tee-three code", words(["T3 Code", ["tee three code", "tee-three code"]])],
  ["go to see sharp, c#, C# now", words(["C#", ["see sharp"]])],
  ["k8s and kubernetes and K8S", words(["Kubernetes", ["k8s"]])],
  ["漢字foo漢字 éfoo foo", words("foo", ["Foo", ["fOO"]])],
  ["nothing to see", []],
  ["ab abc abcd", words(["X", ["ab", "abc"]], ["Y", ["abcd"]])],
  ["straße STRASSE", words(["Street", ["straße"]])],
];
const fillerCases = [
  ["Um, so uh, I think hmm we should. Uhm ok", "en", undefined],
  ["umbrella uh-huh uhh, mmm. Ah eh", "en", undefined],
  ["Um this stays in auto", "auto", undefined],
  ["Äh das ist ähm gut, euh", "de", undefined],
  ["Euh bonjour, um", "fr-CA", undefined],
  ["Make it 42, sorry, 24 uh", "en", "sorry"],
  ["I mean, wait no I mean  the other", "en", "I  mean"],
  ["a.b uh. c\t\t d \n  uh  \r\n e", "en", undefined],
  ["хм ммм привет", "ru", undefined],
  ["  uh  ", "en", ""],
  ["regex (a+) um", "en", "(a+)"],
];
const text = {
  aliases: aliasCases.map(([input, dictionary]) => ({ text: input, words: dictionary, out: applySpeechAliases(input, dictionary) })),
  fillers: fillerCases.map(([input, language, cue]) => ({
    text: input,
    language,
    ...(cue !== undefined ? { cue } : {}),
    out: removeSpeechFillerWords(input, language, cue),
  })),
};

// Every error reply the routes give, encoded by the original's own codecs.
const errors = {
  cloudSpeechError: Schema.encodeSync(C.CloudSpeechError)(new C.CloudSpeechError({ provider: "xai", reason: "rate-limit" })),
  synthesisError: Schema.encodeSync(C.SpeechSynthesisError)(new C.SpeechSynthesisError({ provider: "elevenlabs", reason: "unavailable" })),
  signInError: Schema.encodeSync(C.OpenRouterSignInError)(new C.OpenRouterSignInError({ reason: "expired" })),
};

const fixture = { transcribe, catalog, synthesisCatalogs, synthesisRequests, signIns, bodies, text, errors };
const written = JSON.stringify(fixture, null, 2) + "\n";
if (process.argv.includes("--write")) {
  writeFileSync(fixturePath, written);
  console.log(`Wrote ${transcribe.length + catalog.length + synthesisCatalogs.length + synthesisRequests.length + signIns.length + bodies.length} cases.`);
} else {
  deepStrictEqual(JSON.parse(written), JSON.parse(readFileSync(fixturePath, "utf8")));
  console.log("The original cloud speech services matched every fixture case.");
}
