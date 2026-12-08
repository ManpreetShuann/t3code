//! Opt-in, display-only view of one independently approved stored transcript.
use std::io::{self, IsTerminal};

use clap::Parser;
use gpui::{
    App, Application, Bounds, Context, ScrollHandle, SharedString, Window, WindowBounds,
    WindowOptions, div, point, prelude::*, px, rgb, size,
};
use t3_native_desktop::persisted_transcript::{SavedTranscript, TextRole};

#[derive(Parser)]
#[command(about = "Browse literal saved text from one approved copied original thread")]
struct Args {
    #[arg(long)]
    project_id: String,
    #[arg(long)]
    thread_id: String,
    #[arg(long)]
    headless: bool,
}

const PAGE: usize = 16;

fn main() -> Result<(), &'static str> {
    let args = Args::parse();
    let input = io::stdin();
    if input.is_terminal() {
        return Err("Provide one approved transcript frame through stdin.");
    }
    let snapshot = SavedTranscript::read_frame(input.lock(), &args.project_id, &args.thread_id)?;
    if args.headless {
        let rows = snapshot.items();
        if rows.len() != 2
            || !matches!(rows[0].role(), TextRole::User)
            || !matches!(rows[1].role(), TextRole::Assistant)
            || rows.iter().any(|item| item.text().is_empty())
        {
            return Err(
                "The headless saved-text fixture needs one user and one assistant message.",
            );
        }
        println!("Native copied thread verified two scoped saved text items.");
        return Ok(());
    }

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(920.), px(650.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        if cx
            .open_window(options, move |_, cx| {
                cx.new(|_| TranscriptView {
                    page: page_count(snapshot.items().len()) - 1,
                    snapshot,
                    scroll: ScrollHandle::new(),
                })
            })
            .is_err()
        {
            eprintln!("Could not open the read-only saved-text window.");
            cx.quit();
        } else {
            cx.activate(true);
        }
    });
    Ok(())
}

fn page_count(len: usize) -> usize {
    len.div_ceil(PAGE).max(1)
}

struct TranscriptView {
    page: usize,
    snapshot: SavedTranscript,
    scroll: ScrollHandle,
}

impl Render for TranscriptView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.snapshot.items();
        let count = page_count(rows.len());
        let start = self.page * PAGE;
        let end = (start + PAGE).min(rows.len());
        let messages = rows[start..end].iter().map(|item| {
            let (role, panel) = match item.role() {
                TextRole::User => ("You", 0x22374b),
                TextRole::Assistant => ("Assistant", 0x202b37),
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .p_4()
                .bg(rgb(panel))
                .child(div().text_sm().text_color(rgb(0xa7bbd0)).child(role))
                // Literal text is never parsed as markup, URLs, paths or commands.
                .child(div().text_sm().child(item.text().to_owned()))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x101723))
            .text_color(rgb(0xecf2f8))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .bg(rgb(0x192432))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x9eafc3))
                            .child("Copied original thread · Saved text only · Read only"),
                    )
                    .child(
                        div()
                            .text_2xl()
                            .truncate()
                            .child(self.snapshot.title().to_owned()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_5()
                    .py_3()
                    .child(page_button("text-older", "Older", false, self.page > 0, cx))
                    .child(page_button(
                        "text-newer",
                        "Newer",
                        true,
                        self.page + 1 < count,
                        cx,
                    ))
                    .child(div().text_sm().text_color(rgb(0x9eafc3)).child(format!(
                        "Page {} of {} · {} saved text items",
                        self.page + 1,
                        count,
                        rows.len()
                    ))),
            )
            .child(
                div()
                    .id("copied-thread-messages")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .px_5()
                    .pb_6()
                    .gap_3()
                    .when(rows.is_empty(), |panel| {
                        panel.child("No settled local plain-text messages in this copy.")
                    })
                    .children(messages),
            )
    }
}

fn page_button(
    id: &'static str,
    label: impl Into<SharedString>,
    newer: bool,
    enabled: bool,
    cx: &mut Context<TranscriptView>,
) -> impl IntoElement {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(if enabled { 0x2c4055 } else { 0x22303c }))
        .text_color(rgb(if enabled { 0xecf2f8 } else { 0x8794a3 }))
        .child(label.into())
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|style| style.bg(rgb(0x355471)))
                .on_click(cx.listener(move |view, _, _, cx| {
                    let target = if newer {
                        (view.page + 1).min(page_count(view.snapshot.items().len()) - 1)
                    } else {
                        view.page.saturating_sub(1)
                    };
                    if target != view.page {
                        view.page = target;
                        view.scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify();
                    }
                }))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagination_has_an_empty_state_and_never_exceeds_a_full_page() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(16), 1);
        assert_eq!(page_count(17), 2);
        assert_eq!(page_count(512), 32);
    }
}
