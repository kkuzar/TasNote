//! The root view: workspace lifecycle, layout, actions and background events.
//!
//! All workspace calls that may touch the disk or the index run through [`TasApp::bg`] on the
//! background executor; the main thread only applies the results.

use crate::editor::{self, Tab};
use crate::palette::{Palette, PaletteEvent, PaletteMode};
use crate::save::{self, Leave};
use crate::sidebar::{self, SidebarData, SidebarMode};
use crate::{bookmarks, preview, sync_ui, *};
use gpui::{
    AnyElement, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement, PathPromptOptions, PromptLevel, Render, SharedString, Styled, Subscription,
    Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, Position};
use gpui_component::notification::Notification;
use gpui_component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, Theme, ThemeMode, TitleBar, WindowExt as _,
    h_flex, h_resizable, resizable_panel, v_flex,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tas_doc::Document;
use tas_workspace::{Event, Mode, TreeEntry, Workspace};

/// The workspace, shared with background tasks. Queries lock it for a few milliseconds.
pub type Ws = Arc<Mutex<Workspace>>;

pub fn lock(ws: &Ws) -> MutexGuard<'_, Workspace> {
    ws.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Dark,
    Light,
}

/// `~/Library/Application Support/TasNote/state.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppState {
    #[serde(default)]
    pub last_folder: Option<PathBuf>,
    /// Security-scoped bookmark of `last_folder`, base64.
    #[serde(default)]
    pub last_folder_bookmark: Option<String>,
    /// Security-scoped bookmarks of the picked sync folders, by path.
    #[serde(default)]
    pub sync_bookmarks: BTreeMap<String, String>,
    #[serde(default)]
    pub theme: ThemePref,
}

impl AppState {
    fn path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/TasNote/state.json"))
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
    }

    /// Writes on the background executor; a failed write only loses the "reopen" convenience.
    fn save_in_background(&self, cx: &mut Context<TasApp>) {
        if let Some(path) = Self::path() {
            let state = self.clone();
            cx.background_executor()
                .spawn(async move { state.save_to(&path) })
                .detach();
        }
    }
}

