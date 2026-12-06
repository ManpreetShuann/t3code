//! The request payloads of the preview methods, decoded as the original
//! `packages/contracts/src/preview.ts` schemas decode them.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::decode::{
    Decoded, boolean, bounded, bounded_array, bounded_string, int, int_between, invalid, literal,
    number_literal, object, optional, required, string, trimmed,
};

/// `PREVIEW_URL_MAX_LENGTH`.
pub const URL_MAX_LENGTH: usize = 2_048;
/// `PREVIEW_TITLE_MAX_LENGTH`.
const TITLE_MAX_LENGTH: usize = 512;
/// `PreviewTabId`'s bound.
const TAB_ID_MAX_LENGTH: usize = 128;
/// `BrowserProfileId`'s bound.
const PROFILE_ID_MAX_LENGTH: usize = 64;
/// `BROWSER_PROFILE_NAME_MAX_LENGTH`.
const PROFILE_NAME_MAX_LENGTH: usize = 48;
/// `BROWSER_PROFILE_MAX_COUNT`.
const PROFILE_MAX_COUNT: usize = 24;
/// `CONFIGURED_LOCAL_SERVER_URLS_MAX_ITEMS`.
pub const CONFIGURED_URLS_MAX_ITEMS: usize = 32;
const VIEWPORT_MIN_DIMENSION: i64 = 240;
const VIEWPORT_MAX_DIMENSION: i64 = 3840;
const VIEWPORT_MAX_AREA: i64 = 3840 * 2160;

const RUNTIMES: &[&str] = &["desktop", "server"];
const APPEARANCES: &[&str] = &["system", "light", "dark"];
const CLEAR_TARGETS: &[&str] = &["cookies", "cache"];
const PROFILE_KINDS: &[&str] = &["persistent", "incognito"];
const THEME_APPEARANCES: &[&str] = &["dark", "light"];

/// `PREVIEW_ZOOM_LEVELS`.
const ZOOM_LEVELS: &[f64] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// `BROWSER_RECORDING_FRAME_RATES`.
const RECORDING_FRAME_RATES: &[f64] = &[30.0, 60.0];

/// `StoredPreviewViewportPresetId`: the current ids and the legacy ones a
/// stored setting can still carry.
const VIEWPORT_PRESET_IDS: &[&str] = &[
    "iphone-se",
    "iphone-xr",
    "iphone-12-pro",
    "iphone-14-pro-max",
    "pixel-7",
    "samsung-galaxy-s8-plus",
    "samsung-galaxy-s20-ultra",
    "ipad-mini",
    "ipad-air",
    "ipad-pro",
    "surface-pro-7",
    "surface-duo",
    "galaxy-z-fold-5",
    "asus-zenbook-fold",
    "samsung-galaxy-a51-71",
    "nest-hub",
    "nest-hub-max",
    "desktop-1920x1080",
    "desktop-1440x900",
    "laptop-1366x768",
    "laptop-1280x800",
    "ipad-pro-11",
    "iphone-15-pro",
    "pixel-8",
    "galaxy-s24",
];

/// `BrowserProfileId`: no control characters, so a client cache key cannot be
/// split into another partition.
fn profile_id(value: &Value, path: &str) -> Decoded<String> {
    let id = bounded(value, path, PROFILE_ID_MAX_LENGTH)?;
    if id.chars().any(|c| c.is_control()) {
        return invalid(path, "an id without control characters");
    }
    Ok(id)
}

fn url(value: &Value, path: &str) -> Decoded<String> {
    bounded(value, path, URL_MAX_LENGTH)
}

fn tab_id(value: &Value, path: &str) -> Decoded<String> {
    bounded(value, path, TAB_ID_MAX_LENGTH)
}

/// `PreviewViewportSetting`, re-encoded as the original stores it.
fn viewport(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let tag = required(map, path, "_tag", |value, path| {
        literal(value, path, &["fill", "freeform", "preset"])
    })?;
    if tag == "fill" {
        return Ok(json!({"_tag": "fill"}));
    }
    let width = required(map, path, "width", |value, path| {
        int_between(value, path, VIEWPORT_MIN_DIMENSION, VIEWPORT_MAX_DIMENSION)
    })?;
    let height = required(map, path, "height", |value, path| {
        int_between(value, path, VIEWPORT_MIN_DIMENSION, VIEWPORT_MAX_DIMENSION)
    })?;
    if width * height > VIEWPORT_MAX_AREA {
        return invalid(
            path,
            &format!("a viewport area of at most {VIEWPORT_MAX_AREA} pixels"),
        );
    }
    if tag == "freeform" {
        return Ok(json!({"_tag": "freeform", "width": width, "height": height}));
    }
    let preset = required(map, path, "presetId", |value, path| {
        literal(value, path, VIEWPORT_PRESET_IDS)
    })?;
    Ok(json!({
        "_tag": "preset",
        "width": width,
        "height": height,
        "presetId": preset,
    }))
}

