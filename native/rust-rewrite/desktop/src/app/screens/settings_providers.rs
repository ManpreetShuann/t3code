//! Settings → Providers (`/_chat/settings/providers`): over a live server, the provider
//! instances with their status and an on/off switch (`app/providers_panel.rs`). Without a live
//! connection there is nothing to list.

use gpui::{AnyElement, Context, Entity, IntoElement, Render, Window, div, prelude::*};

use crate::app::{
    AppState, Screen,
    providers_panel::ProvidersPanel,
    theme::{self},
    widgets,
};

pub(crate) struct View {
    panel: Option<Entity<ProvidersPanel>>,
}

impl Screen for View {
    const ID: &'static str = "settings-providers";
    const TITLE: &'static str = "Providers";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            panel: app
                .live
                .clone()
                .map(|store| cx.new(|cx| ProvidersPanel::new(store, cx))),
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
                "Providers",
                "Connect to a server to see its providers.",
                Vec::<AnyElement>::new(),
            )
            .into_any_element(),
        }
    }
}
