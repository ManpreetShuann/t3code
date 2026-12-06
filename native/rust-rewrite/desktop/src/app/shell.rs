//! The chat layout: the sidebar beside the screen the app opened on.
//!
//! The original is apps/web/src/routes/_chat.tsx with
//! components/AppSidebarLayout.tsx around it: a fixed-width sidebar whose
//! header holds the thread search and the new-thread action, and a main area
//! the route fills. Only the shell lives here. What goes in the main area is
//! the screen's business, and screen files never edit this one.

use gpui::{
    AnyElement, App, Context, FontWeight, Render, SharedString, Window, div, prelude::*, px, rgba,
};

use crate::appearance::LAYOUT;

use super::{
    AppState,
    registry::OpenScreen,
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

pub(crate) struct Shell {
    screen: Option<OpenScreen>,
    unknown: Option<String>,
    /// Resolved once here so that no render reads the machine's font list.
    sans: Option<SharedString>,
}

impl Shell {
    /// Open the shell on one screen. An id no screen owns leaves a short
    /// notice in the main area, listing what the registry does hold.
    pub(crate) fn open(
        app: &AppState,
        id: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let sans = theme::family(cx, theme::SANS_STACK);
        match screens::open(id, app, window, cx) {
            Some(screen) => Self {
                screen: Some(screen),
                unknown: None,
                sans,
            },
            None => Self {
                screen: None,
                unknown: Some(id.to_owned()),
                sans,
            },
        }
    }

    fn sidebar(&self, theme: Theme) -> impl IntoElement {
        let icon_button = |glyph: &str| {
            div()
                .flex()
                .size(px(32.))
                .items_center()
                .justify_center()
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.sidebar_icon))
                .child(glyph.to_owned())
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(LAYOUT.sidebar_default))
            .h_full()
            .bg(rgba(theme.sidebar))
            .border_r_1()
            .border_color(rgba(theme.sidebar_border))
            .text_color(rgba(theme.sidebar_foreground))
            .child(
                // sidebar/SidebarThreadHeader.tsx: the search field, the project
                // scope button and the new-thread button on one row.
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p(px(LAYOUT.sidebar_inset))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(32.))
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(px(METRICS.radius_md))
                            .text_size(px(METRICS.text_sm))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child(div().text_color(rgba(theme.sidebar_icon)).child("⌕"))
                            .child("Search"),
                    )
                    .child(icon_button("❑"))
                    .child(icon_button("✎")),
            )
            .child(
                // Sidebar.tsx's thread list. The threads themselves are a screen
                // of their own; the shell only keeps their place.
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px(px(LAYOUT.sidebar_inset))
                    .child(
                        div()
                            .px(px(LAYOUT.sidebar_row_inset))
                            .py_2()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child("No threads yet"),
                    ),
            )
    }

    fn topbar(&self, theme: Theme) -> impl IntoElement {
        let title = self
            .screen
            .as_ref()
            .map_or("T3 Code", |screen| screen.title);
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(LAYOUT.topbar_height))
            .px(px(LAYOUT.header_gutter))
            .border_b_1()
            .border_color(rgba(theme.border))
            .text_size(px(METRICS.text_sm))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgba(theme.foreground))
            .child(title.to_owned())
    }

    fn body(&self, theme: Theme) -> AnyElement {
        match &self.screen {
            Some(screen) => screen.view.clone().into_any_element(),
            None => widgets::empty_hero(
                theme,
                &format!("No screen is registered as {}", self.unknown.as_deref().unwrap_or("")),
                &format!("The registry holds {}.", screens::ids().join(", ")),
                Vec::new(),
            )
            .into_any_element(),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .id("app-shell")
            .flex()
            .size_full()
            .min_h_0()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .when_some(self.sans.clone(), |shell, sans| shell.font_family(sans))
            .child(self.sidebar(theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(self.topbar(theme))
                    .child(self.body(theme)),
            )
    }
}