/// `PreviewNavStatus`, re-encoded so the snapshot and the `failed` event carry
/// exactly the members the contract names.
fn nav_status(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let tag = required(map, path, "_tag", |value, path| {
        literal(value, path, &["Idle", "Loading", "Success", "LoadFailed"])
    })?;
    if tag == "Idle" {
        return Ok(json!({"_tag": "Idle"}));
    }
    let status_url = required(map, path, "url", url)?;
    let title = required(map, path, "title", |value, path| {
        bounded_string(value, path, TITLE_MAX_LENGTH)
    })?;
    if tag != "LoadFailed" {
        return Ok(json!({"_tag": tag, "url": status_url, "title": title}));
    }
    let code = required(map, path, "code", int)?;
    let description = required(map, path, "description", string)?;
    let mut status = Map::new();
    status.insert("_tag".into(), json!(tag));
    status.insert("url".into(), json!(status_url));
    status.insert("title".into(), json!(title));
    status.insert("code".into(), json!(code));
    status.insert("description".into(), json!(description));
    if let Some(download) = optional(map, path, "download", |value, path| {
        let map = object(value, path)?;
        Ok(json!({
            "id": required(map, path, "id", string)?,
            "fileName": required(map, path, "fileName", string)?,
        }))
    })? {
        status.insert("download".into(), download);
    }
    Ok(Value::Object(status))
}

/// `PreviewOpenInput`, plus the `automationOwner` the server browser passes in
/// process for a tab it drives.
pub struct OpenInput {
    pub thread_id: String,
    pub url: Option<String>,
    pub viewport: Option<Value>,
    pub profile_id: Option<String>,
    pub runtime: Option<String>,
    pub color_scheme: Option<String>,
    pub zoom_factor: Option<f64>,
    pub reveal: Option<bool>,
    pub automation_owner: Option<String>,
}

pub fn open(payload: &Value) -> Decoded<OpenInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(OpenInput {
        thread_id: required(map, path, "threadId", trimmed)?,
        url: optional(map, path, "url", url)?,
        viewport: optional(map, path, "viewport", viewport)?,
        profile_id: optional(map, path, "profileId", profile_id)?,
        runtime: optional(map, path, "runtime", |value, path| {
            literal(value, path, RUNTIMES)
        })?
        .map(str::to_owned),
        color_scheme: optional(map, path, "colorScheme", |value, path| {
            literal(value, path, APPEARANCES)
        })?
        .map(str::to_owned),
        zoom_factor: optional(map, path, "zoomFactor", |value, path| {
            number_literal(value, path, ZOOM_LEVELS)
        })?,
        reveal: optional(map, path, "reveal", boolean)?,
        automation_owner: None,
    })
}

/// `PreviewReportStatusInput`.
pub struct ReportStatusInput {
    pub thread_id: String,
    pub tab_id: String,
    pub nav_status: Value,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

pub fn report_status(payload: &Value) -> Decoded<ReportStatusInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(ReportStatusInput {
        thread_id: required(map, path, "threadId", trimmed)?,
        tab_id: required(map, path, "tabId", tab_id)?,
        nav_status: required(map, path, "navStatus", nav_status)?,
        can_go_back: required(map, path, "canGoBack", boolean)?,
        can_go_forward: required(map, path, "canGoForward", boolean)?,
    })
}

/// `PreviewResizeInput`.
pub struct ResizeInput {
    pub thread_id: String,
    pub tab_id: String,
    pub viewport: Value,
}

pub fn resize(payload: &Value) -> Decoded<ResizeInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(ResizeInput {
        thread_id: required(map, path, "threadId", trimmed)?,
        tab_id: required(map, path, "tabId", tab_id)?,
        viewport: required(map, path, "viewport", viewport)?,
    })
}

/// `PreviewAdjustInput`.
pub struct AdjustInput {
    pub thread_id: String,
    pub tab_id: String,
    pub color_scheme: Option<String>,
    pub zoom_factor: Option<f64>,
    pub hard_reload: Option<bool>,
    pub clear: Option<String>,
}

