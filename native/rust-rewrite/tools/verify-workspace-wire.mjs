// Decodes the pinned workspace replies with the original's own Effect schemas, so the Rust
// family's wire shapes are checked against the contract rather than against a copy of it.
//
//   node --experimental-strip-types --no-warnings \
//     /home/claude/w2-workspace/native/rust-rewrite/tools/verify-workspace-wire.mjs
//
// Run it from /home/claude/t3code/packages/contracts, or give that directory as the second
// argument. Every reply is decoded with `onExcessProperty: "error"`, so a key the contract does
// not declare fails. Negative controls prove the check has teeth.

import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { resolve } from "node:path";

const samplesPath =
  process.argv[2] ??
  resolve(import.meta.dirname, "../server/tests/fixtures/workspace_wire_samples.json");
const contractsDir = process.argv[3] ?? process.cwd();

// `effect` is resolved from the contracts package, not from this file's own folder.
const fromContracts = createRequire(resolve(contractsDir, "package.json"));
const Schema = await import(pathToFileURL(fromContracts.resolve("effect/Schema")).href);
const rpc = await import(pathToFileURL(resolve(contractsDir, "src/rpc.ts")).href);

const samples = JSON.parse(readFileSync(samplesPath, "utf8"));

/** Which schema each sample is decoded with: the method's success, or one error member. */
const METHODS = {
  "projects.mutate": { tag: "projects.mutate", kind: "success" },
  "projects.mutate.update": { tag: "projects.mutate", kind: "success" },
  "workspace.listFolders": { tag: "workspace.listFolders", kind: "success" },
  "workspace.scanFolders": { tag: "workspace.scanFolders", kind: "success" },
  "workspace.taskFolder": { tag: "workspace.taskFolder", kind: "success" },
  "workspace.layoutCommands": { tag: "workspace.layoutCommands", kind: "success" },
  "workspace.approveLayoutCommands": {
    tag: "workspace.approveLayoutCommands",
    kind: "success",
  },
  "projects.createNew": { tag: "projects.createNew", kind: "success" },
  "subscribeProjectClones.initial": { tag: "subscribeProjectClones", kind: "success" },
  "subscribeProjectClones.update": { tag: "subscribeProjectClones", kind: "success" },
  "projectClone.start": { tag: "projectClone.start", kind: "success" },
  "projectClone.cancel": { tag: "projectClone.cancel", kind: "success" },
  "projectClone.retry": { tag: "projectClone.retry", kind: "success" },
  "subscribeWorktreeSetup.initial": { tag: "subscribeWorktreeSetup", kind: "success" },
  "worktreeSetup.cancel": { tag: "worktreeSetup.cancel", kind: "success" },
  "error.WorkspaceFoldersError": { tag: "workspace.listFolders", kind: "error" },
  "error.TaskFolderError": { tag: "workspace.addTaskFolderRepository", kind: "error" },
  "error.OrchestrationDispatchCommandError": {
    tag: "projects.createFromThread",
    kind: "error",
  },
  "error.ProjectMutationError": { tag: "projects.mutate", kind: "error" },
  "error.SourceControlRepositoryError": { tag: "projectClone.start", kind: "error" },
  "error.EnvironmentAuthorizationError": { tag: "projectClone.cancel", kind: "error" },
};

/** Replies the family can produce that no pinned sample covers, decoded inline. */
const EXTRA = {
  "workspace.taskFolder with a task folder": {
    tag: "workspace.taskFolder",
    kind: "success",
    value: {
      taskFolder: {
        root: "/w/.t3/tasks/t1",
        projectId: "p1",
        projectRoot: "/w/project",
        anchor: "/w",
        projectPath: "/w/.t3/tasks/t1/project",
        projectIsWorktree: true,
        repositories: [
          {
            repositoryPath: "/w/project/inner",
            worktreePath: "/w/.t3/tasks/t1/project/inner",
            name: "inner",
          },
        ],
      },
    },
  },
  "projects.createNew with a commit that failed": {
    tag: "projects.createNew",
    kind: "success",
    value: {
      projectId: "p1",
      workspaceRoot: "/state/projects/notes",
      commitError: "Git has no name or email on this machine.",
    },
  },
  "a clone that is stalled": {
    tag: "subscribeProjectClones",
    kind: "success",
    value: [
      {
        projectId: "p1",
        remoteUrl: "https://example.com/owner/repo.git",
        destinationPath: "/w/repo",
        repository: null,
        phase: "running",
        stage: "receiving",
        percent: 42,
        detail: "Receiving objects: 42% (42/100)",
        stalled: true,
        error: null,
        startedAt: "2026-01-01T00:00:00.000Z",
        endedAt: null,
        sequence: 7,
      },
    ],
  },
  "a clone that was cancelled": {
    tag: "subscribeProjectClones",
    kind: "success",
    value: [
      {
        projectId: "p1",
        remoteUrl: "https://example.com/owner/repo.git",
        destinationPath: "/w/repo",
        repository: null,
        phase: "cancelled",
        stage: "connecting",
        percent: null,
        detail: null,
        stalled: false,
        error: "The clone was cancelled.",
        startedAt: "2026-01-01T00:00:00.000Z",
        endedAt: "2026-01-01T00:00:01.000Z",
        sequence: 8,
      },
    ],
  },
};

