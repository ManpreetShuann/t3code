import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

// The launcher checks that this is the pinned reference worktree.
const original = process.argv[2];
assert.ok(original, "Pass the pinned original worktree path.");
const contracts = resolve(original, "packages/contracts");
const require = createRequire(resolve(contracts, "package.json"));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { OrchestrationV2ThreadBoundedSnapshot } = await import(
  pathToFileURL(resolve(contracts, "src/orchestrationV2.ts")).href
);
const decode = Schema.decodeUnknownSync(
  Schema.toCodecJson(OrchestrationV2ThreadBoundedSnapshot),
  { onExcessProperty: "error" },
);
const { threadId, projectId, initial, snapshot, native, sibling, stopped, stoppedPrompt } = JSON.parse(
  readFileSync(0, "utf8"),
);
const empty = decode(initial);
const final = decode(snapshot);
const other = decode(sibling);
const interrupted = decode(stopped);
for (const view of [empty, final, other, interrupted]) {
  assert.equal(view.projection.thread.projectId, projectId);
  assert.equal(view.historyCursor, null);
  assert.equal(view.hasMoreHistory, false);
}
assert.equal(empty.projection.thread.id, threadId);
assert.equal(final.projection.thread.id, threadId);
assert.notEqual(other.projection.thread.id, threadId);
assert.equal(interrupted.projection.thread.id, other.projection.thread.id);
assert.ok(interrupted.snapshotSequence > other.snapshotSequence);
assert.deepEqual(interrupted.projection.messages.map(({ role, text }) => ({ role, text })), [
  { role: "user", text: stoppedPrompt },
]);
assert.deepEqual(interrupted.projection.visibleTurnItems.map(({ item }) => item.type), [
  "user_message",
]);
assert.ok(final.snapshotSequence > empty.snapshotSequence);
for (const view of [empty, other]) {
  assert.deepEqual(view.projection.messages, []);
  assert.deepEqual(view.projection.turnItems, []);
  assert.deepEqual(view.projection.visibleTurnItems, []);
}
assert.equal(native.before, null);
assert.equal(native.turns.length, 2);
assert.equal(final.projection.messages.length, 2 * native.turns.length);
const { messages, turnItems, visibleTurnItems, runs } = final.projection;
assert.equal(runs.length, native.turns.length);
assert.equal(new Set(messages.map(({ id }) => id)).size, messages.length);
assert.equal(new Set(turnItems.map(({ id }) => id)).size, turnItems.length);
assert.deepEqual(visibleTurnItems.map(({ item }) => item.type), [
  "user_message", "assistant_message", "user_message", "assistant_message",
]);
for (const { commandId, ordinal, text, reply } of native.turns) {
  const runId = `fixture-project:run:${threadId}:${commandId}`;
  const userId = `fixture-project:message:${threadId}:${commandId}`;
  const run = runs.find(({ id }) => id === runId);
  assert.equal(run?.status, "completed");
  assert.equal(run?.ordinal, ordinal);
  const prompt = messages.find(({ id }) => id === userId);
  assert.equal(prompt?.runId, runId);
  assert.equal(prompt?.threadId, threadId);
  assert.equal(prompt?.role, "user");
  assert.equal(prompt?.text, text);
  const replies = messages.filter((message) => message.runId === runId && message.role === "assistant");
  assert.equal(replies.length, 1);
  const [assistant] = replies;
  assert.equal(assistant.threadId, threadId);
  assert.equal(assistant.text, reply);
  assert.equal(assistant.streaming, false);
  for (const [message, type] of [[prompt, "user_message"], [assistant, "assistant_message"]]) {
    const visible = visibleTurnItems.filter(({ item }) => item.messageId === message.id);
    assert.equal(visible.length, 1);
    assert.equal(visible[0].sourceThreadId, threadId);
    assert.equal(visible[0].visibility, "local");
    const item = visible[0].item;
    assert.equal(visible[0].sourceItemId, item.id);
    assert.equal(item.type, type);
    assert.equal(item.runId, runId);
    assert.equal(item.text, message.text);
    assert.equal(turnItems.some(({ id }) => id === item.id), type === "user_message");
  }
}
console.log("Pinned original bounded schema decoded both Rust-written turns and their exact native history.");
