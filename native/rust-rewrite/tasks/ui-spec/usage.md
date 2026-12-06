# usage

`AppRouteModal` frame, backdrop and close button: the same shell the settings
modal uses, described in [settings.md](settings.md) "Frame, top to bottom".
Pixels, dialog chrome and control primitives: [TOKENS-B.md](TOKENS-B.md). Row
and filter idioms shared with the other WORK pages: [work.md](work.md).

Unlike `/issues`, `/pull-requests` and `/workflows`, **usage is a route modal,
not a workspace page**: it opens over whatever is behind it and closes back to
it.

## Original files read

- `apps/web/src/routes/_chat.usage.tsx` (7 lines)
- `apps/web/src/components/usage/UsagePage.tsx` (1490 lines, header, overview,
  totals, share bars, breakdown, both filters, skeleton)
- `apps/web/src/components/usage/usageShortcuts.ts` (metric and period options,
  their commands, the shortcut gate)
- `apps/web/src/components/usage/usageProviders.ts` (provider order, labels,
  colours)
- `apps/web/src/components/usage/UsageShareBar.tsx`
- `apps/web/src/components/usage/UsageLimits.tsx`,
  `UsageLimitsPooled.tsx`
- `apps/web/src/components/usage/UsageModelDialog.tsx`,
  `UsagePriceOverrides.tsx`, `UsageAccessDialog.tsx`
- `apps/web/src/components/usage/UsageProviderChart.tsx` (602 lines; this spec
  fixes its headings and axes, not its bar geometry)
- `apps/web/src/components/usage/usagePagePreferences.ts`, `usageBreakdown.ts`

Route path: `/usage`. No search params; the metric, period and hidden providers
live in device preferences (`readUsagePagePreferences` /
`saveUsagePagePreferences`), so the page reopens where it was left.

## Component tree

```
AppRouteModal label "Usage"                           → settings.md frame
└ column, min-h 0, flex-1
  ├ header  @container/usage-header, min-h 48, shrink 0,
  │         1px bottom border, ps 20, pe 8, gap 4
  │  ├ topbar grid [minmax(0,1fr) auto], gap-x 12, py 8
  │  │        (becomes a plain row at @4xl)
  │  │  ├ WorkspaceBreadcrumb  aria-label "Usage breadcrumb"
  │  │  │   ├ item     → h1 "Usage"
  │  │  │   ├ separator
  │  │  │   ├ item     → UsageEnvironmentFilter
  │  │  │   ├ separator
  │  │  │   └ current  → UsageProviderFilter
  │  │  ├ window label  text-xs --muted-foreground, only at @7xl and
  │  │  │               only outside Limits
  │  │  ├ wide cluster  (@4xl and up): period ToggleGroup, metric
  │  │  │               ToggleGroup, refresh icon-sm ghost
  │  │  └ narrow cluster (below @4xl): period Select, metric Select, refresh
  │  └ AppRouteModalClose
  └ ScrollArea (min-h 0, flex-1, observes its content)
     └ WorkspacePageContainer width="wide" (1024, px 20/24, pt 24, pb 48,
       24px gaps)
        └ one of: UsageAccessQuestion | an empty sentence |
          UsageLimitsSection | UsageSkeleton | per-environment errors |
          UsageOverview
overlays
├ UsageModelDialog     opened by a model row, outside Limits
└ UsagePriceOverrides  opened from "Model prices"
```

## Header

**Environment filter** (`UsageEnvironmentFilter`) — an inline-button menu
trigger inside the breadcrumb. Its text is **"All environments"**, the one
selected environment's label, or `<n> environments`. The trailing 14px slot
holds a `ChevronDown` at 60% opacity (full on hover, focus or while open), or,
outside Limits when some selected environment failed or mismatched the usage
contract, a `CircleAlert` in `--warning-foreground` with the `aria-label`
**"Some environments could not report usage"**.

The popup (start-aligned) holds a **"All environments"** checkbox, a separator,
then one checkbox per environment: the label truncated, and outside Limits a
right-aligned `text-xs` status, in `--destructive` when it failed:
**"Unavailable"**, **"Update required"**, **"Connecting…"**, **"Scanning…"**,
**"Refreshing…"**, the "updating providers" sentence while partway, else
**"Ready"**. None of these items closes the menu. With no environments at all a
paragraph reads **"No environments connected."** Outside Limits, a partial read
adds **"Totals are partial while selected environments scan."**, and
`UsageCoverageNotice` adds a 1px-top-bordered block, px 8, py 8, `text-xs
--muted-foreground`, with one line per failed environment
(`<label>: <error>`), one per contract mismatch, and, when transcript
directories are shared, `Counted once across environments sharing a transcript
directory: <sources>`. The popup ends with a separator and a **"Model
prices"** item behind a `SlidersHorizontal` icon.

