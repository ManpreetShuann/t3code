// Regenerates third_party_licenses.json from the original's license config:
//   node gen-licenses.mjs /path/to/t3code > third_party_licenses.json
// The original builds its manifest while bundling the web app; package notices
// come from node_modules, so only the config's custom notices are produced here.
// Rendering mirrors scripts/lib/third-party-licenses.ts (renderGeneratedNotice).
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(process.argv[2]);
const config = JSON.parse(readFileSync(join(root, "third-party-licenses.config.json"), "utf8"));
const versions = JSON.parse(readFileSync(join(root, "apps/server/src/device/deviceToolVersions.json"), "utf8"));
const spdx = (id) =>
  JSON.parse(readFileSync(join(root, "third-party-licenses/spdx/v3.28.0", `${id}.json`), "utf8")).licenseText.trim();

function render(notice) {
  const copyrights = notice.copyrights ?? [];
  let text = spdx(notice.licenseId);
  if (copyrights.length > 0) {
    const placeholder = /^Copyright[^\n]*(?:<year>|<copyright holders>|<owner>)[^\n]*$/m;
    if (placeholder.test(text)) text = text.replace(placeholder, copyrights.join("\n"));
    else if (notice.licenseId === "ISC") text = text.replace(/^(?:Copyright[^\n]*\n)+/m, `${copyrights.join("\n")}\n`);
    else text = `${copyrights.join("\n")}\n\n${text}`;
  }
  return [...(notice.preamble ?? []), text].join("\n\n").trim();
}

const entries = config.customNotices.map((notice) => {
  const files = notice.noticeFile ? [notice.noticeFile] : (notice.noticeFiles ?? []);
  const noticeText = notice.generatedNotices
    ? notice.generatedNotices.map(render).join("\n\n---\n\n")
    : files.map((file) => readFileSync(resolve(root, file), "utf8").trim()).join("\n\n---\n\n");
  return {
    bundles: [...(notice.bundles ?? ["assets"])].sort((a, b) => a.localeCompare(b)),
    kind: "custom",
    license: notice.license,
    name: notice.name,
    noticeText,
    sourceUrl: notice.sourceUrl ?? null,
    version: versions[notice.name] ?? notice.version ?? null,
  };
});
entries.sort(
  (a, b) => a.name.localeCompare(b.name) || (a.version ?? "").localeCompare(b.version ?? "") || a.kind.localeCompare(b.kind),
);
process.stdout.write(`${JSON.stringify({ schemaVersion: 1, entries })}\n`);
