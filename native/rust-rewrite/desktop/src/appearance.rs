//! Standard dark launch-thread appearance from Electron's pinned web renderer
//! (manpreets-code 02d727552763da9f5440b9c96271f8152dae2454). This is a small
//! static subset, not a theme engine or a verified screenshot match.

/// Opaque 0xRRGGBB unless a field name ends in `_rgba` (0xRRGGBBAA).
#[allow(dead_code)] // Some semantic roles are deliberately reserved for wiring subsequent controls.
pub(crate) struct DarkPalette {
    pub(crate) canvas: u32,
    pub(crate) foreground: u32,
    pub(crate) muted: u32,
    pub(crate) border_rgba: u32,
    pub(crate) sidebar: u32,
    pub(crate) sidebar_foreground: u32,
    pub(crate) sidebar_muted: u32,
    pub(crate) sidebar_active: u32,
    pub(crate) user_message: u32,
    pub(crate) composer_surface: u32,
    pub(crate) composer_outline_rgba: u32,
    pub(crate) action: u32,
    pub(crate) action_foreground: u32,
    pub(crate) selection_rgba: u32,
}

pub(crate) const DARK: DarkPalette = DarkPalette {
    // apps/web/src/index.css :root @variant dark and
    // apps/web/src/themePalette.ts getStandardPaintedThemeColors().
    canvas: 0x000000,
    foreground: 0xf5f5f5, // Tailwind neutral-100, also the shared semantic text color.
    muted: 0xa3a3a3,      // Tailwind neutral-400.
    border_rgba: 0xffffff14, // white at 8%, rounded to a byte.
    // apps/web/src/index.css [data-app-sidebar] @variant dark.
    sidebar: 0x000000,
    sidebar_foreground: 0xf1f3f7,
    sidebar_muted: 0xa3a3a3,
    // SidebarThreadRow's active-row bg-sidebar-row-active. Approximate its
    // 11% foreground mix over black without the CSS contrast control.
    sidebar_active: 0x1b1b1b,
    user_message: 0x1e1e1e, // getStandardPaintedThemeColors dark messageSurface.
    // ComposerSurface.tsx dark glass uses --surface-raised from index.css.
    // Approximate that base as opaque; browser blur and 80% opacity aren't represented.
    composer_surface: 0x111111, // sRGB mix: 97% neutral-950 (#0a0a0a), 3% white.
    composer_outline_rgba: 0xffffff0d, // ComposerSurface dark outline: 5% white.
    // index.css --message-action/--ring use --primary: oklch(0.571 0.21 264).
    // Rounded to sRGB bytes; also the shared T3_CODE_DARK_THEME_COLORS action/focus.
    action: 0x346bf1,
    action_foreground: 0xffffff,
    // Native text selection approximation using the same focus hue at 35%.
    // The browser uses its text selection painting, not this exact role.
    selection_rgba: 0x346bf159,
};

/// Logical pixels at the original default 16px root size (before display scaling).
#[allow(dead_code)] // Keep paired responsive values visible even on the initial fixed-width shell.
pub(crate) struct LaunchLayout {
    pub(crate) sidebar_default: f32,
    pub(crate) content_min: f32,
    pub(crate) topbar_height: f32,
    pub(crate) header_gutter: f32,
    pub(crate) header_gutter_wide: f32,
    pub(crate) sidebar_inset: f32,
    pub(crate) sidebar_row_inset: f32,
    pub(crate) lane_max: f32,
    pub(crate) lane_gutter: f32,
    pub(crate) lane_gutter_wide: f32,
    pub(crate) wide_breakpoint: f32,
    pub(crate) composer_radius: f32,
}

pub(crate) const LAYOUT: LaunchLayout = LaunchLayout {
    // apps/web/src/components/threadSidebarWidth.ts default width and main minimum.
    sidebar_default: 256.0,
    content_min: 640.0,
    // apps/web/src/index.css --workspace-topbar-height; ChatView.tsx [data-chat-header]
    // Electron branch px-3 sm:px-5 (no OS-native control inset here).
    topbar_height: 52.0,
    header_gutter: 12.0,
    header_gutter_wide: 20.0,
    // index.css --sidebar-content-inset and --sidebar-row-content-inset.
    sidebar_inset: 8.0,
    sidebar_row_inset: 10.0,
    // index.css --chat-content-max-width, .chat-composer-lane, and
    // [data-chat-canvas] .messages-timeline-scroll with zero dynamic lane insets.
    lane_max: 736.0,
    lane_gutter: 12.0,
    lane_gutter_wide: 48.0,
    wide_breakpoint: 640.0,
    composer_radius: 16.0, // ComposerSurface.tsx rounded-2xl, standard Tailwind radius.
};
