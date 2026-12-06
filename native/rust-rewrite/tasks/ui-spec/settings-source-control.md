# settings-source-control

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).
The first section on the page is the shared one specified in
[settings-project-defaults-section.md](settings-project-defaults-section.md).

## Original files read

- `apps/web/src/routes/_chat.settings.source-control.tsx` (7) →
  `SourceControlSettingsPanel`
- `apps/web/src/components/settings/SourceControlSettings.tsx` (658)
- `apps/web/src/components/settings/SourceControlWritingSettings.tsx` (648)
- `apps/web/src/components/settings/ProjectDefaultsSettings.tsx`
  (`category="source-control"`), `AdvancedSettings.tsx`,
  `IssueTrackerSettings.tsx`, `SourceControlHostSettings.tsx`,
  `SourceControlTokenSettings.tsx`, `SourceControlAccountSettings.tsx`,
  `SourceControlAppSignInSettings.tsx`, `RedactedSensitiveText.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (11 rows)

Route path: `/settings/source-control`. Nav label "Source control".

## Layout

```
SettingsPageContainer                                (max-w 896, gap 32)
├ ProjectDefaultsSettings category="source-control"   → see the shared spec
│    rows: automatic-pull, remove-agent-credits-on-merge,
│          pull-request-merge-method
├ "Server environment" | "Version Control[ · <env>]" + "Source control providers"
│    (one of: not-connected note / two skeletons / the discovery lists /
│     the empty state)
├ IssueTrackerSettings            (anchor #issue-trackers, per environment)
└ SourceControlWritingSettingsSection
     id="source-control-text-generation", title "Commits & pull requests"
```

With several connected environments and no single environment in scope, the
section titles gain the suffix `" · <environment label>"` (the aggregate case).
The suffix goes on the Version Control section; the providers section gets it
only when there is no Version Control section above it — the scan button and the
`#source-control` anchor move the same way, always onto the first of the two
sections that renders.

### Discovery rows (`DiscoveryItemRow`)

One per detected tool. The row is a plain block, not a `SettingsRow`:
first/last rows round the section's 12px corners (`rounded-t-xl` /
`rounded-b-xl`), hover tint `--muted/20`, 12px horizontal padding (16px from
640px up) and 12px vertical. A "coming soon" VCS renders at 80% opacity.

Body: a column with 12px gaps that becomes a space-between row from 640px up.

**Left block** (4px vertical rhythm):
- **Mark** — a 20px square holding the tool's 18px icon (`--foreground/80`) with
  an 8px status dot pinned 2px outside its top-left corner, ringed 2px in
  `--background`. Without an icon the mark is just the 8px dot. Dot colour:
  `--warning` when the item is not available or not ready, otherwise
  `--success`.
- **Label** — 14px medium `--foreground`, truncated.
- **Version** — 12px monospace `--muted-foreground`, when known.
- **Badges** (`sm`) — `warning` **"Coming Soon"** for a not-ready VCS, and the
  auth badge: **"Not authenticated"** (secondary variant); "Authenticated" and
  "Status unknown" carry no badge.
- **Summary** — 12px, normal leading, `--muted-foreground/80`, wrapping, 4px
  between inline parts. One of:

| condition | text |
| --- | --- |
| VCS not ready | `Support for <label> is coming soon.` |
| status ≠ available | `Not available on this server: <install hint>` |
| authenticated, account known | `Authenticated as <masked account>` (+ ` · <detail>`) |
| authenticated, no account | `Authenticated` (+ ` · <detail>`) |
| unauthenticated, no executable | `Available. <install hint>` |
| unauthenticated but some host authenticated | the auth detail, else `Every <label> host is turned off.` |
| unauthenticated | `<label> is not authenticated on this server. Sign in or configure credentials using the <code>executable</code> tool on the server host to enable change request features.` — the executable is inline code: `--muted` background, 4px horizontal / 1px vertical padding, 11px text, rounded |
| other | `Could not verify <label>. <detail or install hint>` |
| no auth object | `Available` |

  A masked account is a `RedactedSensitiveText` with `aria-label` "Toggle source
  control account visibility" and tooltips "Click to reveal account" / "Click to
  hide account".

**Right block** — 8px gap, full width stacked and auto-width end-aligned from
640px up:
- a 24px `icon-xs ghost-muted` chevron button when the row has a details panel,
  `aria-label` `Toggle <label> details`, the 14px `ChevronDownIcon` rotating
  180° when open;
