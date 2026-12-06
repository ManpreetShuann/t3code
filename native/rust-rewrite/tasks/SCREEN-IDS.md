# Screen ids

A screen id comes from the original's route file in `apps/web/src/routes/`:
drop the leading `_chat.` and the `.tsx`, turn dots into hyphens, turn `$name`
into `name`.

| Route file | Screen id |
| --- | --- |
| `_chat.index.tsx` | `home` |
| `_chat.tsx` | `chat-layout` |
| `__root.tsx` | `root` |
| `_chat.settings.general.tsx` | `settings-general` |
| `_chat.pull-requests.tsx` | `pull-requests` |
| `_chat.$environmentId.$threadId.tsx` | `environmentId-threadId` (alias `thread`) |
| `welcome.tsx` | `welcome` |

Panels and overlays that are not routes use `panel-<name>` and
`overlay-<name>`, for example `panel-diff` and `overlay-command-palette`.

An id is lower case, digits and hyphens only; `app/mod.rs` has a test that says
so. Its screen file is the id with hyphens written as underscores, so
`settings-general` is `desktop/src/app/screens/settings_general.rs`.

`tasks/UI-APP-CONTRACT.md` is how to add one. `tasks/ui-spec/<screen_id>.md` is
what it should show.
