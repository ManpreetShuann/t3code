//! Restores and records the main window's frame; the rules live in `logic::window_state`.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gpui::{App, Bounds, Context, Entity, Pixels, Size, Window, WindowBounds, point, px, size};

use super::logic::window_state::{self as state, Saved};
use crate::live::config::ConfigStore;

const SAVE_DELAY: Duration = Duration::from_millis(500);

pub(crate) fn min_size() -> Size<Pixels> {
    size(px(state::MIN_SIZE.0 as f32), px(state::MIN_SIZE.1 as f32))
}

fn to_state(bounds: Bounds<Pixels>) -> state::Bounds {
    state::Bounds {
        x: f32::from(bounds.origin.x).round() as i64,
        y: f32::from(bounds.origin.y).round() as i64,
        width: f32::from(bounds.size.width).round() as i64,
        height: f32::from(bounds.size.height).round() as i64,
    }
}

fn to_gpui(bounds: state::Bounds) -> Bounds<Pixels> {
    Bounds::new(
        point(px(bounds.x as f32), px(bounds.y as f32)),
        size(px(bounds.width as f32), px(bounds.height as f32)),
    )
}

pub(crate) struct Memory {
    directory: Option<PathBuf>,
    saved: Saved,
}

impl Memory {
    pub(crate) fn open(_cx: &App) -> Self {
        let directory = ConfigStore::default_location().map(|store| store.directory().to_path_buf());
        let saved = directory.as_deref().map(state::load).unwrap_or_default();
        Self { directory, saved }
    }

    pub(crate) fn initial_bounds(&self, cx: &App) -> WindowBounds {
        let displays: Vec<state::Bounds> =
            cx.displays().iter().map(|display| to_state(display.bounds())).collect();
        let restored = state::resolve_initial(self.saved.bounds, &displays);
        let bounds = match restored {
            Some(bounds) => to_gpui(bounds),
            None => Bounds::centered(
                None,
                size(px(state::DEFAULT_SIZE.0 as f32), px(state::DEFAULT_SIZE.1 as f32)),
                cx,
            ),
        };
        if restored.is_some() && self.saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }

    /// Records the frame after the window stops moving; a minimized window keeps the last frame.
    pub(crate) fn follow<T: 'static>(self, view: &Entity<T>, window: &mut Window, cx: &mut App) {
        let Some(directory) = self.directory else {
            return;
        };
        let latest = Rc::new(RefCell::new(None::<Saved>));
        let pending = Rc::new(RefCell::new(false));
        view.update(cx, |_, cx: &mut Context<T>| {
            cx.observe_window_bounds(window, move |_, window, cx| {
                let (maximized, bounds) = match window.window_bounds() {
                    WindowBounds::Windowed(bounds) => (false, bounds),
                    WindowBounds::Maximized(bounds) => (true, bounds),
                    WindowBounds::Fullscreen(bounds) => (false, bounds),
                };
                let Some(bounds) = state::normalize(to_state(bounds)) else {
                    return;
                };
                *latest.borrow_mut() = Some(Saved { bounds: Some(bounds), maximized });
                if std::mem::replace(&mut *pending.borrow_mut(), true) {
                    return;
                }
                let (latest, pending, directory) = (latest.clone(), pending.clone(), directory.clone());
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(SAVE_DELAY).await;
                    *pending.borrow_mut() = false;
                    if let Some(saved) = latest.borrow_mut().take() {
                        let _ = state::save(&directory, saved);
                    }
                })
                .detach();
            })
            .detach();
        });
    }
}