pub fn adjust(payload: &Value) -> Decoded<AdjustInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(AdjustInput {
        thread_id: required(map, path, "threadId", trimmed)?,
        tab_id: required(map, path, "tabId", tab_id)?,
        color_scheme: optional(map, path, "colorScheme", |value, path| {
            literal(value, path, APPEARANCES)
        })?
        .map(str::to_owned),
        zoom_factor: optional(map, path, "zoomFactor", |value, path| {
            number_literal(value, path, ZOOM_LEVELS)
        })?,
        hard_reload: optional(map, path, "hardReload", boolean)?,
        clear: optional(map, path, "clear", |value, path| {
            literal(value, path, CLEAR_TARGETS)
        })?
        .map(str::to_owned),
    })
}

/// `PreviewCloseInput`; also `PreviewListInput`, whose tab is always absent.
pub struct CloseInput {
    pub thread_id: String,
    pub tab_id: Option<String>,
}

pub fn close(payload: &Value) -> Decoded<CloseInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(CloseInput {
        thread_id: required(map, path, "threadId", trimmed)?,
        tab_id: optional(map, path, "tabId", tab_id)?,
    })
}

pub fn list(payload: &Value) -> Decoded<String> {
    let map = object(payload, "payload")?;
    required(map, "", "threadId", trimmed)
}

pub fn clear_profile(payload: &Value) -> Decoded<String> {
    let map = object(payload, "payload")?;
    required(map, "", "profileId", profile_id)
}

/// `PreviewReportProfilesInput`.
pub struct ReportProfilesInput {
    /// Each profile as `{id, name, kind}`, in the order reported.
    pub profiles: Vec<Value>,
    pub default_profile_id: String,
    pub recording_frame_rate: Option<f64>,
}

pub fn report_profiles(payload: &Value) -> Decoded<ReportProfilesInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(ReportProfilesInput {
        profiles: required(map, path, "profiles", |value, path| {
            bounded_array(value, path, PROFILE_MAX_COUNT, |item, path| {
                let fields = object(item, path)?;
                Ok(json!({
                    "id": required(fields, path, "id", profile_id)?,
                    "name": required(fields, path, "name", |value, path| bounded(
                        value,
                        path,
                        PROFILE_NAME_MAX_LENGTH
                    ))?,
                    "kind": required(fields, path, "kind", |value, path| literal(
                        value,
                        path,
                        PROFILE_KINDS
                    ))?,
                }))
            })
        })?,
        default_profile_id: required(map, path, "defaultProfileId", profile_id)?,
        recording_frame_rate: optional(map, path, "recordingFrameRate", |value, path| {
            number_literal(value, path, RECORDING_FRAME_RATES)
        })?,
    })
}

/// `PreviewStopLocalServerInput`.
pub struct StopLocalServerInput {
    pub pid: i64,
    pub port: i64,
}

pub fn stop_local_server(payload: &Value) -> Decoded<StopLocalServerInput> {
    let map = object(payload, "payload")?;
    let path = "";
    Ok(StopLocalServerInput {
        pid: required(map, path, "pid", |value, path| {
            int_between(value, path, 1, i64::MAX)
        })?,
        port: required(map, path, "port", |value, path| {
            int_between(value, path, 1, 65_535)
        })?,
    })
}

/// `Schema.Struct({})`, which accepts any object and nothing else.
pub fn empty(payload: &Value) -> Decoded<()> {
    object(payload, "payload").map(|_| ())
}

/// `{ configuredUrls?: ConfiguredLocalServerUrls }`.
pub fn configured_urls(payload: &Value) -> Decoded<Vec<String>> {
    let map = object(payload, "payload")?;
    Ok(optional(map, "", "configuredUrls", |value, path| {
        bounded_array(value, path, CONFIGURED_URLS_MAX_ITEMS, url)
    })?
    .unwrap_or_default())
}

/// `HtmlPreviewColor`'s pattern, which bounds what a theme can inject into the
/// HTML renderer's CSS variables.
static COLOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:#[\da-f]{3,8}|[a-z]+|(?:rgba?|hsla?|oklch|oklab|lch|lab|hwb|color)\([a-z\d.,%+ /-]+\))$",
    )
    .expect("the color pattern is valid")
});

static COLOR_VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^--[a-z0-9-]{1,40}$").expect("the variable pattern is valid"));

/// `{ threadId, theme }` of `subscribeHtmlPreviewTheme`.
pub struct HtmlThemeInput {
    pub thread_id: String,
    /// `{appearance, colors}`, as the HTML renderer reads it.
    pub theme: Value,
}

