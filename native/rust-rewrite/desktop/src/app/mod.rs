//! `--app`: the port of the original web app, one screen at a time.
//!
//! The window is the original's chat layout (`shell`), the colours are the
//! original's tokens (`theme`), the shared controls are its components
//! (`widgets`), and every screen is one file under `screens/` named in
//! `screens/mod.rs`. `tasks/UI-APP-CONTRACT.md` is the page to read before
//! adding one.
//!
//! The connection is made before the window opens, off the UI thread, so a
//! screen never waits on a sign-in to draw. A server that refuses leaves the
//! screens with no client, and each shows its own unreachable state.

mod app_menu;
mod branch_picker;
pub(crate) mod client_settings;
pub(crate) mod chat;
mod command_palette;
mod composer_bar;
mod connections_panel;
mod icons;
mod window_memory;
mod icons_data;
mod key_event;
mod keybinding_editor;
mod keybindings_fixture_check;
mod live;
pub(crate) mod logic;
mod project_picker;
mod providers_panel;
pub(crate) mod registry;
pub(crate) mod sample_attachment_fixture_check;
pub(crate) mod sample_terminal_fixture_check;
mod screens;
mod shell;
mod sidebar_list;
pub(crate) mod theme;
mod widgets;

use std::net::SocketAddr;

use gpui::{AppContext, Application, WindowOptions};

pub(crate) use registry::{AppState, Screen};

pub(crate) use crate::live::store::LaunchPlan;
use crate::live::store::LiveStore;

use crate::{appearance::Appearance, rpc::Client};

pub(crate) const DEFAULT_SCREEN: &str = "home";
pub(crate) const SAMPLE_THREAD_SCREEN: &str = "sample-thread";
pub(crate) const SAMPLE_TERMINAL_SCREEN: &str = "sample-terminal";
pub(crate) const SAMPLE_ATTACHMENTS_SCREEN: &str = "sample-attachments";
pub(crate) const WORKTREES_SCREEN: &str = "settings-worktrees";
pub(crate) const KEYBINDINGS_SCREEN: &str = "settings-keybindings";

/// Every screen id the registry holds, for `--app-screen` and its error.
pub(crate) fn screen_ids() -> Vec<&'static str> {
    screens::ids().into_iter().chain(screens::settings_more::ROUTES.iter().map(|entry| entry.0)).collect()
}

/// Use the same desktop bootstrap and RPC transport as the shell without
/// opening a window. Never print settings, connection details, or credentials.
pub(crate) fn check_read_only_fixture(
    server: SocketAddr,
    credential: &str,
    verify_sample: bool,
    verify_keybindings: bool,
    verify_worktrees: bool,
) -> Result<(), &'static str> {
    use serde_json::json;
    use std::time::{Duration, Instant};
    let client = Client::connect(server, credential)
        .map_err(|_| "Could not connect to the disposable app shell server.")?;
    if !client.scopes().is_read_only_orchestration() {
        return Err("The app shell check requires a read-only fixture session.");
    }
    let titles = client.request("orchestration.getThreadTitles", json!({"threadIds": []}));
    let settings = client.request("server.getSettings", json!({}));
    let deadline = Instant::now() + Duration::from_secs(4);
    let read = |call: crate::rpc::Call| {
        loop {
            if let Some(result) = call.try_recv() {
                return result.map_err(|_| "A read-only app shell probe was refused.");
            }
            if Instant::now() >= deadline {
                return Err("The disposable app shell server did not answer in time.");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let settings = read(settings)?;
    if read(titles)? != json!({}) || !settings.is_object() {
        return Err("The app shell fixture returned an unexpected response.");
    }
    if verify_worktrees {
        screens::settings_worktrees::check_defaults(&settings)?;
    }
    if verify_sample {
        use crate::rpc::StreamEvent;
        let stream = client.stream(
            "orchestration.subscribeThread",
            screens::sample_thread::subscription_payload(),
        );
        loop {
            match stream.try_next() {
                Some(StreamEvent::Chunk(value)) => {
                    screens::sample_thread::parse_sample_snapshot(&value)?;
                    break;
                }
                Some(StreamEvent::End(_)) => {
                    return Err("The sample thread did not send a snapshot.");
                }
                None if Instant::now() >= deadline => {
                    return Err("The sample thread did not answer in time.");
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
    if verify_keybindings {
        keybindings_fixture_check::check(&client)?;
    }
    Ok(())
}

/// Open the app window on one screen.
pub(crate) fn run(
    server: SocketAddr,
    credential: &str,
    appearance: Appearance,
    screen: String,
    fixture_mode: bool,
    native_keybindings_scratch: bool,
    live: Option<LaunchPlan>,
) {
    let client = if live.is_some()
        || matches!(
            screen.as_str(),
            SAMPLE_TERMINAL_SCREEN | SAMPLE_ATTACHMENTS_SCREEN
        ) {
        // A bundled display, not a server or terminal connection.
        None
    } else {
        match Client::connect(server, credential) {
            Ok(client) => Some(client),
            Err(error) => {
                // Not fatal: the screens say so themselves, and a screenshot of
                // that state is worth as much as one of the connected state.
                eprintln!("Could not reach the server: {}", error.message());
                None
            }
        }
    };
    let fixture_preview = fixture_mode
        && client
            .as_ref()
            .is_some_and(|client| client.scopes().is_read_only_orchestration());
    let state = AppState {
        client,
        fixture_preview,
        native_keybindings_scratch,
        live: None,
    };
    let server_slot = LiveStore::new_server_slot();
    let window_slot = server_slot.clone();
    Application::new().with_assets(icons::Assets).run(move |cx| {
        crate::appearance::install(cx, appearance);
        crate::composer::bind(cx);
        // Until a window exists, System resolves the way the rest of the
        // preview resolves it. The window reinstalls what it actually shows.
        theme::install(
            cx,
            theme::Theme::of(appearance, gpui::WindowAppearance::Dark),
        );
        app_menu::install(cx);
        let memory = window_memory::Memory::open(cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(memory.initial_bounds(cx)),
                window_min_size: Some(window_memory::min_size()),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                crate::appearance::follow_window(window, cx);
                theme::install(cx, theme::Theme::of(appearance, window.appearance()));
                let mut state = state.clone();
                if let Some(plan) = live.clone() {
                    state.live = Some(cx.new(|cx| LiveStore::start(plan, window_slot.clone(), cx)));
                }
                let shell = cx.new(|cx| shell::Shell::open(&state, &screen, window, cx));
                memory.follow(&shell, window, cx);
                shell
            },
        );
        match opened {
            Ok(_) => cx.activate(true),
            Err(_) => {
                eprintln!("Could not open the app window.");
                std::process::exit(1);
            }
        }
    });
    // The window loop has ended; stop the server this process started, by the PID it captured.
    drop(server_slot.lock().ok().and_then(|mut slot| slot.take()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_answers_for_every_screen_that_ships_and_nothing_else() {
        let ids = screen_ids();
        assert!(ids.contains(&DEFAULT_SCREEN), "{ids:?} has no default");
        assert!(ids.contains(&"settings-general"), "{ids:?}");
        assert!(!ids.contains(&"welcome"), "an unbuilt screen is registered");
    }

    #[test]
    fn no_two_screens_claim_one_id() {
        let mut ids = screen_ids();
        let total = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total, "two screens share an id");
    }

    #[test]
    fn every_screen_id_follows_the_convention_in_tasks_screen_ids() {
        for id in screen_ids() {
            assert!(!id.is_empty());
            assert!(
                id.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
                "{id} is not a lower-case hyphenated screen id"
            );
        }
    }
}
