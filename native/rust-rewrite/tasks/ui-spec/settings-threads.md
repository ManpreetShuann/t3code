# settings-threads

Shell and row geometry: [settings.md](settings.md). The "New threads" section is
specified in [settings-project-defaults-section.md](settings-project-defaults-section.md).
Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.threads.tsx` → `ThreadsSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 1834–2344
  (`CompactIdleThreadsRow`, `ScopedCompactIdleThreadsRow`,
  `ThreadsSettingsPanel`) and 813–859 (`AutoSettleDaysInput`)
- `apps/web/src/components/settings/ProjectDefaultsSettings.tsx` (shared section)
- `apps/web/src/components/settings/SnoozePresetsSettings.tsx` (504)
- `apps/web/src/components/settings/ThreadTitleInstructionsSettings.tsx` (63)
- `apps/web/src/components/settings/ScopedSwitch.tsx`, `AdvancedSettings.tsx`
- `apps/web/src/components/settings/settingsSearch.ts`

Route path: `/settings/threads`. Scoped page: the scope sentence is shown and the
scope gates apply. 17 registry rows, several of them conditional.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="new-projects"   "New projects"
│   ├ SettingsRow "Add project starts in"   #add-project-starts-in   (environment scope)
│   └ SettingsRow "Clone into host folders" #ghq-clone-layout        (environment scope)
├ ProjectDefaultsSettings category="general"  →  section "New threads"
│       Model, Fallback model, Permissions (see the shared spec)
├ SettingsSection id="snooze"         "Snooze"        (hidden in project/checkout scope)
│   └ SettingsRow "Snooze options"          #snooze-options
├ SettingsSection id="usage-limits"   "Usage limits"
│   ├ SettingsRow "Resume after usage limits"  #auto-resume-limited-threads
│   └ SettingsRow "Snooze until limits reset"  #snooze-limited-threads
├ SettingsSection id="auto-settle"    "Auto-settle"   (only with a connected environment)
│   ├ SettingsRow "Auto-settle merged threads"    #auto-settle-merged-threads
│   ├ SettingsRow "Auto-settle inactive threads"  #auto-settle-inactive-threads
│   ├ SettingsRow "Days of inactivity before auto-settle"  (only while inactive settle is on)
│   └ SettingsRow "Keep threads with a PR"        (only while on and the capability exists)
└ SettingsSection id="text-generation" "Text generation"
    ├ SettingsRow "Text generation model"   #text-generation-model
    └ AdvancedSettings  "Advanced"
        ├ SettingsRow "Thread title instructions" #thread-title-instructions
        └ SettingsRow "Response streaming"        #response-streaming
