//! Installs the menu bar described by `logic::app_menu` and handles its actions.

use gpui::{App, Menu, MenuItem, OsAction, actions};

use super::{
    logic::app_menu::{self, Command, Item, Platform},
    shell::{SettingsPage, Shell},
};
use crate::composer;

actions!(
    t3_app_menu,
    [
        OpenSettings,
        OpenUpdates,
        OpenAbout,
        CloseWindow,
        Minimize,
        ZoomWindow,
        ToggleFullScreen,
        HideApp,
        HideOthers,
        ShowAll,
        QuitApp
    ]
);

fn gpui_item(label: &str, command: Command) -> MenuItem {
    match command {
        Command::About => MenuItem::action(label.to_owned(), OpenAbout),
        Command::CheckForUpdates => MenuItem::action(label.to_owned(), OpenUpdates),
        Command::OpenSettings => MenuItem::action(label.to_owned(), OpenSettings),
        Command::Hide => MenuItem::action(label.to_owned(), HideApp),
        Command::HideOthers => MenuItem::action(label.to_owned(), HideOthers),
        Command::ShowAll => MenuItem::action(label.to_owned(), ShowAll),
        Command::Quit => MenuItem::action(label.to_owned(), QuitApp),
        Command::CloseWindow => MenuItem::action(label.to_owned(), CloseWindow),
        Command::Undo => MenuItem::action(label.to_owned(), composer::Undo),
        Command::Redo => MenuItem::action(label.to_owned(), composer::Redo),
        Command::Cut => MenuItem::os_action(label.to_owned(), composer::Cut, OsAction::Cut),
        Command::Copy => MenuItem::os_action(label.to_owned(), composer::Copy, OsAction::Copy),
        Command::Paste => MenuItem::os_action(label.to_owned(), composer::Paste, OsAction::Paste),
        Command::SelectAll => {
            MenuItem::os_action(label.to_owned(), composer::SelectAll, OsAction::SelectAll)
        }
        Command::ToggleFullScreen => MenuItem::action(label.to_owned(), ToggleFullScreen),
        Command::Minimize => MenuItem::action(label.to_owned(), Minimize),
        Command::Zoom => MenuItem::action(label.to_owned(), ZoomWindow),
    }
}

fn show_settings(page: SettingsPage, cx: &mut App) {
    let Some(window) = cx.active_window().or_else(|| cx.windows().into_iter().next()) else {
        return;
    };
    let _ = window.update(cx, |root, window, cx| {
        if let Ok(shell) = root.downcast::<Shell>() {
            shell.update(cx, |shell, cx| shell.show_settings(page, window, cx));
        }
    });
}

fn on_window(cx: &mut App, act: impl FnOnce(&mut gpui::Window) + 'static) {
    if let Some(window) = cx.active_window() {
        let _ = window.update(cx, |_, window, _| act(window));
    }
}

pub(crate) fn install(cx: &mut App) {
    cx.on_action(|_: &QuitApp, cx| cx.quit());
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &OpenSettings, cx| show_settings(SettingsPage::General, cx));
    cx.on_action(|_: &OpenUpdates, cx| show_settings(SettingsPage::Maintenance, cx));
    cx.on_action(|_: &OpenAbout, cx| show_settings(SettingsPage::More("about"), cx));
    cx.on_action(|_: &CloseWindow, cx| on_window(cx, |window| window.remove_window()));
    cx.on_action(|_: &Minimize, cx| on_window(cx, |window| window.minimize_window()));
    cx.on_action(|_: &ZoomWindow, cx| on_window(cx, |window| window.zoom_window()));
    cx.on_action(|_: &ToggleFullScreen, cx| on_window(cx, |window| window.toggle_fullscreen()));
    let menus = app_menu::template(Platform::current(), "T3 Code")
        .into_iter()
        .map(|menu| Menu {
            name: menu.name.into(),
            items: menu
                .items
                .iter()
                .map(|item| match item {
                    Item::Separator => MenuItem::separator(),
                    Item::Command { label, command } => gpui_item(label, *command),
                })
                .collect(),
        })
        .collect();
    cx.set_menus(menus);
}
