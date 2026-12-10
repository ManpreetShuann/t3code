// Lists every HTTP route and WebSocket RPC method of the original server and
// reports which ones the Rust server does not handle.
//
//   /opt/node22/bin/node tools/verify-route-parity.mjs [--json] [--only-missing]
//   /opt/node22/bin/node tools/verify-route-parity.mjs --rpc-methods > server/fixtures/rpc-methods.json
//
// T3_ORIGINAL_DIR (default /home/user/t3code-original) is the reference
// checkout. Exit status is 0 whatever the gap, so the tool can run in a
// report pipeline; the summary line carries the counts.
//
// HTTP routes come from three places in the original: the endpoints of
// `EnvironmentHttpApi` (read by importing the contract), `HttpRouter.add` /
// `router.add` calls under apps/server/src, and `McpServer.layerHttp` mounts.
// RPC methods are the keys of `WsRpcGroup.requests`.
//
// "handled" on the Rust side is a grep over server/src and protocol/src with
// `#[cfg(test)]` items and `*_tests.rs` files removed: a route counts when its
// path is registered by a `.route(path, verb(..))` call (constants resolved),
// or written out as a path literal for a hand-matched handler ("literal": often
// only a client of the same path, so review it); an RPC method is "handled"
// when its tag heads a match arm and "listed" when it only appears in a table
// or in a lane that is not the services lane. Lane-specific mounting (a route
// that only some server modes serve) is not modelled, so "routed" means "some
// mode of this server answers it". `cargo test --test route_parity` is the
// authority on which methods the services dispatch table really answers.
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const rustRoot = resolve(here, "..");
const original = process.env.T3_ORIGINAL_DIR ?? "/home/user/t3code-original";
const args = new Set(process.argv.slice(2));
const asJson = args.has("--json");
const onlyMissing = args.has("--only-missing");

function walk(dir, keep, out = []) {
  for (const name of readdirSync(dir).sort()) {
    if (name === "node_modules" || name === "target" || name === ".git") continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path, keep, out);
    else if (keep(path)) out.push(path);
  }
  return out;
}

const read = (path) => readFileSync(path, "utf8");

// ---------------------------------------------------------- shared text tools

/** Top-level arguments of the call whose `(` is at `open`. */
function callArguments(text, open) {
  let depth = 0;
  let quote = null;
  const out = [];
  let start = open + 1;
  for (let index = open; index < text.length; index += 1) {
    const char = text[index];
    if (quote !== null) {
      if (char === "\\") index += 1;
      else if (char === quote) quote = null;
      continue;
    }
    if (char === '"' || char === "'" || char === "`") quote = char;
    else if (char === "(" || char === "[" || char === "{") depth += 1;
    else if (char === ")" || char === "]" || char === "}") {
      depth -= 1;
      if (depth === 0) {
        out.push(text.slice(start, index));
        return out;
      }
    } else if (char === "," && depth === 1) {
      out.push(text.slice(start, index));
      start = index + 1;
    }
  }
  return out;
}

/** Resolve `${NAME}` holes against a constant table, a few levels deep. */
function substitute(value, constants) {
  let current = value;
  for (let round = 0; round < 4; round += 1) {
    current = current.replace(/\$\{([A-Za-z_][\w.]*)\}/g, (hole, name) => {
      const key = name.split(".").pop();
      return constants.get(key) ?? hole;
    });
  }
  return current;
}

/** A call argument as a string: a literal, or a constant by name. */
function resolveArgument(argument, constants) {
  const text = argument.trim();
  if (text.length >= 2 && `"'\``.includes(text[0]) && text.at(-1) === text[0]) {
    return substitute(text.slice(1, -1), constants);
  }
  const name = text.split("::").pop().split(".").pop();
  const value = constants.get(name);
  return value === undefined ? null : substitute(value, constants);
}

function collectConstants(files, pattern) {
  const table = new Map();
  for (const file of files) {
    for (const match of read(file).matchAll(pattern)) {
      if (!table.has(match[1])) table.set(match[1], match[2]);
    }
  }
  for (let round = 0; round < 4; round += 1) {
    for (const [name, value] of table) table.set(name, substitute(value, table));
  }
  return table;
}

/** `:name`, `{name}` and `{*rest}` all become one spelling. */
function normalize(path) {
  const unified = path
    .replace(/\{\*[^}]*\}/g, "*")
    .replace(/\{[^}]*\}/g, ":p")
    .replace(/:[A-Za-z_]\w*/g, ":p");
  return unified.length > 1 ? unified.replace(/\/+$/, "") : unified;
}

