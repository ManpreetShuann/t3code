// Boot the unchanged, prebuilt web app against a disposable Rust fixture.
// Playwright fulfills only static local build files. Browser auth and /ws stay live.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, realpath, rm, stat } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { setTimeout as delay } from "node:timers/promises";
import { dirname, extname, isAbsolute, join, relative, resolve, sep } from "node:path";

assert.equal(process.argv.length, 4,
  "Usage: node tools/smoke_original_browser.mjs /path/to/t3-native-server /path/to/apps/web/dist");

const server = resolve(process.argv[2]);
const dist = await realpath(process.argv[3]);
const require = createRequire(join(dirname(dist), "package.json"));
const { chromium } = require("playwright");

function within(root, path) {
  const rel = relative(root, path);
  return rel !== ".." && !rel.startsWith(".." + sep) && !isAbsolute(rel);
}

async function asset(pathname) {
  const candidate = resolve(dist, "." + decodeURIComponent(pathname));
  if (!within(dist, candidate)) return null;
  try {
    const path = await realpath(candidate);
    if (!within(dist, path) || !(await stat(path)).isFile()) return null;
    return path;
  } catch (error) {
    if (error.code !== "ENOENT" && error.code !== "ENOTDIR") throw error;
    return null;
  }
}

const index = await asset("/index.html");
assert.ok(index, "Original web build not found; build the pinned source first");
const state = await mkdtemp(join(tmpdir(), "t3-original-browser-"));
const nonce = randomBytes(32).toString("hex");
const env = { ...process.env, T3_NATIVE_DESKTOP_BOOTSTRAP: nonce };
for (const key of Object.keys(env)) {
  if (key.startsWith("T3_NATIVE_TEST_") || key === "T3_NATIVE_DESKTOP_READINESS_SECRET") {
    delete env[key];
  }
}
const child = spawn(server, [
  "--listen", "127.0.0.1:0", "--state-dir", state,
  "--test-thread-fixture", "--test-web-startup",
], { env, stdio: ["ignore", "ignore", "pipe"] });
const exited = once(child, "exit");
exited.catch(() => {});

function fixtureAddress() {
  return new Promise((accept, reject) => {
    let buffer = "";
    const timer = setTimeout(() => fail("Fixture did not start"), 8000);
    const fail = (message) => { cleanup(); reject(new Error(message)); };
    const onError = () => fail("Fixture could not start");
    const onExit = () => fail("Fixture exited without a loopback address");
    const cleanup = () => {
      clearTimeout(timer);
      child.off("error", onError);
      child.off("exit", onExit);
      child.stderr.off("data", parse);
      child.stderr.resume();
    };
    const parse = (chunk) => {
      buffer = (buffer + chunk).slice(-4096);
      const match = /^Listening on (http:\/\/127\.0\.0\.1:[1-9]\d{0,4}) \(Rust preview, loopback only\)$/m.exec(buffer);
      if (match) {
        cleanup();
        accept(match[1]);
      }
    };
    child.once("error", onError);
    child.once("exit", onExit);
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", parse);
  });
}

function inspectFrame(frame, fn) {
  try {
    const parsed = JSON.parse(typeof frame === "string" ? frame : frame.toString("utf8"));
    for (const message of Array.isArray(parsed) ? parsed : [parsed]) fn(message);
  } catch {
    // Packetization may split larger messages; the fixtures used here are small.
  }
}