**Provider filter** (`UsageProviderFilter`) — the breadcrumb's current item.
Its text is **"All providers"**, **"No providers"**, the one visible provider's
label, or `<n> providers`, with the same `ChevronDown`. The popup is an **"All
providers"** checkbox, a separator, then one checkbox per provider in
`PROVIDER_ORDER` with its mark and label; none closes the menu.

Provider order, labels and legend colours (`usageProviders.ts`):

| key | label | colour |
| --- | --- | --- |
| codex | Codex | `--contrast-foreground` |
| claude | Claude Code | `#d97757` |
| grok | Grok (the driver's display name) | `--contrast-foreground` mixed 72% with `--background` |
| cursor | Grok Build (the driver's display name) | `#8b8b8b` |
| opencode | OpenCode | `#5b9bbd` |
| antigravity | Antigravity | `#8c7bd1` |
| pi | Pi | `#4d9f8a` |
| muse | Muse Code | `#0866ff` |
| copilot | GitHub Copilot | `#6e7bf2` |
| kiro | Kiro | `#9046ff` |

**Period** — a `segmented` ToggleGroup, `aria-label` **"Usage period"**, with
**"Past 24h"**, **"7 days"**, **"30 days"**, **"90 days"**. Hidden entirely in
the Limits metric, because limits are always current, and it sits *before* the
metric tabs so dropping it never moves them. Each toggle's `title` is its label
plus its shortcut in parentheses when one is bound.

**Metric** — a `segmented` ToggleGroup, `aria-label` **"Usage metric"**:
**"Cost"**, **"Tokens"**, **"Limits"**, bound to `usage.cost`, `usage.tokens`
and `usage.limits`.

Below `@4xl` both groups collapse into `compact ghost` Selects with the same
`aria-label`s and an end-aligned popup.

**Window label** — `<start> to <end>` from the shown window's days, in the
locale's short day format, or the single-day form for the 24-hour window.

**Refresh** — `icon-sm ghost`, `aria-label` **"Refresh limits"** in the Limits
metric else **"Refresh usage"**, `aria-busy` while refreshing, disabled while
refreshing and, outside Limits, whenever diagnostics cannot be read.

## Body states

1. **Access prompts pending** — `UsageAccessQuestion`: the dialog asks **"Show
   agent usage?"** with **"T3 Code reads these from each agent, system-wide.
   Pick which agents to allow."** and the two buttons **"Don't allow"** and
   **"Allow"**. A failed write raises the toast **"Could not save usage
   access"**.
2. **No environment selected** — one `text-sm --muted-foreground` paragraph,
   one of: "Connect an environment to see limits.", "Connect an environment to
   see usage.", "Select an environment to see limits.", "Select an environment
   to see usage." (connect when none exists, select when some do; the limits
   wording inside the Limits metric).
3. **Limits** — `UsageLimitsSection` → `UsageLimitsPooled`, the pooled
   subscription windows per source and account. With nothing to show it reads
   **"No provider on the selected environments reports subscription limits."**
   Each source is an `h2` with its label, each account an `h3`, and each window
   a bar with `<n>% left`. The pace glyphs carry the sentences "Ahead of pace:
   spending faster than the window elapses", "On pace with the window" and
   "Under pace: headroom left for the rest of the window", and the chart's
   guide line is explained by **"The line is where even spending would be."**
   A window line reads `Resets <at> · <in>` or `Resets <at>`, and an account
   row can reveal its email behind a toggle whose `aria-label` is **"Toggle
   account email visibility"** with the tooltips **"Click to reveal email"** /
   **"Click to hide email"**. A reset credit opens the confirmation **"Use a
   reset credit?"** with Cancel / **"Use credit"**, the button reading
   **"Using…"** while it runs, and the outcomes **"Reset applied. Your windows
   have cleared."**, **"Nothing to reset right now."**, **"No reset credit
   left."**, **"That credit was already redeemed."** A ChatGPT link block adds
   **"View usage in ChatGPT with your connected account."** and a **"Manage
   usage"** button.
4. **First load** — `UsageSkeleton` (below).
5. **Diagnostics denied** — a centred column, py 48, `text-sm
   --muted-foreground`, one paragraph per selected environment: the error
   alone, or `<label>: <error>` when several are selected.
6. **Loaded** — `UsageOverview`.

## UsageOverview

`aria-busy` while any provider is still scanning. A column with 24px gaps.

Source messages, if any, print first as `text-sm --muted-foreground`
paragraphs.

**Headline and providers** — a grid that becomes `[288px 1fr]` at `lg`, 24px
gaps.

Left column, 20px gaps:

- the total: `text-4xl` (36/40) `font-semibold --foreground`, tabular, the
  formatted USD cost or token count, then a `text-xs --muted-foreground` line
  with `<n> session(s)` and, in the cost metric, ` · API estimate`. When some
  records are unpriced, a hover popover (`aria-label` **"Unpriced usage
  details"**, 12px `Info`) reads "API estimate excludes `<n>%` unpriced
  records."
- when ChatGPT sharing applies, a `justify-between text-xs
  --muted-foreground` row: **"ChatGPT shared usage"** and an `xs` ChatGPT
  usage button.
- one block per provider, ranked by the active metric: a `dl` with
  `items-baseline justify-between`, gap 16. The `dt` carries an 8px colour dot
  in the provider's colour, a 16px provider mark, the label truncated, and the
  session count in `text-[11px] --muted-foreground` tabular; the `dd` is the
  provider's cost or tokens in `text-sm font-medium`, or `-` while its first
  read is outstanding. Underneath, `text-xs --muted-foreground`:
  `<share>% of cost · <n> tokens` in the cost metric, `<share>% of tokens ·
  <cost>` in the token metric. A provider still loading fades to 40% opacity
  after a 150ms delay; one with no data yet keeps its lines invisible rather
  than blank.

Right column, 12px gaps: an `h2` in `text-sm font-medium` reading **"Hourly
processed tokens"**, **"Hourly cost"**, **"Daily processed tokens"** or
**"Daily cost"**, then `UsageProviderChart` for the shown resolution, window,
time zone and 12/24-hour preference.

**Totals** — an `h2` **"Totals"** over a `dl` grid, 2 columns (5 at `md`),
gap-x 24, gap-y 16, py 4. Each metric is a label in `text-xs
--muted-foreground` over a value in `text-base font-medium` tabular:
**"Processed tokens"**, **"Cached input"**, **"Uncached input"**,
**"Output"**, **"Cache savings"**.

**Share bars** — only when some tokens were processed; a grid that becomes two
columns at `lg`, gap-x 48, gap-y 32. In the token metric one bar, **"Tokens by
type"**; in the cost metric **"Cost by type"** and, when any fast or ultrafast
spend exists, **"Cost by speed"** with the speed premium as its aside.

`UsageShareBar`: an `h3` in `text-sm font-medium` with the aside on the right,
then an 8px-tall `aria-hidden` bar of segments with 2px gaps (each segment
`rounded-xs`, min-w 4, the first and last rounded off at their outer end, each
flexed by its value) whose pointer tooltip is `<label> · <value> ·
<percent>`, then a legend `ul` labelled by the heading: wrapping items with an
8px swatch, the label in `--muted-foreground`, the value in `--foreground`
tabular, and the percentage for screen readers only.

**Breakdown** — a `justify-between` row with the `h2` **"Breakdown"** and a
`segmented` ToggleGroup, `aria-label` **"Usage breakdown"**, holding
**"Model"** and **"Hour"**/**"Day"** (the latter follows the window's
resolution). Then one of two tables.

*By model* — `w-full text-sm`, a 1px `--border` bottom-bordered header row in
`text-xs --muted-foreground`, right-aligned: `#` (left), **"Model"** (left,
full width), **"Cost"**, **"Share"** (hidden below `sm`), **"Tokens"**. Rows
are 1px `--border/50` bordered, right-aligned, nowrap, tabular,
`--muted-foreground`, hover and focus-within `--muted/50`. Each row: the rank,
then a button that fills the row (`after:absolute inset-0`) carrying the 14px
provider mark and the model id in `--foreground`, with a 2px bar underneath
capped at 192px wide, filled to `max(8px, value/peak)` in the provider's
colour; then the cost, **"Unpriced"** in `--muted-foreground` when the model
has no price; then the share, blank when unknown; then the tokens. An empty
window spans all five columns with **"No activity in this window."**, py 24,
centred.

*By time* — a horizontally scrolling `role="region"` with `aria-label`
**"Usage breakdown by time"** and `tabIndex 0` (a 2px inset `--ring` focus
ring). The table's first column takes 2/5 of the width. Header, left-aligned
`text-xs --muted-foreground`: **"Hour"**/**"Day"**, then one right-aligned
column per active provider with its label, then **"Total"** and **"Tokens"**.
Each row is a period: the hour or short day label, each provider's cost, the
total cost in `--foreground`, and the tokens. Empty reads **"No activity in
this window."** across every column.

## UsageSkeleton

Mirrors the loaded layout so nothing jumps: the `[288px 1fr]` grid with a 40x144
and a 16x128 bar for the headline, one row per provider in `PROVIDER_ORDER` (an
8px pill, a 16px pill, a 14x80 bar, a 14x56 bar, then a 16x144 bar), and a
20x96 bar over a 224px-tall chart block inset 64px from the left with a 16px
caption bar. Then the real **"Totals"** heading over five labelled 24x64 bars,
a share-bar block (20x112, an 8px bar, 16x288), and the real **"Breakdown"**
heading with a 28x112 `card` skeleton where the toggle group sits and a
176px-tall table block.

## Interactions and keyboard

A capturing `keydown` listener on the window resolves usage commands. It is
inert while a modifier-free key lands in an input, textarea, select,
contenteditable or any dialog, modal or popup that is not the route modal
itself, and while the command palette or the model picker is open; repeats and
IME composition are ignored.

| command | effect |
| --- | --- |
| `usage.open` | closes the modal (the same shortcut toggles it) |
| `usage.cost`, `usage.tokens`, `usage.limits` | picks that metric |
| `usage.period.day`, `.week`, `.month`, `.quarter` | picks that period, ignored in Limits |

A model row opens `UsageModelDialog`: the title is the model id, the
description is its provider's label plus ` · <share>% of cost` outside the
unpriced case, a stat grid of **"Cost"** (or **"Unpriced"**), **"Tokens"**,
**"Per 1M tokens"** and **"Cache hit"**, the same share bars scoped to that
model, and a **"Set price"** action that closes it and opens
`UsagePriceOverrides` for that model. "Model prices" in the environment menu
opens the same dialog with no model preselected.

The metric and the period are saved to device preferences on every change, as
is the hidden-provider set. Refresh re-reads the window (or the limits) and
guards against overlapping refreshes with a ref.

## Data

| RPC tag | direction | fields |
| --- | --- | --- |
| usage summary per environment (the diagnostics usage read) | read | per provider `costUsd`, `totalTokens`, `sessions`, `costShare`, `tokenShare`; `daily[]` and `hourly[]` buckets; `models[]` with `provider`, `model`, `costUsd`, `totalTokens`, `costShare`; `categoryCost`, `speedCost` (`fast`, `ultrafast`, `premium`), `cachedInputTokens`, `uncachedInputTokens`, `outputTokens`, `costQuality` (`unpricedShare`, `cacheSavingsUsd`), `contractVersion`, `transcriptSources` |
| usage access prompts | read / write | which agents may be read system-wide; the write raises "Could not save usage access" on failure |
| usage limits (`usageLimitSources` on each environment's server config, plus the pooled limits read) | read | per source and account: `driver`, `label`, `displayName`, `email`, windows with `remaining`, `resetsAt`, pace and reset credits |
| reset-credit redemption | write | one account's window reset |
| model price overrides | read / write | per-model price per environment |
| `primaryServerKeybindingsAtom` | read | the shortcut labels in each toggle's `title` |
| environment presentations | read | labels, connection state and provider lists for both filters |

Reads are merged across the selected environments, with transcript directories
shared between environments counted once; a contract version the client does
not understand is reported per environment instead of being merged.

## Checklist

1. The page is a full-screen route modal with an X in its header, not a
   workspace page.
2. The breadcrumb is `Usage / <environments> / <providers>`, the last two being
   menus.
3. The period toggles disappear in the Limits metric and the metric toggles
   stay put.
4. Below a wide window both toggle groups become compact ghost selects.
5. The headline figure is 36px semibold with the session count under it.
6. A still-scanning provider's figures fade to 40% rather than disappearing.
7. Totals is a five-column grid at `md`, two columns below it.
8. Share bars are 8px tall with a wrapping legend carrying every figure.
9. The model table's rows carry a 2px provider-coloured bar under the model id
   and open a dialog when pressed.
10. An unpriced model reads "Unpriced" in the Cost column and leaves Share
    blank.
11. The time breakdown scrolls sideways and is reachable by keyboard as one
    region.
12. The skeleton holds the real "Totals" and "Breakdown" headings so the layout
    does not jump.
