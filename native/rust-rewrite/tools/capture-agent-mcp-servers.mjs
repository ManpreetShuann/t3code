// Captures what the original's AgentMcpServers lists for a set of config files,
// for server/fixtures/agent-mcp-servers.json. Run from the original's
// apps/server:
//   cd /home/user/t3code-original/apps/server && \
//   /opt/node22/bin/node <rust-rewrite>/tools/capture-agent-mcp-servers.mjs <output path>
//
// Each case names files relative to a temporary home (and environment values
// that may mention `{home}`); the original runs against that home and its
// answer is pinned as `expected`.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const load = (path) => import(pathToFileURL(resolve(server, path)).href);
const { layer, AgentMcpServers } = await load("src/mcp/AgentMcpServers.ts");
const HostProcess = await load("../../packages/shared/src/HostProcess.ts");
const require = createRequire(pathToFileURL(resolve(server, "package.json")));
const resolved = (specifier) => import(pathToFileURL(require.resolve(specifier)).href);
const Effect = await resolved("effect/Effect");
const Layer = await resolved("effect/Layer");
const NodeServices = await resolved("@effect/platform-node/NodeServices");

const claude = (value) => JSON.stringify(value);
const notes = { command: "notes-mcp", args: [] };

const cases = [
  {
    name: "a server several agents share is listed once with each file",
    files: {
      ".claude.json": claude({
        mcpServers: { notes, old: { type: "sse", url: "https://old.example" } },
      }),
      ".cursor/mcp.json": `{ // mine\n "mcpServers": ${claude({ notes })} }`,
    },
  },
  {
    name: "written secrets stay behind and references come along",
    files: {
      ".claude.json": claude({
        mcpServers: {
          tracker: {
            type: "http",
            url: "https://tracker.example/mcp",
            headers: {
              Authorization: "Bearer sk-live-123",
              "X-Team": "${TEAM_ID}",
              "X-Env": "Bearer ${env:API_TOKEN}",
              "X-Key": "${KEY:-sk-live-456}",
              "X-Num": 7,
            },
          },
          runner: {
            command: "  run-it ",
            args: ["--a", 3, "--b"],
            env: { TOKEN: "secret", REF: "${HOME_REF}" },
            cwd: "/srv",
            timeout: 30,
            disabled: true,
          },
        },
      }),
    },
  },
  {
    name: "claude projects add their own servers with a project folder",
    files: {
      ".claude.json": claude({
        mcpServers: { shared: { command: "shared" } },
        projects: {
          "{home}/work/app": { mcpServers: { local: { url: "https://local.example/mcp" } } },
          "/elsewhere/app": { mcpServers: { shared: { command: "shared" }, off: { command: "off", enabled: false } } },
          "/not/a/record": 4,
        },
      }),
    },
  },
  {
    name: "codex tables read passed-through variables, bearer tokens and header variables",
    files: {
      ".codex/config.toml": [
        "[mcp_servers.notes]",
        'command = "notes-mcp"',
        'args = ["--stdio"]',
        'env_vars = ["NOTES_HOME", "NOTES_TEAM", 7]',
        'cwd = "/srv"',
        "",
        "[mcp_servers.notes.env]",
        'NOTES_TEAM = "${TEAM}"',
        'NOTES_SECRET = "hunter2"',
        "",
        "[mcp_servers.tracker]",
        'url = "https://tracker.example/mcp"',
        'bearer_token_env_var = "TRACKER_TOKEN"',
        "enabled = false",
        "startup_timeout_sec = 20",
        "",
        "[mcp_servers.tracker.http_headers]",
        "authorization = \"Bearer abc\"",
        'X-Team = "${TEAM}"',
        "",
        "[mcp_servers.tracker.env_http_headers]",
        'X-Region = "REGION"',
        'Authorization = "AUTH_FROM_ENV"',
        "",
        "[mcp_servers.empty]",
        'cwd = "/nowhere"',
        "",
      ].join("\n"),
    },
  },
  {
    name: "environment variables move the claude and codex config",
    env: { CLAUDE_CONFIG_DIR: "{home}/claude-cfg", CODEX_HOME: " {home}/codex-cfg " },
    files: {
      ".claude.json": claude({ mcpServers: { ignored: { command: "ignored" } } }),
      "claude-cfg/.claude.json": claude({ mcpServers: { moved: { command: "moved" } } }),
      "codex-cfg/config.toml": '[mcp_servers.moved]\ncommand = "moved-codex"\n',
    },
  },
  {
    name: "jsonc comments and trailing commas, kiro antigravity and fx files",
    files: {
      ".kiro/settings/mcp.json": '{\n // a\n "mcpServers": { "k": { "command": "kiro-mcp", /* inline */ "args": ["x",], }, }, }',
      ".gemini/antigravity/mcp_config.json": claude({ mcpServers: { a: { serverUrl: "https://a.example/mcp" } } }),
      ".fx/mcp.json": claude({ mcpServers: { f: { httpUrl: "https://f.example/mcp", type: "sse" } } }),
    },
  },
  {
    name: "unreadable files and entries that do not decode name no server",
    files: {
      ".claude.json": "{ not json at all",
      ".codex/config.toml": "[mcp_servers.x\ncommand = 1",
      ".cursor/mcp.json": claude({
        mcpServers: {
          blank: { command: "   " },
          noUrl: { type: "http" },
          badName: { command: "x", env: { " ": "v" } },
          notRecord: 5,
          good: { command: "ok", env: { " PADDED ": "${ref}" } },
        },
      }),
    },
  },
  {
    name: "integer-like names list first and a repeated name keeps its first place",
    files: {
      ".cursor/mcp.json": '{"mcpServers":{"b":{"command":"x"},"2":{"command":"y"},"1":{"command":"z"},"b":{"command":"x2"}}}',
    },
  },
  { name: "no config files at all", files: {} },
];

const run = (home, env) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const servers = yield* AgentMcpServers;
      return yield* servers.list.pipe(
        Effect.provideService(HostProcess.HomeDirectory, home),
        Effect.provideService(HostProcess.Environment, env),
      );
    }).pipe(Effect.provide(layer.pipe(Layer.provideMerge(NodeServices.layer)))),
  );

const out = [];
for (const { name, files, env = {} } of cases) {
  const home = mkdtempSync(join(tmpdir(), "agent-mcp-"));
  try {
    const fill = (text) => text.replaceAll("{home}", home);
    for (const [relative, text] of Object.entries(files)) {
      const path = join(home, relative);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, fill(text));
    }
    const environment = Object.fromEntries(Object.entries(env).map(([key, value]) => [key, fill(value)]));
    const expected = JSON.parse(JSON.stringify(await run(home, environment)).replaceAll(home, "{home}"));
    out.push({ name, files, env, expected });
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
}

const target = process.argv[2];
if (!target) throw new Error("usage: capture-agent-mcp-servers.mjs <output path>");
writeFileSync(target, `${JSON.stringify(out, null, 2)}\n`);
console.log(`Captured ${out.length} cases.`);
