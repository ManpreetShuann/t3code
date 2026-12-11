//! The main window's size and position, restored the way the original desktop shell does in
//! `apps/desktop/src/window/DesktopWindow.ts` and `settings/DesktopAppSettings.ts`: saved bounds
//! are used only when they fit inside a connected display, otherwise the default size is used.

use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

pub(crate) const MIN_SIZE: (i64, i64) = (400, 360);
pub(crate) const DEFAULT_SIZE: (i64, i64) = (1100, 780);
const EDGE_TOLERANCE: i64 = 1;
const FILE: &str = "window-state.json";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Bounds {
    pub(crate) x: i64,
    pub(crate) y: i64,
    pub(crate) width: i64,
    pub(crate) height: i64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Saved {
    pub(crate) bounds: Option<Bounds>,
    pub(crate) maximized: bool,
}

/// Bounds smaller than the minimum window size are not valid saved state.
pub(crate) fn normalize(bounds: Bounds) -> Option<Bounds> {
    (bounds.width >= MIN_SIZE.0 && bounds.height >= MIN_SIZE.1).then_some(bounds)
}

pub(crate) fn fits_within(window: Bounds, display: Bounds) -> bool {
    window.x >= display.x - EDGE_TOLERANCE
        && window.y >= display.y - EDGE_TOLERANCE
        && window.x + window.width <= display.x + display.width + EDGE_TOLERANCE
        && window.y + window.height <= display.y + display.height + EDGE_TOLERANCE
}

/// The saved bounds when a connected display still holds them, else `None` for the default size.
pub(crate) fn resolve_initial(saved: Option<Bounds>, displays: &[Bounds]) -> Option<Bounds> {
    let saved = normalize(saved?)?;
    displays
        .iter()
        .any(|display| fits_within(saved, *display))
        .then_some(saved)
}

pub(crate) fn load(directory: &Path) -> Saved {
    let Ok(bytes) = fs::read(directory.join(FILE)) else {
        return Saved::default();
    };
    let Ok(mut saved) = serde_json::from_slice::<Saved>(&bytes) else {
        return Saved::default();
    };
    saved.bounds = saved.bounds.and_then(normalize);
    saved
}

pub(crate) fn save(directory: &Path, saved: Saved) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let scratch = directory.join(format!("{FILE}.{}.tmp", std::process::id()));
    fs::write(&scratch, serde_json::to_vec_pretty(&saved).map_err(io::Error::other)?)?;
    fs::rename(scratch, directory.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Bounds = Bounds { x: 0, y: 0, width: 1920, height: 1080 };
    const SECOND: Bounds = Bounds { x: 1920, y: 0, width: 1280, height: 1024 };

    fn window(x: i64, y: i64, width: i64, height: i64) -> Bounds {
        Bounds { x, y, width, height }
    }

    #[test]
    fn saved_bounds_that_fit_a_display_are_restored() {
        let saved = window(100, 80, 1200, 800);
        assert_eq!(resolve_initial(Some(saved), &[DISPLAY]), Some(saved));
        let on_second = window(2000, 10, 1000, 700);
        assert_eq!(resolve_initial(Some(on_second), &[DISPLAY, SECOND]), Some(on_second));
    }

    #[test]
    fn bounds_off_every_display_fall_back_to_the_default() {
        assert_eq!(resolve_initial(Some(window(2000, 10, 1000, 700)), &[DISPLAY]), None);
        assert_eq!(resolve_initial(Some(window(1500, 0, 1000, 700)), &[DISPLAY, SECOND]), None);
        assert_eq!(resolve_initial(Some(window(0, 0, 100, 100)), &[DISPLAY]), None);
        assert_eq!(resolve_initial(None, &[DISPLAY]), None);
        assert_eq!(resolve_initial(Some(window(0, 0, 800, 600)), &[]), None);
    }

    #[test]
    fn a_window_snapped_one_pixel_past_the_edge_still_fits() {
        assert!(fits_within(window(-1, 0, 1921, 1081), DISPLAY));
        assert!(!fits_within(window(-2, 0, 1920, 1080), DISPLAY));
    }

    #[test]
    fn the_state_round_trips_and_a_damaged_file_means_defaults() {
        let directory = std::env::temp_dir().join(format!("t3-window-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        assert_eq!(load(&directory), Saved::default());
        let saved = Saved { bounds: Some(window(10, 20, 900, 700)), maximized: true };
        save(&directory, saved).unwrap();
        assert_eq!(load(&directory), saved);
        fs::write(directory.join(FILE), b"{not json").unwrap();
        assert_eq!(load(&directory), Saved::default());
        fs::write(
            directory.join(FILE),
            br#"{"bounds":{"x":0,"y":0,"width":10,"height":10},"maximized":false}"#,
        )
        .unwrap();
        assert_eq!(load(&directory).bounds, None);
        let _ = fs::remove_dir_all(&directory);
    }
}
