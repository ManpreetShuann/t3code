//! The chat transcript and the panels that sit beside it.
//!
//! Each file names the original component it ports. The logic modules are
//! pure and tested headless; the `*_view` modules are thin GPUI renderers.

pub(crate) mod markdown;
pub(crate) mod syntax;
pub(crate) mod style;
pub(crate) mod requests;
pub(crate) mod work;
pub(crate) mod time;
pub(crate) mod timeline;
pub(crate) mod markdown_view;
pub(crate) mod widgets;
pub(crate) mod history;
pub(crate) mod diff;
pub(crate) mod diff_panel;
pub(crate) mod transcript;
pub(crate) mod revert;
pub(crate) mod empty;
pub(crate) mod announce;
pub(crate) mod toasts;
pub(crate) mod thumbs;
pub(crate) mod vt;
pub(crate) mod term_keys;
pub(crate) mod term_select;
pub(crate) mod terminal_session;
pub(crate) mod terminal;
pub(crate) mod files;
pub(crate) mod item_detail;
pub(crate) mod linked_panel;
pub(crate) mod files_panel;
pub(crate) mod git_actions;
pub(crate) mod panel_tabs;
pub(crate) mod side_panel;
