//! Image attachments in user messages: how the server hands one over and how
//! the thumbnails of `TimelineUserMessageRow.tsx` are laid out.
//!
//! The server mints a signed URL per attachment (`assets.createUrl`); the URL
//! is its own authorization, so the download carries no bearer token.

use std::{io::Read, time::Duration};

use gpui::ImageFormat;
use serde_json::{Value, json};

const MAX_BYTES: u64 = 25 * 1024 * 1024;

pub(crate) fn create_url_request(attachment_id: &str, name: &str, mime_type: &str) -> (&'static str, Value) {
    (
        "assets.createUrl",
        json!({"resource": {"_tag": "attachment", "attachmentId": attachment_id, "fileName": name, "mimeType": mime_type}}),
    )
}

pub(crate) fn relative_url(reply: &Value) -> Option<String> {
    let url = reply.get("relativeUrl")?.as_str()?;
    url.starts_with('/').then(|| url.to_owned())
}

pub(crate) fn format_of(mime_type: &str, name: &str) -> Option<ImageFormat> {
    let by_mime = match mime_type.to_ascii_lowercase().as_str() {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(ImageFormat::Jpeg),
        "image/webp" => Some(ImageFormat::Webp),
        "image/gif" => Some(ImageFormat::Gif),
        "image/svg+xml" => Some(ImageFormat::Svg),
        "image/bmp" => Some(ImageFormat::Bmp),
        "image/tiff" => Some(ImageFormat::Tiff),
        _ => None,
    };
    by_mime.or_else(|| {
        match name.rsplit('.').next()?.to_ascii_lowercase().as_str() {
            "png" => Some(ImageFormat::Png),
            "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
            "webp" => Some(ImageFormat::Webp),
            "gif" => Some(ImageFormat::Gif),
            "svg" => Some(ImageFormat::Svg),
            "bmp" => Some(ImageFormat::Bmp),
            "tif" | "tiff" => Some(ImageFormat::Tiff),
            _ => None,
        }
    })
}

