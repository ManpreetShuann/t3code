//! The toast stack for background thread status (`ThreadNotificationCoordinator.tsx`).
//!
//! The stack is pure state; the transcript renders it and owns the timers.

use super::announce::Announcement;
use crate::app::icons::Icon;

pub(crate) const DISMISS_AFTER_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Toast {
    pub(crate) id: u64,
    pub(crate) thread_key: String,
    pub(crate) tone: Tone,
    pub(crate) icon: Icon,
    pub(crate) title: &'static str,
    pub(crate) description: String,
}

/// Stopped runs never raise a toast, matching the coordinator.
pub(crate) fn describe(announcement: &Announcement) -> Option<(Tone, Icon, &'static str)> {
    match announcement.status {
        "Done" => Some((Tone::Success, Icon::CircleCheck, "Thread completed")),
        "Failed" => Some((Tone::Error, Icon::CircleAlert, "Thread failed")),
        "Needs approval" => Some((Tone::Warning, Icon::ShieldQuestion, "Approval needed")),
        "Needs your input" => Some((Tone::Warning, Icon::MessageCircleQuestion, "Input needed")),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Stack {
    next: u64,
    items: Vec<Toast>,
}

impl Stack {
    pub(crate) fn items(&self) -> &[Toast] {
        &self.items
    }

    pub(crate) fn push(&mut self, announcement: &Announcement) -> Option<u64> {
        let (tone, icon, title) = describe(announcement)?;
        self.next += 1;
        self.items.push(Toast {
            id: self.next,
            thread_key: announcement.key.clone(),
            tone,
            icon,
            title,
            description: announcement.title.clone(),
        });
        Some(self.next)
    }

    pub(crate) fn dismiss(&mut self, id: u64) {
        self.items.retain(|toast| toast.id != id);
    }

    /// Opening a thread answers whatever its toasts said.
    pub(crate) fn dismiss_thread(&mut self, key: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|toast| toast.thread_key != key);
        self.items.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(status: &'static str, key: &str) -> Announcement {
        Announcement { key: key.into(), status, title: format!("Thread {key}") }
    }

    #[test]
    fn statuses_map_to_the_coordinators_titles_and_tones() {
        let cases = [
            ("Done", Tone::Success, Icon::CircleCheck, "Thread completed"),
            ("Failed", Tone::Error, Icon::CircleAlert, "Thread failed"),
            ("Needs approval", Tone::Warning, Icon::ShieldQuestion, "Approval needed"),
            ("Needs your input", Tone::Warning, Icon::MessageCircleQuestion, "Input needed"),
        ];
        for (status, tone, icon, title) in cases {
            assert_eq!(describe(&said(status, "a")), Some((tone, icon, title)));
        }
        assert_eq!(describe(&said("Stopped", "a")), None);
    }

    #[test]
    fn toasts_stack_and_clear_by_id_or_thread() {
        let mut stack = Stack::default();
        let first = stack.push(&said("Done", "a")).unwrap();
        assert_eq!(stack.push(&said("Stopped", "a")), None);
        let second = stack.push(&said("Failed", "b")).unwrap();
        stack.push(&said("Done", "a")).unwrap();
        assert_ne!(first, second);
        assert_eq!(stack.items().len(), 3);
        stack.dismiss(first);
        assert_eq!(stack.items().len(), 2);
        assert!(stack.dismiss_thread("a"));
        assert!(!stack.dismiss_thread("a"));
        assert_eq!(stack.items()[0].description, "Thread b");
    }
}