pub fn html_theme(payload: &Value) -> Decoded<HtmlThemeInput> {
    let map = object(payload, "payload")?;
    let path = "";
    let thread_id = required(map, path, "threadId", trimmed)?;
    let theme = required(map, path, "theme", |value, path| {
        let fields = object(value, path)?;
        let appearance = required(fields, path, "appearance", |value, path| {
            literal(value, path, THEME_APPEARANCES)
        })?;
        let colors = required(fields, path, "colors", |value, path| {
            let entries = object(value, path)?;
            if entries.len() > 48 {
                return invalid(path, "at most 48 colors");
            }
            let mut colors = Map::new();
            for (name, value) in entries {
                if !COLOR_VARIABLE.is_match(name) {
                    return invalid(path, "CSS variable names such as --text-primary");
                }
                let color = bounded_string(value, &format!("{path}.{name}"), 96)?;
                if !COLOR.is_match(&color) {
                    return invalid(&format!("{path}.{name}"), "a CSS color");
                }
                colors.insert(name.clone(), json!(color));
            }
            Ok(Value::Object(colors))
        })?;
        Ok(json!({"appearance": appearance, "colors": colors}))
    })?;
    Ok(HtmlThemeInput { thread_id, theme })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fill_viewport_drops_any_dimensions_sent_with_it() {
        let decoded = viewport(&json!({"_tag": "fill", "width": 400, "height": 400}), "v").unwrap();
        assert_eq!(decoded, json!({"_tag": "fill"}));
    }

    #[test]
    fn a_viewport_over_the_area_limit_is_refused() {
        let over = json!({"_tag": "freeform", "width": 3840, "height": 3840});
        assert!(viewport(&over, "v").is_err());
        let under = json!({"_tag": "freeform", "width": 3840, "height": 2160});
        assert!(viewport(&under, "v").is_ok());
    }

    #[test]
    fn a_dimension_below_the_minimum_is_refused() {
        let small = json!({"_tag": "freeform", "width": 239, "height": 400});
        assert!(viewport(&small, "v").is_err());
    }

    #[test]
    fn a_legacy_preset_id_still_decodes() {
        let legacy =
            json!({"_tag": "preset", "width": 1440, "height": 900, "presetId": "desktop-1440x900"});
        assert!(viewport(&legacy, "v").is_ok());
    }

    #[test]
    fn a_load_failure_keeps_its_download() {
        let status = json!({
            "_tag": "LoadFailed",
            "url": "https://example.com/f.zip",
            "title": "",
            "code": -3,
            "description": "aborted",
            "download": {"id": "d1", "fileName": "f.zip"},
            "extra": true,
        });
        let decoded = nav_status(&status, "navStatus").unwrap();
        assert_eq!(decoded["download"]["fileName"], json!("f.zip"));
        assert!(decoded.get("extra").is_none());
    }

    #[test]
    fn an_unknown_zoom_step_is_refused() {
        let payload = json!({"threadId": "t", "tabId": "tab_1", "zoomFactor": 1.2});
        assert!(adjust(&payload).is_err());
        let payload = json!({"threadId": "t", "tabId": "tab_1", "zoomFactor": 1.25});
        assert_eq!(adjust(&payload).unwrap().zoom_factor, Some(1.25));
    }

    #[test]
    fn a_blank_thread_id_is_refused() {
        assert!(list(&json!({"threadId": "  "})).is_err());
        assert_eq!(list(&json!({"threadId": " t "})).unwrap(), "t");
    }

    #[test]
    fn a_theme_colour_outside_the_pattern_is_refused() {
        let good = json!({
            "threadId": "t",
            "theme": {"appearance": "dark", "colors": {"--text-primary": "oklch(0.7 0.1 20)"}},
        });
        assert!(html_theme(&good).is_ok());
        let script = json!({
            "threadId": "t",
            "theme": {"appearance": "dark", "colors": {"--text-primary": "url(javascript:1)"}},
        });
        assert!(html_theme(&script).is_err());
        let bad_name = json!({
            "threadId": "t",
            "theme": {"appearance": "dark", "colors": {"text-primary": "red"}},
        });
        assert!(html_theme(&bad_name).is_err());
    }

    #[test]
    fn a_profile_id_with_a_control_character_is_refused() {
        let payload = json!({"profileId": "work\u{1}"});
        assert!(clear_profile(&payload).is_err());
    }

    #[test]
    fn a_port_outside_the_range_is_refused() {
        assert!(stop_local_server(&json!({"pid": 10, "port": 65536})).is_err());
        assert!(stop_local_server(&json!({"pid": 0, "port": 3000})).is_err());
        assert!(stop_local_server(&json!({"pid": 10, "port": 3000})).is_ok());
    }
}
