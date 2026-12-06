# ORCH-READ2 — five orchestration reads

Branch `swarm4/orch-read2`. All five methods of the slice are in
`server/src/services/orchestration.rs`'s `METHODS` and answered by the
`orchestration` family:

| method | state |
| --- | --- |
| `orchestration.getTurnDiff` | ported |
| `orchestration.getFullThreadDiff` | ported |
| `orchestration.searchThreads` | ported, two narrowings below |
| `orchestration.searchThread` | ported, two narrowings below |
| `orchestration.getNativeChildWork` | gate ported; the provider read is a gap |

A restart cut the first worker off part-way; its two checkpoint diffs were
read, found green and kept, and the other three were built on top. The one
claim of its notes that did not survive checking is recorded under
"Corrections" below.

## The RPC lane

`auth/rpc/service_lane.rs`'s `answered_elsewhere` sends an
`orchestration.*` tag to the older handler in `auth/rpc.rs` only when
`orchestration::owns(tag)` is false. Adding these five tags to `METHODS`
therefore moves them from that older lane to this family. `auth/rpc.rs` has
fixture handlers for `getThreadProjection`, `dispatchCommand`,
`subscribeShell` and `subscribeThread` only, so none of the five was answered
anywhere before this slice and none is shadowed now. The test
`the_three_new_reads_are_owned_and_need_the_read_scope` checks `owns` and the
scope for the three new tags, and
`services_orchestration.rs`'s `the_family_does_not_answer_tags_a_later_wave_owns`
keeps its list of still-unowned tags in step.

## How parity was established

Reading the original and porting it is not enough for this slice: its
scoring, folding and cutting rules are dense, and three hand-written
expectations I was confident about turned out to be wrong about the original
rather than about the port (see "Corrections"). So two generated fixtures pin
the original's own answers.

* `tools/orchestration-capture-fold.mjs` → `orchestration/fold_table.rs`.
  Runs the original's own `foldCharacter`, `STROKE_LETTERS` and
  `COMBINING_MARKS` over the BMP and emits `FOLDED` (2812 pairs), `CLASSES`
  (2077 runs) and `ASTRAL_MARKS` (136 runs). The crate has no Unicode
  normalizer and `--locked` makes adding one risky, so the UCD-derived data
  is generated and reviewable instead.

  ```
  cd /home/claude/t3code && node --experimental-strip-types --no-warnings \
    /home/claude/w4-orch-read2/native/rust-rewrite/tools/orchestration-capture-fold.mjs \
    /home/claude/w4-orch-read2/native/rust-rewrite/server/src/services/orchestration
  ```

* `tools/orchestration-capture-palette.mjs` →
  `server/fixtures/orchestration-read2-palette.json`. Pins the original's
  answers for 55 `messageMatcher` grades, 12 `buildSearchSnippet` cuts and 8
  `countThreadSearchOccurrences` counts, each with its `foldSearchQuery`,
  `pickedQuery` and `messageSearchTokens`. The Rust test
  `the_palette_model_answers_what_the_original_answers` asserts the port
  against every case.

  ```
  cd /home/claude/w4-orch-read2 && T3_ORIGINAL_ROOT=/home/claude/t3code \
    node --experimental-strip-types --no-warnings \
    native/rust-rewrite/tools/orchestration-capture-palette.mjs \
    native/rust-rewrite/server/fixtures/orchestration-read2-palette.json
  ```

* `tools/verify-orchestration-read2.mjs` decodes every pinned reply in
  `server/fixtures/orchestration-read2-wire.json` with that method's own
  schema from the original's `WsRpcGroup`, with `onExcessProperty: "error"`,
  and checks it round-trips through the codec. 13 samples across all 5
  methods, success and error for each. It also fails if a method is added to
  `METHODS` without a pinned reply.

  ```
  cd /home/claude/t3code/packages/contracts && node --experimental-strip-types \
    --no-warnings /home/claude/w4-orch-read2/native/rust-rewrite/tools/verify-orchestration-read2.mjs
  # Original TypeScript codecs accepted 13 pinned reply samples across 5 methods.
  ```

  Rewrite the wire fixture with `T3_WRITE_ORCH_READ2_FIXTURE=1` on the test
  run, then re-run this script; the patch bodies come from the Git on the
  machine, so a Git upgrade can change one.