pub struct TasApp {
    focus: FocusHandle,
    pub ws: Option<Ws>,
    root: Option<PathBuf>,
    mode: Mode,
    opening: bool,
    /// The "unsaved changes" prompt is open.
    pub leaving: bool,
    state: AppState,
    pub expanded: HashSet<String>,
    pub tree: Vec<TreeEntry>,
    pub sidebar_mode: SidebarMode,
    pub sidebar: SidebarData,
    show_sidebar: bool,
    show_preview: bool,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    /// Parsed document of the active tab, for the preview and the note outline.
    pub doc: Option<Arc<Document>>,
    palette: Entity<Palette>,
    palette_open: bool,
    preview_task: Task<()>,
    events_task: Task<()>,
    pub auto_sync: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl TasApp {
    pub fn new(folder: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::path()
            .map(|p| AppState::load_from(&p))
            .unwrap_or_default();
        let palette = cx.new(|cx| Palette::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&palette, window, Self::on_palette_event),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.state.theme == ThemePref::System {
                    this.apply_theme(window, cx);
                }
            }),
        ];
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = Self {
            focus,
            ws: None,
            root: None,
            mode: Mode::Notebook,
            opening: false,
            leaving: false,
            state,
            expanded: HashSet::new(),
            tree: Vec::new(),
            sidebar_mode: SidebarMode::Files,
            sidebar: SidebarData::default(),
            show_sidebar: true,
            show_preview: true,
            tabs: Vec::new(),
            active: None,
            doc: None,
            palette,
            palette_open: false,
            preview_task: Task::ready(()),
            events_task: Task::ready(()),
            auto_sync: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.apply_theme(window, cx);
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.should_close(window, cx))
                .unwrap_or(true)
        });
        // Open the workspace after the first frame, so the window shows at once.
        cx.on_next_frame(window, move |this, window, cx| {
            // The sandbox needs the access to the folders before anything reads them.
            for bookmark in this.state.sync_bookmarks.values() {
                bookmarks::resolve(bookmark);
            }
            let root = folder.or_else(|| {
                let resolved = this
                    .state
                    .last_folder_bookmark
                    .as_deref()
                    .and_then(bookmarks::resolve);
                reopen_path(this.state.last_folder.clone(), resolved)
            });
            if let Some(root) = root {
                this.open_root(root, window, cx);
            }
        });
        this
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Runs `f` with the workspace on the background executor, then `then` on the main thread.
    pub fn bg<T: Send + 'static>(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&Workspace) -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let Some(ws) = self.ws.clone() else {
            return Task::ready(());
        };
        cx.spawn_in(window, async move |this, cx| {
            let value = cx
                .background_executor()
                .spawn(async move { f(&lock(&ws)) })
                .await;
            this.update_in(cx, |this, window, cx| then(this, value, window, cx))
                .ok();
        })
    }

    pub fn notify_error(
        &self,
        message: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.push_notification(Notification::error(message), cx);
    }

    // Workspace lifecycle.

    pub fn open_root(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.opening = true;
        self.ws = None;
        self.tabs.clear();
        self.active = None;
        self.doc = None;
        self.tree.clear();
        self.expanded.clear();
        self.sidebar = SidebarData::default();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let opened = {
                let root = root.clone();
                cx.background_executor()
                    .spawn(async move { Workspace::open(&root) })
                    .await
            };
            this.update_in(cx, |this, window, cx| {
                this.root_opened(root, opened, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn root_opened(
        &mut self,
        root: PathBuf,
        opened: anyhow::Result<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.opening = false;
        let mut ws = match opened {
            Ok(ws) => ws,
            Err(err) => {
                let message = format!("Cannot open {}: {err:#}", root.display());
                self.notify_error(message, window, cx);
                cx.notify();
                return;
            }
        };
        self.mode = ws.mode();
        if let Some(events) = ws.events() {
            self.events_task = Self::poll_events(events, window, cx);
        }
        let ws = Arc::new(Mutex::new(ws));
        self.ws = Some(ws.clone());
        window.set_window_title(&format!("{} — TasNote", folder_name(&root)));
        self.root = Some(root.clone());
        let bookmark = bookmarks::create(&root);
        // Keeps the old bookmark of the same folder if a new one cannot be made.
        if bookmark.is_some() || self.state.last_folder.as_ref() != Some(&root) {
            self.state.last_folder_bookmark = bookmark;
        }
        self.state.last_folder = Some(root);
        self.state.save_in_background(cx);
        self.palette.update(cx, |p, _| p.set_workspace(ws));
        self.refresh_tree(window, cx);
        sync_ui::schedule_auto_sync(self, window, cx);
        cx.notify();
    }

    fn poll_events(events: Receiver<Event>, window: &Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let mut batch = Vec::new();
                let alive = loop {
                    match events.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(TryRecvError::Empty) => break true,
                        Err(TryRecvError::Disconnected) => break false,
                    }
                };
                if batch.is_empty() && alive {
                    continue;
                }
                let applied = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        this.on_event(event, window, cx);
                    }
                });
                if !alive || applied.is_err() {
                    return;
                }
            }
        })
    }

    fn on_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::IndexUpdated { .. } => {
                self.refresh_tree(window, cx);
                self.refresh_sidebar(window, cx);
            }
            Event::FileChangedOnDisk(path) => self.disk_changed(&path, window, cx),
            Event::SyncFinished(result) => sync_ui::sync_finished(result, window, cx),
        }
    }

    pub fn refresh_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let expanded = self.expanded.clone();
        self.bg(
            window,
            cx,
            move |ws| ws.tree(&expanded),
            |this, tree, _, cx| {
                this.tree = tree;
                cx.notify();
            },
        )
        .detach();
    }

    pub fn toggle_folder(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_owned());
        }
        self.refresh_tree(window, cx);
    }

    pub fn set_sidebar_mode(
        &mut self,
        mode: SidebarMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_mode = mode;
        self.refresh_sidebar(window, cx);
        cx.notify();
    }

    /// Reloads the data of the visible sidebar page.
    pub fn refresh_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.active_tab().map(|t| t.path.clone());
        match self.sidebar_mode {
            SidebarMode::Files => {}
            SidebarMode::Outline => {
                let Some(path) = path else { return };
                if self
                    .active_tab()
                    .is_some_and(|t| t.kind.doc_format.is_some())
                {
                    self.sidebar.outline = self.note_outline(cx);
                    cx.notify();
                } else {
                    self.bg(
                        window,
                        cx,
                        move |ws| ws.outline(&path),
                        |this, symbols, _, cx| {
                            this.sidebar.outline = sidebar::code_outline(&symbols);
                            cx.notify();
                        },
                    )
                    .detach();
                }
            }
            SidebarMode::Backlinks => {
                let Some(path) = path else { return };
                self.bg(
                    window,
                    cx,
                    move |ws| ws.backlinks(&path),
                    |this, links, _, cx| {
                        this.sidebar.backlinks = links;
                        cx.notify();
                    },
                )
                .detach();
            }
            SidebarMode::Tags => self
                .bg(
                    window,
                    cx,
                    |ws| ws.tags(),
                    |this, tags, _, cx| {
                        this.sidebar.tags = tags;
                        cx.notify();
                    },
                )
                .detach(),
            SidebarMode::Tasks => self
                .bg(
                    window,
                    cx,
                    |ws| ws.tasks(false),
                    |this, tasks, _, cx| {
                        this.sidebar.tasks = tasks;
                        cx.notify();
                    },
                )
                .detach(),
        }
    }

    fn note_outline(&self, cx: &Context<Self>) -> Vec<sidebar::OutlineItem> {
        match (&self.doc, self.active_tab()) {
            (Some(doc), Some(tab)) => sidebar::note_outline(doc, &tab.editor.read(cx).value()),
            _ => Vec::new(),
        }
    }

    // Tabs and files.

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|ix| self.tabs.get(ix))
    }

    /// Opens `path` (or focuses its tab) and moves the cursor to the 0-based `line`.
    pub fn open_file(
        &mut self,
        path: &str,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.tabs.iter().position(|t| t.path == path) {
            self.activate(ix, window, cx);
            self.go_to_line(line, window, cx);
            return;
        }
        let rel = path.to_owned();
        let path = path.to_owned();
        self.bg(
            window,
            cx,
            move |ws| ws.read(&rel),
            move |this, text, window, cx| match text {
                Ok(text) => {
                    let tab = Tab::new(path, &text, window, cx);
                    this.tabs.push(tab);
                    this.activate(this.tabs.len() - 1, window, cx);
                    this.go_to_line(line, window, cx);
                }
                Err(err) => this.notify_error(format!("Cannot open {path}: {err:#}"), window, cx),
            },
        )
        .detach();
    }

    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(ix);
        self.doc = None;
        if let Some(tab) = self.tabs.get(ix) {
            tab.editor.update(cx, |e, cx| e.focus(window, cx));
        }
        self.schedule_preview(Duration::ZERO, window, cx);
        self.refresh_sidebar(window, cx);
        cx.notify();
    }

    fn go_to_line(&mut self, line: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(line), Some(tab)) = (line, self.active_tab()) {
            tab.editor.update(cx, |e, cx| {
                e.set_cursor_position(Position::new(line, 0), window, cx)
            });
        }
    }

    pub fn on_editor_event(
        &mut self,
        path: &str,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let Some(ix) = self.tabs.iter().position(|t| t.path == path) else {
            return;
        };
        let tab = &mut self.tabs[ix];
        tab.version += 1;
        if !tab.dirty {
            tab.dirty = true;
            cx.notify();
        }
        if self.active == Some(ix) {
            self.schedule_preview(Duration::from_millis(150), window, cx);
        }
    }

    /// Parses the active document in the background after `delay`; a newer call cancels it.
    pub fn schedule_preview(
        &mut self,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(format) = self.active_tab().and_then(|t| t.kind.doc_format) else {
            self.preview_task = Task::ready(());
            return;
        };
        self.preview_task = cx.spawn_in(window, async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(Some(text)) = this.update(cx, |this, cx| {
                this.active_tab()
                    .map(|t| t.editor.read(cx).value().to_string())
            }) else {
                return;
            };
            let doc = cx
                .background_executor()
                .spawn(async move { tas_doc::parse(&text, format) })
                .await;
            this.update(cx, |this, cx| {
                this.doc = Some(Arc::new(doc));
                if this.sidebar_mode == SidebarMode::Outline {
                    this.sidebar.outline = this.note_outline(cx);
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// Reloads a clean tab; marks a dirty one, so that the user knows before saving.
    fn disk_changed(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.iter().any(|t| t.path == path) {
            return;
        }
        let rel = path.to_owned();
        let path = path.to_owned();
        self.bg(
            window,
            cx,
            move |ws| ws.read(&rel),
            move |this, text, window, cx| {
                let Some(ix) = this.tabs.iter().position(|t| t.path == path) else {
                    return;
                };
                let tab = &mut this.tabs[ix];
                let on_disk = text.as_deref().ok().map(save::hash);
                let mut known = tab.disk_hash.lock().unwrap_or_else(PoisonError::into_inner);
                if tab.dirty {
                    tab.changed_on_disk = on_disk != Some(*known);
                    cx.notify();
                    return;
                }
                let (Ok(text), Some(on_disk)) = (text, on_disk) else {
                    return;
                };
                *known = on_disk;
                drop(known);
                let editor = tab.editor.clone();
                if editor.read(cx).value().as_ref() != text {
                    editor.update(cx, |e, cx| e.set_value(text, window, cx));
                    if this.active == Some(ix) {
                        this.schedule_preview(Duration::ZERO, window, cx);
                    }
                }
            },
        )
        .detach();
    }

    pub fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else { return };
        if !tab.dirty {
            self.remove_tab(ix, window, cx);
            return;
        }
        let path = tab.path.clone();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close {path} without saving?"),
            None,
            &["Close", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| {
                    if let Some(ix) = this.tabs.iter().position(|t| t.path == path) {
                        this.remove_tab(ix, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        match editor::next_active(self.active, ix, self.tabs.len()) {
            Some(next) => self.activate(next, window, cx),
            None => {
                self.active = None;
                self.doc = None;
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// Follows a link of the preview: wiki link, `sym:` link, URL or relative path.
    pub fn follow_link(
        &mut self,
        target: String,
        wiki: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if wiki {
            let name = target
                .split('#')
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned();
            self.bg(
                window,
                cx,
                move |ws| match ws.resolve_wiki(&target) {
                    Some(path) => Ok((path, false)),
                    None => ws.create_note(&name).map(|path| (path, true)),
                },
                |this, resolved, window, cx| match resolved {
                    Ok((path, created)) => {
                        if created {
                            this.refresh_tree(window, cx);
                        }
                        this.open_file(&path, None, window, cx);
                    }
                    Err(err) => {
                        this.notify_error(format!("Cannot create the note: {err:#}"), window, cx)
                    }
                },
            )
            .detach();
        } else if let Some((path, name)) = preview::parse_sym_link(&target) {
            let (path, name) = (path.to_owned(), name.to_owned());
            self.bg(
                window,
                cx,
                move |ws| ws.definitions(preview::last_segment(&name), Some(&path)),
                |this, hits, window, cx| match hits.first() {
                    Some(hit) => {
                        let (path, line) = (hit.location.path.clone(), hit.location.line);
                        this.open_file(&path, Some(line), window, cx);
                    }
                    None => this.notify_error("Symbol not found", window, cx),
                },
            )
            .detach();
        } else if target.contains("://") || target.starts_with("mailto:") {
            cx.open_url(&target);
        } else if let Some(path) = self
            .active_tab()
            .and_then(|t| preview::resolve_relative(&t.path, &target))
        {
            self.open_file(&path, None, window, cx);
        }
    }

    // Palette.

    fn open_palette(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.ws.is_none() {
            return;
        }
        self.palette_open = true;
        self.palette.update(cx, |p, cx| p.open(mode, window, cx));
        cx.notify();
    }

    /// Definitions or usages of the word under the cursor.
    fn open_word_palette(&mut self, usages: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let state = tab.editor.read(cx);
        let Some(word) = editor::word_at(&state.value(), state.cursor()) else {
            return;
        };
        let mode = if usages {
            PaletteMode::Usages(word)
        } else {
            PaletteMode::Definitions(word, tab.path.clone())
        };
        self.open_palette(mode, window, cx);
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<Palette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette_open = false;
        match event {
            PaletteEvent::Open { path, line } => self.open_file(path, *line, window, cx),
            PaletteEvent::Dismiss => match self.active_tab() {
                Some(tab) => tab.editor.update(cx, |e, cx| e.focus(window, cx)),
                None => self.focus.focus(window, cx),
            },
        }
        cx.notify();
    }

    /// Stores the bookmark of a sync folder that the user picked.
    pub fn remember_sync_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        if let Some(bookmark) = bookmarks::create(folder) {
            let key = folder.to_string_lossy().into_owned();
            self.state.sync_bookmarks.insert(key, bookmark);
            self.state.save_in_background(cx);
        }
    }

    // Theme.

    fn apply_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.state.theme {
            ThemePref::System => Theme::sync_system_appearance(Some(window), cx),
            ThemePref::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
            ThemePref::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        }
    }

    fn set_theme(&mut self, pref: ThemePref, window: &mut Window, cx: &mut Context<Self>) {
        self.state.theme = pref;
        self.state.save_in_background(cx);
        self.apply_theme(window, cx);
    }

    // Actions.

    fn on_open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(root) = paths.pop()
            {
                this.update_in(cx, |this, window, cx| {
                    this.leave(Leave::Open(root), window, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn on_new_note(&mut self, _: &NewNote, window: &mut Window, cx: &mut Context<Self>) {
        let name = format!("Untitled {}", unix_seconds());
        self.bg(
            window,
            cx,
            move |ws| ws.create_note(&name),
            |this, created, window, cx| match created {
                Ok(path) => {
                    this.refresh_tree(window, cx);
                    this.open_file(&path, None, window, cx);
                }
                Err(err) => {
                    this.notify_error(format!("Cannot create the note: {err:#}"), window, cx)
                }
            },
        )
        .detach();
    }

    fn on_open_external(&mut self, _: &OpenExternal, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else { return };
        let path = tab.path.clone();
        let line = tab.editor.read(cx).cursor_position().line;
        self.bg(
            window,
            cx,
            move |ws| ws.open_external(&path, line),
            |this, opened, window, cx| {
                if let Err(err) = opened {
                    let message = format!("Cannot open the external editor: {err:#}");
                    this.notify_error(message, window, cx);
                }
            },
        )
        .detach();
    }

    // Rendering.

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .root
            .as_deref()
            .map_or_else(|| "TasNote".into(), folder_name);
        let mode = match self.mode {
            Mode::Notebook => "Notebook",
            Mode::Ide => "IDE",
        };
        TitleBar::new().child(
            h_flex()
                .w_full()
                .pr_3()
                .justify_between()
                .child(div().text_sm().font_semibold().child(title))
                .when(self.ws.is_some(), |this| {
                    this.child(
                        h_flex()
                            .gap_2()
                            .child(sidebar::badge(mode, cx.theme().primary))
                            .child(
                                Button::new("sync-now")
                                    .ghost()
                                    .xsmall()
                                    .label("Sync")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        sync_ui::sync_now(this, window, cx)
                                    })),
                            ),
                    )
                }),
        )
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(div().text_2xl().font_semibold().child("TasNote"))
            .child(div().text_sm().text_color(muted).child(if self.opening {
                "Opening the folder…"
            } else {
                "Notes and code in one place. Open a folder to start."
            }))
            .when(!self.opening, |this| {
                this.child(
                    Button::new("welcome-open")
                        .primary()
                        .label("Open Folder…")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.on_open_folder(&OpenFolder, window, cx)
                        })),
                )
            })
            .into_any_element()
    }

    fn render_center(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .child(editor::render_tab_bar(self, cx))
            .child(match self.active_tab() {
                Some(tab) => div()
                    .flex_1()
                    .min_h_0()
                    .child(editor::render_editor(tab))
                    .into_any_element(),
                None => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(muted)
                    .child("⌘P Quick Open · ⌘T Go to Symbol · ⌘⇧F Search")
                    .into_any_element(),
            })
            .child(self.render_status(cx))
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (path, cursor) = match self.active_tab() {
            Some(tab) => {
                let pos = tab.editor.read(cx).cursor_position();
                (
                    format!("{} · {}", tab.path, tab.kind.language),
                    format!("Ln {}, Col {}", pos.line + 1, pos.character + 1),
                )
            }
            None => (String::new(), String::new()),
        };
        let theme = cx.theme();
        h_flex()
            .h(px(24.))
            .px_3()
            .justify_between()
            .border_t_1()
            .border_color(theme.status_bar_border)
            .bg(theme.status_bar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(path)
            .child(cursor)
    }
}

impl Focusable for TasApp {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TasApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_preview = self.show_preview
            && self
                .active_tab()
                .is_some_and(|t| t.kind.doc_format.is_some());
        let body = if self.ws.is_none() {
            self.render_welcome(cx)
        } else {
            // One layout id per panel set: the group keeps the sizes of each set apart.
            let id = match (self.show_sidebar, has_preview) {
                (true, true) => "main-sp",
                (true, false) => "main-s",
                (false, true) => "main-p",
                (false, false) => "main",
            };
            h_resizable(id)
                .child(
                    resizable_panel()
                        .size(px(260.))
                        .size_range(px(160.)..px(520.))
                        .visible(self.show_sidebar)
                        .child(sidebar::render(self, cx)),
                )
                .child(resizable_panel().child(self.render_center(cx)))
                .child(
                    resizable_panel()
                        .size(px(480.))
                        .visible(has_preview)
                        .child(preview::render(self, window, cx)),
                )
                .into_any_element()
        };
        let theme = cx.theme();
        v_flex()
            .id("tasnote")
            .key_context("TasApp")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(Self::on_open_folder))
            .on_action(cx.listener(Self::on_new_note))
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save_active(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(ix) = this.active {
                    this.close_tab(ix, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.open_palette(PaletteMode::QuickOpen, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| {
                this.open_palette(PaletteMode::Symbols, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SearchText, window, cx| {
                this.open_palette(PaletteMode::Search, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToDefinition, window, cx| {
                this.open_word_palette(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindUsages, window, cx| {
                this.open_word_palette(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.show_preview = !this.show_preview;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.show_sidebar = !this.show_sidebar;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ThemeSystem, window, cx| {
                this.set_theme(ThemePref::System, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ThemeDark, window, cx| {
                this.set_theme(ThemePref::Dark, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ThemeLight, window, cx| {
                this.set_theme(ThemePref::Light, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SyncNow, window, cx| sync_ui::sync_now(this, window, cx)),
            )
            .on_action(cx.listener(|this, _: &SyncSettings, window, cx| {
                sync_ui::open_settings(this, window, cx)
            }))
            .on_action(cx.listener(Self::on_open_external))
            .child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when(self.palette_open, |this| this.child(self.palette.clone()))
    }
}

/// The folder to reopen: the stored path, unless the bookmark says that the folder moved. The
/// stored spelling is kept, because the Keychain item is named after it.
fn reopen_path(stored: Option<PathBuf>, resolved: Option<PathBuf>) -> Option<PathBuf> {
    match (stored, resolved) {
        (Some(stored), Some(resolved))
            if stored.canonicalize().ok() != resolved.canonicalize().ok() =>
        {
            Some(resolved)
        }
        (stored, resolved) => stored.or(resolved),
    }
}

fn folder_name(root: &Path) -> SharedString {
    root.file_name()
        .map_or_else(
            || root.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
        .into()
}

/// Seconds since the Unix epoch: keeps "Untitled" note names unique.
fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/state.json");
        let state = AppState {
            last_folder: Some(PathBuf::from("/tmp/vault")),
            last_folder_bookmark: Some("Ym9vaw==".into()),
            sync_bookmarks: BTreeMap::from([("/Volumes/B".into(), "c3luYw==".into())]),
            theme: ThemePref::Dark,
        };
        state.save_to(&path).unwrap();
        assert_eq!(AppState::load_from(&path), state);
    }

    #[test]
    fn reopen_keeps_the_stored_path_unless_the_folder_moved() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().to_path_buf();
        let spelled = here.join(".");
        let gone = here.join("gone");
        assert_eq!(
            reopen_path(Some(spelled.clone()), Some(here.clone())),
            Some(spelled)
        );
        assert_eq!(
            reopen_path(Some(gone.clone()), Some(here.clone())),
            Some(here)
        );
        assert_eq!(reopen_path(Some(gone.clone()), None), Some(gone));
        assert_eq!(reopen_path(None, None), None);
    }

    #[test]
    fn state_defaults_on_missing_or_bad_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert_eq!(AppState::load_from(&path), AppState::default());
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(AppState::load_from(&path), AppState::default());
        std::fs::write(&path, br#"{"theme":"light"}"#).unwrap();
        assert_eq!(AppState::load_from(&path).theme, ThemePref::Light);
    }
}
