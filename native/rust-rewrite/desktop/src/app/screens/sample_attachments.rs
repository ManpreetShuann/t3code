//! Read-only sample message attachments; metadata is the entire fixture.
use crate::{
    app::{
        AppState, Screen,
        theme::{self, METRICS, Theme},
    },
    sample_attachment_data::{self, AttachmentRow, Availability, MimeFamily},
};
use gpui::{
    Context, Div, FontWeight, IntoElement, Render, Window, div, prelude::*, px, relative, rgba,
};

fn availability_copy(availability: Availability, image: bool) -> &'static str {
    match (availability, image) {
        (Availability::MetadataOnly, true) => "Preview not bundled",
        (Availability::MetadataOnly, false) => "File contents not bundled",
        (Availability::Unavailable, true) => "Preview unavailable",
        (Availability::Unavailable, false) => "File unavailable",
    }
}
fn subtitle(row: &AttachmentRow) -> String {
    format!("{} · {}", row.family.label(), row.size_label())
}
fn image_card(theme: Theme, row: &AttachmentRow) -> impl IntoElement {
    div()
        .id(row.id)
        .flex()
        .flex_col()
        .gap_1()
        .w(px(210.))
        .max_w(relative(1.))
        .child(
            div()
                .h(px(157.5))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .px_2()
                .rounded(px(METRICS.radius_lg))
                .border_1()
                .border_color(rgba(theme.border))
                .bg(rgba(theme.card))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .truncate()
                        .text_size(px(METRICS.text_sm))
                        .child(row.name),
                )
                .child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(availability_copy(row.availability, true)),
                ),
        )
        .child(
            div()
                .px_2()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(subtitle(row)),
        )
}
fn file_card(theme: Theme, row: &AttachmentRow) -> impl IntoElement {
    div()
        .id(row.id)
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(METRICS.radius_lg))
        .border_1()
        .border_color(rgba(theme.border))
        .bg(rgba(theme.card))
        .child(
            div()
                .flex_shrink_0()
                .px_1()
                .py_1()
                .rounded_md()
                .bg(rgba(theme.muted))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(row.family.label()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .truncate()
                        .text_size(px(METRICS.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .child(row.name),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(availability_copy(row.availability, false)),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(row.size_label()),
        )
}
fn attachment_group(theme: Theme, rows: &'static [AttachmentRow]) -> Div {
    let images = rows
        .iter()
        .filter(|row| matches!(row.family, MimeFamily::Image));
    let files = rows
        .iter()
        .filter(|row| !matches!(row.family, MimeFamily::Image));
    div()
        .w(px(360.))
        .max_w(relative(1.))
        .flex()
        .flex_col()
        .items_end()
        .gap_2()
        .children(images.map(|row| image_card(theme, row)))
        .children(files.map(|row| file_card(theme, row)))
}
pub(crate) struct View;
impl Screen for View {
    const ID: &'static str = "sample-attachments";
    const TITLE: &'static str = "Attachments";
    fn open(_: &AppState, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self
    }
}
impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let rows = sample_attachment_data::rows();
        div().id("sample-attachments-scroll").size_full().min_h_0().overflow_y_scroll()
            .bg(rgba(theme.background)).text_color(rgba(theme.foreground))
            .child(div().w_full().max_w(px(768.)).mx_auto().px_4().py_6()
                .flex().flex_col().gap_4()
                .child(div().flex().flex_col().gap_1()
                    .child(div().text_size(px(METRICS.text_base)).font_weight(FontWeight::SEMIBOLD).child("Sample attachments"))
                    .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Bundled metadata only. Files can’t be opened or uploaded here.")))
                .child(div().flex().flex_col().items_end().gap_2()
                    .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("You · sample message"))
                    .child(div().max_w(relative(0.8)).px_3().py_2().rounded(px(METRICS.radius_xl))
                        .bg(rgba(theme.message_surface)).text_color(rgba(theme.message_foreground)).text_size(px(METRICS.text_sm)).child("Here are the files for review."))
                    .when(!rows.is_empty(), |message| message.child(attachment_group(theme, rows)))
                    .when(rows.is_empty(), |message| message.child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("No sample attachment metadata is available.")))))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_fixture_does_not_claim_to_have_a_preview() {
        assert_eq!(
            availability_copy(Availability::MetadataOnly, true),
            "Preview not bundled"
        );
        assert_eq!(
            availability_copy(Availability::MetadataOnly, false),
            "File contents not bundled"
        );
        assert_eq!(
            availability_copy(Availability::Unavailable, true),
            "Preview unavailable"
        );
        assert_eq!(
            availability_copy(Availability::Unavailable, false),
            "File unavailable"
        );
        assert_eq!(
            subtitle(&sample_attachment_data::rows()[0]),
            "Image · 48 KB"
        );
    }
}
