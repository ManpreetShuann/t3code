// The `message.dispatch` payload `server/tests/orch_message_attachments.rs` sends,
// with a pending upload, decodes with the original command schema.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const contracts = process.env.T3_CONTRACTS_DIR
  ? resolve(process.env.T3_CONTRACTS_DIR)
  : fileURLToPath(new URL("../../../packages/contracts", import.meta.url));
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { OrchestrationV2Command } = await import(pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href);

const command = {
  type: "message.dispatch",
  commandId: "send-1",
  threadId: "thread:with-files",
  messageId: "message:send-1",
  text: "see attached",
  attachments: [
    {
      type: "file",
      id: "pending-0b0e5c5e-6f5b-4c0e-9d2a-5d8f2a7e9c11-txt",
      name: "notes.txt",
      mimeType: "Text/Plain",
      sizeBytes: 17,
    },
  ],
  dispatchMode: { type: "queue_after_active" },
  createdBy: "user",
  creationSource: "web",
};
const codec = Schema.toCodecJson(OrchestrationV2Command);
const decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(command);
assert.equal(decoded.attachments.length, 1);
console.log("Checked the message.dispatch payload with an uploaded attachment against the original contracts.");
