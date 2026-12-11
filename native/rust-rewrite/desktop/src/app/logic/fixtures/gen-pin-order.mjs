// Regenerates pin_order.json from the original ordering helpers:
//   node gen-pin-order.mjs /path/to/t3code > pin_order.json
// threadSort.ts is loaded from a temp copy whose only change is the two type-only imports dropped
// and the `@t3tools/shared` import pointed at the checkout.
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = process.argv[2];
const dir = mkdtempSync(join(tmpdir(), "pin-order-"));
const source = readFileSync(`${root}/packages/client-runtime/src/state/threadSort.ts`, "utf8")
  .replaceAll('from "@t3tools/shared/pinOrderKey"', `from "${root}/packages/shared/src/pinOrderKey.ts"`)
  .replace(/import type [^;]+;\n/g, "");
writeFileSync(join(dir, "threadSort.ts"), source);
const m = await import(join(dir, "threadSort.ts"));

const bounds = [null, "n", "nn", "b", "ab", "0b", "0nn", "t", "zz", "mmm", "c", "d", "bn", "n!"];
const between = [];
for (const before of bounds)
  for (const after of bounds)
    between.push({ before, after, key: m.pinOrderKeyBetween(before, after) });

const spread = [0, 1, 2, 3, 5, 10, 25, 26, 27, 30, 100].map((count) => ({
  count,
  keys: m.generateSpreadPinOrderKeys(count),
}));

const active = [0, 1, 1700000000000, 1767225600000, 9e15].map((timestamp) => ({
  timestamp,
  key: m.activeOrderKeyAt(timestamp),
}));

const scenarios = [
  { name: "keyed", ordered: ["a", "b", "c", "d"], keys: { a: "b", b: "d", c: "f", d: "h" } },
  { name: "tight", ordered: ["a", "b", "c"], keys: { a: "n", b: "nb", c: "o" } },
  { name: "keyless", ordered: ["a", "b", "c"], keys: {} },
  { name: "mixed", ordered: ["a", "b", "c", "d"], keys: { a: "c", b: null, c: "m", d: null } },
  { name: "hidden", ordered: ["a", "b", "c"], keys: { a: "c", b: "k", c: "q", hidden1: "h", hidden2: "n" } },
  { name: "dupes", ordered: ["a", "b", "c", "d"], keys: { a: "m", b: "m", c: "m", d: "z" } },
];
const reorders = [];
for (const scenario of scenarios)
  for (const topKey of [null, "0mm"])
    for (const moved of scenario.ordered) {
      const keys = new Map(Object.entries(scenario.keys));
      reorders.push({
        name: scenario.name,
        ordered: scenario.ordered,
        keys: scenario.keys,
        moved,
        topKey,
        assignments: m.planPinnedReorder({
          orderedIds: scenario.ordered,
          keysById: keys,
          movedId: moved,
          topKey,
        }),
      });
    }

const threads = [
  { id: "t1", createdAt: "2026-01-01T00:00:00.000Z", pinOrderKey: "m" },
  { id: "t2", createdAt: "2026-01-03T00:00:00.000Z", pinOrderKey: null },
  { id: "t3", createdAt: "2026-01-02T00:00:00.000Z", pinOrderKey: "b" },
  { id: "t4", createdAt: "2026-01-05T00:00:00.000Z" },
  { id: "t5", createdAt: "2026-01-04T00:00:00.000Z", pinOrderKey: "m" },
];
const sorted = m.sortPinnedThreadsByOrderKey(threads).map((thread) => thread.id);

console.log(JSON.stringify({ between, spread, active, reorders, threads, sorted }, null, 1));