```

`CompactIdleThreadsRow` ("Compact idle threads") is defined in this file but
rendered by the **Providers** panel, not here; its registry entry points at
`/settings/threads`, so a search hit for it lands on this page. Port it with the
Providers screen and keep the anchor reachable. Its control is a Select
`size="sm"`, width 100%/224px (`sm:w-56`), `aria-label` "Compact idle threads",
options "When you return" (`onReturn`), "Before the cache expires (beta)"
(`beforeCacheExpires`), "Never" (`off`; **disabled** when a target's server is
too old to store it), trigger "Mixed" when targets differ, description: "When to
compact an idle Claude thread over 200,000 tokens: after you return, just before
its prompt cache expires, or never. Each Claude provider can override this."

## Rows

**Add project starts in** — `serverScoped`. A `DraftInput` (commit-on-blur text
field) `size="sm"`, width 100% / 288px (`sm:w-72`), `aria-label` "Add project
base directory", spellcheck off, placeholder `~/` (or "Mixed" when the targets
differ, with the field left empty). Pasted paths are normalised
(`resolvePastedPath`). Description: `Leave empty to use "~/" when the Add Project
browser opens.`

**Clone into host folders** — `ScopedSwitch`, `aria-label` "Clone into host
folders". Description: "Clones go to github.com/owner/repo under the folder
above, like ghq."

**Snooze options** — `serverScoped`, setting key `snoozePresets`. The row's
control area is empty; the editor is the row's **children** block (padding-top
12, bottom 8, 6px gaps), so the row renders in its `pt-3 pb-1` form.
Description: "Choices in every snooze menu, listed soonest first. Weekdays mean
the next one after today."

Each preset is a wrapping flex row, 8px gaps, `role="group"` with `aria-label`
"Snooze option `<n>`":

- a "When" Select, `size="sm"`, width 128px (`w-32`), `aria-label` "When", with
  options "In" (a duration), "Today", "Tomorrow", then the seven weekday names
  rendered from the UI locale, capitalised.
- for "In": a number field with `aria-label` "Amount" plus stepper buttons
  (`aria-label`s "Decrease" and "Increase") and a unit Select (`aria-label`
  "Unit") offering "minutes", "hours", "days" — pluralised against the current
  amount ("1 minute" / "2 minutes"). Typing stays local until blur, `Enter`, or
  a step; the chosen unit does not flip when 59 becomes 60.
- for a day: the word "at" (12px `--muted-foreground`) then a native `time`
  input, `size="sm"`, width 128px, `aria-label` "Time".
- a right-aligned preview (12px `--muted-foreground`, `ml-auto`): either the menu
  label in `--foreground` with the resolved time after an 8px gap in
  tabular numerals, or one of "Passed for today", "Duplicate of an option
  above", "Same time as an option above".
- a remove button, `icon-sm ghost-muted`, `X` icon, `aria-label` "Remove snooze
  option `<n>`".

Under the list: one 12px `--muted-foreground` line, either "Menus offer only
Custom…" or "Menu now: `<labels joined by " · ">`". Then a `compact
ghost-muted` button with a `Plus` icon and the label **"Add option"**; at the
cap it becomes `aria-disabled` (not `disabled`, to keep focus) and the text "Up
to `<MAX_SNOOZE_PRESETS>` options" appears 8px after it.

The list re-sorts itself (soonest first) when focus leaves it, not on every
keystroke; focus moving into a select popup does not count as leaving.

**Resume after usage limits** — `ScopedSwitch`, `aria-label` "Resume after usage
limits". Description: "Automatically resume threads when their usage limits
reset. You can cancel auto-resume in each thread."

**Snooze until limits reset** — `ScopedSwitch`, `aria-label` "Snooze until limits
reset". Description: "Snooze threads until their usage limits reset. Enable
auto-resume to continue the agent after the reset."

**Auto-settle merged threads** — `ScopedSwitch`, `aria-label` "Auto-settle merged
threads". Description: "Settle a thread when its pull request merges. Closed pull
requests still settle automatically."

**Auto-settle inactive threads** — `ScopedSwitch`, `aria-label` "Auto-settle
inactive threads", checked when the day count is non-null. Turning it on writes
the default day count; turning it off writes null. Description: "Sidebar threads
with no activity for this long settle automatically."

**Days of inactivity before auto-settle** — appears only while the previous row
is on. A number `Input size="sm"`, width 100% / 96px (`sm:w-24`), min/max from
the contract, `aria-label` "Days of inactivity before auto-settle". Commits on
blur or `Enter`; `Escape` reverts the draft and is swallowed so the settings
modal does not close. A rejected write restores the previous value.
Description: "Any new activity un-settles a thread automatically."

**Keep threads with a PR** — appears only while inactive settle is on **and**
every connected target reports the `threadAutoSettlementScope` capability.
`ScopedSwitch`, `aria-label` "Keep threads with a PR". Description: "Inactivity
does not settle threads with a pull request. Merge and close still do."

**Text generation model** — `serverScoped`. Control, in order of precedence:

1. nothing connected → 14px `--muted-foreground` text "Connect an environment to
   choose its text generation model."
2. no usable provider → "No text generation providers available."
3. otherwise a right-aligned wrapping row (6px gaps) with a
   `ProviderModelPicker` and, when an instance is resolved, a `TraitsPicker`,
   both styled `SETTINGS_PICKER_TRIGGER_CLASSNAME`. Trigger label "Mixed" when
   targets differ.

Description: "For thread titles and other generated text. Source control has its
own setting. Text generators from Providers also appear here." Choosing a model
the target cannot use raises an error toast titled **"Text generation model not
saved"** with the reason as its body, and nothing is written. The picker can
jump to `/settings/providers?environmentId=…&instanceId=…`.

**Thread title instructions** (Advanced) — a textarea-style field,
`aria-label` "Thread title instructions", placeholder "Keep titles to a few
words. Lead with the main subject." (or, when targets differ, "Mixed. Enter
instructions to apply to all selected targets."). Description: "Appended to the
prompt for new and regenerated thread titles." Reset `aria-label` "Reset thread
title instructions to default".

**Response streaming** (Advanced) — Select `size="sm"`, width 100% / 224px
(`sm:w-56`), `aria-label` "Response streaming". Options "Wait for the full
response" (`turn`) and "Show finished paragraphs" (`paragraph`); trigger reads
"Mixed" when targets differ. The description is the chosen option's own text:
`turn` → "Text appears once the agent finishes its turn.", `paragraph` → "Each
paragraph or code block appears as soon as it is complete."; when targets differ
it becomes "The selected targets use different streaming modes."

## States

- **Scope gates** (settings.md): unavailable scope message; "Reconnect `<label>`
  to change its settings."; the search-target notices.
- **No connected environment:** the whole Auto-settle section is absent, and the
  text-generation control is the "Connect an environment…" sentence.
- **Project or checkout scope:** the Snooze section is absent; the fallback-model
  row is absent (environment-only); device-saved rows become read-only with
  "Saved on this device. Select All projects to change it."
- **Mixed targets:** every control shows "Mixed" (placeholder, trigger label or
  select value) and the inheritance marker reads "Mixed across selected
  environments".
- **Managed by policy / no write permission:** controls inert at 50% with the
  tooltips listed in settings.md.
- **Loading:** no skeleton; rows render from the last known settings snapshot.
- **Error:** writes surface as toasts, not inline errors (model-not-saved
  titles above); the days field reverts on a failed write.

## Interactions and keyboard

- Switches and selects write immediately; text and number fields commit on blur
  or `Enter` and revert on `Escape` (swallowed so the modal stays open).
- The snooze list sorts on focus-out; `Add option` appends the next unused
  candidate; the per-row `X` removes one.
- The Advanced fold opens itself when a search jumps to one of its two rows.
- `#auto-settle-inactive-threads` is the anchor for three rows (the toggle, the
  day count and "Keep threads with a PR").