The accented-Latin tables `searchThreads` needs — `accentedForms`,
`ACCENTED_LATIN` and `MESSAGE_HOLDS_ACCENTED_LATIN` — are not transcribed
either. `thread_search::accents()` folds the same character ranges through the
ported `fold` module, so the GLOB character classes and the UTF-8 lead-byte
test are the original's by construction.

## What each module is

| file | the original it ports |
| --- | --- |
| `orchestration/fold.rs` | `paletteSearch.ts`'s folding, word-start and word-end model, over `Vec<u16>` because every offset the original computes is a JS UTF-16 offset |
| `orchestration/fold_table.rs` | generated; see above |
| `orchestration/matcher.rs` | `messageMatcher`, `messageSearchTokens`, `findMessageToken`, the phrase and HEX_ID rules, `shortestSpan` |
| `orchestration/snippet.rs` | `buildSearchSnippet` |
| `orchestration/find_text.rs` | `countThreadSearchOccurrences` and `threadFindText.ts`'s searchable segments |
| `orchestration/thread_search.rs` | `ThreadSearch.ts`: `messageHitsQuery`, `buildMessageSearch`, hit collection, `rankMessageMatches`, `searchOlderSettled` |
| `orchestration/thread_find.rs` | `ThreadFind.ts`: the timeline index, `createOrchestrationV2TurnItemVisibility`, `selectMatch`, `resultForSelection`, `readRevision` |
| `orchestration/native_child_work.rs` | `NativeChildWorkQuery.ts`'s gate and `resolveAntigravityInstanceDirectories` |
| `orchestration/checkpoints.rs`, `diffs.rs`, `git.rs` | `CheckpointDiffQuery` and the refs its capture writes |

`messageHitsQuery` is ported clause for clause, including the `eligible`
MATERIALIZED CTE, both the FTS5 `MATCH` path and the scan path, the
async-answer, rolled-back and cancelled-run exclusions and the two narrowing
`NOT EXISTS` filters. `rusqlite` is `bundled` with FTS5, so the trigram index
the original's migrations create exists in a seeded store and the index path is
the one the tests exercise;
`the_scan_path_answers_what_the_trigram_index_answers` drops the index and
checks the scan path answers the same.

`searchThread` answers the last frame of `searchThreadStream`, which is always
`finish`'s own result, so the stream's early "first hit" frame has no bearing
on the method's answer. `ThreadFind`'s four caches (`scans`, `rendered`,
`text`, `largeText`) make a second keystroke cheap and change no answer, so
the port reads the thread each time.

## Gaps

1. **`getNativeChildWork`'s provider read.** Every check of the original's
   gate is ported, so every thread the original answers `{children: []}` for
   is answered the same way — which is every thread but an Antigravity
   provider-native subagent whose parent's records prove which session it ran
   in. For that one case the answer is
   `readAntigravityChildWork`, a 1700-line reader of the Antigravity CLI's own
   trajectory files, for a provider this port does not drive at all. The port
   derives the profile directory (covered by a test) and then answers
   `OrchestrationV2GetNativeChildWorkError`, because an empty list is the
   original's word that the records prove nothing and the client draws it as
   "no child work", where a typed error says this server cannot read it.

