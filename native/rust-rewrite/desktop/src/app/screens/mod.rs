//! The app's screens. One line per screen, in the order the original's
//! navigation lists them. A screen's file is `app/screens/<module>.rs`, named
//! after its screen id with hyphens written as underscores.

crate::app::registry::screens! {
    home,
    sample_thread,
    sample_terminal,
    sample_attachments,
    settings_general,
    settings_providers,
    settings_appearance,
    settings_keybindings,
    settings_source_control,
    settings_worktrees,
    settings_connections,
    settings_maintenance,
    settings_more,
    work,
}
