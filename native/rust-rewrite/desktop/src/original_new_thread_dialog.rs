//! A private, offline title chooser. Only one bounded title can leave on
//! the supervisor's pipe. It never mounts a workspace or authenticates.
use std::{
    ffi::OsString,
    io::{self, Write},
};

use gpui::{
    App, Application, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance},
    composer::{self, Composer, SendRequested},
    project_data::validate_title,
};

const FLAG: &str = "--private-original-new-thread-title-window";

pub(crate) fn startup_selected(args: &[OsString]) -> Result<bool, ()> {
    if !args.iter().any(|arg| arg == FLAG) {
        return Ok(false);
    }
    match args {
        [only] if only == FLAG => Ok(true),
        _ => Err(()),
    }
}

fn selected_record(raw: &str) -> Result<String, &'static str> {
    let title = validate_title(raw)?;
    Ok(format!("{title}\n"))
}

struct TitleDialog {
    input: Entity<Composer>,
    error: Option<&'static str>,
    submitted: bool,
    cancel_focus: FocusHandle,
    create_focus: FocusHandle,
}

impl TitleDialog {
    fn submit(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if self.submitted || input.is_composing() {
            return;
        }
        let record = match selected_record(input.draft()) {
            Ok(record) => record,
            Err(_) => {
                self.error = Some("Enter a plain title of at most 160 UTF-8 bytes.");
                cx.notify();
                return;
            }
        };
        self.submitted = true;
        // A failed or incomplete write cannot authorize creation.
        let stdio = io::stdout();
        let mut writer = stdio.lock();
        if writer
            .write_all(record.as_bytes())
            .and_then(|()| writer.flush())
            .is_err()
        {
            eprintln!("Could not return the selected thread title.");
            std::process::exit(1);
        }
        cx.quit();
    }
}

fn activate_button(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.modifiers.number_of_modifiers() == 0
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

impl Render for TitleDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if !event.is_held
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && !view.input.read(cx).is_composing()
                {
                    cx.stop_propagation();
                    cx.quit();
                }
            }))
            .child(div().text_lg().child("New thread"))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Name a thread in the disposable Rust preview."),
            )
            .child(self.input.clone())
            .when_some(self.error, |view, error| {
                view.child(div().text_sm().text_color(rgb(palette.error)).child(error))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("cancel-original-title")
                            .track_focus(&self.cancel_focus)
                            .tab_stop(true)
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(rgba(palette.border_rgba))
                            .child("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.quit()))
                            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                                if view.cancel_focus.is_focused(window) && activate_button(event) {
                                    cx.stop_propagation();
                                    cx.quit();
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("create-original-title")
                            .track_focus(&self.create_focus)
                            .tab_stop(true)
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette.action))
                            .text_color(rgb(palette.action_foreground))
                            .child("Create thread")
                            .on_click(cx.listener(|view, _, _, cx| view.submit(cx)))
                            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                                if view.create_focus.is_focused(window) && activate_button(event) {
                                    cx.stop_propagation();
                                    view.submit(cx);
                                }
                            })),
                    ),
            )
    }
}

pub(crate) fn run() {
    Application::new().run(|cx: &mut App| {
        appearance::install(cx, Appearance::System);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(490.), px(300.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — New Thread".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| {
                    let input = cx.new(|cx| Composer::with_placeholder("Thread title", false, cx));
                    cx.subscribe_in(
                        &input,
                        window,
                        |view: &mut TitleDialog, _, _: &SendRequested, _, cx| {
                            view.submit(cx);
                        },
                    )
                    .detach();
                    input.read(cx).focus(window);
                    TitleDialog {
                        input,
                        error: None,
                        submitted: false,
                        cancel_focus: cx.focus_handle(),
                        create_focus: cx.focus_handle(),
                    }
                })
            },
        );
        if opened.is_ok() {
            cx.activate(true);
        } else {
            eprintln!("Could not open the new thread dialog.");
            std::process::exit(1);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_contains_only_one_valid_title() {
        assert_eq!(
            selected_record("  A new thread  "),
            Ok("A new thread\n".into())
        );
        assert!(selected_record("  ").is_err());
        assert!(selected_record("first\nsecond").is_err());
        assert!(selected_record(&"é".repeat(81)).is_err());
    }

    #[test]
    fn dialog_startup_cannot_combine_with_the_app() {
        let parse = |args: &[&str]| {
            startup_selected(&args.iter().copied().map(OsString::from).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]), Ok(false));
        assert_eq!(parse(&[FLAG]), Ok(true));
        assert_eq!(parse(&[FLAG, "--app"]), Err(()));
    }
}
