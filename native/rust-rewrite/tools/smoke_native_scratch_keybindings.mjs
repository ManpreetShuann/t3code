// Exercise the explicitly opted-in scratch editor over actual ticketed loopback.
// Requires Node with global fetch/WebSocket; no packages, Git or external service.
// node tools/smoke_native_scratch_keybindings.mjs target/debug/t3-native-server
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";

const bin = resolve(process.argv[2]);
const root = await realpath(await mkdtemp(join(tmpdir(), "t3-native-keybindings-")));
const state = join(root, "state");
const workspace = join(root, "workspace");
const scratch = join(state, "native-keybindings-scratch.json");
const ordinary = join(state, "keybindings.json");
const LIST = "native.settings.listScratchKeybindings";
const SET = "native.settings.upsertScratchKeybinding";
const REMOVE = "native.settings.removeScratchKeybinding";
const timeout = 8000;
let child;
let socket;

async function within(promise) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error("Loopback fixture timed out")), timeout);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function stop() {
  socket?.close();
  socket = undefined;
  if (child && child.exitCode === null && child.signalCode === null) {
    const exited = new Promise((done) => child.once("exit", done));
    child.kill("SIGKILL");
    await within(exited);
  }
  child = undefined;
}

async function rejectScratchStartup(statePath) {
  child = spawn(bin, [
    "--listen", "127.0.0.1:0",
    "--state-dir", statePath,
    "--workspace-services", workspace,
    "--native-keybindings-scratch",
  ], {
    env: { T3_NATIVE_DESKTOP_BOOTSTRAP: randomBytes(32).toString("hex"), HOME: root },
    stdio: ["ignore", "ignore", "ignore"],
  });
  const rejection = await within(new Promise((done, reject) => {
    child.once("error", reject);
    child.once("exit", (code) => done(code));
  }));
  assert.equal(typeof rejection, "number", "startup should reject the scratch directory");
  assert.notEqual(rejection, 0);
  child = undefined;
}

async function start(optedIn) {
  const secret = randomBytes(32).toString("hex");
  child = spawn(bin, [
    "--listen", "127.0.0.1:0",
    "--state-dir", state,
    "--workspace-services", workspace,
    ...(optedIn ? ["--native-keybindings-scratch"] : []),
  ], {
    env: { T3_NATIVE_DESKTOP_BOOTSTRAP: secret, HOME: root },
    stdio: ["ignore", "ignore", "pipe"],
  });
  const origin = await within(new Promise((done, reject) => {
    createInterface({ input: child.stderr }).on("line", (line) => {
      const bound = line.match(/^Listening on (http:\/\/127\.0\.0\.1:\d+) /);
      if (bound) done(bound[1]);
    });
    child.once("error", reject);
    child.once("exit", (code) => reject(new Error(`Server exited before readiness: ${code}`)));
  }));
  const request = (path, init) =>
    fetch(`${origin}${path}`, { ...init, signal: AbortSignal.timeout(timeout) });
  const ticketPath = "/api/auth/websocket-ticket/rpc";
  assert.notEqual((await request(ticketPath, { method: "POST" })).status, 200);
  const signIn = await request("/api/auth/browser-session", {
    method: "POST",
    headers: { Origin: origin, "Content-Type": "application/json" },
    body: JSON.stringify({ credential: secret }),
  });
  assert.equal(signIn.status, 200);
  assert.ok((await signIn.json()).permissions.includes("settings:write"));
  const cookie = signIn.headers.get("set-cookie").split(";")[0];
  const ticketReply = await request(ticketPath, { method: "POST", headers: { Cookie: cookie } });
  assert.equal(ticketReply.status, 200);
  const { ticket } = await ticketReply.json();
  assert.equal(typeof ticket, "string");
  socket = new WebSocket(`${origin.replace("http", "ws")}/ws?orchestrationProtocol=2&wsTicket=${ticket}`);
  await within(new Promise((done, reject) => {
    socket.addEventListener("open", done, { once: true });
    socket.addEventListener("error", reject, { once: true });
  }));
}

let id = 0;
async function rpc(tag, payload = {}) {
  const requestId = String(++id);
  const ws = socket;
  let receive;
  try {
    return await within(new Promise((done) => {
      receive = (event) => {
        const frame = JSON.parse(event.data);
        if (frame._tag === "Exit" && frame.requestId === requestId) done(frame.exit);
      };
      ws.addEventListener("message", receive);
      ws.send(JSON.stringify({ _tag: "Request", id: requestId, tag, payload }));
    }));
  } finally {
    if (receive) ws.removeEventListener("message", receive);
  }
}

async function ok(tag, payload) {
  const exit = await rpc(tag, payload);
  assert.equal(exit._tag, "Success", tag);
  return exit.value;
}

try {
  await mkdir(state);
  await mkdir(workspace);
  const outside = join(root, "outside-state");
  const symlinkState = join(root, "redirected-state");
  await mkdir(outside);
  await symlink(outside, symlinkState, "dir");
  await rejectScratchStartup(symlinkState);
  assert.deepEqual(await readdir(outside), [], "rejected scratch startup must not create an environment ID");
  const missingState = join(root, "absent-state");
  await rejectScratchStartup(missingState);
  await assert.rejects(readdir(missingState), { code: "ENOENT" });

  const ordinarySentinel = '[{"command":"sidebar.toggle","key":"mod+y"}]\n';
  await writeFile(ordinary, ordinarySentinel);
  const original = { command: "sidebar.toggle", key: "mod+k" };
  const edited = { command: "sidebar.toggle", key: "mod+q" };
  const unrelated = { command: "chat.find", key: "mod+l" };

  await start(false);
  assert.equal((await rpc(LIST))._tag, "Failure");
  assert.equal((await rpc(SET, original))._tag, "Failure");
  await assert.rejects(readFile(scratch), { code: "ENOENT" });
  await stop();

  await start(true);
  assert.deepEqual(await ok(LIST), { rules: [] });
  assert.equal((await rpc(SET, { ...original, key: "ctrl+shift+" }))._tag, "Failure");
  assert.equal((await rpc(SET, { ...original, command: "unknown.command" }))._tag, "Failure");
  await assert.rejects(readFile(scratch), { code: "ENOENT" });
  assert.deepEqual(await ok(SET, original), { rules: [original] });
  assert.deepEqual(await ok(SET, unrelated), { rules: [original, unrelated] });
  assert.deepEqual(await ok(SET, { ...edited, replace: original }), { rules: [unrelated, edited] });
  assert.equal((await rpc(REMOVE, original))._tag, "Failure");
  assert.equal(await readFile(ordinary, "utf8"), ordinarySentinel);
  await stop();

  await start(true);
  assert.deepEqual(await ok(LIST), { rules: [unrelated, edited] });
  assert.deepEqual(await ok(REMOVE, edited), { rules: [unrelated] });
  await stop();

  await start(true);
  assert.deepEqual(await ok(LIST), { rules: [unrelated] });
  assert.equal(await readFile(ordinary, "utf8"), ordinarySentinel);
  console.log("Scratch keybindings: opt-in, exact edit/remove, restart persistence, and ordinary config isolation passed.");
} finally {
  await stop();
  await rm(root, { recursive: true, force: true });
}
