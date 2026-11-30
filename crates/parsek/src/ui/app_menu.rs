//! Application-wide actions, key bindings, the native menu bar and quitting.
//!
//! Every command reachable from the keyboard is an [`Action`](gpui_kit::Action),
//! so the menu bar, the key bindings and the buttons all trigger the same
//! handler and the menus show the real shortcuts.

use gpui_kit::component::input;
use gpui_kit::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

use crate::backend::Backend;
use crate::strings;

actions!(
    parsek,
    [
        /// Shows the native dialog for adding PDF documents.
        AddDocuments,
        /// Opens the settings dialog.
        OpenSettings,
        /// Shows the version and licence.
        About,
        /// Quits the application.
        Quit,
    ]
);

/// Installs key bindings, the menu bar and the quit behaviour.
pub(crate) fn init(cx: &mut App) {
    // Command on macOS, Control elsewhere.
    let (add, settings, quit) = if cx.platform_info().is_mac() {
        ("cmd-o", "cmd-,", "cmd-q")
    } else {
        ("ctrl-o", "ctrl-,", "ctrl-q")
    };
    cx.bind_keys([
        KeyBinding::new(add, AddDocuments, None),
        KeyBinding::new(settings, OpenSettings, None),
        KeyBinding::new(quit, Quit, None),
    ]);

    // The service is stopped explicitly before every quit, and once more from
    // the quit observer for exits the application does not initiate (the
    // Dock's Quit, logging out). GPUI runs quit observers synchronously in
    // `App::shutdown` before the platform terminates the process, so the
    // service's worker (which owns the model) is always joined first.
    cx.on_action(|_: &Quit, cx| {
        Backend::shut_down(cx);
        cx.quit();
    });
    cx.on_app_quit(|cx| {
        Backend::shut_down(cx);
        async {}
    })
    .detach();

    // A single-window application: closing the window quits on every platform.
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            Backend::shut_down(cx);
            cx.quit();
        }
    })
    .detach();

    cx.set_menus([
        Menu::new(crate::identity::NAME).items([
            MenuItem::action(strings::ABOUT, About),
            MenuItem::separator(),
            MenuItem::action(strings::SETTINGS_MENU, OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(strings::QUIT, Quit),
        ]),
        Menu::new(strings::FILE_MENU)
            .items([MenuItem::action(strings::ADD_DOCUMENTS_MENU, AddDocuments)]),
        Menu::new(strings::EDIT_MENU).items([
            MenuItem::os_action(strings::UNDO, input::Undo, OsAction::Undo),
            MenuItem::os_action(strings::REDO, input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(strings::CUT, input::Cut, OsAction::Cut),
            MenuItem::os_action(strings::COPY, input::Copy, OsAction::Copy),
            MenuItem::os_action(strings::PASTE, input::Paste, OsAction::Paste),
            MenuItem::os_action(strings::SELECT_ALL, input::SelectAll, OsAction::SelectAll),
        ]),
    ]);
}
