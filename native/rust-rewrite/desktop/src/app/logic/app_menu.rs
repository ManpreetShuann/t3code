//! The application menu bar, mirroring `apps/desktop/src/window/DesktopApplicationMenu.ts`.
//! The model is plain data; `app::app_menu` turns it into GPUI menus and actions.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Platform {
    Mac,
    Windows,
    Other,
}

impl Platform {
    pub(crate) fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Command {
    About,
    CheckForUpdates,
    OpenSettings,
    Hide,
    HideOthers,
    ShowAll,
    Quit,
    CloseWindow,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    ToggleFullScreen,
    Minimize,
    Zoom,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Item {
    Separator,
    Command { label: String, command: Command },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Menu {
    pub(crate) name: String,
    pub(crate) items: Vec<Item>,
}

fn command(label: impl Into<String>, command: Command) -> Item {
    Item::Command { label: label.into(), command }
}

/// The menus in bar order. `app_name` is the display name the original puts in the app menu.
pub(crate) fn template(platform: Platform, app_name: &str) -> Vec<Menu> {
    let mac = platform == Platform::Mac;
    let mut menus = Vec::new();
    if mac {
        menus.push(Menu {
            name: app_name.to_owned(),
            items: vec![
                command(format!("About {app_name}"), Command::About),
                command("Check for Updates...", Command::CheckForUpdates),
                Item::Separator,
                command("Settings...", Command::OpenSettings),
                Item::Separator,
                command(format!("Hide {app_name}"), Command::Hide),
                command("Hide Others", Command::HideOthers),
                command("Show All", Command::ShowAll),
                Item::Separator,
                command(format!("Quit {app_name}"), Command::Quit),
            ],
        });
    }
    let mut file = Vec::new();
    if !mac {
        file.push(command("Settings...", Command::OpenSettings));
        file.push(Item::Separator);
    }
    file.push(if mac {
        command("Close Window", Command::CloseWindow)
    } else if platform == Platform::Windows {
        command("Exit", Command::Quit)
    } else {
        command("Quit", Command::Quit)
    });
    menus.push(Menu { name: "File".into(), items: file });
    menus.push(Menu {
        name: "Edit".into(),
        items: vec![
            command("Undo", Command::Undo),
            command("Redo", Command::Redo),
            Item::Separator,
            command("Cut", Command::Cut),
            command("Copy", Command::Copy),
            command("Paste", Command::Paste),
            Item::Separator,
            command("Select All", Command::SelectAll),
        ],
    });
    menus.push(Menu {
        name: "View".into(),
        items: vec![command("Toggle Full Screen", Command::ToggleFullScreen)],
    });
    menus.push(Menu {
        name: "Window".into(),
        items: vec![command("Minimize", Command::Minimize), command("Zoom", Command::Zoom)],
    });
    menus.push(Menu {
        name: "Help".into(),
        items: vec![command("Check for Updates...", Command::CheckForUpdates)],
    });
    menus
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(menus: &[Menu]) -> Vec<&str> {
        menus.iter().map(|menu| menu.name.as_str()).collect()
    }

    fn commands(menu: &Menu) -> Vec<Command> {
        menu.items
            .iter()
            .filter_map(|item| match item {
                Item::Command { command, .. } => Some(*command),
                Item::Separator => None,
            })
            .collect()
    }

    #[test]
    fn the_bar_follows_the_original_order_per_platform() {
        assert_eq!(
            names(&template(Platform::Mac, "T3 Code")),
            ["T3 Code", "File", "Edit", "View", "Window", "Help"]
        );
        assert_eq!(
            names(&template(Platform::Other, "T3 Code")),
            ["File", "Edit", "View", "Window", "Help"]
        );
    }

    #[test]
    fn settings_sit_in_the_app_menu_on_mac_and_the_file_menu_elsewhere() {
        let mac = template(Platform::Mac, "T3 Code");
        assert!(commands(&mac[0]).contains(&Command::OpenSettings));
        assert_eq!(commands(&mac[1]), [Command::CloseWindow]);
        let other = template(Platform::Other, "T3 Code");
        assert_eq!(commands(&other[0]), [Command::OpenSettings, Command::Quit]);
        let windows = template(Platform::Windows, "T3 Code");
        assert!(matches!(
            windows[0].items.last(),
            Some(Item::Command { label, command: Command::Quit }) if label == "Exit"
        ));
    }

    #[test]
    fn the_edit_menu_has_the_original_entries() {
        let menus = template(Platform::Other, "T3 Code");
        assert_eq!(
            commands(&menus[1]),
            [
                Command::Undo,
                Command::Redo,
                Command::Cut,
                Command::Copy,
                Command::Paste,
                Command::SelectAll
            ]
        );
        assert!(matches!(
            menus[4].items.as_slice(),
            [Item::Command { label, command: Command::CheckForUpdates }] if label == "Check for Updates..."
        ));
    }
}
