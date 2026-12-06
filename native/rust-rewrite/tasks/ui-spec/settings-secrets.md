# settings-secrets

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.secrets.tsx` (19) → `SecretsSettingsPanel`
- `apps/web/src/components/settings/SecretsSettings.tsx` (285)
- `apps/web/src/components/settings/SecretsSettings.logic.ts`,
  `SecretProviderDialog.tsx`, `SecretProviderDialog.logic.ts`,
  `RedactedSensitiveText.tsx`, `ProviderSettingsPanel.logic.ts`
- `apps/web/src/components/settings/settingsSearch.ts` (2 rows)

Route path: `/settings/secrets`. Nav label "Secrets". The whole page is gated:
the route renders `<Navigate to="/settings/general" replace>` once **every**
environment has reported its flags and none enables secret providers
(`useHasSecretProvidersEnvironment`), so the page and its nav entry appear only
where the capability exists. Registry rows carry the `secretProvidersOnly` flag
for the same reason.

## Layout

`SettingsPageContainer` with a single `SettingsSection` whose title comes from the
registry row `secret-providers` → **"Secret providers"**, anchor
`#secret-providers`.

Three top-level shapes, chosen by connection state:

1. **Connected, server too old** (`serverConfig.secretProviderSettings !== true`)
   — the section body is one paragraph, 14px `--muted-foreground`, padding
   16px horizontal / 12px vertical: "Update T3 Code on **&lt;environment
   label&gt;** to manage its secret providers."
2. **Connected and capable** — the provider list (below).
3. **Not connected** — the same paragraph slot reading: "Connect an environment
   to manage the secret providers its provider variables read from."

### The provider list

Section header gains a `headerAction` when the list is editable: an `xs outline`
button with a 12px `PlusIcon` and the label **"Add provider"** (registry row
`secret-providers-add` → "Add secret provider").

Read-only (no operate grant, or a project scope is selected) adds a note above
the rows: 12px `--muted-foreground`, 16px horizontal padding and 12px top
padding — "Environment-wide setting. Select an environment to change it."

**Empty:** one `SettingsRow`, title "No secret providers configured.",
description "Add a 1Password account, then pick it as the source of a provider
variable."

**Each provider row:**

- **title** — an `inline-flex items-center gap-2` (8px) holding the kind icon at
  18px (`size-4.5`, `--foreground` at 80%) and the provider's label, wrapping
  anywhere so long labels break mid-word.
- **description** — for a 1Password provider, a 4px-gap flex: the literal kind
  name `1Password ·` then a `RedactedSensitiveText` showing the account,
  truncated. That control masks the value until clicked; `aria-label` "Toggle
  account visibility", tooltip "Click to reveal account" when hidden and "Click
  to hide account" when shown. For any other kind the description is the single
  string `Unsupported provider (<kind>)`.
- **control** (editable only) — a 4px-gap row: an `xs ghost` **"Edit"** button
  (only for a known kind) and an `xs ghost` **"Remove"** button.

Known kinds: `one_password` → name "1Password", icon `OnePasswordIcon`. Anything
else renders without an icon and with the unsupported description.

### Remove confirmation

The Remove button opens an alert dialog:

- Title: "Remove **&lt;label&gt;**?"
- Body, when nothing reads from it: "Nothing reads from **&lt;label&gt;**. The
  secrets themselves are untouched."
- Body, when something does: "These read from **&lt;label&gt;** and will be
  unset. The secrets themselves are untouched." followed by a bulleted list of
  the uses — 14px, disc markers, 20px inline-start padding (`ps-5`), 2px between
  items, capped at 192px high (`max-h-48`) with its own vertical scroll, wrapping
  anywhere.
- Footer: `outline` **"Cancel"** (closes), then `destructive` **"Remove
  provider"**, which closes the dialog and writes the removal.

### Add / edit dialog

`SecretProviderDialog` in `mode: "add"` or `mode: "edit"` with the provider id.
Editing an id that has vanished from settings falls back to the add shape.

## States

- **Not connected** / **server too old** — the two paragraphs above.
- **Loading the session grant** — `classifyProviderEnvironmentAccess` treats a
  pending or failed operate-access read as not editable, so the page shows the
  read-only note and no Add/Edit/Remove controls.
- **Project scope selected** — read-only, same note.
- **Empty** — the "No secret providers configured." row.
- **Populated** — one row per configured provider.
- **Unsupported kind** — no icon, `Unsupported provider (<kind>)`, and no Edit
  button (Remove still shows).
- **Account hidden / revealed** — the redacted text's two tooltips.

## Data

- Reads `useSettingsScope()` for `scope` and `environment` (`connection.phase`,
  `label`, `serverConfig.secretProviderSettings`),
  `useEnvironmentSessionState(environmentId)` for the remote operate grant, and
  `useEnvironmentSettings(environmentId, s => s.secretProviders)`.
- Writes through `useUpdateEnvironmentSettings(environmentId)`: adding or
  editing writes `secretProviders[id]`, removing writes
  `{ secretProviders: { [id]: null } }`.
- `secretProviderUses(settings, id, messages)` computes the list of provider
  variables that read from a provider, for the confirmation body.
- Settings key: `secretProviders` (environment-scoped, a record keyed by
  `SecretProviderId`).

## Checklist

1. The page exists only where an environment reports secret-provider support;
   otherwise the app redirects to `/settings/general`.
2. One section titled "Secret providers".
3. "Add provider" is an extra-small outline button with a plus icon in the
   section header, and absent when read-only.
4. The read-only note reads "Environment-wide setting. Select an environment to
   change it." at 12px above the rows.
5. Empty state is the "No secret providers configured." row with its exact
   description.
6. A provider row shows an 18px kind icon, the label, then `1Password · ` and a
   masked account.
7. Clicking the masked account reveals it; its tooltips read "Click to reveal
   account" / "Click to hide account".
8. Edit and Remove are extra-small ghost buttons, 4px apart.
9. Remove opens a dialog titled "Remove &lt;label&gt;?" with the right one of
   the two body sentences and a bulleted, scrollable list of uses.
10. The dialog's confirm button is destructive and reads "Remove provider".
11. An unsupported kind reads `Unsupported provider (<kind>)` and offers no
    Edit.
12. Not-connected and outdated-server states show their exact paragraph.
