//! Plain UTF-8 editing through the current workspace service. Drafts are
//! memory-only and scoped by server, checkout and path across tab switches.
use std::collections::HashMap;

use gpui::{Global, KeyDownEvent, prelude::FluentBuilder};

use crate::composer::{FILE_EDIT_LIMIT, FileEditRejected};

use super::*;

#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    origin: String,
    cwd: String,
    path: String,
}

#[derive(Default)]
struct Drafts(HashMap<Key, (Rc<Preview>, String)>);
impl Global for Drafts {}

pub(super) struct Edit {
    key: Key,
    base: Rc<Preview>,
    input: Entity<Composer>,
    saving: bool,
    discard: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

fn editable(preview: &Preview) -> bool {
    !preview.read_only
        && !preview.truncated
        && preview.bytes <= FILE_EDIT_LIMIT as u64
        && matches!(
            preview.bytes.checked_sub(preview.text.len() as u64),
            Some(0 | 3)
        )
        && !preview.text.starts_with('\u{feff}')
        && !preview.text.contains('\0')
}

// Keep CRLF on disk. Mixed endings are left verbatim for existing lines.
fn input_text(text: &str) -> String {
    if uses_crlf(text) {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    }
}

fn uses_crlf(text: &str) -> bool {
    text.contains("\r\n") && !text.replace("\r\n", "").contains(['\n', '\r'])
}

fn output_text(base: &str, text: &str) -> String {
    if uses_crlf(base) {
        text.replace('\n', "\r\n")
    } else {
        text.to_owned()
    }
}

impl FilesPanel {
    fn key(&self, path: &str, cx: &App) -> Option<Key> {
        Some(Key {
            origin: self.store.read(cx).origin.clone(),
            cwd: self.workspace.as_ref()?.0.clone(),
            path: path.to_owned(),
        })
    }

    pub(super) fn can_edit(&self) -> bool {
        matches!(&self.opened, Some(Opened::Ready { preview, .. }) if editable(preview))
    }

    pub(super) fn has_draft(&self, path: &str, cx: &App) -> bool {
        self.key(path, cx).is_some_and(|key| {
            cx.try_global::<Drafts>()
                .is_some_and(|d| d.0.contains_key(&key))
        })
    }

