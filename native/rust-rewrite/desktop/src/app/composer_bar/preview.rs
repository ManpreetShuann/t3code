use super::*;
use crate::app::logic::attachments::{Kind, Source};
use gpui::{Image, ObjectFit, StyledImage, img};
use std::{io::Read, sync::Arc};

const TEXT_LIMIT: usize = 8192;

pub(super) enum Preview {
    Loading,
    Image(Arc<Image>),
    Text(String),
    Note(String),
}

fn text(bytes: &[u8]) -> Preview {
    let prefix = &bytes[..bytes.len().min(TEXT_LIMIT)];
    let visible = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() && bytes.len() > TEXT_LIMIT => {
            std::str::from_utf8(&prefix[..error.valid_up_to()]).unwrap_or_default()
        }
        _ => return Preview::Note("Binary file. Preview unavailable.".into()),
    };
    if visible.contains('\0') {
        return Preview::Note("Binary file. Preview unavailable.".into());
    }
    Preview::Text(if bytes.len() > TEXT_LIMIT {
        format!("{visible}\n… Preview truncated")
    } else {
        visible.into()
    })
}

fn read(attachment: Attachment) -> Preview {
    let limit = if attachment.kind == Kind::Image {
        attachments::MAX_IMAGE_BYTES
    } else {
        TEXT_LIMIT as u64
    };
    let bytes = match attachment.source {
        Source::Bytes(bytes) => bytes,
        Source::Path(path) => {
            let mut bytes = Vec::new();
            let result = std::fs::File::open(path).and_then(|file| {
                let meta = file.metadata()?;
                if !meta.is_file() || meta.len() != attachment.size {
                    return Err(std::io::Error::other("File changed. Attach it again."));
                }
                file.take(limit + 1).read_to_end(&mut bytes)
            });
            if let Err(error) = result {
                return Preview::Note(format!("Cannot preview this file. {error}"));
            }
            bytes
        }
    };
    if attachment.kind == Kind::Image {
        if bytes.len() as u64 == attachment.size
            && let Some(format) =
                crate::app::chat::thumbs::format_of(&attachment.mime, &attachment.name)
        {
            return Preview::Image(Arc::new(Image::from_bytes(format, bytes)));
        }
        return Preview::Note("Image preview unavailable.".into());
    }
    text(&bytes)
}

impl ComposerBar {
    pub(super) fn toggle_preview(&mut self, key: u64, cx: &mut Context<Self>) {
        if self.preview.as_ref().is_some_and(|(id, _)| *id == key) {
            self.preview = None;
        } else if let Some(file) = self
            .chosen
            .attachments
            .iter()
            .find(|a| a.key == key)
            .cloned()
        {
            self.preview = Some((key, Preview::Loading));
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move { read(file) })
                    .await;
                let _ = this.update(cx, |bar, cx| {
                    if let Some((id, state)) = bar.preview.as_mut()
                        && *id == key
                    {
                        *state = loaded;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn preview_element(
        &self,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (key, preview) = self.preview.as_ref()?;
        let file = self.chosen.attachments.iter().find(|a| a.key == *key)?;
        let content = match preview {
            Preview::Image(image) => img(image.clone())
                .w_full()
                .h(px(154.))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            Preview::Text(text) => div()
                .id("attachment-content")
                .max_h(px(154.))
                .overflow_y_scroll()
                .child(text.clone())
                .into_any_element(),
            Preview::Note(note) => div().child(note.clone()).into_any_element(),
            Preview::Loading => div().child("Loading preview…").into_any_element(),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded(px(METRICS.radius_md))
                .bg(rgba(theme.muted))
                .text_size(px(METRICS.text_xs))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(file.name.clone()))
                        .child(
                            div()
                                .text_color(rgba(theme.muted_foreground))
                                .child(file.mime.clone()),
                        )
                        .child(
                            div()
                                .id("attachment-close")
                                .cursor_pointer()
                                .child("Close")
                                .on_click(cx.listener(|bar, _, _, cx| {
                                    bar.preview = None;
                                    cx.notify();
                                })),
                        ),
                )
                .child(content)
                .into_any_element(),
        )
    }
}

#[test]
fn preview_bounds_text_at_a_utf8_boundary_and_skips_binary() {
    assert!(matches!(text(b"\0abc"), Preview::Note(_)));
    let body = format!("{}🌱", "a".repeat(TEXT_LIMIT - 1));
    assert!(
        matches!(text(body.as_bytes()), Preview::Text(s) if s.ends_with("Preview truncated") && !s.contains('�'))
    );
}
