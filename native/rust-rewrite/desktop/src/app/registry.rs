//! The screen registry: one line per screen, and the contract every screen meets.
//!
//! A screen is one file under `app/screens/`, named after its screen id as
//! `tasks/SCREEN-IDS.md` spells it, holding a `View` that implements `Screen`.
//! Adding it to the app is one line in `app/screens/mod.rs`; nothing else in
//! the shell changes, so two people can add two screens without meeting.

use gpui::{AnyView, Entity, Window};

use crate::{live::store::LiveStore, rpc::Client};

/// What a screen is given when it opens. Cloning is cheap.
#[derive(Clone)]
pub(crate) struct AppState {
    /// `None` when the server refused the connection; show the screen's offline state.
    pub(crate) client: Option<Client>,
    /// Only set by the explicit launcher mode after exact read-only login.
    pub(crate) fixture_preview: bool,
    /// Only the explicit shell launcher can request the opt-in scratch editor.
    pub(crate) native_keybindings_scratch: bool,
    /// Set by the live launch: the connection to a real server and what it streams.
    pub(crate) live: Option<Entity<LiveStore>>,
}

/// One screen of the original web app.
pub(crate) trait Screen: gpui::Render + Sized {
    /// The screen id, from the route file as `tasks/SCREEN-IDS.md` derives it.
    const ID: &'static str;
    /// The page title the original shows for this route.
    const TITLE: &'static str;

    /// Build the screen. Start any RPC here; never block the window.
    fn open(app: &AppState, window: &mut Window, cx: &mut gpui::Context<Self>) -> Self;
}

pub(crate) struct OpenScreen {
    pub(crate) title: &'static str,
    pub(crate) view: AnyView,
}

/// Declare the app's screens. One module name per line, nothing else.
macro_rules! screens {
    ($($module:ident),+ $(,)?) => {
        $(pub(crate) mod $module;)+

        /// Every registered screen id, in registry order.
        pub(crate) fn ids() -> Vec<&'static str> {
            vec![$(<$module::View as $crate::app::Screen>::ID),+]
        }

        /// Open one screen by id, or `None` when no screen owns that id.
        pub(crate) fn open(
            id: &str,
            app: &$crate::app::AppState,
            window: &mut gpui::Window,
            cx: &mut gpui::App,
        ) -> Option<$crate::app::registry::OpenScreen> {
            $(
                if id == <$module::View as $crate::app::Screen>::ID {
                    let state = app.clone();
                    let view = gpui::AppContext::new(cx, |cx| {
                        <$module::View as $crate::app::Screen>::open(&state, window, cx)
                    });
                    return Some($crate::app::registry::OpenScreen {
                        title: <$module::View as $crate::app::Screen>::TITLE,
                        view: view.into(),
                    });
                }
            )+
            None
        }
    };
}

pub(crate) use screens;
