// Drive the real service families over a live `--workspace-services` socket
// and decode every reply with the original WsRpcGroup schemas.
//
// Run from the original contracts package so `effect` resolves:
//   cd packages/contracts && node --experimental-strip-types --no-warnings \
//     ../../native/rust-rewrite/tools/smoke_workspace_services.mjs \
//     ../../native/rust-rewrite/target/debug/t3-native-server
// Uses a disposable state directory and a generated Git repository only.
import { spawn, execFileSync } from "node:child_process";
import { mkdtempSync, writeFileSync, rmSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { randomBytes } from "node:crypto";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const Schema = await import(pathToFileURL(resolve(process.cwd(), "node_modules/effect/dist/Schema.js")).href);
const { WsRpcGroup } = await import(pathToFileURL(resolve(process.cwd(), "src/rpc.ts")).href);
const binary = resolve(process.argv[2]);

const work = realpathSync(mkdtempSync(join(tmpdir(), "t3-services-smoke-")));
const state = join(work, "state");
const repo = join(work, "repo");
execFileSync("mkdir", ["-p", state, repo]);
const gitEnv = {
  ...process.env,
  GIT_CONFIG_GLOBAL: "/dev/null",
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_AUTHOR_NAME: "Smoke",
  GIT_AUTHOR_EMAIL: "smoke@example.invalid",
  GIT_COMMITTER_NAME: "Smoke",
  GIT_COMMITTER_EMAIL: "smoke@example.invalid",
};
const git = (...args) => execFileSync("git", ["-C", repo, ...args], { env: gitEnv });
git("init", "-q", "-b", "main");
writeFileSync(join(repo, "README.md"), "hello\n");
git("add", ".");
git("commit", "-q", "-m", "initial");
writeFileSync(join(repo, "README.md"), "hello\nchanged\n");

const nonce = randomBytes(32).toString("hex");
const server = spawn(
  binary,
  ["--listen", "127.0.0.1:0", "--state-dir", state, "--workspace-services", repo],
  { env: { ...gitEnv, T3_NATIVE_DESKTOP_BOOTSTRAP: nonce, SHELL: "/bin/sh" }, stdio: ["ignore", "ignore", "pipe"] },
);
const firstLine = await new Promise((done, fail) => {
  createInterface({ input: server.stderr }).once("line", done);
  server.once("exit", (code) => fail(new Error(`server exited ${code}`)));
});
const origin = firstLine.split(" ")[2];

let failures = 0;
const check = (label, ok, detail = "") => {
  if (!ok) failures++;
  console.log(`${ok ? "OK  " : "FAIL"} ${label}${detail ? ` ${detail}` : ""}`);
};

try {
  const signIn = await fetch(`${origin}/api/auth/browser-session`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: origin },
    body: JSON.stringify({ credential: nonce }),
  });
  const session = await signIn.json();
  check("owner session holds terminal:operate", session.permissions.includes("terminal:operate"));
  const cookie = signIn.headers.get("set-cookie").split(";")[0];
  const ticket = await (
    await fetch(`${origin}/api/auth/websocket-ticket/rpc`, { method: "POST", headers: { Cookie: cookie } })
  ).json();
  const socket = new WebSocket(`${origin.replace("http", "ws")}/ws?orchestrationProtocol=2&wsTicket=${ticket.ticket}`);
  await new Promise((done, fail) => {
    socket.onopen = done;
    socket.onerror = fail;
  });

  const waiting = new Map();
  socket.onmessage = (event) => {
    const frame = JSON.parse(event.data);
    const entry = waiting.get(String(frame.requestId));
    if (!entry) return;
    if (frame._tag === "Chunk") {
      socket.send(JSON.stringify({ _tag: "Ack", requestId: frame.requestId }));
      entry.chunks.push(...frame.values);
      entry.onChunk?.();
    } else if (frame._tag === "Exit") {
      waiting.delete(String(frame.requestId));
      entry.exit(frame.exit);
    }
  };
  let next = 1;
  const open = (tag, payload) => {
    const id = String(next++);
    const entry = { chunks: [] };
    entry.done = new Promise((done) => (entry.exit = done));
    waiting.set(id, entry);
    socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
    return { id, entry };
  };
  const decode = (tag, value, kind) => {
    const rpc = WsRpcGroup.requests.get(tag);
    const success = rpc.successSchema.success ?? rpc.successSchema;
    const failure = rpc.successSchema.error ?? rpc.errorSchema;
    const schema = Schema.toCodecJson(kind === "error" ? Schema.Union([failure, rpc.errorSchema]) : success);
    Schema.decodeUnknownSync(schema)(value, { onExcessProperty: "error" });
  };
  const call = async (tag, payload) => {
    const { entry } = open(tag, payload);
    const exit = await entry.done;
    try {
      if (exit._tag === "Success") decode(tag, exit.value, "success");
      else decode(tag, exit.cause[0].error, "error");
      check(tag, exit._tag === "Success", exit._tag === "Success" ? "" : JSON.stringify(exit.cause[0]).slice(0, 160));
    } catch (error) {
      check(`${tag} decodes with the original schema`, false, String(error.message).slice(0, 300));
    }
    return exit;
  };
  const firstChunk = async (tag, payload) => {
    const { id, entry } = open(tag, payload);
    await new Promise((done) => {
      entry.onChunk = done;
      entry.done.then(done);
    });
    try {
      for (const value of entry.chunks) decode(tag, value, "success");
      check(`${tag} stream`, entry.chunks.length > 0);
    } catch (error) {
      check(`${tag} stream decodes with the original schema`, false, String(error.message).slice(0, 300));
    }
    return { id, entry };
  };

  await call("server.getSettings", {});
  await call("server.getHostResources", {});
  await call("projects.listEntries", { cwd: repo });
  const read = await call("projects.readFile", { cwd: repo, relativePath: "README.md" });
  check("readFile returns the working copy", JSON.stringify(read.value ?? {}).includes("changed"));
  await call("projects.writeFile", { cwd: repo, relativePath: "notes.txt", contents: "from rust\n" });
  await call("projects.searchEntries", { cwd: repo, query: "read", limit: 10 });
  const status = await call("vcs.refreshStatus", { cwd: repo });
  check("status sees the edited README", JSON.stringify(status.value ?? {}).includes("README.md"));
  await call("vcs.listRefs", { cwd: repo });
  const vcsStream = await firstChunk("subscribeVcsStatus", { cwd: repo });
  socket.send(JSON.stringify({ _tag: "Interrupt", requestId: vcsStream.id }));
  const interrupted = await vcsStream.entry.done;
  check("interrupt ends the status stream", interrupted.cause?.[0]?._tag === "Interrupt");
  await firstChunk("scheduledTasks.subscribe", {});

  await call("terminal.open", { threadId: "smoke", terminalId: "term-1", cwd: repo });
  const attach = open("terminal.attach", { threadId: "smoke", terminalId: "term-1" });
  await call("terminal.write", { threadId: "smoke", terminalId: "term-1", data: "echo rust-$((40+2))\n" });
  const echoed = await new Promise((done) => {
    const timer = setTimeout(() => done(false), 5000);
    attach.entry.onChunk = () => {
      if (JSON.stringify(attach.entry.chunks).includes("rust-42")) {
        clearTimeout(timer);
        done(true);
      }
    };
  });
  check("terminal output streams back over the socket", echoed);
  for (const value of attach.entry.chunks) {
    try {
      decode("terminal.attach", value, "success");
    } catch (error) {
      check("terminal.attach event decodes", false, String(error.message).slice(0, 300));
      break;
    }
  }
  await call("terminal.close", { threadId: "smoke", terminalId: "term-1" });

  await call("preview.list", { threadId: "smoke" });
  await call("orchestration.getThreadTitles", { threadIds: [] });

  const unknown = open("smoke.notAMethod", {});
  const unknownExit = await unknown.entry.done;
  check("an unported method fails as a defect, not a hang", unknownExit.cause?.[0]?._tag === "Die");
  socket.close();
} finally {
  server.kill("SIGINT");
  await new Promise((done) => server.once("exit", done));
  rmSync(work, { recursive: true, force: true });
}
console.log(failures === 0 ? "ALL CHECKS PASSED" : `${failures} FAILED`);
process.exit(failures === 0 ? 0 : 1);