- a `Switch`. For a provider it decides whether project pickers offer the tool
  (`aria-label` `Offer <label> when adding or publishing a project`, wrapped in a
  tooltip); for a VCS it only reports state (`aria-label` `<label>
  availability`).

**Details panel** — a collapsible below the row, 12px horizontal padding (16px
from 640px up), 4px top and 16px bottom. It holds the host's settings: for a host
with credentials, a 24px-gap grid of app sign-in, then a divider row reading
**"Or use your own credentials"** (11px `--muted-foreground`, a 1px `--border`
rule on each side, 12px gaps), then the token settings, then — only when the item
is available — the account settings. Hosts without credentials get
`SourceControlHostSettings` instead. Jumping here from settings search expands
the row automatically (the search target id is
`sourceControlHostSettingsSearchId(kind)`).

### Scan button

Section `headerAction`: a 24px `icon-xs ghost-muted` button with the spinning
refresh icon, `aria-label` "Rescan server environment", tooltip **"Rescan Git and
hosting integrations"**, disabled while a scan runs.

### Skeleton (initial scan)

Two sections, "Version Control[ · env]" (with the scan button) and "Source
control providers", each with a fixed number of placeholder rows laid out like a
real row: an 18px square plus a pill dot in a 20px mark, a 16×112 pill for the
label, a 20×56 pill for a badge, a 12px full-width pill (max 320px) for the
summary, and on the right a 28px square plus a 20×36 pill.

### Empty state

One section, anchor `#source-control`, title "Server environment", holding the
shared `Empty` block: the pull-request glyph as the icon media, title **"Nothing
detected yet"** (or **"Could not scan the server environment"** on error),
description = the error, else "Install Git on the server, add optional hosting
integrations or credentials your workspace needs, then rescan.", and an
`sm outline` **"Scan"** button with the refresh icon, disabled while pending.

### Not connected

One section, anchor `#source-control`, title "Server environment", body a 14px
`--muted-foreground` paragraph with 16px/12px padding: "Connect an environment to
inspect its version control tools and hosting integrations."

## Commits & pull requests section

Section id `source-control-text-generation`, title **"Commits & pull
requests"**.

### Commit and pull request writing — `source-control-writing-style`
Server-scoped. Control: a small `Select`, full width stacked / 224px
(`sm:w-56`) from 640px, `aria-label` "Commit and pull request writing", popup
end-aligned, items without indicators. The row description is the chosen mode's
sentence:

| mode | label | description |
| --- | --- | --- |
| `repo_conventions` | Repository conventions | Commit messages and pull request titles and descriptions match each project's history. |
| `conventional_commits` | Conventional Commits | Conventional Commit prefixes, with short pull request titles and descriptions. |
| `custom` | Custom instructions | Your instructions shape commit messages and pull request titles and descriptions. |

Reset button `aria-label` "Reset commit and pull request writing to default",
shown while the style differs from the defaults.

Below the row:
- **mode `custom`** — a 12px-top, 14px-bottom block capped at 672px
  (`max-w-2xl`) with a 4-row `Textarea`, `aria-label` "Custom commit and pull
  request instructions", placeholder "Keep commit subjects under 60 characters.
  Keep pull request descriptions short and plain.", committed on blur.
