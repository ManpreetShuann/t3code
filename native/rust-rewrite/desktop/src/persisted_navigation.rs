//! Read-only display and navigation for one independently approved original
//! project. This module never opens files, databases, network connections or
//! sessions. A consumer supplies the approved ID and a complete catalog frame;
//! do not derive that approval from the catalog sent by the responder.

use std::io::Read;

use t3_native_protocol::persisted_navigation::{
    PERSISTED_NAVIGATION_MAX_WIRE_BYTES, PersistedNavigationCatalog, PersistedNavigationThread,
};

use crate::project_navigation_history::{Direction, Entry, History};

const INVALID_FRAME: &str = "The scoped original project navigation frame was invalid.";
const UNREADABLE_FRAME: &str = "Could not read the scoped original project navigation frame.";

pub struct Navigation {
    catalog: PersistedNavigationCatalog,
    selection: Entry,
    history: History,
}

impl Navigation {
    /// Decode the entire existing JSON frame. Non-whitespace after the first
    /// object is rejected, rather than silently treating it as another frame.
    pub fn from_frame(frame: &[u8], approved_project_id: &str) -> Result<Self, &'static str> {
        if frame.is_empty() || frame.len() > PERSISTED_NAVIGATION_MAX_WIRE_BYTES {
            return Err(INVALID_FRAME);
        }
        let mut decoder = serde_json::Deserializer::from_slice(frame);
        let catalog = PersistedNavigationCatalog::decode_for_project(
            &mut decoder,
            frame.len(),
            approved_project_id,
        )
        .map_err(|_| INVALID_FRAME)?;
        decoder.end().map_err(|_| INVALID_FRAME)?;
        Ok(Self {
            selection: Entry::Project(catalog.project().id().into()),
            catalog,
            history: History::default(),
        })
    }

    /// Read a caller-owned EOF-framed stream (for example, the bounded body
    /// of an already-authorized response). The caller handles timeouts and
    /// must not pass a multiplexed stream lacking an EOF at this frame's end.
    pub fn read_frame(reader: impl Read, approved_project_id: &str) -> Result<Self, &'static str> {
        let mut frame = Vec::new();
        reader
            .take(PERSISTED_NAVIGATION_MAX_WIRE_BYTES as u64 + 1)
            .read_to_end(&mut frame)
            .map_err(|_| UNREADABLE_FRAME)?;
        Self::from_frame(&frame, approved_project_id)
    }

    pub fn project_id(&self) -> &str {
        self.catalog.project().id()
    }

    pub fn project_title(&self) -> &str {
        self.catalog.project().title()
    }

    /// Original catalog order, with IDs and titles only.
    pub fn threads(&self) -> &[PersistedNavigationThread] {
        self.catalog.threads()
    }

    pub fn selected_thread(&self) -> Option<&PersistedNavigationThread> {
        match &self.selection {
            Entry::Project(_) => None,
            Entry::Thread { id, .. } => self.catalog.exact_thread(id),
        }
    }

    pub fn selected_title(&self) -> &str {
        self.selected_thread()
            .map_or_else(|| self.project_title(), PersistedNavigationThread::title)
    }

    /// False means absent or already selected. In either case preserve
    /// selection, scroll-independent history and the forward stack.
    pub fn select_thread(&mut self, thread_id: &str) -> bool {
        let Some(thread) = self.catalog.exact_thread(thread_id) else {
            return false;
        };
        let target = Entry::Thread {
            project: thread.project_id().into(),
            id: thread.id().into(),
        };
        self.visit(target)
    }

    pub fn select_project(&mut self) -> bool {
        self.visit(Entry::Project(self.project_id().into()))
    }

    pub fn back(&mut self) -> bool {
        self.navigate(Direction::Back)
    }

    pub fn forward(&mut self) -> bool {
        self.navigate(Direction::Forward)
    }

    /// Reuse the desktop's exact platform-secondary bracket chord policy.
    /// The caller translates its platform key event and handles focus gates.
    pub fn history_shortcut(
        &mut self,
        key: &str,
        secondary: bool,
        modifier_count: u8,
        held: bool,
    ) -> bool {
        Direction::from_bracket(key, secondary, modifier_count, held)
            .is_some_and(|direction| self.navigate(direction))
    }

    fn visit(&mut self, target: Entry) -> bool {
        if target == self.selection {
            return false;
        }
        let previous = std::mem::replace(&mut self.selection, target.clone());
        self.history.visit(Some(previous), target);
        true
    }

    fn navigate(&mut self, direction: Direction) -> bool {
        let Some((position, entry)) = self.history.target(direction, |entry| match entry {
            Entry::Project(project) => project == self.project_id(),
            Entry::Thread { project, id } => {
                project == self.project_id() && self.catalog.exact_thread(id).is_some()
            }
        }) else {
            return false;
        };
        let entry = entry.clone();
        self.history.confirm(position, &entry);
        self.selection = entry;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{io, io::Cursor};

    use super::*;

    const FRAME: &[u8] = br#"{
      "project":{"id":"repo-42","title":"Stored project"},
      "threads":[
        {"id":"original/thread-2","projectId":"repo-42","title":"Second thread"},
        {"id":"original/thread-1","projectId":"repo-42","title":"First thread"}
      ]
    }"#;

    #[test]
    fn exact_stored_selection_updates_display_and_uses_the_shared_history() {
        let mut view = Navigation::read_frame(Cursor::new(FRAME), "repo-42").unwrap();
        assert_eq!(view.project_id(), "repo-42");
        assert_eq!(view.selected_title(), "Stored project");
        assert!(view.selected_thread().is_none());
        assert_eq!(
            view.threads()
                .iter()
                .map(PersistedNavigationThread::id)
                .collect::<Vec<_>>(),
            ["original/thread-2", "original/thread-1"]
        );
        assert!(!view.back());
        assert!(view.select_thread("original/thread-1"));
        assert_eq!(view.selected_title(), "First thread");
        assert!(view.select_thread("original/thread-2"));
        assert_eq!(view.selected_title(), "Second thread");
        assert!(view.history_shortcut("[", true, 1, false));
        assert_eq!(view.selected_thread().unwrap().id(), "original/thread-1");
        for rejected in [
            "Original/thread-1",
            "original/thread-1 ",
            "First thread",
            "elsewhere",
        ] {
            assert!(!view.select_thread(rejected));
        }
        assert!(!view.select_thread("original/thread-1"));
        assert!(!view.history_shortcut("]", true, 2, false));
        assert!(view.forward());
        assert_eq!(view.selected_title(), "Second thread");
        assert!(view.select_thread("original/thread-1"));
        assert_eq!(view.selected_title(), "First thread");
        assert!(view.back());
        assert_eq!(view.selected_title(), "Second thread");
        assert!(view.select_project());
        assert_eq!(view.selected_title(), "Stored project");
        assert!(!view.forward());
    }

    #[test]
    fn frame_rejects_wrong_scope_and_trailing_payload() {
        for scope in ["foreign", " repo-42", "REPO-42"] {
            assert!(Navigation::from_frame(FRAME, scope).is_err());
        }
        let foreign = String::from_utf8(FRAME.to_vec()).unwrap().replace(
            r#""projectId":"repo-42","title":"Second thread""#,
            r#""projectId":"elsewhere","title":"Second thread""#,
        );
        assert!(Navigation::from_frame(foreign.as_bytes(), "repo-42").is_err());
        for trailing in [&b"{}"[..], &b"null"[..], &b"\0"[..]] {
            assert!(Navigation::from_frame(&[FRAME, trailing].concat(), "repo-42").is_err());
        }
        assert!(Navigation::from_frame(&[FRAME, b" \t\r\n"].concat(), "repo-42").is_ok());
    }

    #[test]
    fn overlong_reader_stops_after_one_byte_beyond_the_actual_frame_ceiling() {
        let mut input = io::repeat(b' ');
        let mut taken = (&mut input).take(PERSISTED_NAVIGATION_MAX_WIRE_BYTES as u64 + 50);
        assert!(Navigation::read_frame(&mut taken, "repo-42").is_err());
        assert_eq!(taken.limit(), 49);
        let mut reader = io::empty().chain(io::repeat(b' '));
        let mut exact_prefix = Cursor::new(FRAME)
            .chain((&mut reader).take((PERSISTED_NAVIGATION_MAX_WIRE_BYTES - FRAME.len()) as u64));
        assert!(Navigation::read_frame(&mut exact_prefix, "repo-42").is_ok());
    }
}
