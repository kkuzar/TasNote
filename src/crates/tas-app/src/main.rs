//! TasNote desktop app: window, menus and key bindings.
//!
//! The window opens first; the workspace opens after the first frame (see [`app::TasApp`]).
//! `tasnote [folder]` opens `folder`, else the last folder from `state.json`, else a welcome screen.

mod app;
mod bookmarks;
mod editor;
mod mermaid;
mod palette;
mod preview;
mod save;
mod sidebar;
mod sync_ui;
mod updater;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, KeyBinding, Menu, MenuItem,
    TaskExt as _, WindowBounds, WindowOptions, actions, px, size,
};
use gpui_component::{Root, TitleBar};

actions!(
    tasnote,
    [
        OpenFolder,
        NewNote,
        Save,
        CloseTab,
        QuickOpen,
        GoToSymbol,
        FindUsages,
        GoToDefinition,
        SearchText,
        TogglePreview,
        ToggleSidebar,
        ThemeSystem,
        ThemeDark,
        ThemeLight,
        SyncNow,
        SyncSettings,
        OpenExternal,
        CheckForUpdates,
        Quit,
    ]
);

fn main() {
    let folder = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            bind_keys(cx);
            let updates = updater::start();
            cx.on_action(|_: &CheckForUpdates, _| updater::check());
            set_menus(updates, cx);
            cx.activate(true);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..TitleBar::window_options()
            };
            cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| app::TasApp::new(folder, window, cx));
                handle_quit(&view, window.window_handle(), cx);
                cx.new(|cx| Root::new(view, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

/// Quit asks about unsaved tabs first; without a window there is nothing to lose.
fn handle_quit(view: &Entity<app::TasApp>, window: AnyWindowHandle, cx: &mut App) {
    let view = view.downgrade();
    cx.on_action(move |_: &Quit, cx| {
        let view = view.clone();
        // The action arrives while the window is in use, so look at it afterwards.
        cx.defer(move |cx| {
            let asked = window.update(cx, |_, window, cx| {
                view.update(cx, |app, cx| app.leave(save::Leave::Quit, window, cx))
            });
            if !matches!(asked, Ok(Ok(()))) {
                cx.quit();
            }
        });
    });
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-o", OpenFolder, None),
        KeyBinding::new("cmd-n", NewNote, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-p", QuickOpen, None),
        KeyBinding::new("cmd-t", GoToSymbol, None),
        KeyBinding::new("shift-f12", FindUsages, None),
        KeyBinding::new("f12", GoToDefinition, None),
        KeyBinding::new("cmd-shift-f", SearchText, None),
        // The editor binds cmd-shift-f to Replace; project search wins inside it too.
        KeyBinding::new("cmd-shift-f", SearchText, Some("Input")),
        KeyBinding::new("cmd-shift-v", TogglePreview, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-shift-o", OpenExternal, None),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

fn set_menus(updates: bool, cx: &mut App) {
    let check = updates.then(|| MenuItem::action("Check for Updates…", CheckForUpdates));
    cx.set_menus([
        Menu::new("TasNote").items(
            check
                .into_iter()
                .chain([MenuItem::action("Quit TasNote", Quit)]),
        ),
        Menu::new("File").items([
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::action("New Note", NewNote),
            MenuItem::separator(),
            MenuItem::action("Save", Save),
            MenuItem::action("Close Tab", CloseTab),
            MenuItem::separator(),
            MenuItem::action("Open in External IDE", OpenExternal),
        ]),
        Menu::new("Go").items([
            MenuItem::action("Quick Open…", QuickOpen),
            MenuItem::action("Go to Symbol…", GoToSymbol),
            MenuItem::action("Go to Definition", GoToDefinition),
            MenuItem::action("Find Usages", FindUsages),
            MenuItem::action("Search…", SearchText),
        ]),
        Menu::new("View").items([
            MenuItem::action("Toggle Preview", TogglePreview),
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action("Follow System Theme", ThemeSystem),
            MenuItem::action("Dark Theme", ThemeDark),
            MenuItem::action("Light Theme", ThemeLight),
        ]),
        Menu::new("Sync").items([
            MenuItem::action("Sync Now", SyncNow),
            MenuItem::action("Sync Settings…", SyncSettings),
        ]),
    ]);
}