/** Values the contract must refuse, so a passing run means the decode is doing work. */
const CONTROLS = [
  {
    name: "an unknown key on a project",
    tag: "projects.mutate",
    kind: "success",
    value: { ...samples["projects.mutate"], surprise: true },
  },
  {
    name: "a clone stage the contract does not declare",
    tag: "subscribeProjectClones",
    kind: "success",
    value: [{ ...samples["subscribeProjectClones.update"][0], stage: "finished" }],
  },
  {
    name: "a folder state the contract does not declare",
    tag: "workspace.listFolders",
    kind: "success",
    value: { folders: [{ name: "x", path: "/x", state: "unknown" }] },
  },
  {
    name: "a layout command kind the contract does not declare",
    tag: "workspace.layoutCommands",
    kind: "success",
    value: { commands: [{ kind: "update", command: "x", approved: false }] },
  },
  {
    name: "a blank project id",
    tag: "projectClone.start",
    kind: "success",
    value: { ...samples["projectClone.start"], projectId: "   " },
  },
  {
    name: "a percent above a hundred",
    tag: "subscribeProjectClones",
    kind: "success",
    value: [{ ...samples["subscribeProjectClones.update"][0], percent: 101 }],
  },
  {
    name: "an error tag outside the method's union",
    tag: "projectClone.cancel",
    kind: "error",
    value: samples["error.SourceControlRepositoryError"],
  },
  {
    name: "a task folder with no anchor",
    tag: "workspace.taskFolder",
    kind: "success",
    value: {
      taskFolder: {
        root: "/w/t",
        projectId: "p1",
        projectRoot: "/w/p",
        projectPath: "/w/t/p",
        projectIsWorktree: true,
        repositories: [],
      },
    },
  },
];

const STREAM_MARKER = "~effect/rpc/RpcSchema/StreamSchema";

function schemaFor(tag, kind) {
  const request = rpc.WsRpcGroup.requests.get(tag);
  if (request === undefined) throw new Error(`no such method: ${tag}`);
  if (kind === "error") return request.errorSchema;
  // A streaming method's success is wrapped; one event has the element schema.
  const success = request.successSchema;
  return STREAM_MARKER in success ? success.success : success;
}

function decode(tag, kind, value) {
  const codec = Schema.toCodecJson(schemaFor(tag, kind));
  return Schema.decodeUnknownSync(codec)(value, { onExcessProperty: "error", errors: "all" });
}

let failures = 0;
const report = (ok, label, detail) => {
  if (!ok) failures += 1;
  console.log(`${ok ? "ok  " : "FAIL"}  ${label}${detail === undefined ? "" : `: ${detail}`}`);
};

for (const [key, { tag, kind }] of Object.entries(METHODS)) {
  if (!(key in samples)) {
    report(false, key, "the pinned file has no such sample");
    continue;
  }
  try {
    decode(tag, kind, samples[key]);
    report(true, `${key} (${tag} ${kind})`);
  } catch (error) {
    report(false, `${key} (${tag} ${kind})`, String(error.message ?? error).split("\n")[0]);
  }
}

for (const key of Object.keys(samples)) {
  if (!(key in METHODS)) report(false, key, "no method is named for this sample");
}

for (const [name, { tag, kind, value }] of Object.entries(EXTRA)) {
  try {
    decode(tag, kind, value);
    report(true, `extra: ${name}`);
  } catch (error) {
    report(false, `extra: ${name}`, String(error.message ?? error).split("\n")[0]);
  }
}

for (const { name, tag, kind, value } of CONTROLS) {
  let refused = false;
  try {
    decode(tag, kind, value);
  } catch {
    refused = true;
  }
  report(refused, `control: ${name}`, refused ? undefined : "was accepted");
}

console.log(failures === 0 ? "\nevery reply decodes, every control is refused" : `\n${failures} failed`);
process.exit(failures === 0 ? 0 : 1);