// ---------------------------------------------------------- original: HTTP

const contractsDir = `${original}/packages/contracts`;
const serverSrc = `${original}/apps/server/src`;

const tsFiles = [contractsDir, `${original}/packages/shared/src`, serverSrc]
  .flatMap((dir) => walk(dir, (path) => path.endsWith(".ts") && !/\.test(kit)?\.ts$|\.testkit\.ts$/.test(path)))
  .filter((path) => !path.endsWith(".test.ts"));
const tsConstants = collectConstants(
  tsFiles,
  /^\s*(?:export\s+)?const\s+([A-Za-z_]\w*)\s*(?::[^=\n]+)?=\s*["'`]([^"'`]*)["'`]\s*;/gm,
);

const originalRoutes = [];

const { EnvironmentHttpApi } = await import(`${contractsDir}/src/environmentHttp.ts`);
for (const [groupName, group] of Object.entries(EnvironmentHttpApi.groups)) {
  for (const [name, endpoint] of Object.entries(group.endpoints)) {
    originalRoutes.push({
      method: endpoint.method,
      path: endpoint.path,
      source: `contracts environmentHttp.ts ${groupName}.${name}`,
    });
  }
}

for (const file of walk(serverSrc, (path) => path.endsWith(".ts") && !path.endsWith(".test.ts"))) {
  const text = read(file);
  const source = relative(original, file);
  for (const match of text.matchAll(/(?:HttpRouter|router)\.add\(/g)) {
    const found = callArguments(text, match.index + match[0].length - 1);
    if (found.length < 2) continue;
    const method = resolveArgument(found[0], tsConstants);
    const path = resolveArgument(found[1], tsConstants);
    if (method === null || path === null) continue;
    originalRoutes.push({ method: method.toUpperCase(), path, source });
  }
  for (const match of text.matchAll(/McpServer\.layerHttp\(/g)) {
    const found = callArguments(text, match.index + match[0].length - 1);
    const path = /path:\s*([^,\n]+)/.exec(found[0] ?? "");
    const resolved = path === null ? null : resolveArgument(path[1], tsConstants);
    if (resolved === null) continue;
    originalRoutes.push({ method: "POST", path: resolved, source });
    originalRoutes.push({ method: "GET", path: resolved, source });
  }
}

const seenRoutes = new Set();
const httpRoutes = originalRoutes.filter((route) => {
  const key = `${route.method} ${normalize(route.path)}`;
  if (seenRoutes.has(key)) return false;
  seenRoutes.add(key);
  return true;
});

// ---------------------------------------------------------- original: RPC

const { WsRpcGroup } = await import(`${contractsDir}/src/rpc.ts`);
const rpcMethods = [...WsRpcGroup.requests.keys()];
if (args.has("--rpc-methods")) {
  console.log(JSON.stringify(rpcMethods, null, 2));
  process.exit(0);
}

// ---------------------------------------------------------- Rust sources

/** Drop `#[cfg(test)]` items so a test fixture cannot count as a handler. */
function withoutTestItems(text) {
  let out = "";
  let cursor = 0;
  const marker = /#\[cfg\(test\)\]/g;
  for (let match = marker.exec(text); match !== null; match = marker.exec(text)) {
    if (match.index < cursor) continue;
    out += text.slice(cursor, match.index);
    let depth = 0;
    let index = match.index + match[0].length;
    let opened = false;
    for (; index < text.length; index += 1) {
      const char = text[index];
      if (char === '"') {
        index += 1;
        while (index < text.length && text[index] !== '"') index += text[index] === "\\" ? 2 : 1;
      } else if (char === "{") {
        depth += 1;
        opened = true;
      } else if (char === "}") {
        depth -= 1;
        if (opened && depth === 0) {
          index += 1;
          break;
        }
      } else if (char === ";" && !opened) {
        index += 1;
        break;
      }
    }
    cursor = index;
    marker.lastIndex = index;
  }
  return out + text.slice(cursor);
}

const rustFiles = [`${rustRoot}/server/src`, `${rustRoot}/protocol/src`]
  .flatMap((dir) => walk(dir, (path) => path.endsWith(".rs") && !/(?:_tests|tests)\.rs$/.test(path)))
  .map((path) => ({ path: relative(rustRoot, path), text: withoutTestItems(read(path)) }));

const rustConstants = collectConstants(
  rustFiles.map((file) => join(rustRoot, file.path)),
  /^\s*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_]\w*)\s*:\s*&(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;/gm,
);

const registered = new Map();
for (const file of rustFiles) {
  const local = new Map(rustConstants);
  for (const match of file.text.matchAll(
    /^\s*(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_]\w*)\s*:\s*&(?:'static\s+)?str\s*=\s*"([^"]*)"\s*;/gm,
  )) {
    local.set(match[1], match[2]);
  }
  for (const match of file.text.matchAll(/\.route\(/g)) {
    const found = callArguments(file.text, match.index + match[0].length - 1);
    if (found.length < 2) continue;
    const path = resolveArgument(found[0], local);
    if (path === null || !path.startsWith("/")) continue;
    const methods = [...found[1].matchAll(/\b(get|post|put|patch|delete|head|options|any)\s*\(/g)];
    for (const verb of methods) {
      const key = `${verb[1].toUpperCase()} ${normalize(path)}`;
      if (!registered.has(key)) registered.set(key, file.path);
    }
  }
}

const literalPaths = new Map();
for (const file of rustFiles) {
  for (const match of file.text.matchAll(/"(\/[A-Za-z0-9_.\-/{}*:]*)"/g)) {
    const key = normalize(match[1]);
    if (!literalPaths.has(key)) literalPaths.set(key, file.path);
  }
}

function httpStatus(route) {
  const path = normalize(route.path);
  const exact = registered.get(`${route.method} ${path}`);
  if (exact !== undefined) return { status: "routed", where: exact };
  for (const [key, where] of registered) {
    const [method, pattern] = [key.slice(0, key.indexOf(" ")), key.slice(key.indexOf(" ") + 1)];
    if (method !== route.method && method !== "ANY") continue;
    if (pattern.endsWith("*") && path.startsWith(pattern.slice(0, -1))) {
      return { status: "routed", where: `${where} (${pattern})` };
    }
  }
  if (route.path === "*") {
    const fallback = rustFiles.find((file) => file.text.includes(".fallback("));
    return fallback === undefined
      ? { status: "missing", where: "" }
      : { status: "routed", where: `${fallback.path} (fallback)` };
  }
  if (route.method === "ANY") return { status: "missing", where: "" };
  const literal = literalPaths.get(path);
  if (literal !== undefined) return { status: "literal", where: literal };
  return { status: "missing", where: "" };
}

function rpcStatus(tag) {
  // A match arm (`"tag" =>`, `"tag" |`) answers the method; a tag that only
  // appears in a table or catalog does not.
  const arm = new RegExp(`"${tag.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"\\s*(?:=>|\\|)`);
  const answering = rustFiles.filter((file) => arm.test(file.text)).map((file) => file.path);
  if (answering.length > 0) return { status: "handled", where: answering[0] };
  const mentioned = rustFiles.filter((file) => file.text.includes(`"${tag}"`)).map((file) => file.path);
  return mentioned.length === 0
    ? { status: "missing", where: "" }
    : { status: "listed", where: mentioned[0] };
}

const httpRows = httpRoutes.map((route) => ({ ...route, ...httpStatus(route) }));
const rpcRows = rpcMethods.map((tag) => ({ tag, ...rpcStatus(tag) }));

const missingHttp = httpRows.filter((row) => row.status === "missing");
const missingRpc = rpcRows.filter((row) => row.status !== "handled");

if (asJson) {
  console.log(JSON.stringify({ http: httpRows, rpc: rpcRows }, null, 2));
} else {
  const pad = (value, width) => value.padEnd(width);
  const shownHttp = onlyMissing ? missingHttp : httpRows;
  console.log("HTTP routes (method, path, original source, Rust status)");
  for (const row of shownHttp) {
    console.log(
      `${pad(row.method, 6)} ${pad(row.path, 52)} ${pad(row.status, 8)} ${row.where || row.source}`,
    );
  }
  console.log("");
  const shownRpc = onlyMissing ? missingRpc : rpcRows;
  console.log("WebSocket RPC methods (tag, Rust status)");
  for (const row of shownRpc) {
    console.log(`${pad(row.tag, 52)} ${pad(row.status, 8)} ${row.where}`);
  }
  console.log("");
  console.log(
    `http: ${httpRows.length} original routes, ${httpRows.filter((row) => row.status === "routed").length} routed, ` +
      `${httpRows.filter((row) => row.status === "literal").length} literal-only, ${missingHttp.length} missing`,
  );
  console.log(
    `rpc: ${rpcRows.length} original methods, ${rpcRows.length - missingRpc.length} handled, ` +
      `${missingRpc.filter((row) => row.status === "listed").length} only listed in a table, ` +
      `${missingRpc.filter((row) => row.status === "missing").length} missing`,
  );
}

