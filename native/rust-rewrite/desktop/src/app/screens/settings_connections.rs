//! Settings → Environments (`/_chat/settings/connections`): over a live server, this app's
//! connection and the clients authorized on it (`app/connections_panel.rs`). Without a live
//! connection there is nothing to list.

use gpui::{AnyElement, Context, Entity, IntoElement, Render, Window, div, prelude::*};

use crate::app::{
    AppState, Screen,
    connections_panel::ConnectionsPanel,
    theme::{self},
    widgets,
};

pub(crate) struct View {
    panel: Option<Entity<ConnectionsPanel>>,
}

impl Screen for View {
    const ID: &'static str = "settings-connections";
    const TITLE: &'static str = "Environments";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            panel: app
                .live
                .clone()
                .map(|store| cx.new(|cx| ConnectionsPanel::new(store, false, cx))),
        }
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        match &self.panel {
            Some(panel) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(panel.clone())
                .into_any_element(),
            None => widgets::empty_hero(
                theme,
                "Environments",
                "Connect to a server to see its clients.",
                Vec::<AnyElement>::new(),
            )
            .into_any_element(),
        }
    }
}