## Data

All server settings, written per target through `useUpdateScopedSettings`:
`addProjectBaseDirectory`, `ghqCloneLayout`, `snoozePresets`,
`autoResumeLimitedThreads`, `snoozeLimitedThreads`, `sidebarAutoSettleOnMerge`,
`sidebarAutoSettleAfterDays` (null = off), `sidebarAutoSettleKeepPullRequests`,
`textGenerationModelSelection`, `threadTitleInstructions`,
`responseStreamingMode`, `idleCompaction` (the Providers-rendered row), plus the
shared section's `defaultModelSelection`, `fallbackModelSelection`,
`defaultRuntimeMode`.

Reads beyond settings: the environment's provider list
(`useEnvironmentProviders`, for the two model pickers) and
`serverConfig.environment.capabilities.threadAutoSettlementScope`. No page-level
RPC tag of its own.

## Checklist

1. Section order: New projects, New threads, Snooze, Usage limits, Auto-settle,
   Text generation. Snooze disappears in a project scope; Auto-settle disappears
   with nothing connected.
2. Scope sentence is present at the top of the page.
3. "Add project starts in" is a 288px text field with the `~/` placeholder.
4. Snooze editor renders inside the row, not in the control column, and its rows
   wrap: When (128px) + amount/unit or "at" + time (128px) + preview + X.
5. Unit labels pluralise with the amount.
6. "Menu now: …" line joins labels with " · "; the empty case reads "Menus offer
   only Custom…".
7. "Add option" is a compact ghost button with a plus icon; at the cap it looks
   disabled and the "Up to N options" hint shows.
8. Days field (96px) appears only while inactive auto-settle is on, and "Keep
   threads with a PR" only with the capability.
9. Text generation shows picker + traits picker, or one of the two fallback
   sentences.
10. Advanced fold holds exactly two rows and opens on a search jump.
11. Response-streaming description changes with the selected option.
12. Every row here except the two "New projects" ones shows an inheritance
    marker, and markers for default/environment values stay hidden until hover.
13. "Mixed" appears in triggers, not as an extra option in the list.
