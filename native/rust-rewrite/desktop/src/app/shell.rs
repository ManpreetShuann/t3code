//! The chat layout: the sidebar beside the screen the app opened on.
//!
//! The original is apps/web/src/routes/_chat.tsx with
//! components/AppSidebarLayout.tsx around it: a fixed-width sidebar whose
//! header holds the thread search and the new-thread action, and a main area
//! the route fills. Only the shell lives here. What goes in the main area is
//! the screen's business, and screen files never edit this one.

use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, KeyDownEvent, Render, SharedString, Subscription,
    Window, div, prelude::*, px, rgba,
};

use crate::appearance::{self, Appearance, LAYOUT};

use super::{
    AppState, DEFAULT_SCREEN, SAMPLE_THREAD_SCREEN, Screen,
    registry::OpenScreen,
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

const APPEARANCE_SCREEN: &str = screens::settings_appearance::View::ID;

pub(crate) struct Shell {
    app: AppState,
    appearance_screen: Option<OpenScreen>,
    showing_appearance: bool,
    showing_sample: bool,
    sample_screen: Option<OpenScreen>,
    sample_focus: FocusHandle,
    settings_focus: FocusHandle,
    _appearance_observer: Subscription,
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
        cx: &mut Context<Self>,
    ) -> Self {
        let sans = theme::family(cx, theme::SANS_STACK);
        let showing_appearance = id == APPEARANCE_SCREEN;
        let showing_sample = id == SAMPLE_THREAD_SCREEN && app.fixture_preview;
        let primary_id = if showing_appearance || showing_sample {
            DEFAULT_SCREEN
        } else {
            id
        };
        let screen = screens::open(primary_id, app, window, cx);
        let unknown = screen.is_none().then(|| primary_id.to_owned());
        let sample_screen = if showing_sample {
            screens::open(SAMPLE_THREAD_SCREEN, app, window, cx)
        } else {
            None
        };
        let appearance_screen = if showing_appearance {
            screens::open(APPEARANCE_SCREEN, app, window, cx)
        } else {
            None
        };
        let observer = cx.observe_window_appearance(window, |_, window, cx| {
            if appearance::selected(cx) == Appearance::System {
                theme::install(cx, Theme::of(Appearance::System, window.appearance()));
                window.refresh();
                cx.notify();
            }
        });
        let settings_focus = cx.focus_handle();
        let sample_focus = cx.focus_handle();
        window.focus(if showing_sample {
            &sample_focus
        } else {
            &settings_focus
        });

        Self {
            app: app.clone(),
            screen,
            unknown,
            appearance_screen,
            showing_appearance,
            showing_sample,
            sample_screen,
            sample_focus,
            settings_focus,
            _appearance_observer: observer,
            sans,
        }
    }

    fn current(&self) -> Option<&OpenScreen> {
        if self.showing_appearance {
            self.appearance_screen.as_ref()
        } else if self.showing_sample {
            self.sample_screen.as_ref()
        } else {
            self.screen.as_ref()
        }
    }

    fn toggle_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.app.fixture_preview {
            return;
        }
        if self.sample_screen.is_none() {
            self.sample_screen = screens::open(SAMPLE_THREAD_SCREEN, &self.app, window, cx);
        }
        self.showing_sample =
            self.sample_screen.is_some() && (!self.showing_sample || self.showing_appearance);
        self.showing_appearance = false;
        window.focus(&self.sample_focus);
        cx.notify();
    }

    fn toggle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.appearance_screen.is_none() {
            self.appearance_screen = screens::open(APPEARANCE_SCREEN, &self.app, window, cx);
        }
        self.showing_appearance = !self.showing_appearance && self.appearance_screen.is_some();
        window.focus(&self.settings_focus);
        cx.notify();
    }

    fn sidebar(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(if self.app.fixture_preview {
                        div()
                            .id("sidebar-sample-thread")
                            .track_focus(&self.sample_focus)
                            .tab_stop(true)
                            .rounded(px(METRICS.radius_md))
                            .border_1()
                            .border_color(rgba(if self.sample_focus.is_focused(window) {
                                theme.ring
                            } else {
                                0
                            }))
                            .px(px(LAYOUT.sidebar_row_inset))
                            .py_2()
                            .text_size(px(METRICS.text_sm))
                            .hover(|style| style.bg(rgba(theme.accent)))
                            .cursor_pointer()
                            .child(if self.showing_sample && !self.showing_appearance {
                                "Back from sample"
                            } else {
                                "Open sample thread"
                            })
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.toggle_sample(window, cx);
                            }))
                            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                                if key_intent(event) == Some(KeyIntent::Activate) {
                                    shell.toggle_sample(window, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .px(px(LAYOUT.sidebar_row_inset))
                            .py_2()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child("No threads yet")
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .p(px(LAYOUT.sidebar_inset))
                    .border_t_1()
                    .border_color(rgba(theme.sidebar_border))
                    .child(
                        div()
                            .id("sidebar-appearance")
                            .track_focus(&self.settings_focus)
                            .tab_stop(true)
                            .flex()
                            .items_center()
                            .h(px(32.))
                            .px_2()
                            .rounded(px(METRICS.radius_md))
                            .border_1()
                            .border_color(rgba(if self.settings_focus.is_focused(window) {
                                theme.ring
                            } else {
                                0
                            }))
                            .text_size(px(METRICS.text_sm))
                            .hover(|style| style.bg(rgba(theme.accent)))
                            .cursor_pointer()
                            .child(if self.showing_appearance {
                                let back = if self.showing_sample {
                                    self.sample_screen.as_ref()
                                } else {
                                    self.screen.as_ref()
                                };
                                match back.map(|screen| screen.title) {
                                    Some(screens::home::View::TITLE) => "Back to chat".to_owned(),
                                    Some(title) => format!("Back to {title}"),
                                    None => "Back".to_owned(),
                                }
                            } else {
                                "Appearance".to_owned()
                            })
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.toggle_appearance(window, cx);
                            }))
                            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                                if key_intent(event) == Some(KeyIntent::Activate) {
                                    shell.toggle_appearance(window, cx);
                                    cx.stop_propagation();
                                }
                            })),
                    ),
            )
    }

    fn topbar(&self, theme: Theme) -> impl IntoElement {
        let title = self.current().map_or("T3 Code", |screen| screen.title);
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
        match self.current() {
            Some(screen) => screen.view.clone().into_any_element(),
            None => widgets::empty_hero(
                theme,
                &format!(
                    "No screen is registered as {}",
                    self.unknown.as_deref().unwrap_or("")
                ),
                &format!("The registry holds {}.", screens::ids().join(", ")),
                Vec::new(),
            )
            .into_any_element(),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .id("app-shell")
            .flex()
            .size_full()
            .min_h_0()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .when_some(self.sans.clone(), |shell, sans| shell.font_family(sans))
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                match key_intent(event) {
                    Some(KeyIntent::Next) => window.focus_next(),
                    Some(KeyIntent::Previous) => window.focus_prev(),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .child(self.sidebar(theme, window, cx))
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

#[derive(Debug, PartialEq, Eq)]
enum KeyIntent {
    Activate,
    Next,
    Previous,
}

fn key_intent(event: &KeyDownEvent) -> Option<KeyIntent> {
    let key = &event.keystroke;
    if event.is_held {
        return None;
    }
    match (
        key.key.as_str(),
        key.modifiers.number_of_modifiers(),
        key.modifiers.shift,
    ) {
        ("space" | "enter", 0, false) => Some(KeyIntent::Activate),
        ("tab", 0, false) => Some(KeyIntent::Next),
        ("tab", 1, true) => Some(KeyIntent::Previous),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_navigation_preserves_modified_shortcuts() {
        for (input, expected) in [
            ("enter", Some(KeyIntent::Activate)),
            ("space", Some(KeyIntent::Activate)),
            ("tab", Some(KeyIntent::Next)),
            ("shift-tab", Some(KeyIntent::Previous)),
            ("ctrl-tab", None),
            ("cmd-enter", None),
            ("shift-space", None),
        ] {
            let mut event = KeyDownEvent {
                keystroke: gpui::Keystroke::parse(input).unwrap(),
                is_held: false,
            };
            assert_eq!(key_intent(&event), expected, "{input}");
            event.is_held = true;
            assert_eq!(key_intent(&event), None);
        }
    }
}