    pub(super) fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Opened::Ready { preview, .. }) = &self.opened else {
            return;
        };
        let Some(key) = self.key(&preview.path, cx) else {
            return;
        };
        if !editable(preview) {
            return;
        }
        let (base, text) = cx
            .default_global::<Drafts>()
            .0
            .get(&key)
            .cloned()
            .unwrap_or_else(|| (Rc::new(preview.clone()), input_text(&preview.text)));
        let error = (base.as_ref() != preview)
            .then(|| "This file changed on disk. Copy your draft before discarding it.".into());
        let input = cx.new(Composer::file_editor);
        input.update(cx, |input, cx| {
            input.set_draft(&text, cx);
            input.focus(window);
        });
        let subscriptions = vec![
            cx.observe(&input, |panel, _, cx| panel.remember_edit(cx)),
            cx.subscribe(&input, |panel, _, _: &FileEditRejected, cx| {
                if let Some(edit) = &mut panel.edit {
                    edit.error = Some(
                        "Edit rejected. Files must stay under 128 KiB and contain no NUL bytes."
                            .into(),
                    );
                    cx.notify();
                }
            }),
        ];
        self.edit = Some(Edit {
            key,
            base,
            input,
            saving: false,
            discard: false,
            error,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    pub(super) fn remember_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        let draft = edit.input.read(cx).draft();
        let dirty = draft != input_text(&edit.base.text);
        let saved = if dirty { Some(draft.to_owned()) } else { None };
        let drafts = &mut cx.default_global::<Drafts>().0;
        if let Some(text) = saved {
            drafts.insert(edit.key.clone(), (Rc::clone(&edit.base), text));
        } else {
            drafts.remove(&edit.key);
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, dark: bool, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        if edit.saving {
            return;
        }
        if !edit.discard && edit.input.read(cx).draft() != input_text(&edit.base.text) {
            edit.discard = true;
        } else {
            let path = edit.key.path.clone();
            cx.default_global::<Drafts>().0.remove(&edit.key);
            self.edit = None;
            self.open_file(path, dark, cx);
        }
        cx.notify();
    }

    fn save_edit(&mut self, dark: bool, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        if edit.saving || edit.input.read(cx).is_composing() {
            return;
        }
        let Some(client) = self.store.read(cx).client() else {
            edit.error = Some("Reconnect to save this file.".into());
            cx.notify();
            return;
        };
        let key = edit.key.clone();
        let base = Rc::clone(&edit.base);
        let text = output_text(&base.text, edit.input.read(cx).draft());
        if text == base.text {
            return;
        }
        if text.starts_with('\u{feff}')
            || text.len() as u64 + (base.bytes - base.text.len() as u64) > FILE_EDIT_LIMIT as u64
        {
            edit.error = Some(
                "Remove the leading byte order mark or reduce the file to 128 KiB before saving."
                    .into(),
            );
            cx.notify();
            return;
        }
        if self.store.read(cx).origin != key.origin
            || workspace_of(self.store.read(cx))
                .as_ref()
                .map(|pair| &pair.0)
                != Some(&key.cwd)
        {
            edit.error = Some("Reopen the original workspace to save this file.".into());
            cx.notify();
            return;
        }
        edit.error = None;
        edit.discard = false;
        edit.saving = true;
        edit.input
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let input = edit.input.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: Result<(), String> = async {
                // The existing RPC has no revision field. Re-read before writing
                // so a stale preview never knowingly replaces a newer file.
                let (method, payload) = files::read_request(&key.cwd, &key.path);
                let current = client
                    .request(method, payload)
                    .recv()
                    .await
                    .map_err(|e| failure_message(&e))?;
                let current = files::parse_preview(&key.path, &current)
                    .ok_or_else(|| "Could not verify the current file.".to_owned())?;
                if current.text == text && editable(&current) {
                    return Ok(());
                }
                if current != *base {
                    return Err(
                        "File changed on disk. Copy your draft before discarding it to reload."
                            .into(),
                    );
                }
                let (method, payload) = files::write_request(&key.cwd, &key.path, &text);
                client
                    .request(method, payload)
                    .recv()
                    .await
                    .map_err(|e| failure_message(&e))?;
                Ok(())
            }
            .await;
            let _ = this.update(cx, |panel, cx| {
                let Some(edit) = panel.edit.as_mut().filter(|edit| edit.input == input) else {
                    return;
                };
                edit.saving = false;
                input.update(cx, |input, cx| input.set_pending(false, false, cx));
                match result {
                    Ok(()) => {
                        cx.default_global::<Drafts>().0.remove(&key);
                        panel.edit = None;
                        panel.open_file(key.path, dark, cx);
                    }
                    Err(message) => edit.error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn editor_body(
        &self,
        theme: Theme,
        fonts: &ChatFonts,
        dark: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let edit = self.edit.as_ref()?;
        let dirty = edit.input.read(cx).draft() != input_text(&edit.base.text);
        let status = if edit.saving {
            "Saving…"
        } else if dirty {
            "Unsaved"
        } else {
            "Editing"
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_2()
                .p_2()
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    let key = &event.keystroke;
                    if key.key == "s" && (key.modifiers.platform || key.modifiers.control) {
                        view.save_edit(dark, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.crumbs(&edit.key.path, theme)),
                        )
                        .child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.muted_foreground))
                                .child(status),
                        )
                        .when(!edit.saving, |row| {
                            row.child(
                                widgets::ghost(
                                    "cancel-edit",
                                    if edit.discard && dirty {
                                        "Discard changes"
                                    } else {
                                        "Cancel"
                                    },
                                    theme,
                                )
                                .on_click(
                                    cx.listener(move |view, _, _, cx| view.cancel_edit(dark, cx)),
                                ),
                            )
                        })
                        .when(dirty && !edit.saving, |row| {
                            row.child(widgets::ghost("save-edit", "Save", theme).on_click(
                                cx.listener(move |view, _, _, cx| view.save_edit(dark, cx)),
                            ))
                        }),
                )
                .children(edit.error.clone().map(|message| {
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.error))
                        .child(message)
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .font_family(fonts.mono.clone())
                        .text_size(px(CODE_SIZE))
                        .child(edit.input.clone()),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_preserves_crlf_and_trailing_newline() {
        let base = "one\r\ntwo\r\n";
        assert_eq!(output_text(base, &input_text(base)), base);
        assert_eq!(output_text(base, "new\nline"), "new\r\nline");
        assert_eq!(output_text("lf\n", "new\n"), "new\n");
    }

    #[test]
    fn only_complete_writable_files_can_be_edited() {
        let mut p = Preview {
            path: "a".into(),
            text: "abc".into(),
            bytes: 3,
            truncated: false,
            read_only: false,
        };
        assert!(editable(&p));
        p.truncated = true;
        assert!(!editable(&p));
        p.truncated = false;
        p.read_only = true;
        assert!(!editable(&p));
        p.read_only = false;
        p.bytes = 10;
        assert!(!editable(&p));
    }
}
