// Pins the original settings catalog (id, title, route) and each row's
// description into desktop/src/app/logic/fixtures/settings_catalog.json.
// Usage: node tools/gen-settings-catalog.mjs [original-web-src]
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = process.argv[2] ?? "/home/user/t3code-original/apps/web/src";
const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "../desktop/src/app/logic/fixtures/settings_catalog.json");
const dir = join(root, "components/settings");

const search = readFileSync(join(dir, "settingsSearch.ts"), "utf8");
const catalog = new Map();
const entry = /\{\s*id:\s*"([^"]+)",\s*title:\s*msg\(\s*(?:"((?:[^"\\]|\\.)*)"|`([^`]*)`)\s*\),\s*to:\s*"([^"]+)"/g;
for (const m of search.matchAll(entry)) {
  catalog.set(m[1], { id: m[1], title: m[2] ?? m[3], to: m[4] });
}

const descriptions = new Map();
const call = /(?:searchableSetting|setting)\("([^"]+)"\)/g;
for (const file of readdirSync(dir).filter((f) => f.endsWith(".tsx") && !f.includes("test"))) {
  const text = readFileSync(join(dir, file), "utf8");
  const hits = [...text.matchAll(call)];
  hits.forEach((hit, index) => {
    const end = hits[index + 1]?.index ?? text.length;
    const span = text.slice(hit.index, Math.min(end, hit.index + 1500));
    const d = span.match(/description=\{\s*gt`([^`$]*)`\s*\}/);
    if (d && !descriptions.has(hit[1])) descriptions.set(hit[1], d[1].replace(/\s+/g, " ").trim());
  });
}

const rows = [...catalog.values()].map((row) => ({
  ...row,
  ...(descriptions.has(row.id) ? { description: descriptions.get(row.id) } : {}),
}));
writeFileSync(out, JSON.stringify(rows, null, 2) + "\n");
console.log(`${rows.length} rows, ${rows.filter((r) => r.description).length} with descriptions`);
