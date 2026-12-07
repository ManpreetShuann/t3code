//! The app's screens. One line per screen, in the order the original's
//! navigation lists them. A screen's file is `app/screens/<module>.rs`, named
//! after its screen id with hyphens written as underscores.

crate::app::registry::screens! {
    home,
    sample_thread,
    sample_terminal,
    settings_general,
    settings_appearance,
    settings_keybindings,
}
