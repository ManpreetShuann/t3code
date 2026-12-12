//! Bounded, single-frame image previews. Decode off the UI thread and pass
//! premapped BGRA pixels to GPUI so GIFs never expand into unbounded frames.
use std::{io::Cursor, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use image::{Frame, ImageFormat, ImageReader, Limits};
use serde_json::Value;

pub(super) struct Raster {
    pub image: Arc<RenderImage>,
    pub meta: String,
}

pub(super) fn decode(reply: Value) -> Result<Raster, &'static str> {
    const INVALID: &str = "This image could not be decoded.";
    const LIMIT: &str = "Image preview supports files up to 1 MiB and 16 megapixels.";
    if reply["truncated"] == true { return Err(LIMIT); }
    let encoded = reply["imageBase64"].as_str().ok_or(INVALID)?;
    let bytes = STANDARD.decode(encoded).map_err(|_| INVALID)?;
    if bytes.len() > 1024 * 1024 { return Err(LIMIT); }
    let format = match reply["mimeType"].as_str() {
        Some("image/png") => ImageFormat::Png,
        Some("image/jpeg") => ImageFormat::Jpeg,
        Some("image/webp") => ImageFormat::WebP,
        Some("image/gif") => ImageFormat::Gif,
        _ => return Err(INVALID),
    };
    let reader = || ImageReader::with_format(Cursor::new(&bytes), format);
    let (w, h) = reader().into_dimensions().map_err(|_| INVALID)?;
    if u64::from(w) * u64::from(h) > 16_000_000 || w.max(h) > 8192 { return Err(LIMIT); }
    let mut input = reader();
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    input.limits(limits);
    let mut buffer = input.decode().map_err(|_| INVALID)?.into_rgba8();
    for pixel in buffer.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Raster {
        image: Arc::new(RenderImage::new(vec![Frame::new(buffer)])),
        meta: format!("{w} × {h} · {}", super::style_bytes(bytes.len() as u64)),
    })
}

#[test]
fn image_previews_check_headers_and_truncation() {
    use serde_json::json;
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(3,2).write_to(&mut bytes,ImageFormat::Png).unwrap();
    let mut reply = json!({"mimeType":"image/png","imageBase64":STANDARD.encode(bytes.into_inner())});
    assert!(decode(reply.clone()).unwrap().meta.starts_with("3 × 2"));
    reply["truncated"] = json!(true);
    assert!(decode(reply).is_err());
    assert!(decode(json!({"mimeType":"image/png","imageBase64":"AAAA"})).is_err());
}
