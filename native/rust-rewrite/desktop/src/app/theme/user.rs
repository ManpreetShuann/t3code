//! Device theme files use the v1 web names. Only literal RGB overrides are
//! accepted here. Never load stylesheets or execute content from the clipboard.
use super::{BUILTINS, DARK, LIGHT, Theme};
use serde_json::{Value, json};

pub(crate) fn color(s: &str) -> Option<u32> {
    let digits = s.strip_prefix('#')?;
    if !matches!(digits.len(), 6 | 8) || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(digits, 16).ok()?;
    Some(if digits.len() == 6 { n << 8 | 255 } else { n })
}

pub(crate) fn file(id: &str, name: &str, night: bool, palette: Theme) -> Value {
    let hex = |value: u32| format!("#{value:08x}");
    json!({"version":1,"name":name,"id":id,"appearance":if night {"dark"}else{"light"},
        "colors":{"canvas":hex(palette.background),"text":hex(palette.foreground),
          "accent":hex(palette.primary),"accentForeground":hex(palette.primary_foreground),
          "focus":hex(palette.ring),"sidebar":hex(palette.sidebar),
          "surfaceRaised":hex(palette.card),"surfaceOverlay":hex(palette.popover),
          "mutedForeground":hex(palette.muted_foreground),"border":hex(palette.border)}})
}

pub(crate) fn parse(v: &Value) -> Result<Theme, &'static str> {
    let id = v["id"].as_str().unwrap_or_default();
    let name = v["name"].as_str().unwrap_or_default().trim();
    if v["version"] != 1
        || name.is_empty()
        || name.chars().count() > 48
        || name.chars().any(char::is_control)
    {
        return Err("Use a version 1 theme with a name of 1–48 characters.");
    }
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || BUILTINS.iter().any(|t| t.0 == id)
        || matches!(
            id,
            "light"
                | "dark"
                | "system"
                | "t3-chat-dark"
                | "t3-grove"
                | "t3-ocean"
                | "t3-ember"
                | "t3-iris"
        )
    {
        return Err("Use a unique lowercase theme id with letters, numbers or hyphens.");
    }
    if v.get("css").is_some() || v.get("variants").is_some() {
        return Err("Only single-mode themes without CSS are supported.");
    }
    let mut t = match v["appearance"].as_str() {
        Some("light") => LIGHT,
        Some("dark") => DARK,
        _ => return Err("Choose light or dark appearance."),
    };
    let colors = v["colors"]
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or("Supply at least one theme color.")?;
    for (key, s) in colors {
        let c = s
            .as_str()
            .and_then(color)
            .ok_or("Colors must use #RRGGBB or #RRGGBBAA.")?;
        match key.as_str() {
            "canvas" => t.background = c,
            "text" => {
                t.foreground = c;
                t.card_foreground = c;
                t.popover_foreground = c;
            }
            "sidebar" => t.sidebar = c,
            "sidebarForeground" => t.sidebar_foreground = c,
            "surfaceRaised" => {
                t.card = c;
                t.surface_raised = c;
            }
            "surfaceOverlay" => t.popover = c,
            "accent" => t.primary = c,
            "accentForeground" => t.primary_foreground = c,
            "focus" => t.ring = c,
            "mutedForeground" => t.muted_foreground = c,
            "border" => t.border = c,
            "input" => t.input = c,
            "accentSurface" => t.accent = c,
            _ => return Err("This theme contains a color role not supported by GPUI yet."),
        }
    }
    if t.background & 255 != 255 || t.foreground & 255 != 255 || t.foreground == t.background {
        return Err("Use distinct opaque text and background colors.");
    }
    Ok(t)
}

pub(crate) fn lookup(saved: &Value, id: &str, dark: bool) -> Option<Theme> {
    saved["nativeThemes"]
        .as_array()?
        .iter()
        .find(|v| v["id"] == id && v["appearance"] == if dark { "dark" } else { "light" })
        .and_then(|v| parse(v).ok())
}

#[test]
fn rgb_theme_round_trip_and_invalid_files() {
    let mut v = file("my-dark", "Custom", true, DARK);
    assert_eq!(parse(&v).unwrap().primary, DARK.primary);
    let saved = json!({"nativeThemes":[v.clone()]});
    assert!(lookup(&saved, "my-dark", true).is_some());
    assert!(lookup(&saved, "my-dark", false).is_none());
    v["colors"]["accent"] = json!("#ab🍏");
    assert!(parse(&v).is_err());
    v["colors"]["accent"] = json!("#112233");
    assert_eq!(parse(&v).unwrap().primary, 0x112233ff);
    v["id"] = json!("grove");
    assert!(parse(&v).is_err());
}