2. **`searchThread`'s segmentation.** The original renders each message
   through the chat client's Markdown pipeline (`remark-parse`, the app's
   `remarkAssistantInsights`, the chat remark and rehype plugin lists,
   `remark-rehype`) and searches the rendered text, so porting it exactly
   means porting the chat renderer. `find_text::segments` walks
   `pulldown-cmark` events and cuts a segment at every boundary the
   original's `THREAD_FIND_BLOCK_TAGS` cuts at, which agrees for prose,
   emphasis, headings, lists, tables, block quotes and code. It differs for a
   Markdown link, image or inline code that resolves to a file in the
   thread's working directory (indexed by its own text, not the file-link
   label the client draws), an assistant citation's quote card, a Codex
   artifact template, an inline skill chip, raw HTML, and a proposed plan's
   preamble that `stripDisplayedPlanMarkdown` drops. None of that changes
   *which* messages match, only how many times a query matches inside one, so
   the find bar can land on a different occurrence of a message that does
   contain the query. `theme` and `skills` are decoded and checked but not
   used, since they only feed that renderer.

3. **`searchThread` in a run-forked thread.** `readTimelineIndex` follows
   `inheritedRunFork` and shows the source thread's items as an inherited
   prefix. `thread_find.rs` reads the thread's own items only, so find in a
   run-forked thread covers the fork and not what it inherited. (The same gap
   is already recorded for `getThreadProjection` in the ORCHSTORE slice.)

4. **`searchThreads`'s older-settled title rows.** `searchOlderSettled`
   returns up to `OLDER_SETTLED_TITLE_ROWS` (15) threads whose *titles*,
   branches, pull requests or project names match, ranked by
   `scoreThreadSearch`, and then the older ones among the message matches.
   The port returns the second half exactly and not the first:
   `scoreThreadSearch` pulls in the command palette's whole field matcher
   (`matchSearchFields`, `matchToken`, `preparedField`, `queryTokens`,
   `matchExactPhrase`, `findWholePhrase`, `matchHint`, `threadSearchFields`,
   `threadFieldQuery`, the typo handling and `matchReference`), which is a
   slice of its own. So a thread settled before the cursor whose title
   matches but whose messages do not is missing from the `threads` rows. The
   `matches` array itself is unaffected, and no row comes back that the
   original would leave out. `environmentLabel` is decoded and checked but
   not used, since it only reaches that ranking.

5. **`getTurnDiff` / `getFullThreadDiff`**, from the first worker and
   unchanged: `listAuthoredPaths` is unported, `fallbackFromToHead` and
   `filePaths` are omitted, submodule folders are not excluded from a
   tracked repository's patch, and no error carries a `cause` (a defect in
   the original, which the wire does not carry).

6. **Unicode normalization.** `fold.rs` folds precomposed characters through
   the generated table rather than NFC/NFD, which `fold.rs`'s own module
   documentation records. `thread_search::nfd_stripped` derives the original's
   `normalize("NFD").replace(/\p{M}/gu, "")` from that table by undoing
   `foldCharacter`'s three extra substitutions and restoring the source's
   case; it agrees for every letter and differs only for a compatibility
   character whose NFKD form is one unit (`²` folds to `2` there, where NFD
   leaves it alone). Those spellings only widen a SQL narrowing filter that
   the matcher then checks in full.

## Corrections to the first worker's notes

Its log said the other three reads "stay out of `METHODS`, so
`services::route` answers `None` and the older lane keeps answering them".
That is wrong: `auth/rpc.rs` has no handler for any of the three, so nothing
answered them. The note was the stated reason for shipping 2 of 5, which is
why all three were implemented here.

## Checks

```
cd /home/claude/w4-orch-read2/native/rust-rewrite
cargo fmt --all --check
cargo clippy --locked -p t3-native-server --all-targets -- -D warnings
CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo test --locked -p t3-native-server
```

No change to `Cargo.toml` or `Cargo.lock`: `regex`, `pulldown-cmark`,
`rusqlite` (bundled, FTS5), `serde_json`, `sha2`, `hex` and `tempfile` were
already there. Git tests set `GIT_CONFIG_GLOBAL=/dev/null` and
`GIT_CONFIG_NOSYSTEM=1` and run in a `tempfile::TempDir`; no test makes a
network call or reads a credential, and
`tools/verify-orchestration-read2.mjs` fails if a pinned sample carries one or
names the folder a test ran in.
