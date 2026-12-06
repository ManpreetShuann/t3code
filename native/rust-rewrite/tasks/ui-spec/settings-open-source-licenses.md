# settings-open-source-licenses

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.open-source-licenses.tsx` (7) →
  `OpenSourceLicensesPanel`
- `apps/web/src/components/settings/OpenSourceLicenses.tsx` (318)
- `apps/web/src/components/settings/openSourceLicenses.logic.ts`
  (`decodeThirdPartyLicenseManifest`, `filterThirdPartyLicenseEntries`,
  `formatLicenseBundles`, `thirdPartyLicenseEntryKey`)

Route path: `/settings/open-source-licenses`. Reached from the About page's
"Open-source licenses" row, not from the nav list; it carries no registry rows
(so settings search does not surface individual notices).

## Layout

```
SettingsPageContainer
└ SettingsSection title "Third-party notices"
  headerAction = LicenseHeaderAction  (count + search)
  body, one of
  ├ loading  : "Loading open-source notices…"
  ├ error    : LicenseManifestError
  ├ no match : "No licenses match that search."
  └ list     : one LicenseNoticeRow per entry, inside a text-base/sm wrapper
```

The list wrapper is `text-base sm:text-sm` — 16px on narrow windows, 14px from
640px up — so the whole list scales down on desktop.

### Header action

Two shapes:

**Collapsed (search closed):** a 6px-gap row holding the count, then an icon
button (`SearchIcon` 12px) with `aria-label` "Search open-source licenses" and
the tooltip **"Search licenses"**.

**Expanded:** an 8px-gap row: the count, hidden below 640px (`hidden sm:block`),
then an `InputGroup` 144px wide, 176px from 640px up (`w-36 sm:w-44`), with a
12px leading search icon, `aria-label` "Search open-source licenses" and
placeholder **"Search licenses"**. Escape in the field closes the search and
returns focus to the enclosing modal (`[data-app-modal]`), rather than closing
the settings dialog.

**The count** (`LicenseCount`) is 12px, `--muted-foreground`, non-wrapping, with
tabular figures:
- unfiltered: `<total> notices` (the plural's `one` and `other` forms are
  identical in English)
- filtered: `<filtered> of <total>`

### A notice row

Each entry is a `Collapsible` wrapping an `<article>`:

- **Trigger row:** `min-h-10` (40px), 36px from 640px up (`sm:min-h-9`), hover
  background `--muted/35`. Inside, the trigger fills the row: 10px gap
  (`gap-2.5`), 12px horizontal padding (16px from 640px).
  - `ChevronRightIcon` 14px, `--muted-foreground`, rotating 90° over 200ms when
    the panel opens.
  - The package **name**, medium weight, `--foreground`, truncated; beside it, in
    a baseline-aligned 8px-gap flex, the **version** as 12px monospace
    `--muted-foreground`.
  - At the end of the trigger, the licence bundle summary
    (`formatLicenseBundles`): 12px `--muted-foreground`, truncated, capped at 42%
    of the row width.
  - After the trigger, outside it, an optional icon button linking to the
    project source: `ExternalLinkIcon` 12px, `aria-label` `View project source
    for <name>`, `title` **"Project source"**, 12px end margin (16px from
    640px up).
- **Panel:** the notice text, mounted only while open. 36px horizontal padding
  (40px from 640px up), 4px top and 16px bottom padding; the text is a `<pre>`,
  monospace 12px with 20px line height (`text-xs/5`), `--foreground` at 80%,
  wrapped (`whitespace-pre-wrap break-words`) and capped at 76 characters wide
  (`max-w-[76ch]`).

### Error state

`LicenseManifestError`: a column with 12px gaps, 12px horizontal padding (16px
from 640px up) and 20px vertical padding.
- Heading, 14px medium `--foreground`: **"Open-source notices are unavailable"**
- Paragraph, 12px normal leading, `--muted-foreground` at 80%, capped at 70
  characters: the failure message, one of
  - "The license manifest could not load."
  - "The license manifest took too long to load."
- An `xs outline` button **"Try again"** that re-runs the load.

### Other bodies

- **Loading:** a paragraph, 14px with 24px line height, `--muted-foreground`,
  12px horizontal padding (16px from 640px) and 20px vertical — "Loading
  open-source notices…" (note the single-character ellipsis).
- **No match:** centred paragraph, same type, 32px vertical padding — "No
  licenses match that search."

## States

loading · error (two messages, with Try again) · populated · filtered ·
no-match · a row collapsed vs expanded · search collapsed vs expanded. The count
switches wording between unfiltered and filtered.

## Data

The manifest is fetched as a static asset and decoded by
`decodeThirdPartyLicenseManifest`; failures become a `LicenseManifestLoadError`
with the two messages above (the timeout message comes from the load's own
deadline). Entries are filtered client-side by
`filterThirdPartyLicenseEntries(entries, query)` and keyed by
`thirdPartyLicenseEntryKey`. Fields read per entry: `name`, `version`,
`noticeText`, the licence bundle list, and the project source URL. No settings
keys and no RPC tags.

## Checklist

1. One section titled "Third-party notices".
2. The header shows `<n> notices`, with tabular figures, and a search icon
   button whose tooltip reads "Search licenses".
3. Opening search swaps in a ~176px input with a leading magnifier and the
   placeholder "Search licenses"; the count hides on narrow windows.
4. Escape in the search field closes search without closing the settings modal.
5. Each row is a 36px (40px narrow) line: chevron, bold name, monospace version,
   then the licence summary truncated at 42% width.
6. The chevron rotates 90° when a row opens.
7. The expanded notice is monospace 12px/20px, wrapped, no wider than 76
   characters, indented to about 40px.
8. A row with a project URL shows a trailing external-link icon button titled
   "Project source".
9. Filtering changes the count to `<filtered> of <total>`; no result shows the
   centred "No licenses match that search."
10. The load failure shows the heading "Open-source notices are unavailable",
    one of the two messages, and a "Try again" outline button.
11. The list text is 14px on desktop and 16px on narrow windows.
