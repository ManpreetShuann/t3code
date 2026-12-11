// Capture what the original puts in a `ServerProvider` for an ACP Registry instance, from its own
// `buildCheckedAcpRegistrySnapshot` (`packages/provider-acp-registry/src/server/driver.ts`): the
// identity, icon, continuation, model and command fields that `baseSnapshot` derives from the
// instance entry and decoded settings. The readiness fields of a checked snapshot (status, auth,
// message) are not captured: this server reports the original's pre-check placeholder for them.
// Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-acp-provider-snapshot.mjs \
//     native/rust-rewrite/server/fixtures/acp-provider-snapshot-capture.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const require = createRequire(`${server}/package.json`);
const at = (path) => import(new URL(path, pathToFileURL(`${server}/`)).href);
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { buildCheckedAcpRegistrySnapshot } = await at(
  "../../packages/provider-acp-registry/src/server/driver.ts",
);
const { AcpRegistrySettings } = await at("../../packages/provider-acp-registry/src/settings.ts");
const { defaultProviderContinuationIdentity } = await at(
  "../../packages/provider-core/src/server/driver.ts",
);
const { ProviderInstanceId, ProviderDriverKind, ServerProvider } = await at(
  "../../packages/contracts/src/index.ts",
);
const { buildUnavailableProviderSnapshot } = await at("src/provider/unavailableProviderSnapshot.ts");
const Effect = await import(pathToFileURL(require.resolve("effect/Effect")).href);

const decodeSettings = Schema.decodeUnknownSync(AcpRegistrySettings);
const encodeProvider = Schema.encodeSync(Schema.toCodecJson(ServerProvider));

const capability = {
  optionDescriptors: [
    {
      type: "select",
      id: "effort",
      label: "Effort",
      options: [{ id: "low", label: "Low" }, { id: "high", label: "High", isDefault: true }],
    },
  ],
};

const cases = [
  {
    label: "registry agent with a name and accent",
    instanceId: "acp-atlas",
    displayName: "Atlas",
    accentColor: "#aF990B",
    config: { agentId: "atlas" },
  },
  {
    label: "registry agent without a name",
    instanceId: "acp-plain",
    config: { agentId: "devin", enabled: true },
  },
  {
    label: "disabled registry agent",
    instanceId: "acp-off",
    displayName: "Off",
    config: { agentId: "atlas", enabled: false },
  },
  {
    label: "local command has no icon",
    instanceId: "acp-local",
    displayName: "Local",
    config: { source: "local", commandPath: "/usr/bin/agent", agentId: "atlas" },
  },
  {
    label: "agent id outside the icon pattern",
    instanceId: "acp-odd",
    config: { agentId: "Bad/Agent" },
  },
  {
    label: "agent id with dots and dashes",
    instanceId: "acp-dots",
    config: { agentId: "my-agent.v2_x" },
  },
  {
    label: "unconfigured agent",
    instanceId: "acp-empty",
    config: {},
  },
  {
    label: "custom models in both forms",
    instanceId: "acp-models",
    displayName: "Models",
    config: {
      agentId: "atlas",
      customModels: [
        "legacy-one",
        { slug: "entry-two", name: "Entry Two" },
        { slug: "entry-three", capabilities: capability },
        "legacy-one",
        { slug: "default", name: "Renamed Default" },
        { slug: "entry-two", name: "Dropped Duplicate" },
      ],
    },
  },
];

const rows = cases.map((entry) => {
  const settings = decodeSettings(entry.config);
  const continuationKey = defaultProviderContinuationIdentity({
    driverKind: ProviderDriverKind.make("acpRegistry"),
    instanceId: ProviderInstanceId.make(entry.instanceId),
  }).continuationKey;
  const snapshot = buildCheckedAcpRegistrySnapshot({
    instanceId: ProviderInstanceId.make(entry.instanceId),
    displayName: entry.displayName,
    accentColor: entry.accentColor,
    continuationKey,
    settings,
    checkedAt: "2026-01-01T00:00:00.000Z",
    inspection: { status: "failed", message: "capture" },
  });
  const wire = encodeProvider(snapshot);
  const expected = {};
  for (const key of [
    "instanceId",
    "driver",
    "displayName",
    "accentColor",
    "iconUrl",
    "continuation",
    "enabled",
    "models",
    "slashCommands",
    "skills",
  ]) {
    if (wire[key] !== undefined) expected[key] = wire[key];
  }
  return {
    label: entry.label,
    instanceId: entry.instanceId,
    ...(entry.displayName === undefined ? {} : { displayName: entry.displayName }),
    ...(entry.accentColor === undefined ? {} : { accentColor: entry.accentColor }),
    config: entry.config,
    expected,
  };
});

// `buildUnavailableProviderSnapshot` is what the instance registry reports for an instance whose
// driver is retired or not registered.
const unavailableCases = [
  {
    label: "retired grok with a name and accent",
    instanceId: "grok-old",
    driverKind: "grok",
    displayName: "My Grok",
    accentColor: "#112233",
    reason:
      "The legacy Grok Build ACP integration was retired. You can read existing threads and start new work with Grok Build.",
  },
  {
    label: "retired grok without a name",
    instanceId: "grok",
    driverKind: "grok",
    displayName: "Grok Build (legacy ACP)",
    reason:
      "The legacy Grok Build ACP integration was retired. You can read existing threads and start new work with Grok Build.",
  },
  {
    label: "unregistered driver without a name",
    instanceId: "mystery-1",
    driverKind: "mystery",
    reason: "Driver 'mystery' is not registered in this build.",
  },
  {
    label: "unregistered driver with a name",
    instanceId: "mystery-2",
    driverKind: "mystery",
    displayName: "Named Mystery",
    accentColor: "#abcdef",
    reason: "Driver 'mystery' is not registered in this build.",
  },
];
const unavailable = unavailableCases.map((entry) => {
  const snapshot = Effect.runSync(
    buildUnavailableProviderSnapshot({
      driverKind: entry.driverKind,
      instanceId: ProviderInstanceId.make(entry.instanceId),
      displayName: entry.displayName,
      accentColor: entry.accentColor,
      reason: entry.reason,
      checkedAt: "2026-01-01T00:00:00.000Z",
    }),
  );
  return { ...entry, wire: encodeProvider(snapshot) };
});

writeFileSync(process.argv[2], `${JSON.stringify({ live: rows, unavailable }, null, 2)}\n`);
console.log(`Captured ${rows.length} ACP Registry and ${unavailable.length} unavailable provider snapshots.`);
