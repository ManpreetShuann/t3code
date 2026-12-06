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

pub(crate) mod registry;
mod screens;
mod shell;
pub(crate) mod theme;
mod widgets;

use std::net::SocketAddr;

use gpui::{AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};

pub(crate) use registry::{AppState, Screen};

use crate::{appearance::Appearance, rpc::Client};

pub(crate) const DEFAULT_SCREEN: &str = "home";

/// Every screen id the registry holds, for `--app-screen` and its error.
pub(crate) fn screen_ids() -> Vec<&'static str> {
    screens::ids()
}

/// Open the app window on one screen.
pub(crate) fn run(server: SocketAddr, credential: &str, appearance: Appearance, screen: String) {
    let client = match Client::connect(server, credential) {
        Ok(client) => Some(client),
        Err(error) => {
            // Not fatal: the screens say so themselves, and a screenshot of
            // that state is worth as much as one of the connected state.
            eprintln!("Could not reach the server: {}", error.message());
            None
        }
    };
    let state = AppState { client };
    Application::new().run(move |cx| {
        crate::appearance::install(cx, appearance);
        // Until a window exists, System resolves the way the rest of the
        // preview resolves it. The window reinstalls what it actually shows.
        theme::install(cx, theme::Theme::of(appearance, gpui::WindowAppearance::Dark));
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                crate::appearance::follow_window(window, cx);
                theme::install(cx, theme::Theme::of(appearance, window.appearance()));
                cx.new(|cx| shell::Shell::open(&state, &screen, window, cx))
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
