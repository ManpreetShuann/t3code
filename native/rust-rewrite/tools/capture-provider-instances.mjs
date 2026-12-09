// Capture which provider instances the original builds from a few settings
// documents, for server/fixtures/provider-instances.json. Run from the
// original's apps/server:
//   node <this file> <output path>
//
// Settings decode with the real `ServerSettings`, the config map comes from the
// real `deriveProviderInstanceConfigMap`, and the real registry
// (`makeProviderInstanceRegistry`) decodes, enables and builds each entry. Only
// each driver's `create` is replaced, because it launches and probes; the stub
// computes the continuation identity with the same helpers the driver calls.
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const require = createRequire(pathToFileURL(resolve(server, "package.json")));
const load = (specifier) => import(pathToFileURL(require.resolve(specifier)).href);
const local = (path) => import(pathToFileURL(resolve(server, path)).href);

const Effect = await load("effect/Effect");
const Layer = await load("effect/Layer");
const Schema = await load("effect/Schema");
const NodeServices = await load("@effect/platform-node/NodeServices");
const HostProcess = await local("../../packages/shared/src/HostProcess.ts");
const SecretResolver = await local(
  "../../packages/secret-provider-core/src/server/SecretResolver.ts",
);
const { ServerSettings } = await local("../../packages/contracts/src/settings.ts");
const { defaultProviderContinuationIdentity } = await local(
  "../../packages/provider-core/src/server/driver.ts",
);
const { mergeProviderInstanceEnvironment } = await local(
  "../../packages/provider-core/src/server/instanceEnvironment.ts",
);
const { BUILT_IN_DRIVERS } = await local("src/provider/builtInDrivers.ts");
const { deriveProviderInstanceConfigMap } = await local(
  "src/provider/ProviderInstanceRegistryHydration.ts",
);
const { makeProviderInstanceRegistry } = await local("src/provider/ProviderInstanceRegistry.ts");
const { resolveCodexHomeLayout, codexContinuationIdentity } = await local(
  "src/provider/Drivers/CodexHomeLayout.ts",
);
const { resolveManagedCodexHomeLayout } = await local("src/provider/CodexManagedHome.ts");
const { mergeClaudeProcessEnvironment, makeClaudeContinuationGroupKey } = await local(
  "src/provider/Drivers/ClaudeHome.ts",
);

const host = {
  home: "/home/tester",
  cwd: "/",
  stateDir: "/home/tester/.t3/userdata",
  env: { PATH: "/usr/bin", CLAUDE_CONFIG_DIR: "  /opt/claude-env  " },
};

// The driver-side glue each `create` runs before naming its continuation key.
const continuationOf = (driverKind, instanceId, config, environment) =>
  Effect.gen(function* () {
    if (driverKind === "codex") {
      if (config.setupMode === "managed") {
        const layout = yield* resolveManagedCodexHomeLayout(host.stateDir, instanceId, config);
        return codexContinuationIdentity(layout);
      }
      // CodexDriver.create.
      const processEnv = yield* mergeProviderInstanceEnvironment(environment, host.env);
      const environmentHome = processEnv.CODEX_HOME;
      const homeConfig =
        !config.homePath.trim() && environmentHome?.trim()
          ? { ...config, homePath: environmentHome }
          : config;
      return codexContinuationIdentity(yield* resolveCodexHomeLayout(homeConfig));
    }
    if (driverKind === "claudeAgent") {
      // ClaudeDriver.create.
      const processEnv = yield* mergeClaudeProcessEnvironment(config, environment, host.env);
      return {
        driverKind,
        continuationKey: yield* makeClaudeContinuationGroupKey(config, processEnv),
      };
    }
    return defaultProviderContinuationIdentity({ driverKind, instanceId });
  });

const stubDrivers = BUILT_IN_DRIVERS.map((driver) => ({
  ...driver,
  create: (input) =>
    Effect.gen(function* () {
      const continuationIdentity = yield* continuationOf(
        driver.driverKind,
        input.instanceId,
        input.config,
        input.environment,
      );
      const snapshot = {
        getSnapshot: Effect.die("not probed"),
        refresh: Effect.die("not probed"),
        streamChanges: undefined,
      };
      return {
        instanceId: input.instanceId,
        driverKind: driver.driverKind,
        continuationIdentity,
        displayName: input.displayName,
        accentColor: input.accentColor,
        enabled: input.enabled,
        snapshot,
        orchestrationAdapter: {},
      };
    }),
}));

// No vault answers, so an enabled instance with a secret parks as unreadable.
const secrets = Layer.succeed(SecretResolver.SecretResolver, {
  read: (references) => Effect.succeed(references.map(() => undefined)),
  invalidate: () => Effect.void,
  label: (provider) => Effect.succeed(provider),
});

