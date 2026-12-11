// Regenerates snooze.json from the original snooze helpers:
//   node gen-snooze.mjs /path/to/t3code/packages/client-runtime/src/state/threadSettled.ts > snooze.json
// Time zones are chosen so no DST change falls inside a case.
const m = await import(process.argv[2]);

const zones = [
  { tz: "UTC", offsetMinutes: 0 },
  { tz: "America/New_York", offsetMinutes: -300, january: true },
  { tz: "Asia/Kolkata", offsetMinutes: 330 },
];
const nows = [
  "2026-01-07T10:00:30.000Z",
  "2026-01-07T22:45:00.000Z",
  "2026-01-11T03:10:00.000Z",
  "2026-01-12T15:00:00.000Z",
  "2026-01-17T23:59:00.000Z",
  "2026-01-31T12:00:00.000Z",
];
const customs = [
  { mode: "duration", amount: "90", unit: "minutes" },
  { mode: "duration", amount: "2.5", unit: "hours" },
  { mode: "duration", amount: "0", unit: "days" },
  { mode: "duration", amount: "x", unit: "days" },
  { mode: "date", date: "2026-01-08", time: "09:30" },
  { mode: "date", date: "2026-01-07", time: "00:00" },
  { mode: "date", date: "2026-02-30", time: "09:00" },
  { mode: "date", date: "2026-1-8", time: "09:00" },
];

const cases = [];
for (const zone of zones) {
  process.env.TZ = zone.tz;
  for (const iso of nows) {
    const now = new Date(iso);
    const presets = m.resolveSnoozePresets(now, { formatTime: () => "T" }).map(
      ({ id, label, whenLabel, snoozedUntil }) => ({ id, label, whenLabel, snoozedUntil }),
    );
    const custom = customs.map((input) => ({ input, wake: m.resolveCustomSnooze(input, now) }));
    cases.push({ offsetMinutes: zone.offsetMinutes, now: iso, presets, custom });
  }
}
const wakeLabels = [];
const base = Date.parse("2026-01-07T10:00:30.000Z");
for (const minutes of [-5, 0, 1, 5, 59, 60, 61, 119, 120, 1439, 1440, 1441, 2880, 100000]) {
  const until = new Date(base + minutes * 60_000).toISOString();
  wakeLabels.push({ now: new Date(base).toISOString(), until, label: m.snoozeWakeLabel(until, { now: new Date(base).toISOString() }) });
}
wakeLabels.push({ now: new Date(base).toISOString(), until: "9999-12-31T23:59:59.000Z", label: m.snoozeWakeLabel("9999-12-31T23:59:59.000Z", { now: new Date(base).toISOString() }) });
console.log(JSON.stringify({ cases, wakeLabels }));
