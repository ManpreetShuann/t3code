//! `subscribeHtmlPreviewTheme`, from the original
//! `apps/server/src/orchestration-v2/ThreadViewers.ts`.
//!
//! A viewer registers its palette for a thread for as long as the stream
//! stays open; the HTML renderer reads the newest registration for a thread
//! when it renders a preview for it. Nothing is written to disk, so a viewer
//! that leaves takes its palette with it and the previous viewer's palette
//! applies again.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::mpsc;

static NEXT_REGISTRATION: AtomicU64 = AtomicU64::new(0);

/// One viewer's palette for one thread. Registrations are kept in the order
/// they arrived, so the newest is last, as the original's `Set` keeps them.
struct Registration {
    id: u64,
    thread_id: String,
    theme: Value,
}

#[derive(Default)]
pub struct Themes {
    registrations: Mutex<Vec<Registration>>,
}

/// Removes a registration when the stream that made it ends, whether the
/// client closed it or the connection's task was dropped.
struct Guard {
    themes: Arc<Themes>,
    id: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.themes
            .registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|registration| registration.id != self.id);
    }
}

impl Themes {
    /// The palette the HTML renderer uses for a thread: the newest one
    /// registered for it, or none while no viewer is watching it.
    pub fn theme(&self, thread_id: &str) -> Option<Value> {
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .rev()
            .find(|registration| registration.thread_id == thread_id)
            .map(|registration| registration.theme.clone())
    }

    /// Registers `theme` for `thread_id` and returns the stream the original
    /// returns: a single `true`, then open until the client goes away.
    pub fn watch(
        themes: &Arc<Self>,
        thread_id: &str,
        theme: Value,
    ) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let id = NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed);
        themes
            .registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Registration {
                id,
                thread_id: thread_id.to_owned(),
                theme,
            });
        let guard = Guard {
            themes: Arc::clone(themes),
            id,
        };
        let (sender, receiver) = mpsc::channel(1);
        tokio::spawn(async move {
            // Holds the registration until the subscriber's queue is dropped.
            let _guard = guard;
            sender.closed().await;
        });
        (vec![json!(true)], receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dark() -> Value {
        json!({"appearance": "dark", "colors": {"--text-primary": "red"}})
    }

    fn light() -> Value {
        json!({"appearance": "light", "colors": {"--text-primary": "blue"}})
    }

    #[tokio::test]
    async fn the_newest_viewer_sets_the_palette_and_leaving_restores_the_previous_one() {
        let themes = Arc::new(Themes::default());
        let (first, _first_stream) = Themes::watch(&themes, "thread-a", dark());
        assert_eq!(first, vec![json!(true)]);
        let (_, second_stream) = Themes::watch(&themes, "thread-a", light());
        assert_eq!(themes.theme("thread-a").unwrap()["appearance"], "light");
        assert!(themes.theme("thread-b").is_none());
        drop(second_stream);
        // The guard runs on the spawned task, which wakes once the queue drops.
        tokio::task::yield_now().await;
        for _ in 0..50 {
            if themes.theme("thread-a").unwrap()["appearance"] == "dark" {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the palette did not fall back to the remaining viewer's");
    }

    #[tokio::test]
    async fn the_last_viewer_leaving_clears_the_thread() {
        let themes = Arc::new(Themes::default());
        let (_, stream) = Themes::watch(&themes, "thread-a", dark());
        drop(stream);
        for _ in 0..50 {
            if themes.theme("thread-a").is_none() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the palette outlived its viewer");
    }
}
