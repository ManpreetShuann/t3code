// Regenerates thread_sort.json from the original thread ordering helpers:
//   node gen-thread-sort.mjs /path/to/t3code > thread_sort.json
// threadSort.ts is loaded from a temp copy with only the type-only imports dropped and the
// `@t3tools/shared` import pointed at the checkout.
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = process.argv[2];
const dir = mkdtempSync(join(tmpdir(), "thread-sort-"));
const source = readFileSync(`${root}/packages/client-runtime/src/state/threadSort.ts`, "utf8")
  .replaceAll('from "@t3tools/shared/pinOrderKey"', `from "${root}/packages/shared/src/pinOrderKey.ts"`)
  .replace(/import type [^;]+;\n/g, "");
writeFileSync(join(dir, "threadSort.ts"), source);
const m = await import(join(dir, "threadSort.ts"));

const t = (id, extra = {}) => ({
  id,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
  ...extra,
});
const scenarios = [
  {
    name: "newest created first when nobody arranged",
    threads: [
      t("a", { createdAt: "2026-01-01T00:00:00.000Z" }),
      t("b", { createdAt: "2026-03-01T00:00:00.000Z" }),
      t("c", { createdAt: "2026-02-01T00:00:00.000Z" }),
    ],
  },
  {
    name: "an unsettled thread anchors at its unsettle time",
    threads: [
      t("a", { createdAt: "2026-01-01T00:00:00.000Z", unsettledAt: "2026-05-01T00:00:00.000Z" }),
      t("b", { createdAt: "2026-03-01T00:00:00.000Z" }),
    ],
  },
  {
    name: "arranged keys sort among implied ones",
    threads: [
      t("a", { activeOrderKey: "0zzzzzzzzzzn" }),
      t("b", { createdAt: "2026-03-01T00:00:00.000Z" }),
      t("c", { activeOrderKey: "n" }),
      t("d", { activeOrderKey: "b" }),
    ],
  },
  { name: "equal anchors break ties by id", threads: [t("b"), t("a"), t("c")] },
];
const settledScenarios = [
  {
    name: "settled time first, else the latest activity",
    threads: [
      t("a", { settledAt: "2026-02-01T00:00:00.000Z" }),
      t("b", { updatedAt: "2026-03-01T00:00:00.000Z" }),
      t("c", { latestUserMessageAt: "2026-04-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z" }),
      t("d", { settledAt: "garbage", updatedAt: "2026-02-01T00:00:00.000Z" }),
      t("e", { latestRun: { requestedAt: "2026-05-01T00:00:00.000Z" } }),
    ],
  },
  { name: "ties use plain id order", threads: [t("b"), t("a"), t("B"), t("c")] },
];
const out = {
  active: scenarios.map((s) => ({ name: s.name, threads: s.threads, order: m.sortActiveThreadsByOrderKey(s.threads).map((x) => x.id) })),
  settled: settledScenarios.map((s) => ({ name: s.name, threads: s.threads, order: m.sortSettledThreads(s.threads).map((x) => x.id) })),
};
process.stdout.write(JSON.stringify(out, null, 1) + "\n");
