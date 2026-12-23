//! TasNote desktop app: window, menus and key bindings.
//!
//! The window opens first; the workspace opens after the first frame (see [`app::TasApp`]).
//! `tasnote [path]` opens the folder or file `path`, else the last folder from `state.json`, else
//! the StartPage.

mod app;
mod big_page;
mod bookmarks;
mod byte_view;
mod command_bar;
mod details;
mod editor;
mod inspector;
mod mermaid;
mod page;
mod peek;
mod preview;
mod save;
mod settings;
mod shelf;
mod space;
mod stack;
mod status_bar;
mod sync_ui;
mod theme;
mod title_strip;
mod updater;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, KeyBinding, Menu, MenuItem,
    TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions, actions, point, px, size,
};
use gpui_component::{Root, TitleBar};

pub use space::SpaceKind;

actions!(
    tasnote,
    [
        OpenFile,
        OpenFolder,
        NewVault,
        NewNote,
        Save,
        CloseDocument,
        CommandBar,
        GoToSymbol,
        FindUsages,
        GoToDefinition,
        PeekUsages,
        SearchText,
        StackList,
        StackNext,
        StackPrevious,
        ToggleShelf,
        ToggleDetails,
        ToggleLive,
        ToggleBytes,
        Dismiss,
        ThemeSystem,
        ThemeDark,
        ThemeLight,
        SyncNow,
        OpenSettings,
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
            theme::install(cx);
            bind_keys(cx);
            big_page::bind_keys(cx);
            let updates = updater::start();
            cx.on_action(|_: &CheckForUpdates, _| updater::check());
            set_menus(updates, cx);
            cx.activate(true);
            let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    // Centres the traffic lights in the 40 px TitleStrip.
                    traffic_light_position: Some(point(px(12.), px(13.))),
                    ..TitleBar::title_bar_options()
                }),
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
        KeyBinding::new("cmd-o", OpenFile, None),
        KeyBinding::new("cmd-shift-o", OpenFolder, None),
        KeyBinding::new("cmd-n", NewNote, None),
        KeyBinding::new("cmd-s", Save, None),
        KeyBinding::new("cmd-w", CloseDocument, None),
        KeyBinding::new("cmd-k", CommandBar, None),
        KeyBinding::new("cmd-t", GoToSymbol, None),
        KeyBinding::new("shift-f12", FindUsages, None),
        KeyBinding::new("f12", GoToDefinition, None),
        KeyBinding::new("alt-f12", PeekUsages, None),
        KeyBinding::new("cmd-shift-f", SearchText, None),
        // The editor binds cmd-shift-f to Replace; project search wins inside it too.
        KeyBinding::new("cmd-shift-f", SearchText, Some("Input")),
        KeyBinding::new("cmd-e", StackList, None),
        KeyBinding::new("ctrl-tab", StackNext, None),
        KeyBinding::new("ctrl-shift-tab", StackPrevious, None),
        KeyBinding::new("cmd-1", ToggleShelf, None),
        KeyBinding::new("cmd-2", ToggleDetails, None),
        KeyBinding::new("cmd-shift-l", ToggleLive, None),
        KeyBinding::new("cmd-shift-b", ToggleBytes, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("escape", Dismiss, Some("TasApp")),
        KeyBinding::new("cmd-q", Quit, None),
    ]);
}

fn set_menus(updates: bool, cx: &mut App) {
    let check = updates.then(|| MenuItem::action("Check for Updates…", CheckForUpdates));
    cx.set_menus([
        Menu::new("TasNote").items(check.into_iter().chain([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit TasNote", Quit),
        ])),
        Menu::new("File").items([
            MenuItem::action("New Note", NewNote),
            MenuItem::action("New Vault…", NewVault),
            MenuItem::separator(),
            MenuItem::action("Open File…", OpenFile),
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::separator(),
            MenuItem::action("Save", Save),
            MenuItem::action("Close", CloseDocument),
            MenuItem::separator(),
            MenuItem::action("Open in External IDE", OpenExternal),
        ]),
        Menu::new("Go").items([
            MenuItem::action("Command Bar…", CommandBar),
            MenuItem::action("Go to Symbol…", GoToSymbol),
            MenuItem::action("Go to Definition", GoToDefinition),
            MenuItem::action("Peek Usages", PeekUsages),
            MenuItem::action("Find Usages", FindUsages),
            MenuItem::action("Search", SearchText),
            MenuItem::separator(),
            MenuItem::action("Stack List", StackList),
            MenuItem::action("Next in Stack", StackNext),
            MenuItem::action("Previous in Stack", StackPrevious),
        ]),
        Menu::new("View").items([
            MenuItem::action("Shelf", ToggleShelf),
            MenuItem::action("Details", ToggleDetails),
            MenuItem::action("Live", ToggleLive),
            MenuItem::action("Bytes", ToggleBytes),
            MenuItem::separator(),
            MenuItem::action("Follow System Theme", ThemeSystem),
            MenuItem::action("Dark Theme", ThemeDark),
            MenuItem::action("Light Theme", ThemeLight),
        ]),
        Menu::new("Sync").items([
            MenuItem::action("Sync Now", SyncNow),
            MenuItem::action("Sync Settings…", OpenSettings),
        ]),
    ]);
}
