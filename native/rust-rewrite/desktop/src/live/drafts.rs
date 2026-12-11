//! Composer drafts that survive switching threads and restarting the app.
//!
//! The original keeps them in `composerDraftStore` (local storage), one per
//! thread or new-thread target. Here they live in the client's own config
//! directory, never in a server's state, as one small JSON file.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const FILE: &str = "composer-drafts.json";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct DraftBook {
    #[serde(default)]
    drafts: BTreeMap<String, String>,
}

pub(crate) fn key_for(thread: Option<&str>, project: Option<&str>) -> String {
    match thread {
        Some(thread) => format!("thread:{thread}"),
        None => format!("new:{}", project.unwrap_or_default()),
    }
}

impl DraftBook {
    pub(crate) fn path(directory: &Path) -> PathBuf {
        directory.join(FILE)
    }

    /// A missing or damaged file is an empty book.
    pub(crate) fn load(directory: &Path) -> Self {
        fs::read(Self::path(directory))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        let target = Self::path(directory);
        let temporary = target.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_vec(self)?)?;
        fs::rename(temporary, target)
    }

    pub(crate) fn get(&self, key: &str) -> &str {
        self.drafts.get(key).map_or("", String::as_str)
    }

    /// An empty draft is not kept. Returns whether anything changed.
    pub(crate) fn set(&mut self, key: &str, text: &str) -> bool {
        if text.is_empty() {
            return self.drafts.remove(key).is_some();
        }
        if self.drafts.get(key).is_some_and(|current| current == text) {
            return false;
        }
        self.drafts.insert(key.to_owned(), text.to_owned());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_are_kept_per_target_and_empty_ones_are_dropped() {
        let mut book = DraftBook::default();
        assert!(book.set("thread:a", "hello"));
        assert!(!book.set("thread:a", "hello"));
        assert!(book.set(&key_for(None, Some("p")), "new"));
        assert_eq!(book.get("thread:a"), "hello");
        assert_eq!(book.get("new:p"), "new");
        assert_eq!(book.get("thread:b"), "");
        assert!(book.set("thread:a", ""));
        assert_eq!(book.get("thread:a"), "");
        assert!(!book.set("thread:a", ""));
    }

    #[test]
    fn a_book_survives_a_restart_and_a_damaged_file_is_empty() {
        let directory = std::env::temp_dir().join(format!("t3-drafts-{}", std::process::id()));
        let mut book = DraftBook::default();
        book.set("thread:a", "line one\nline two");
        book.save(&directory).unwrap();
        assert_eq!(DraftBook::load(&directory), book);
        fs::write(DraftBook::path(&directory), b"{not json").unwrap();
        assert_eq!(DraftBook::load(&directory), DraftBook::default());
        let _ = fs::remove_dir_all(directory);
    }
}
