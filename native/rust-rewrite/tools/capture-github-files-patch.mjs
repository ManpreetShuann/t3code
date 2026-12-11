// Capture what the original's GitHub files-API patch builder answers, so the
// Rust port in `services/pull_requests/diff.rs` is compared with the real one.
// Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     <this file> <output.json>
import { writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const json = await import(
  pathToFileURL(
    `${process.cwd()}/../../packages/source-control-github/src/server/gitHubPullRequestJson.ts`,
  ).href
);

const file = (overrides) => ({ filename: "src/a.ts", status: "modified", patch: "@@ -1 +1 @@\n-a\n+b", additions: 1, deletions: 1, ...overrides });
const pages = {
  plain: [file({})],
  trailingNewline: [file({ patch: "@@ -1 +1 @@\n-a\n+b\n" })],
  added: [file({ filename: "new.txt", status: "added", patch: "@@ -0,0 +1 @@\n+x", additions: 1, deletions: 0 })],
  removed: [file({ filename: "gone.txt", status: "removed", patch: "@@ -1 +0,0 @@\n-x", additions: 0, deletions: 1 })],
  renamedPure: [file({ filename: "b.txt", previous_filename: "a.txt", status: "renamed", patch: null, additions: 0, deletions: 0 })],
  renamedChanged: [file({ filename: "b.txt", previous_filename: "a.txt", status: "renamed" })],
  renamedNoPrevious: [file({ filename: "b.txt", previous_filename: "", status: "renamed" })],
  binary: [file({ filename: "img.png", patch: undefined, additions: 0, deletions: 0, status: "added" })],
  largeModified: [file({ patch: undefined, additions: 0, deletions: 0, status: "modified" })],
  changedNoPatch: [file({ patch: "", additions: 3, deletions: 1 })],
  statusSpaces: [file({ status: "  RENAMED ", previous_filename: "old.ts" })],
  quoted: [file({ filename: 'we "ird"\tname\u0001.txt' }), file({ filename: "café/\u{1f680}.ts" })],
  nullFields: [file({ status: null, previous_filename: null, additions: null, deletions: null })],
  invalidEntries: [null, 5, "x", {}, { filename: 3 }, file({ additions: 1.5 }), file({ patch: 4 }), file({ filename: "ok.ts" })],
  empty: [],
};
const cases = [];
for (const [name, entries] of Object.entries(pages)) {
  const raw = JSON.stringify(entries);
  const decoded = json.decodePullRequestFilesJson(raw);
  const out = decoded._tag === "Success" || decoded.success !== undefined ? decoded.success : null;
  cases.push({ name, kind: "pull", input: raw, output: out });
  const commit = JSON.stringify({ files: entries });
  const decodedCommit = json.decodeCommitFilesJson(commit);
  cases.push({
    name,
    kind: "commit",
    input: commit,
    output: decodedCommit.success ?? null,
  });
}
for (const [name, raw] of Object.entries({
  notJson: "nope",
  objectForPull: "{}",
  arrayForCommit: "[]",
  nullFiles: '{"files":null}',
  noFiles: "{}",
  filesNotArray: '{"files":3}',
})) {
  const pull = json.decodePullRequestFilesJson(raw);
  const commit = json.decodeCommitFilesJson(raw);
  cases.push({ name, kind: "pull", input: raw, output: pull.success ?? null });
  cases.push({ name, kind: "commit", input: raw, output: commit.success ?? null });
}
writeFileSync(process.argv[2], JSON.stringify(cases, null, 1));
console.log(`${cases.length} cases`);