- **mixed targets** — the same block with 8px rhythm: either an `sm outline`
  button **"Write custom instructions for all"**, or, once pressed, the textarea
  (`aria-label` "Custom commit and pull request instructions for all selected
  environments", placeholder "Write the instructions each selected environment
  should use.") above an `sm outline` **"Apply instructions to all"** button,
  disabled until something is typed. Applying also switches the mode to
  `custom`.
- The select trigger reads **"Mixed"** across mixed modes.

### Review guides (beta) — `review-guides`
Server-scoped `Switch`, `aria-label` "Review guides". Description: "Add a Guide
tab to pull requests. An agent explains the changes and points out decisions that
need review." While on, two more rows follow, both anchored `#review-guides`:

- **Review guide model** — a `ProviderModelPicker` behind an enabling switch
  (`aria-label` "Use a separate review guide model"); the picker's trigger
  carries `aria-label` "Review guide model" and reads "Mixed" across mixed
  targets. Description: "Must be a coding agent: it reads the pull request over
  many steps. Off uses the writer model, or Codex or Claude if that model is a
  text generator." A rejected write raises the toast "Review guide model not
  saved".
- **Review guide instructions** — description "Your preferences for review
  guides: what to show first, dwell on, or skip. The guide's format and coverage
  stay the same." Below it, a 672px-capped block (12px top, 14px bottom) with a
  4-row `Textarea`, `aria-label` "Review guide instructions", committed on blur,
  placeholder "Show service interfaces before implementations. Skip test files
  unless they change behavior. Keep summaries to two sentences." — or, across
  mixed targets, "Mixed. Enter instructions to apply to all selected targets."
  Reset `aria-label` "Reset review guide instructions to default".

### Advanced (collapsed)

The last two rows sit inside `AdvancedSettings`, which hides them behind the
shared "Advanced" disclosure (see settings.md) and auto-opens when search targets
either id:

- **Follow pull request templates** — `follow-change-request-templates`,
  server-scoped switch, `aria-label` "Follow pull request templates",
  description "Use the repository's pull request template when it has one.",
  reset `aria-label` "Reset pull request templates to default".
- **Source control writer model** — `source-control-writer-model`, a
  `ProviderModelPicker` behind a switch (`aria-label` "Use a separate source
  control writer model"), trigger `aria-label` "Source control writer model",
  "Mixed" across mixed targets, description "Model for commit messages, pull
  request text, and branch or bookmark names. When disabled, use the text
  generation model configured for this environment." Failed writes toast
  "Source control writer model not saved" / "Writer model not saved".

## States

not connected · initial scan (skeletons) · nothing detected · scan error ·
populated (VCS section, providers section, or only one of them) · a row expanded
with host credentials · aggregate scope (title suffix) · mixed targets ("Mixed"
in every picker and select) · review guides off/on · advanced collapsed/expanded
· a provider switch disabled by permissions.

## Data

- `sourceControlEnvironment.discovery({ environmentId, input: {} })` through
  `useEnvironmentQuery`, re-run by the scan button and by `useLiveRefresh` on
  window focus (no interval — discovery runs every hosting CLI, so it is not
  polled). Result fields: `versionControlSystems[]` and
  `sourceControlProviders[]`, each item with `kind`, `label`, `status`,
  `version`, `installHint`, `executable`, `appSignIn`, and for providers `auth`
  (`status`, `account`, `detail`, `accounts[]`).
- `serverEnvironment.updateSettings` writes
  `settings.offeredSourceControlProviders`; its `permissionAtom(environmentId)`
  decides whether the provider switches are enabled.
- Scoped settings written: `sourceControlWritingStyle` (`mode`,
  `customInstructions`, `followChangeRequestTemplates`),
  `reviewGuidesEnabled`, `reviewGuideModelSelection`, `reviewGuideInstructions`,
  `sourceControlWriterModelSelection`. Project-default rows write the keys named
  in the shared project-defaults spec.
- Model options come from `providerInstanceEntriesFor`,
  `useEnvironmentProviders`, `getTextGenerationModelOptionsByInstance` and
  `resolveAppModelSelectionState`.

## Checklist

1. Project-defaults section first, then the discovery sections, then issue
   trackers, then "Commits & pull requests".
2. Discovery rows are flush blocks with a hover tint, not bordered cards.
3. Each row's mark is an 18px tool icon with an 8px status dot overlapping its
   top-left, ringed in the page background.
4. The dot is amber when unavailable and green when available.
5. "Coming Soon" shows as a small warning badge and dims the row to 80%.
6. The summary sentence matches the item's auth state exactly, with the
   executable rendered as inline code in the unauthenticated case.
7. An account in the summary is masked until clicked.
8. The scan button is a 24px ghost icon in the first section's header, tooltip
   "Rescan Git and hosting integrations".
9. Initial load shows two skeleton sections with the same row rhythm.
10. Nothing detected shows the pull-request glyph, "Nothing detected yet" and a
    "Scan" button.
11. With several environments and no single one in scope, the first section's
    title ends ` · <environment>`.
12. The writing-style row's description changes with the selected mode, and
    `custom` reveals a 4-row textarea capped at 672px.
13. Review guides off hides both of its sub-rows.
14. The last two rows are hidden under the Advanced disclosure.