let browser;
let stage = "fixture startup";
try {
  const origin = await fixtureAddress();
  const wsOrigin = origin.replace("http:", "ws:");
  stage = "Chromium startup";
  browser = await chromium.launch({ args: ["--disable-background-networking"] });
  const context = await browser.newContext({ serviceWorkers: "block" });

  await context.routeWebSocket((url) => url.origin !== wsOrigin || url.pathname !== "/ws",
    (socket) => socket.close({ code: 1008, reason: "Non-fixture websocket disabled" }));
  await context.route("**/*", async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort("blockedbyclient");
    if (url.pathname.startsWith("/api/") || url.pathname.startsWith("/.well-known/") ||
        url.pathname === "/ws") {
      // No auth headers, rewritten Origin, or synthetic API responses.
      return route.continue();
    }
    if (!["GET", "HEAD"].includes(route.request().method())) {
      return route.fulfill({ status: 405 });
    }
    const isDocument = route.request().resourceType() === "document";
    const path = await asset(url.pathname).catch(() => null);
    if (path) return route.fulfill({ path });
    if (isDocument && !extname(url.pathname)) return route.fulfill({ path: index });
    return route.fulfill({ status: 404 });
  });

  const page = await context.newPage();
  page.setDefaultTimeout(30_000);
  const requested = new Map();
  const observed = new Set();
  const expected = new Map([
    ["subscribeServerConfig", "snapshot"],
    // Original browser seeds over HTTP when available, then resumes the
    // WebSocket stream. It need not receive a duplicate snapshot on /ws.
    ["orchestration.subscribeShell", "synchronized"],
    ["subscribeServerLifecycle", "welcome"],
  ]);
  let ticketless = false;
  let pageErrors = 0;
  page.on("pageerror", () => { pageErrors += 1; });
  page.on("websocket", (socket) => {
    const url = new URL(socket.url());
    if (url.origin !== wsOrigin || url.pathname !== "/ws" ||
        url.searchParams.get("orchestrationProtocol") !== "2" || url.searchParams.has("wsTicket")) return;
    const calls = new Map();
    ticketless = true;
    socket.on("framesent", ({ payload }) => inspectFrame(payload, (message) => {
      if (message?._tag !== "Request") return;
      if (calls.size >= 256) calls.clear();
      calls.set(message.id, message.tag);
      if (expected.has(message.tag)) requested.set(message.tag, true);
    }));
    socket.on("framereceived", ({ payload }) => inspectFrame(payload, (message) => {
      if (message?._tag !== "Chunk") return;
      const method = calls.get(message.requestId);
      if (expected.has(method) && Array.isArray(message.values) && message.values.some((value) =>
        (value.type ?? value.kind) === expected.get(method))) observed.add(method);
    }));
  });

  stage = "original browser sign-in";
  const exchange = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return url.origin === origin && url.pathname === "/api/auth/browser-session" &&
      response.request().method() === "POST";
  });
  exchange.catch(() => {});
  await page.goto(origin + "/#token=" + encodeURIComponent(nonce), { waitUntil: "domcontentloaded" });
  const signIn = await exchange;
  assert.equal(signIn.status(), 200);
  const result = await signIn.json();
  assert.equal(result.authenticated, true);
  const cookies = await context.cookies(origin);
  assert.ok(cookies.some((cookie) => cookie.httpOnly && cookie.sameSite === "Strict"));

  stage = "original seeded thread view";
  await page.waitForURL((url) => url.origin === origin &&
    url.pathname.endsWith("/launch-check-thread") && !url.hash.includes("token="));
  await page.getByText("Release launch check", { exact: true }).first().waitFor();
  await page.getByText("Does the release open?", { exact: true }).first().waitFor();
  await page.getByText("The release opens and shows this thread.", { exact: true }).first().waitFor();

  stage = "original cookie WebSocket evidence";
  const streamDeadline = Date.now() + 5000;
  while (observed.size < expected.size && Date.now() < streamDeadline) await delay(50);
  assert.equal(ticketless, true);
  assert.equal(pageErrors, 0, "Uncaught errors occurred in the original page");
  for (const method of expected.keys()) {
    stage = `original WebSocket ${method}`;
    assert.ok(requested.has(method) && observed.has(method), `No live ${method} response`);
  }
  console.log("Original web app signed in, streamed config/shell/welcome, and rendered the seeded thread against Rust.");
} catch (error) {
  // Don't print URLs, cookies, browser errors, DOM, or credential-bearing call logs.
  console.error(`Original browser smoke failed at ${stage}: ${error?.name ?? "Error"}.`);
  process.exitCode = 1;
} finally {
  try {
    await browser?.close();
  } finally {
    if (child.pid !== undefined && child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
      await exited.catch(() => {});
    }
    await rm(state, { recursive: true, force: true });
  }
}
