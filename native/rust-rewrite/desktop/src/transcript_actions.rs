//! View feedback for the native transcript's message-level copy action.
//! No clipboard access or rendered markup conversion occurs here.

#[derive(Default)]
pub struct CopyFeedback {
    generation: u64,
    active: Option<String>,
}

impl CopyFeedback {
    pub fn can_copy(source: &str) -> bool {
        !source.trim().is_empty()
    }

    pub fn payload(source: &str) -> Option<&str> {
        Self::can_copy(source).then_some(source)
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.active.as_deref() == Some(id)
    }

    pub fn mark(&mut self, id: &str) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.active = Some(id.to_owned());
        self.generation
    }

    pub fn expire(&mut self, generation: u64) -> bool {
        generation == self.generation && self.active.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_payload_keeps_exact_source_without_rendering_or_trimming() {
        let source = "  **literal**\n\n```rust\n\tprintln!(\"✓\");\n```\n ";
        assert_eq!(CopyFeedback::payload(source), Some(source));
        assert_eq!(CopyFeedback::payload(""), None);
        assert_eq!(CopyFeedback::payload("\t \n"), None);
    }

    #[test]
    fn feedback_is_scoped_to_the_clicked_row_and_ignores_stale_expiration() {
        let mut feedback = CopyFeedback::default();
        let first = feedback.mark("one");
        assert!(feedback.is_active("one"));
        assert!(!feedback.is_active("two"));
        let second = feedback.mark("two");
        assert!(!feedback.expire(first));
        assert!(!feedback.is_active("one"));
        assert!(feedback.is_active("two"));
        assert!(feedback.expire(second));
        assert!(!feedback.is_active("two"));
        assert!(!feedback.expire(second));
    }
}