/// Blocking; call it from a background task.
pub(crate) fn download(origin: &str, relative_url: &str) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(format!("{}{relative_url}", origin.trim_end_matches('/')))
        .call()
        .map_err(|error| format!("Could not reach the server for the image: {error}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("The server answered {status} for the image."));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("The image download was cut off: {error}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The image is too large to show.".into());
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Tile {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Layout {
    /// One image alone in its message: `h-48`, rounded-2xl.
    Lone,
    /// Images alone in their message: `w-80`, a one-pixel gutter, rounded-2xl.
    Collage { height: f32, tiles: Vec<Tile> },
    /// Images above the text in a bubble: `max-w-[210px] grid-cols-2 gap-2`, 4:3 tiles.
    Grid { tile_width: f32 },
}

pub(crate) const LONE_HEIGHT: f32 = 192.;
pub(crate) const COLLAGE_WIDTH: f32 = 320.;
pub(crate) const GRID_WIDTH: f32 = 210.;
pub(crate) const GRID_GAP: f32 = 8.;

pub(crate) fn layout(count: usize, standalone: bool) -> Layout {
    if !standalone {
        return Layout::Grid { tile_width: (GRID_WIDTH - GRID_GAP) / 2. };
    }
    if count <= 1 {
        return Layout::Lone;
    }
    let width = COLLAGE_WIDTH;
    let tile = |x, y, width, height| Tile { x, y, width, height };
    match count {
        2 => {
            let half = (width - 1.) / 2.;
            Layout::Collage { height: LONE_HEIGHT, tiles: vec![tile(0., 0., half, LONE_HEIGHT), tile(half + 1., 0., half, LONE_HEIGHT)] }
        }
        3 => {
            let available = width - 1.;
            let wide = available * 3. / 5.;
            let narrow = available - wide;
            let row = (LONE_HEIGHT - 1.) / 2.;
            Layout::Collage {
                height: LONE_HEIGHT,
                tiles: vec![
                    tile(0., 0., wide, LONE_HEIGHT),
                    tile(wide + 1., 0., narrow, row),
                    tile(wide + 1., row + 1., narrow, row),
                ],
            }
        }
        _ => {
            let half = (width - 1.) / 2.;
            let rows = count.div_ceil(2);
            let height = rows as f32 * 96. + (rows - 1) as f32;
            let tiles = (0..count)
                .map(|index| {
                    let y = (index / 2) as f32 * 97.;
                    if count % 2 == 1 && index == count - 1 {
                        tile(0., y, width, 96.)
                    } else if index % 2 == 0 {
                        tile(0., y, half, 96.)
                    } else {
                        tile(half + 1., y, half, 96.)
                    }
                })
                .collect();
            Layout::Collage { height, tiles }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[test]
    fn the_url_request_names_the_attachment_resource() {
        let (tag, payload) = create_url_request("a1", "shot.png", "image/png");
        assert_eq!(tag, "assets.createUrl");
        assert_eq!(payload["resource"]["_tag"], "attachment");
        assert_eq!(payload["resource"]["attachmentId"], "a1");
        assert_eq!(payload["resource"]["fileName"], "shot.png");
        assert_eq!(payload["resource"]["mimeType"], "image/png");
    }

    #[test]
    fn only_a_rooted_relative_url_is_followed() {
        assert_eq!(relative_url(&json!({"relativeUrl": "/api/assets/x.y/shot.png"})).as_deref(), Some("/api/assets/x.y/shot.png"));
        assert_eq!(relative_url(&json!({"relativeUrl": "https://evil/x"})), None);
        assert_eq!(relative_url(&json!({})), None);
    }

    #[test]
    fn formats_come_from_the_mime_type_then_the_extension() {
        assert_eq!(format_of("image/png", "x"), Some(ImageFormat::Png));
        assert_eq!(format_of("IMAGE/JPEG", "x"), Some(ImageFormat::Jpeg));
        assert_eq!(format_of("application/octet-stream", "photo.WEBP"), Some(ImageFormat::Webp));
        assert_eq!(format_of("application/octet-stream", "notes.txt"), None);
    }

    #[test]
    fn bubble_images_use_a_two_column_grid_and_alone_they_get_the_collage() {
        assert_eq!(layout(3, false), Layout::Grid { tile_width: 101. });
        assert_eq!(layout(1, true), Layout::Lone);
        let Layout::Collage { height, tiles } = layout(2, true) else { panic!() };
        assert_eq!(height, 192.);
        assert_eq!(tiles[0].width + 1. + tiles[1].width, 320.);
        let Layout::Collage { tiles, .. } = layout(3, true) else { panic!() };
        assert_eq!(tiles[0].height, 192.);
        assert_eq!(tiles[2].y, tiles[1].y + tiles[1].height + 1.);
        assert_eq!(tiles[2].y + tiles[2].height, 192.);
        let Layout::Collage { height, tiles } = layout(5, true) else { panic!() };
        assert_eq!(height, 3. * 96. + 2.);
        assert_eq!(tiles[4], Tile { x: 0., y: 194., width: 320., height: 96. });
    }

    #[test]
    fn a_download_returns_the_body_and_reports_other_statuses() {
        fn serve(status: &'static str, body: &'static [u8]) -> (String, thread::JoinHandle<String>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap();
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                String::from_utf8_lossy(&request[..read]).into_owned()
            });
            (origin, handle)
        }
        let (origin, handle) = serve("200 OK", b"\x89PNG");
        assert_eq!(download(&origin, "/api/assets/t.s/a.png").unwrap(), b"\x89PNG");
        let request = handle.join().unwrap();
        assert!(request.starts_with("GET /api/assets/t.s/a.png HTTP/1.1"));
        assert!(!request.to_ascii_lowercase().contains("authorization"));
        let (origin, handle) = serve("404 Not Found", b"");
        assert_eq!(download(&origin, "/x").unwrap_err(), "The server answered 404 for the image.");
        handle.join().unwrap();
    }
}
