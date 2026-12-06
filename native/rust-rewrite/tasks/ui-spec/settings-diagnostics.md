# settings-diagnostics

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.diagnostics.tsx` (7) →
  `DiagnosticsSettingsPanel`
- `apps/web/src/components/settings/DiagnosticsSettings.tsx` (1386)
- `apps/web/src/components/settings/ResourceTelemetryDiagnostics.tsx` (1434)
- `apps/web/src/components/settings/TelemetryExportSettings.tsx` (329)
- `apps/web/src/components/settings/settingsSearch.ts` (1 row:
  `telemetry-export` → "OpenTelemetry export", gated `environment`)

Route path: `/settings/diagnostics`. Nav label "Diagnostics".

## Layout

This page is the one `SettingsPageContainer` with `width="expanded"` and a 40px
section gap (`gap-10`) instead of the usual 896px / 32px — the tables need the
room.

```
SettingsPageContainer width="expanded" gap 40
├ ResourceTelemetryDiagnostics            (live resource telemetry, see below)
├ SettingsSection "Live Processes"
├ SettingsSection "Resource History"
├ SettingsSection "Trace Diagnostics"
├ SettingsSection "Latest Failures"
├ SettingsSection "Most Common Failures"
├ SettingsSection "Slowest Spans"
├ SettingsSection "Span Logs"
├ SettingsSection "Top Span Names"
└ TelemetryExportSettings                 (only for the selected environment)
```

**No access** — the whole page is replaced by one 14px `--muted-foreground`
paragraph: "Connect an environment to see diagnostics." with no environment,
"Checking diagnostics access…" while the access probe runs, else the access
error text.

## Shared pieces

- **`StatsGrid` / `StatBlock`** — a grid of labelled figures; a block may carry
  a tooltip. A value not yet loaded reads `"..."` (three periods, not an
  ellipsis).
- **`DiagnosticsLastChecked`** — in a section header: **"Checking"** while a
  read runs, **"Checked unavailable"** when the time is unknown, else `Checked
  <relative time>`.
- **`DiagnosticsRefreshButton`** — a 24px `icon-xs ghost-muted` refresh button,
  `aria-label` from the caller: "Refresh process diagnostics", "Refresh resource
  history", "Refresh trace diagnostics".
- **Error strip** — under a section's stats: a 1px `--border/60` top border,
  16px horizontal padding (20px from 640px up), 12px vertical, 12px text; each
  error is a 8px-gap row with a 14px `AlertTriangleIcon` and the message in
  `--destructive`.
- **`DiagnosticsTable` / `EmptyRows`** — a header row of column names and a
  single centred row carrying the loading or empty label.
- **Code cells** use the `code` text variant; long ids and messages get an
  expand button (`icon-micro ghost-muted`, `aria-label` `Expand <name>` /
  `Collapse <name>`, and "Show full message" for a log line) and a copy button
  (`aria-label` "Copy trace ID", becoming "Copied trace ID"; tooltip "Copy full
  trace ID" / "Copied").

## Sections

### Live Processes
Header: last-checked + refresh. Stats: **"Child Processes"** (a count),
**"CPU"** (`<n.n>%`, tooltip "Total CPU across live child processes of the
current server process. The desktop shell and other parent processes are not
included."), **"Memory"** (bytes, tooltip "Total resident memory across live
child processes of the current server process. The desktop shell and other
parent processes are not included."), **"Server PID"**.

Table columns: **Name · CPU · Memory · Command · PID · Type · Kill**. Empty
label "No live descendant processes found."; loading label "Loading live
processes..." (three periods). Rows are named `Root process <name>` or `Child
process <name>` for assistive tech, and the per-row expand button toggles the
command.

**Kill** sends a signal. SIGKILL confirms first: `Send SIGKILL to process
<pid>? This cannot be handled by the process.` Failure toasts: `Could not send
<signal>` with `Failed to send <signal>.`, "Could not confirm signal", and
**"Process already exited"** with "The process is not a child of the T3 Server.
It might already have exited."

### Resource History
Header: last-checked + refresh. Stats: **"CPU Time"** (tooltip "Approximate
active CPU time for the T3 server root process and its descendants during the
selected window. It grows only while sampled processes use CPU and older samples
leave as the window moves."), **"Samples"** (tooltip "In-memory process samples
retained by the server. The server samples only while diagnostics is open, and
this resets when the server restarts."), **"Interval"** (**"On demand"** when
there is no timer), **"Processes"**.

A `segmented` toggle group, `aria-label` "Process history period", picks the
window. A bar chart per bucket carries the tooltip `Average CPU <n.n>%, peak CPU
<n.n>%` and the compact label `Avg <n.n>%, peak <n.n>%`.

Table columns: **Process · CPU Time · Current · Average · Peak · Max Mem ·
Command · PID**. Loading "Collecting process resource samples..."; empty "No
process resource samples found for this window."

### Trace Diagnostics
Header: a 24px `icon-xs ghost-muted` button with `aria-label` **"Open logs
folder"** and the same tooltip (failure: the toast "Unable to open logs
folder."), then last-checked and refresh. Stats: **"Spans"**, **"Failures"**,
**"Slow Spans"** (tooltip `Spans with a duration of <duration> or longer.`, or
"Spans at or above the configured slow-span threshold." when no threshold is
known), **"Parse Errors"**. A partial failure shows `Some trace files could not
be read, so diagnostics may be incomplete. <message>`.

### Latest Failures
Columns **Span · Cause · Duration · Ended**. Loading "Loading failures...";
empty "No failed spans found."

### Most Common Failures
Columns **Span · Count · Cause · Last Seen**. Loading "Loading failure
groups..."; empty "No repeated failures found."

### Slowest Spans
Columns **Span · Duration · Ended · Trace**. Loading "Loading slow spans...";
empty "No spans found."

### Span Logs
Columns **Time · Level · Span · Message · Trace**. Loading "Loading recent
logs..."; empty "No warnings or errors found." A long message collapses behind
the "Show full message" button.

### Top Span Names
Columns **Span · Count · Failures · Average · Max**. Loading "Loading span
names..."; empty "No spans found."

## Resource telemetry block

`ResourceTelemetryDiagnostics` sits above the sections and shows live sampling:

- Metric pairs **CPU** (`<n.n>%`), **Memory**, **Read** and **Write** (rates).
- **"Waiting for sample"** before the first sample arrives.
- Outside the desktop app: "Available when this page runs inside the desktop
  app." and the tag **"Desktop only"**; with no errors to report, "No reported
  errors".
- A period toggle, `aria-label` "Resource history period".
- A chart legend of three keys: **"CPU average"** (a 6×12 pill in
  `--foreground/70`), **"I/O reads"** (`--info/70`), **"I/O writes"**
  (`--warning/80`). Bucket tooltips read `CPU avg <n.n>%` / `CPU peak <n.n>%` /
  `Read <bytes>` / `Write <bytes>` on four lines.
- A live process table: **Process · Category · CPU · CPU Time · Memory ·
  Read/s · Write/s · Read Total · Write Total · PID · Kill**, empty label
  "Waiting for the native process monitor."
- A retained-sample table: **Process · Category · CPU Time · Peak CPU · Peak
  Mem · Read · Write · Samples · PID**, empty "No retained process samples in
  this window."
- A per-component table: **Component · Operation · Logical Read · Logical
  Write · …**
- Group rows collapse with a button, `aria-label` `Expand <name>` / `Collapse
  <name>`.

## OpenTelemetry export — `telemetry-export`

A `SettingsSection` titled **"OpenTelemetry export"**, id `telemetry-export`,
rendered only when exactly one environment is selected; otherwise its body is
the single 12px line "Choose one environment to configure its telemetry
exports."

The body is a `<form>`: a 16px-gap grid, 16px horizontal padding (20px from
640px up) and 16px vertical.

- Intro, 12px muted: "Send traces, metrics, and logs to an OTLP HTTP receiver.
  Restart the server to apply. Environment variables override these settings."
- Without permission, a second 12px muted line: `This connection lacks
  permission to change settings on <environment>.` or "This connection lacks
  permission to change settings on the selected environment."
- Three signal fields, each a 6px-gap block:
  - a header row: an optional connection status dot, the `Label` — **"Traces
    endpoint"**, **"Metrics endpoint"**, **"Logs endpoint"** — and, on the right,
    the status text (12px muted; when an env var overrides the value the status
    reads `<override label> · <check label>`).
  - an `sm` input, `title` "Enter an HTTP or HTTPS endpoint, or leave empty to
    disable export.", placeholder `http://localhost:4318/v1/<signal>`.
  - an `sm outline` **"Test"** button, enabled only for an http(s) URL that is
    not already being checked.
  - when the running value differs from the saved one, a 12px muted,
    break-all line: `Running: <url>`, **"Running: Disabled"**, or, with an env
    var, `Running: <url> from <VARIABLE>` / `Running: Disabled from <VARIABLE>`
    with the variable in monospace.