const documents = [
  { label: "defaults only", settings: {} },
  {
    label: "custom instances keep their order ahead of the defaults",
    settings: {
      providerInstances: {
        work: { driver: "codex", displayName: "  Work  ", config: { homePath: "~/work-codex" } },
        codex: {
          driver: "codex",
          environment: [{ name: "CODEX_HOME", value: "~/env-codex", sensitive: false }],
        },
        claudeAlt: { driver: "claudeAgent", config: { homePath: "/opt/claude-home/../claude/" } },
        managed: {
          driver: "codex",
          config: { setupMode: "managed", homePath: "relative/home", shadowHomePath: "~/shadow" },
        },
        cursorTeam: { driver: "cursor", enabled: true, accentColor: "#ff0000" },
      },
    },
  },
  {
    label: "disabled and unavailable instances",
    settings: {
      providerInstances: {
        codex: { driver: "codex", enabled: false },
        claudeAgent: { driver: "claudeAgent", config: { enabled: false } },
        cursor: { driver: "cursor", enabled: true, config: { enabled: false } },
        pi: { driver: "pi", config: { enabled: true } },
        ghost: { driver: "grok" },
        future: { driver: "warpDrive", displayName: "Warp" },
        broken: { driver: "codex", config: { enabled: "yes" } },
        notAnObject: { driver: "kiro", config: "kiro" },
        projectOnly: { driver: "muse" },
      },
      projectSettingsOverrides: {
        "project-1": { providerInstances: { projectOnly: { enabled: true }, codex: { enabled: true } } },
        "project-2": { providerInstances: { fx: { enabled: true }, cursor: { enabled: false } } },
      },
    },
  },
  {
    label: "ACP registry instances",
    settings: {
      providerInstances: {
        devReplay: {
          driver: "acpRegistry",
          displayName: "Replay (dev)",
          config: { source: "local", commandPath: "/usr/bin/node", commandArgs: ["agent.ts"] },
        },
        gemini: { driver: "acpRegistry", config: { agentId: "gemini" } },
        vaulted: {
          driver: "acpRegistry",
          environment: [
            { name: "API_KEY", value: "", secret: { provider: "vault", reference: "op://k" } },
          ],
        },
        opencodeVault: {
          driver: "opencode",
          config: { enabled: true, serverPassword: { provider: "vault", reference: "op://p" } },
        },
        vaultedOff: {
          driver: "acpRegistry",
          enabled: false,
          environment: [
            { name: "API_KEY", value: "", secret: { provider: "vault", reference: "op://k" } },
          ],
        },
      },
    },
  },
];

const capture = (settingsDocument) =>
  Effect.gen(function* () {
    const settings = Schema.decodeUnknownSync(ServerSettings)(settingsDocument);
    const configMap = deriveProviderInstanceConfigMap(settings);
    const { registry } = yield* makeProviderInstanceRegistry({
      drivers: stubDrivers,
      configMap,
    });
    const live = new Map((yield* registry.listInstances).map((i) => [i.instanceId, i]));
    const unavailable = new Map((yield* registry.listUnavailable).map((p) => [p.instanceId, p]));
    return Object.entries(configMap).map(([id, entry]) => {
      const instance = live.get(id);
      const parked = unavailable.get(id);
      const row = { id, driver: entry.driver, displayName: entry.displayName ?? null };
      if (instance !== undefined) {
        return {
          ...row,
          availability: "live",
          enabled: instance.enabled,
          continuation: instance.continuationIdentity,
        };
      }
      const reason = parked?.message ?? "";
      const secretsPending = reason === "Reading secrets…" || reason.startsWith("Could not read ");
      return { ...row, availability: secretsPending ? "needsSecrets" : "unavailable", reason };
    });
  }).pipe(
    Effect.scoped,
    Effect.provide(
      Layer.mergeAll(
        NodeServices.layer,
        secrets,
        Layer.succeed(HostProcess.HomeDirectory, host.home),
        Layer.succeed(HostProcess.Platform, "linux"),
        Layer.succeed(HostProcess.Environment, host.env),
      ),
    ),
  );

const originalCwd = process.cwd();
process.chdir(host.cwd);
const cases = [];
for (const document of documents) {
  cases.push({
    label: document.label,
    // Text, so a reader that keeps key order sees the document's own order.
    settings: JSON.stringify(document.settings),
    instances: await Effect.runPromise(capture(document.settings)),
  });
}
process.chdir(originalCwd);

const output = resolve(process.argv[2] ?? "provider-instances.json");
writeFileSync(output, `${JSON.stringify({ host, cases }, null, 2)}\n`);
console.log(`Wrote ${cases.length} settings documents to ${output}`);
