# UI-APP-CONTRACT: how to add one screen to the `--app` port

Goal: a full Rust port of t3code with 95% UI and server parity. This page is the
whole brief for one screen worker. Read it, read your screen's spec, write one
file, add one line, take a screenshot, commit.

Crate: `native/rust-rewrite/desktop`. Everything below is relative to
`native/rust-rewrite`.

## The two files you touch

1. `desktop/src/app/screens/<module>.rs`, new, yours alone. `<module>` is your
   screen id with hyphens written as underscores, so `settings-general` lives in
   `screens/settings_general.rs`.
2. One line in the `screens! { … }` list in `desktop/src/app/screens/mod.rs`:
   your module name, in the order the original's navigation lists it.

Nothing else. Everyone else's screen is a file you never open.

## Files you never edit

`app/mod.rs`, `app/shell.rs`, `app/registry.rs`, `app/theme.rs`,
`app/widgets.rs`, `rpc/**`, `main.rs`, `tools/ui_capture.sh`, `tools/ui_shot.sh`,
`tools/theme_tokens.py`.

If your screen needs something they do not offer, say so in your report and work
around it in your own file. A change in a shared file collides with every other
screen worker in the wave.

`app/widgets.rs` is the one case with a door in it: add a widget there only when
a second screen already needs the same one, keep it to an addition, and name it
in your report.

## Screen ids

`tasks/SCREEN-IDS.md` has the rule. It comes from the original's route file:
drop the leading `_chat.` and the `.tsx`, dots become hyphens, `$name` becomes
`name`. `_chat.pull-requests.tsx` is `pull-requests`.

## Your spec

`tasks/ui-spec/<screen_id>.md`, written in parallel by the spec workers, says
what the screen shows. The original under `apps/web/src/` is the final word;
read the route file and the components it renders before you write logic.

## The screen itself

```rust
//! `<screen-id>`, from apps/web/src/routes/<route file>.tsx.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, rgba};
use serde_json::json;

use crate::app::{AppState, Screen, theme, widgets};

pub(crate) struct View { /* your state */ }

impl Screen for View {
    const ID: &'static str = "<screen-id>";
    const TITLE: &'static str = "<the title the original shows>";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        // Start the RPC here and return at once. Never block the window.
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        // …
    }
}
```

`AppState::client` is `Option<Client>`: `None` means the server refused the
connection. Draw your own unreachable state for it, the way `screens/home.rs`
does. A screenshot of that state is a real screenshot.

## Calling the server

`desktop/src/rpc` is a generic Effect-RPC client over the `--workspace-services`
websocket. It holds no GPUI, runs its reader on its own thread, and hands you
two calls. `Client` is cheap to clone; every clone shares one socket.

```rust
// One call. The handle resolves once.
let call = client.request("server.getSettings", json!({}));
cx.spawn(async move |view, cx| {
    let answer = call.recv().await;               // Result<Value, RpcError>
    let _ = view.update(cx, |view, cx| { /* … */ cx.notify(); });
})
.detach();

// A subscription. Every chunk is acknowledged for you, so the server keeps
// sending. Keep the Subscription alive: dropping it interrupts the stream.
let mut events = client.stream("terminal.attach", json!({ /* … */ }));
match events.next().await {
    StreamEvent::Chunk(value) => { /* … */ }
    StreamEvent::End(outcome) => { /* Ok(()) or the error that ended it */ }
}
events.interrupt();                               // its last event is End
```

`Call::try_recv` and `Subscription::try_next` are there for a view that polls
inside `render` instead of spawning.

`RpcError` is the four Effect outcomes: `Failed` (the method's typed failure,
with `tag()` and `message()`), `Died` (a defect, such as a tag the Rust server
does not serve yet), `Interrupted`, `Closed`, plus `Transport` for a connection
that never opened. A method waves 1 to 3 did not port comes back as `Died`;
handle it as a visible state, do not panic.

`client.scopes().holds("settings:write")` says what the session may do, for a
screen that hides what it cannot ask for.

## Colours, sizes and shared controls

Name a token, never a colour. `theme::current(cx)` gives the window's `Theme`,
and every field is `0xRRGGBBAA`, so you write `.bg(rgba(theme.card))`. The
fields are the original's CSS custom properties from `apps/web/src/index.css`,
with `-` written as `_`: `--sidebar-row-hover` is `theme.sidebar_row_hover`.
Dark and light are both filled in; your screen is shot in both.

`theme::METRICS` holds the type scale and the radii (`text_sm`, `radius_md`, …).
`crate::appearance::LAYOUT` holds the original's measured distances
(`sidebar_default`, `topbar_height`, `header_gutter`, `sidebar_inset`).

`app/widgets.rs` has the components more than one screen reuses, each naming the
original it comes from: `settings_page`, `settings_section`, `settings_row`,
`switch`, `select`, `button`, `empty_hero`.

`tools/theme_tokens.py --check` says whether the tables in `theme.rs` still
match `index.css`; `--rust` prints replacements. You should not need either.

## The shell around you

`app/shell.rs` draws the original's chat layout from `routes/_chat.tsx` and
`components/AppSidebarLayout.tsx`: the sidebar, and a topbar carrying your
`TITLE`. Your screen fills the main area under it and nothing more. Do not draw
your own sidebar or titlebar.

## Checking it

```
bash tools/ui_shot.sh <screen_id> tasks/ui-shots/<screen_id>-dark.png
bash tools/ui_shot.sh <screen_id> tasks/ui-shots/<screen_id>-light.png --theme light
```

It starts a disposable `t3-native-server --workspace-services` on a temporary
state directory, opens the desktop on your screen under `tools/ui_capture.sh`
(Xvfb, openbox, Mesa lavapipe), saves the PNG and cleans up. It fails loudly
when the app dies, when no window appears, or when the shot is one flat colour.
It reads no real T3 data.

Open both PNGs and look at them. Commit them under `tasks/ui-shots/`.

`--app-screen <id>` is what opens one screen; by hand that is
`T3_NATIVE_DESKTOP_BOOTSTRAP=<credential> t3-native-desktop --server <addr> --app
--app-screen <id> --appearance dark`.

## Before you commit

From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_INCREMENTAL=0` and
`CARGO_TARGET_DIR=<worktree>/native/rust-rewrite/desktop/target`:

```
cargo fmt --all --check
cargo clippy --locked --manifest-path desktop/Cargo.toml --all-targets -- -D warnings
cargo test --locked --manifest-path desktop/Cargo.toml
```

The desktop build is heavy and the machine is shared: never run two of them at
once.

Put the pure parts of your screen's logic behind functions you can test, and
test those in a `#[cfg(test)] mod tests` in your own file. A GPUI render is not
unit-testable here; the screenshot is its check.

## What a finished screen looks like

- One file under `screens/`, one line in `screens/mod.rs`.
- Every string, control and section from the original, in the original's order.
- Tokens, `METRICS` and `LAYOUT` instead of literal colours and sizes.
- Real data from `request`/`stream` where a ported method serves it, and a
  stated, drawn state where none does.
- Two committed screenshots you have looked at.
- Gaps recorded in your log: what the original does that the port does not, and
  which method is missing.