- Footer row: a `role="status"` 12px muted message — after a successful save,
  **"Saved. Restart the server to apply."** — then an `xs outline`
  **"Discard"** button and an `xs` submit button reading **"Save"**, or
  **"Saving…"** while in flight, disabled unless something changed and the
  connection may edit.

Setting keys written: `observability.otlpTracesUrl`,
`observability.otlpMetricsUrl`, `observability.otlpLogsUrl`.

## States

no access (three messages) · initial load (every stat `...`, tables showing
their loading label) · empty tables (their own labels) · populated · a read
error (the destructive strip) · partial trace failure · killing a process
(confirm, failure toasts) · telemetry outside the desktop app · several
environments selected (export section collapsed to one line) · export without
permission · export saving / saved.

## Data

- Process diagnostics, resource history and trace diagnostics are environment
  queries; each exposes `readAt`, an `Option` error, and its payload
  (`processCount`, `totalCpuPercent`, `totalRssBytes`, `serverPid`, buckets,
  `recordCount`, failure counts, `slowSpanThresholdMs`, `partialFailure`).
- A diagnostics access probe decides whether the page renders at all.
- Signal sends and the logs-folder open are server calls; the resource monitor
  is a desktop-only native sampler.
- `updateSettings({ environmentId, input: { patch: { observability } } })` saves
  the export endpoints; a separate check call tests one endpoint.

## Gaps

The two telemetry files total 2.8k lines of tables and charts. This spec fixes
the sections, columns, stat labels, tooltips and every user-visible string, but
not the chart geometry (bar widths, axis ticks) or each table's column widths; a
worker porting the charts should re-read `ResourceTelemetryDiagnostics.tsx`.

## Checklist

1. The page uses the wide container and 40px section gaps, unlike every other
   settings page.
2. Nine sections in the order listed, with the export section last.
3. Each section header carries a last-checked label and a 24px refresh button.
4. Unloaded stats read "..." and loading tables show their own sentence.
5. Stat tooltips match the long sentences quoted above.
6. Errors appear as a bordered strip with a 14px warning triangle in destructive
   colour.
7. Table column headers match exactly, including "Max Mem" and "Read/s".
8. SIGKILL asks for confirmation naming the pid.
9. The export form shows three labelled endpoint fields with a Test button and a
   "Running:" line when the live value differs.
10. The export footer is Discard + Save, with "Saved. Restart the server to
    apply." as the status.
11. With several environments selected the export section shows only its
    one-line note.
