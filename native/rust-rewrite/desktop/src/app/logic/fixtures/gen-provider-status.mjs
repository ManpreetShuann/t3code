// Regenerates provider_status.json from the original provider status helpers:
//   node gen-provider-status.mjs /path/to/t3code > provider_status.json
// providerStatus.ts is loaded from a temp copy with its imports replaced by an identity message
// resolver, so the English text it returns is what the original shows.
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = process.argv[2];
const dir = mkdtempSync(join(tmpdir(), "provider-status-"));
const prelude = `
const render = (strings, values) => strings.reduce((out, part, index) =>
  out + part + (index < values.length ? Object.values(values[index])[0] : ""), "");
const msg = (first, ...values) => {
  if (typeof first === "string") return first;
  if (Array.isArray(first)) return render(first, values);
  return (strings, ...rest) => render(strings, rest);
};
const m = (text) => text;
`;
const source = readFileSync(`${root}/apps/web/src/components/settings/providerStatus.ts`, "utf8")
  .replace(/import type [^;]+;\n/g, "")
  .replace(/import \{ msg \} from "gt-react";\n/, "")
  .replace(/import \{ m, type MessageResolver \} from "..\/..\/i18n\/messages";\n/, "")
  .replace(/export const PROVIDER_STATUS_STYLES/, `${prelude}\nexport const PROVIDER_STATUS_STYLES`);
writeFileSync(join(dir, "providerStatus.ts"), source);
const m = await import(join(dir, "providerStatus.ts"));

const base = { instanceId: "codex", driver: "codex", enabled: true, installed: true, status: "ready", auth: { status: "authenticated" } };
const providers = [
  undefined,
  base,
  { ...base, auth: { status: "authenticated", type: "chatgpt", label: "ChatGPT Plus" } },
  { ...base, auth: { status: "authenticated", type: "customEndpoint" } },
  { ...base, auth: { status: "unauthenticated", type: "apiKey" } },
  { ...base, auth: { status: "unauthenticated" }, message: "Run login" },
  { ...base, enabled: false },
  { ...base, enabled: false, message: "Turned off in settings" },
  { ...base, status: "disabled" },
  { ...base, installed: false, status: "error" },
  { ...base, installed: false, message: "claude not on PATH" },
  { ...base, status: "warning" },
  { ...base, status: "warning", message: "Slow startup" },
  { ...base, status: "error" },
  { ...base, status: "error", message: "Crashed" },
  { ...base, auth: { status: "unknown" } },
  { ...base, driver: "antigravity", status: "warning", auth: { status: "unknown" } },
  { ...base, driver: "antigravity", status: "warning", auth: { status: "unknown", type: "oauth-personal" } },
  { ...base, driver: "antigravity", status: "warning", auth: { status: "unknown", type: "apiKey" } },
  { ...base, status: undefined },
];
const versions = [undefined, null, "", "1.2.3", "v2.0", "nightly", "agy_acp_server_20260105_3", "agy_acp_server_20260105_3_rc1"];

console.log(
  JSON.stringify(
    {
      providers: providers.map((provider) => ({
        provider: provider ?? null,
        key: m.getProviderStatusKey(provider),
        summary: m.getProviderSummary(provider),
      })),
      versions: versions.map((version) => ({ version: version ?? null, label: m.getProviderVersionLabel(version) })),
    },
    null,
    1,
  ),
);
