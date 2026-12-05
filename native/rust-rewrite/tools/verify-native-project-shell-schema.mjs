// Optional acceptance of real Rust project-only HTTP metadata through the
// pinned original contract. The default Python smoke does not need Node.
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { isAbsolute } from "node:path";
import { pathToFileURL } from "node:url";
import { OrchestrationProjectShell } from "../../../packages/contracts/src/orchestrationProject.ts";
import { OrchestrationV2ShellHttpSnapshot } from "../../../packages/contracts/src/orchestrationV2.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const codec = Schema.toCodecJson(OrchestrationV2ShellHttpSnapshot);
const decode = Schema.decodeUnknownSync(codec);
const isRecord = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
const hasOnlyFields = (value, fields) =>
  isRecord(value) && Object.keys(value).every((key) => Object.hasOwn(fields, key));
const isEmptyArray = (value) => Array.isArray(value) && value.length === 0;
const timestamp = (value) =>
  typeof value === "string" &&
  /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/.test(value)
    ? Date.parse(value)
    : NaN;

let input;
try {
  input = JSON.parse(readFileSync(0, "utf8"));
} catch {
  throw new Error("Expected a JSON envelope containing a native project shell snapshot.");
}
if (!isRecord(input) || Object.keys(input).length !== 1 || !Object.hasOwn(input, "snapshot")) {
  throw new Error("Expected exactly one native project shell snapshot.");
}
const { snapshot } = input;
if (
  !hasOnlyFields(snapshot, OrchestrationV2ShellHttpSnapshot.fields) ||
  snapshot.schemaVersion !== 2 ||
  !Number.isSafeInteger(snapshot.snapshotSequence) ||
  snapshot.snapshotSequence < 0 ||
  !Array.isArray(snapshot.projects) ||
  snapshot.projects.length !== 2 ||
  !isEmptyArray(snapshot.threads) ||
  !isEmptyArray(snapshot.archivedThreads)
) {
  throw new Error("Expected a full version-2 native project-only snapshot with two projects.");
}

const ids = new Set();
const roots = new Set();
for (const project of snapshot.projects) {
  if (!hasOnlyFields(project, OrchestrationProjectShell.fields)) {
    throw new Error("The native project shell contains fields outside the pinned contract.");
  }
  const created = timestamp(project.createdAt);
  const updated = timestamp(project.updatedAt);
  if (
    typeof project.id !== "string" ||
    project.id.length === 0 ||
    ids.has(project.id) ||
    typeof project.workspaceRoot !== "string" ||
    !isAbsolute(project.workspaceRoot) ||
    roots.has(project.workspaceRoot) ||
    !Number.isFinite(created) ||
    !Number.isFinite(updated) ||
    updated < created ||
    !isEmptyArray(project.scripts) ||
    project.defaultModelSelection !== null ||
    (Object.hasOwn(project, "repositoryIdentity") && project.repositoryIdentity !== null)
  ) {
    throw new Error("The expected distinct linked project metadata is incomplete.");
  }
  ids.add(project.id);
  roots.add(project.workspaceRoot);
}

let decoded;
try {
  decoded = decode(snapshot, { onExcessProperty: "error" });
} catch {
  // Do not print a decoder tree containing linked paths or project IDs.
  throw new Error("The pinned shell codec rejected native project metadata.");
}
if (
  decoded.projects.length !== snapshot.projects.length ||
  !isEmptyArray(decoded.threads) ||
  !isEmptyArray(decoded.archivedThreads) ||
  decoded.projects.some((project, index) => {
    const sent = snapshot.projects[index];
    return ["id", "title", "workspaceRoot", "createdAt", "updatedAt"].some(
      (key) => project[key] !== sent[key],
    );
  })
) {
  throw new Error("The pinned shell codec did not preserve both linked projects.");
}
console.log("Pinned shell codec accepted both native linked projects without omissions.");
