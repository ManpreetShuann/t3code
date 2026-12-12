use super::*;
use crate::{
    app::{
        client_settings,
        icons::{Icon, icon},
        theme::user,
    },
    composer::Composer,
};
use serde_json::{Value, json};

pub(super) struct Editor {
    fields: [gpui::Entity<Composer>; 4],
    night: bool,
}

fn button(
    id: &'static str,
    label: &'static str,
    glyph: Icon,
    t: Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .px(px(6.))
        .h(px(24.))
        .rounded_md()
        .cursor_pointer()
        .tab_stop(true)
        .border_1()
        .border_color(rgba(t.input))
        .text_xs()
        .font_weight(FontWeight::NORMAL)
        .hover(|s| s.bg(rgba(t.accent)))
        .focus(|s| s.border_color(rgba(t.ring)))
        .child(icon(glyph, 14., t.icon_muted))
        .child(label)
}

impl View {
    pub(super) fn start_editor(
        &mut self,
        base: Theme,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let night = Theme::of(appearance::selected(cx), window.appearance()) == DARK;
        let rgb = |c: u32| format!("#{:06x}", c >> 8);
        let values = [
            name.to_owned(),
            rgb(base.background),
            rgb(base.foreground),
            rgb(base.primary),
        ];
        let fields = std::array::from_fn(|i| {
            cx.new(|cx| {
                let mut input = Composer::search(["Name", "Background", "Text", "Accent"][i], cx);
                input.set_draft(&values[i], cx);
                input
            })
        });
        fields[0].read(cx).focus(window);
        self.editor = Some(Editor { fields, night });
        self.problem = None;
        cx.notify();
    }
    fn store_theme(&mut self, file: Value, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = user::parse(&file) {
            self.problem = Some(error.into());
            cx.notify();
            return;
        }
        let saved = client_settings::current(cx);
        let mut files = saved.values()["nativeThemes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if files.iter().any(|f| f["id"] == file["id"]) {
            self.problem = Some("That theme id is already in use.".into());
            cx.notify();
            return;
        }
        let night = file["appearance"] == "dark";
        let key = if night {
            "nativeDarkTheme"
        } else {
            "nativeLightTheme"
        };
        let id = file["id"].clone();
        files.push(file);
        self.change(json!({"nativeThemes":files,(key):id}), cx);
        if self.problem.is_none() {
            self.editor = None;
            self.choose(
                if night {
                    Appearance::Dark
                } else {
                    Appearance::Light
                },
                window,
                cx,
            );
        }
    }
    fn save_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        let [name, canvas, text, accent] = editor
            .fields
            .each_ref()
            .map(|f| f.read(cx).draft().trim().to_owned());
        let id = format!(
            "custom-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let mut file = user::file(
            &id,
            &name,
            editor.night,
            if editor.night { DARK } else { LIGHT },
        );
        for (role, color) in [
            ("canvas", canvas),
            ("text", text),
            ("accent", accent.clone()),
            ("focus", accent),
        ] {
            file["colors"][role] = json!(color);
        }
        self.store_theme(file, window, cx);
    }
    pub(super) fn theme_controls(&self, t: Theme, cx: &mut Context<Self>) -> AnyElement {
        let saved = client_settings::current(cx);
        let files = saved.values()["nativeThemes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .h(px(28.))
                    .relative().top(px(-2.))
                    .items_center()
                    .px_4()
                    .gap_2()
                    .child(div().flex_1().font_weight(FontWeight::BOLD).child("Themes"))
                    .child(
                        button("create-theme", "Create theme", Icon::Palette, t).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.start_editor(t, "", window, cx)
                            }),
                        ),
                    )
                    .child(
                        button("import-theme", "Add theme", Icon::Plus, t)
                            .tooltip(|_, cx| {
                                cx.new(|_| {
                                    widgets::Hint(
                                        "Import a version 1 JSON theme from the clipboard",
                                    )
                                })
                                .into()
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                let input = cx
                                    .read_from_clipboard()
                                    .and_then(|item| item.text())
                                    .filter(|text| text.len() <= 65536);
                                match input.and_then(|text| serde_json::from_str(&text).ok()) {
                                    Some(file) => view.store_theme(file, window, cx),
                                    None => {
                                        view.problem = Some(
                                            "Copy a version 1 JSON theme first (64 KiB maximum)."
                                                .into(),
                                        );
                                        cx.notify();
                                    }
                                }
                            })),
                    ),
            )
            .when_some(self.editor.as_ref(), |col, editor| {
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .p_3()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(rgba(t.border))
                        .child(if editor.night {
                            "Create dark theme"
                        } else {
                            "Create light theme"
                        })
                        .children(editor.fields.iter().enumerate().map(|(i, f)| {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .w(px(110.))
                                        .child(["Name", "Background", "Text", "Accent"][i]),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .border_1()
                                        .border_color(rgba(t.input))
                                        .rounded_md()
                                        .px_2()
                                        .child(f.clone()),
                                )
                        }))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button("save-theme", "Save", Icon::Check, t).on_click(
                                    cx.listener(|view, _, window, cx| view.save_editor(window, cx)),
                                ))
                                .child(button("cancel-theme", "Cancel", Icon::X, t).on_click(
                                    cx.listener(|view, _, _, cx| {
                                        view.editor = None;
                                        view.problem = None;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            })
            .when_some(self.problem.clone(), |col, error| {
                col.child(div().text_sm().text_color(rgba(t.error)).child(error))
            })
            .children(files.iter().enumerate().filter_map(|(i, file)| {
                let palette = user::parse(file).ok()?;
                let name = file["name"].as_str()?.to_owned();
                let id = file["id"].as_str()?.to_owned();
                let night = file["appearance"] == "dark";
                let mut remaining = files.clone();
                remaining.remove(i);
                let key = if night {
                    "nativeDarkTheme"
                } else {
                    "nativeLightTheme"
                };
                let selected = saved.values()[key] == id;
                Some(
                    div()
                        .id(("custom-theme", i))
                        .flex()
                        .items_center()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(if selected { t.ring } else { t.border }))
                        .child(div().size(px(18.)).rounded_full().bg(rgba(palette.primary)))
                        .child(
                            div()
                                .id(("apply-theme", i))
                                .flex_1()
                                .cursor_pointer()
                                .text_sm()
                                .child(name)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.change(json!({(key):id}), cx);
                                    view.choose(
                                        if night {
                                            Appearance::Dark
                                        } else {
                                            Appearance::Light
                                        },
                                        window,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            div()
                                .id(("remove-theme", i))
                                .cursor_pointer()
                                .child(icon(Icon::X, 16., t.icon_muted))
                                .tooltip(|_, cx| cx.new(|_| widgets::Hint("Remove theme")).into())
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    let mut patch = json!({"nativeThemes":remaining});
                                    if selected {
                                        patch[key] = json!("t3-code");
                                    }
                                    view.change(patch, cx);
                                    let mode = appearance::selected(cx);
                                    theme::install(cx, Theme::of(mode, window.appearance()));
                                    window.refresh();
                                })),
                        ),
                )
            }))
            .into_any_element()
    }
}
