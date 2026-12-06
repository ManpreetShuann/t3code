// Pins what the original's `messageMatcher` and `buildSearchSnippet` answer
// for a list of cases, so the Rust port is checked against the original rather
// than against a reading of it.
//
// `packages/shared` resolves `@t3tools/contracts` through its own
// node_modules, which a worktree does not have, so point T3_ORIGINAL_ROOT at
// the checkout that does:
//
//   T3_ORIGINAL_ROOT=/path/to/t3code node --experimental-strip-types \
//     --no-warnings native/rust-rewrite/tools/orchestration-capture-palette.mjs \
//     native/rust-rewrite/server/fixtures/orchestration-read2-palette.json
//
// `server/tests/services_orchestration_read2.rs` asserts every line of it.

import { writeFileSync } from "node:fs";
import { resolve } from "node:path";

const root = resolve(process.env.T3_ORIGINAL_ROOT ?? resolve(import.meta.dirname, "../../.."));
const shared = `${root}/packages/shared/src`;
const server = `${root}/apps/server/src`;

const { messageMatcher, foldSearchQuery, pickedQuery, messageSearchTokens } = await import(
  `${shared}/paletteSearch.ts`
);
const { buildSearchSnippet } = await import(`${server}/orchestration-v2/ThreadSearch.ts`);
const { countThreadSearchOccurrences } = await import(`${shared}/threadSearch.ts`);

/** Query and message pairs that reach each branch of the matcher. */
const GRADES = [
  ["rust", "the rust port"],
  ["rust", "Rust, rust and RUST"],
  ["mode", "the model port"],
  ["rust", "we Trusted it"],
  ["fts", "many drafts"],
  ["fts", "the fts5 index"],
  ["fts5", "many drafts5"],
  ["port", "the rust port"],
  ["json", "the JSONSchema file"],
  ["json schema", "the JSONSchema file"],
  ["schema json", "the JSONSchema file"],
  ["fix sidebar", "please fix sidebar now"],
  ["fix sidebar", "fix the sidebar"],
  ["fix sidebar", `fix${" ".repeat(90)}sidebar`],
  ["fix  sidebar", "please fix sidebar now"],
  ['"fix sidebar"', "please fix sidebar now"],
  ['"fix sidebar"', "fix the sidebar"],
  ['"fix sidebar"', "fix\n      sidebar"],
  ['"fix sidebar"', `fix${" ".repeat(20)}sidebar`],
  ['"rust"', "the rust port"],
  ['"rust"', "we Trusted it"],
  ["cafe", "the Café opens"],
  ["café", "the cafe opens"],
  ["cafe", "the cafeteria opens"],
  ["cafe open", "Café open today"],
  ["cafe", "a café here"],
  ["istanbul", "İstanbul today"],
  ["odos", "ΟΔΟΣ sign"],
  ["lodz", "Łódź today"],
  ["its", "it’s here"],
  ["it’s", "it's here"],
  ["cafe", "sha 7cafe52bb8 landed"],
  ["7cafe52", "sha 7cafe52bb8 landed"],
  ["cafe", "7cafe52bb8 and the cafe"],
  ["dead", "deadbeef1 is not hex-id enough"],
  ["ошибка", "ОШИБКА в коде"],
  ["ошибка", "ошибка в коде"],
  ["中文", "这是中文文件"],
  ["中", "这是中文文件"],
  ["nvme s", "the nvme drive is slow"],
  ["nvme s", `the nvme drive${" ".repeat(80)}s`],
  ["lakebed perf", "lakebed and perf together"],
  ["release", ""],
  ["release", "RELEASE"],
  [" release ", "the release lands"],
  ["side", "🐈 sidebar"],
  ["sidebar", "🇫🇷🇩🇪 sidebar"],
  ["a b", "a b"],
  ["xyz", "the rust port"],
  ["rust port", "rust\tport"],
  ["rust-port", "the rust-port name"],
  [".ts", "open index.ts now"],
  ["JSONSchema", "the JSONSchema file"],
  ["straße", "Straße 12"],
  ["strasse", "Straße 12"],
];

/** Text and match offsets that reach each cut in the snippet builder. */
const SNIPPETS = [
  ["We should fix the sidebar before the release lands this week.", 18],
  ["fix the sidebar", 8],
  ["**bold**  and\n`code`  here", 0],
  [`start ${"word ".repeat(200)}`, 0],
  [`${"word ".repeat(200)}sidebar`, 1000],
  [`${"🇫🇷🇩🇪🇪🇸".repeat(60)} sidebar`, 480],
  [`${"🐈‍⬛".repeat(80)} sidebar`, 400],
  [`${"é".repeat(200)} sidebar`, 400],
  ["one\r\ntwo\r\nthree", 9],
  [`${"中文".repeat(200)}sidebar`, 800],
  [`${"word ".repeat(10)}   tail`, 50],
  [`a${"*".repeat(10)}b sidebar`, 12],
];

/** Text and query pairs for the find bar's occurrence count. */
const COUNTS = [
  ["the rust port and rust again", "rust"],
  ["RUST and rust", "rust"],
  ["it’s and it's", "it's"],
  ["ΟΔΟΣ and οδος", "οδοσ"],
  ["İstanbul", "istanbul"],
  ["aaaa", "aa"],
  ["", "rust"],
  ["rust", ""],
];

const grades = GRADES.map(([query, text]) => ({
  query,
  text,
  foldedQuery: foldSearchQuery(query),
  pickedQuery: pickedQuery(query),
  tokens: messageSearchTokens(query),
  match: messageMatcher(query)(text) ?? null,
}));

const snippets = SNIPPETS.map(([text, at]) => ({
  text,
  at,
  snippet: buildSearchSnippet(text, at),
}));

const counts = COUNTS.map(([text, query]) => ({
  text,
  query,
  count: countThreadSearchOccurrences(text, query),
}));

const out = process.argv[2];
if (!out) throw new Error("usage: orchestration-capture-palette.mjs <fixture path>");
writeFileSync(out, `${JSON.stringify({ grades, snippets, counts }, null, 2)}\n`);
process.stdout.write(
  `pinned ${grades.length} grades, ${snippets.length} snippets, ${counts.length} counts\n`,
);
