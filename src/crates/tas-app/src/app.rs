//! The root view: Space lifecycle, the Stack, layout, actions and background events.
//!
//! All workspace calls that may touch the disk or the index run through [`TasApp::bg`] on the
//! background executor; the main thread only applies the results.

use crate::command_bar::{CommandBar, CommandBarEvent, Item};
use crate::details::{self, Details, DetailsView};
use crate::editor::{ModeChip, StackEntry};
use crate::page::{self, PromptStrip};
use crate::peek::{self, Peek};
use crate::save::{self, Leave};
use crate::shelf::{self, Shelf, ShelfView};
use crate::space::{SpaceKind, Store};
use crate::stack::Stack;
use crate::status_bar::{self, Level, NoticeLog, SyncState, TaskMeter};
use crate::{
    CommandBar as OpenCommandBar, big_page, bookmarks, byte_view, preview, settings, sync_ui,
    title_strip, *,
};
use futures::channel::oneshot;
use gpui::{
    Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ModifiersChangedEvent, ParentElement, PathPromptOptions, Render, SharedString, Styled,
    Subscription, Task, Window, WindowHandle, div, prelude::FluentBuilder as _,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Root, Theme, ThemeMode, h_flex, v_flex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tas_doc::Document;
use tas_workspace::{DirEntry, Event, IndexState, Mode, Workspace};

/// The workspace, shared with background tasks. It locks inside, per call: a save or a read
/// never waits for a slow query.
pub type Ws = Arc<Workspace>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    System,
    #[default]
    Dark,
    Light,
}

/// One entry of the StartPage's Recent list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    pub path: PathBuf,
    /// Security-scoped bookmark of `path`, base64.
    #[serde(default)]
    pub bookmark: Option<String>,
}

const RECENT_CAP: usize = 8;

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
    /// Folders and files opened before, newest first.
    #[serde(default)]
    pub recent: Vec<Recent>,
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

    /// Puts `path` first in Recent; a missing bookmark keeps the old one.
    pub fn remember(&mut self, path: PathBuf, bookmark: Option<String>) {
        let old = self
            .recent
            .iter()
            .position(|r| r.path == path)
            .and_then(|ix| self.recent.remove(ix).bookmark);
        let bookmark = bookmark.or(old);
        self.recent.insert(0, Recent { path, bookmark });
        self.recent.truncate(RECENT_CAP);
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
    pub store: Option<Store>,
    root: Option<PathBuf>,
    pub space: SpaceKind,
    pub opening: bool,
    /// A native "unsaved changes" prompt is open, or "Save All" runs.
    pub leaving: bool,
    state: AppState,
    /// The open documents, in the order of opening.
    pub entries: Vec<StackEntry>,
    pub active: Option<usize>,
    stack: Stack,
    /// Parsed current note, for the Live view and Details.
    pub doc: Option<Arc<Document>>,
    /// Done, text and line of the current note's tasks.
    pub doc_tasks: Vec<(bool, String, u32)>,
    pub shelf: Shelf,
    pub details: Details,
    command_bar: Entity<CommandBar>,
    command_bar_open: bool,
    /// The one Peek.
    pub peek: Option<Peek>,
    pub peek_focus: FocusHandle,
    /// The menu of the IndexState in the Status bar.
    pub index_menu: bool,
    pub notices: NoticeLog,
    pub log_open: bool,
    pub prompt: Option<PromptStrip>,
    /// Dirty documents that changed on disk while another PromptStrip was open.
    pending_disk: Vec<String>,
    pub meters: Vec<TaskMeter>,
    pub sync_state: SyncState,
    pub index_state: IndexState,
    pub settings: Option<WindowHandle<Root>>,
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
        let command_bar = cx.new(|cx| CommandBar::new(window, cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let subscriptions = vec![
            cx.subscribe_in(&command_bar, window, Self::on_command_bar_event),
            cx.subscribe_in(&search, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.run_search(window, cx),
                InputEvent::PressEnter { .. } => {
                    if let Some(hit) = this.shelf.hits.first() {
                        let (path, line) = (hit.path.clone(), hit.line);
                        this.open_file(&path, Some(line), window, cx);
                    }
                }
                _ => {}
            }),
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
            store: None,
            root: None,
            space: SpaceKind::default(),
            opening: false,
            leaving: false,
            state,
            entries: Vec::new(),
            active: None,
            stack: Stack::default(),
            doc: None,
            doc_tasks: Vec::new(),
            shelf: Shelf::new(search),
            details: Details::default(),
            command_bar,
            command_bar_open: false,
            peek: None,
            peek_focus: cx.focus_handle(),
            index_menu: false,
            notices: NoticeLog::default(),
            log_open: false,
            prompt: None,
            pending_disk: Vec::new(),
            meters: Vec::new(),
            sync_state: SyncState::Off,
            index_state: IndexState::Off,
            settings: None,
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
        // Open the Space after the first frame, so the window shows at once.
        cx.on_next_frame(window, move |this, window, cx| {
            // The sandbox needs the access to the folders before anything reads them.
            for bookmark in this.state.sync_bookmarks.values() {
                bookmarks::resolve(bookmark);
            }
            let path = folder.or_else(|| {
                let resolved = this
                    .state
                    .last_folder_bookmark
                    .as_deref()
                    .and_then(bookmarks::resolve);
                reopen_path(this.state.last_folder.clone(), resolved)
            });
            if let Some(path) = path {
                this.open_path(path, window, cx);
            }
        });
        this
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn recent(&self) -> &[Recent] {
        &self.state.recent
    }

    /// Name and kind of what is open.
    pub fn space_chip(&self) -> Option<(SharedString, SpaceKind)> {
        self.store.as_ref()?;
        let name = match self.space {
            SpaceKind::File => self.entries.first()?.name().to_owned().into(),
            _ => folder_name(self.root()?),
        };
        Some((name, self.space))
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
            let value = cx.background_executor().spawn(async move { f(&ws) }).await;
            this.update_in(cx, |this, window, cx| then(this, value, window, cx))
                .ok();
        })
    }

    /// Like [`Self::bg`], for reading a document of any Space.
    pub fn read_bg(
        &self,
        rel: String,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, anyhow::Result<String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let text = cx
                .background_executor()
                .spawn(async move { store.read(&rel) })
                .await;
            this.update_in(cx, |this, window, cx| then(this, text, window, cx))
                .ok();
        })
        .detach();
    }

    // Notices, the PromptStrip and the LockChip.

    pub fn notify(&mut self, level: Level, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notices.push(level, text);
        cx.notify();
    }

    pub fn notify_error(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notify(Level::Error, text, cx);
    }

    /// Shows a PromptStrip. The receiver gets the chosen button, or an error if another strip
    /// replaced this one.
    pub fn ask(
        &mut self,
        message: String,
        detail: String,
        buttons: &'static [&'static str],
        path: Option<String>,
        locks: bool,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<usize> {
        let (answer, receiver) = oneshot::channel();
        self.prompt = Some(PromptStrip {
            message,
            detail,
            buttons,
            path,
            locks,
            answer,
        });
        cx.notify();
        receiver
    }

    pub fn answer(&mut self, choice: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prompt) = self.prompt.take() {
            // The asker is gone only if its task was dropped with the window.
            let _ = prompt.answer.send(choice);
            self.focus_page(window, cx);
            cx.notify();
            // Asks about the next waiting change, if the document still differs from the disk.
            for path in std::mem::take(&mut self.pending_disk) {
                self.disk_changed(&path, window, cx);
            }
        }
    }

    /// The current document waits for an answer that typing must not get ahead of.
    pub fn locked(&self) -> bool {
        self.prompt.as_ref().is_some_and(|p| {
            p.locks && p.path.as_deref() == self.active_entry().map(|e| e.path.as_str())
        })
    }

    /// The LockChip: only when you cannot type.
    pub fn lock_chip(&self) -> Option<&'static str> {
        if self.locked() {
            Some("Locked (changed on disk)")
        } else if self.active_entry()?.read_only {
            Some("Opened read-only")
        } else if self.active_entry()?.mode == ModeChip::Live {
            Some("Read-only")
        } else {
            None
        }
    }

    // Space lifecycle.

    /// Opens a folder (Folder or Vault) or a single File.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if path.is_file() {
            self.open_single(path, window, cx);
        } else {
            self.open_root(path, window, cx);
        }
    }

    /// Forgets the current Space.
    fn close_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ws = None;
        self.store = None;
        self.root = None;
        self.entries.clear();
        self.stack.clear();
        self.active = None;
        self.doc = None;
        self.doc_tasks.clear();
        self.shelf.reset();
        self.details.reset();
        self.details.word = None;
        self.details.references.clear();
        self.details.heading = None;
        self.peek = None;
        self.index_menu = false;
        self.prompt = None;
        self.pending_disk.clear();
        self.meters.clear();
        self.sync_state = SyncState::Off;
        self.index_state = IndexState::Off;
        self.events_task = Task::ready(());
        self.auto_sync = Task::ready(());
        self.focus.focus(window, cx);
        window.set_window_title("TasNote");
    }

    fn open_root(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.close_space(window, cx);
        self.opening = true;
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
        let ws = match opened {
            Ok(ws) => ws,
            Err(err) => {
                self.notify_error(format!("Cannot open {}: {err:#}", root.display()), cx);
                return;
            }
        };
        self.space = match ws.mode() {
            Mode::Notebook => SpaceKind::Vault,
            Mode::Ide => SpaceKind::Folder,
        };
        if let Some(events) = ws.events() {
            self.events_task = Self::poll_events(events, window, cx);
        }
        // The first build runs now; `poll_events` follows it.
        self.set_index_state(
            IndexState::Building {
                done_files: 0,
                total_files_estimate: 0,
            },
            cx,
        );
        let ws = Arc::new(ws);
        self.ws = Some(ws.clone());
        if self.command_bar_open {
            let ws = ws.clone();
            self.command_bar
                .update(cx, |bar, cx| bar.set_workspace(ws, window, cx));
        }
        self.store = Some(Store::Workspace(ws));
        window.set_window_title(&format!("{} — TasNote", folder_name(&root)));
        self.root = Some(root.clone());
        let bookmark = bookmarks::create(&root);
        // Keeps the old bookmark of the same folder if a new one cannot be made.
        if bookmark.is_some() || self.state.last_folder.as_ref() != Some(&root) {
            self.state.last_folder_bookmark = bookmark.clone();
        }
        self.state.last_folder = Some(root.clone());
        self.state.remember(root, bookmark);
        self.state.save_in_background(cx);
        self.refresh_tree(window, cx);
        self.refresh_panels(window, cx);
        sync_ui::refresh_sync(self, window, cx);
        cx.notify();
    }

    fn open_single(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
            return;
        };
        let store = Store::File(dir.to_path_buf());
        let (dir, name) = (dir.to_path_buf(), name.to_string_lossy().into_owned());
        cx.spawn_in(window, async move |this, cx| {
            let (binary, big, text) = {
                let (store, name, file) = (store.clone(), name.clone(), file.clone());
                cx.background_executor()
                    .spawn(async move {
                        if let Some(buf) = byte_view::open_if_binary(&file) {
                            return (Some(buf), None, Ok(String::new()));
                        }
                        match big_page::open_if_big(&file) {
                            Some(buf) => (None, Some(buf), Ok(String::new())),
                            None => (None, None, store.read(&name)),
                        }
                    })
                    .await
            };
            this.update_in(cx, |this, window, cx| match text {
                Ok(text) => {
                    this.close_space(window, cx);
                    this.space = SpaceKind::File;
                    this.store = Some(store);
                    this.root = Some(dir);
                    window.set_window_title(&format!("{name} — TasNote"));
                    this.state.remember(file.clone(), bookmarks::create(&file));
                    this.state.save_in_background(cx);
                    match (binary, big) {
                        (Some(buf), _) => this.add_binary(name.clone(), buf, window, cx),
                        (_, Some(buf)) => this.add_big(name.clone(), buf, None, window, cx),
                        _ => {
                            let entry = StackEntry::new(name.clone(), &text, window, cx);
                            this.entries.push(entry);
                            this.activate(0, window, cx);
                        }
                    }
                    this.refresh_tree(window, cx);
                }
                Err(err) => {
                    this.notify_error(format!("Cannot open {}: {err:#}", file.display()), cx)
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens a file or folder that a panel returned. A file of the current Folder or Vault
    /// joins the Stack; anything else becomes the Space.
    fn open_chosen(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let inside = self
            .ws
            .as_ref()
            .zip(self.root.as_ref())
            .and_then(|(_, root)| {
                let root = root.canonicalize().ok()?;
                let path = path.canonicalize().ok()?;
                if !path.is_file() {
                    return None;
                }
                Some(path.strip_prefix(root).ok()?.to_str()?.to_owned())
            });
        match inside {
            Some(rel) => self.open_file(&rel, None, window, cx),
            None => self.leave(Leave::Open(path), window, cx),
        }
    }

    pub fn open_recent(&mut self, recent: Recent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(bookmark) = &recent.bookmark {
            bookmarks::resolve(bookmark);
        }
        self.leave(Leave::Open(recent.path), window, cx);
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
                // A build reports its progress only through `index_state`.
                let Ok((ws, busy)) = this.update(cx, |this, _| {
                    let busy = !matches!(
                        this.index_state,
                        IndexState::Ready { .. } | IndexState::Off | IndexState::Error(_)
                    );
                    (this.ws.clone(), busy)
                }) else {
                    return;
                };
                if (busy || !batch.is_empty())
                    && let Some(ws) = ws
                {
                    let state = cx
                        .background_executor()
                        .spawn(async move { ws.index_state() })
                        .await;
                    if this
                        .update(cx, |this, cx| this.set_index_state(state, cx))
                        .is_err()
                    {
                        return;
                    }
                }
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
            // A build's progress shows in the TaskMeter only: the panels wait for its end.
            Event::IndexUpdated { progress, tree, .. } => {
                if tree {
                    self.refresh_tree(window, cx);
                }
                if !progress {
                    self.refresh_panels(window, cx);
                }
                cx.notify();
            }
            Event::FileChangedOnDisk(path) => self.disk_changed(&path, window, cx),
            Event::SyncFinished(result) => sync_ui::sync_finished(self, result, cx),
        }
    }

    /// Keeps the TaskMeter of a running build in step with the IndexState.
    fn set_index_state(&mut self, state: IndexState, cx: &mut Context<Self>) {
        if state == self.index_state {
            return;
        }
        self.meters.retain(|m| m.id != "index");
        if let IndexState::Building {
            done_files,
            total_files_estimate,
        } = state
        {
            self.meters.push(TaskMeter {
                id: "index",
                label: "Indexing".into(),
                progress: status_bar::index_progress(done_files, total_files_estimate),
                cancel: Some(Rc::new(|this, window, cx| {
                    this.bg(
                        window,
                        cx,
                        |ws| {
                            ws.cancel_indexing();
                            ws.index_state()
                        },
                        |this, state, _, cx| this.set_index_state(state, cx),
                    )
                    .detach();
                })),
            });
        }
        self.index_state = state;
        cx.notify();
    }

    /// Scans the Space again after a cancel or an error.
    pub fn reindex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bg(
            window,
            cx,
            |ws| {
                ws.reindex();
                ws.index_state()
            },
            |this, state, _, cx| this.set_index_state(state, cx),
        )
        .detach();
    }

    // Shelf and Details.

    pub fn refresh_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.space == SpaceKind::File {
            let files = self
                .entries
                .iter()
                .map(|e| DirEntry {
                    path: e.path.clone(),
                    name: e.name().to_owned(),
                    is_dir: false,
                    has_children: false,
                })
                .collect();
            self.shelf.set_dirs([(String::new(), files)].into());
            cx.notify();
            return;
        }
        let expanded = self.shelf.expanded.clone();
        self.shelf.tree_task = self.bg(
            window,
            cx,
            move |ws| shelf::load_dirs(ws, &expanded),
            |this, dirs, _, cx| {
                this.shelf.set_dirs(dirs);
                cx.notify();
            },
        );
    }

    pub fn toggle_folder(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shelf.expanded.remove(path) {
            self.shelf.expanded.insert(path.to_owned());
        }
        self.shelf.rebuild();
        cx.notify();
        self.refresh_tree(window, cx);
    }

    /// A Path segment: opens the Shelf's Files view at `path`.
    pub fn reveal(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.shelf.open = true;
        self.shelf.view = ShelfView::Files;
        let is_dir = self.active_entry().is_none_or(|e| e.path != path);
        self.shelf.expand_to(path, is_dir);
        // The click on the Path must not keep the keys.
        self.focus_page(window, cx);
        self.shelf.scroll_pending = true;
        self.refresh_tree(window, cx);
        cx.notify();
    }

    pub fn set_shelf_view(&mut self, view: ShelfView, window: &mut Window, cx: &mut Context<Self>) {
        self.shelf.view = view;
        if view == ShelfView::Search {
            self.shelf.search.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.focus_page(window, cx);
        }
        self.refresh_panels(window, cx);
        cx.notify();
    }

    pub fn set_details_view(
        &mut self,
        view: DetailsView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.details.view = view;
        self.refresh_panels(window, cx);
        cx.notify();
    }

    pub fn on_toggle_shelf(
        &mut self,
        _: &ToggleShelf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shelf.open = !self.shelf.open;
        if self.shelf.open {
            self.set_shelf_view(self.shelf.view, window, cx);
        } else {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    pub fn on_toggle_details(
        &mut self,
        _: &ToggleDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.details.open = !self.details.open;
        self.refresh_panels(window, cx);
        cx.notify();
    }

    /// Opens the Shelf's Search view with `query`.
    pub fn search_for(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.shelf.open = true;
        self.shelf.view = ShelfView::Search;
        self.shelf.search.update(cx, |s, cx| {
            s.set_value(query, window, cx);
            s.focus(window, cx);
        });
        self.run_search(window, cx);
        cx.notify();
    }

    /// Searches in the background; a newer query replaces a running one.
    fn run_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.shelf.search.read(cx).value().trim().to_owned();
        if text.is_empty() {
            self.shelf.hits.clear();
            cx.notify();
            return;
        }
        self.shelf.search_task = self.bg(
            window,
            cx,
            move |ws| ws.search(&text, 200),
            |this, hits, _, cx| {
                this.shelf.hits = hits;
                cx.notify();
            },
        );
    }

    /// Reloads the data of the visible drawer views.
    fn refresh_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shelf.open {
            match self.shelf.view {
                ShelfView::Files => {}
                ShelfView::Search => self.run_search(window, cx),
                ShelfView::Tags => self
                    .bg(
                        window,
                        cx,
                        |ws| (ws.tags(), ws.tasks(false)),
                        |this, (tags, tasks), _, cx| {
                            this.shelf.tags = tags;
                            this.shelf.tasks = tasks;
                            cx.notify();
                        },
                    )
                    .detach(),
            }
        }
        if !self.details.open {
            return;
        }
        let path = self.active_entry().map(|e| e.path.clone());
        match (self.details.view, path) {
            (DetailsView::Outline, Some(path)) => {
                if self.is_note() {
                    self.details.outline = self.note_outline(cx);
                    cx.notify();
                } else {
                    self.bg(
                        window,
                        cx,
                        move |ws| ws.outline(&path),
                        |this, symbols, _, cx| {
                            this.details.outline = details::code_outline(&symbols);
                            cx.notify();
                        },
                    )
                    .detach();
                }
            }
            (DetailsView::Backlinks, Some(path)) => self
                .bg(
                    window,
                    cx,
                    move |ws| ws.backlinks(&path),
                    |this, links, _, cx| {
                        this.details.backlinks = links;
                        cx.notify();
                    },
                )
                .detach(),
            (DetailsView::References, _) => {
                if let Some(word) = self.details.word.clone() {
                    self.bg(
                        window,
                        cx,
                        move |ws| ws.usages(&word),
                        |this, references, _, cx| {
                            this.details.references = references;
                            cx.notify();
                        },
                    )
                    .detach();
                }
            }
            _ => {}
        }
    }

    fn is_note(&self) -> bool {
        self.active_entry()
            .is_some_and(|e| e.kind.doc_format.is_some())
    }

    fn note_outline(&self, cx: &Context<Self>) -> Vec<details::OutlineItem> {
        match (&self.doc, self.active_entry()) {
            (Some(doc), Some(entry)) => details::note_outline(doc, &entry.page.text(cx)),
            _ => Vec::new(),
        }
    }

    // The Stack and files.

    pub fn active_entry(&self) -> Option<&StackEntry> {
        self.active.and_then(|ix| self.entries.get(ix))
    }

    pub fn entry_index(&self, path: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.path == path)
    }

    /// Opens `path` (or shows its document) and moves the caret to the 0-based `line`.
    pub fn open_file(
        &mut self,
        path: &str,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.entry_index(path) {
            self.activate(ix, window, cx);
            self.go_to_line(line, window, cx);
            return;
        }
        self.open_binary_or(
            path.to_owned(),
            window,
            cx,
            move |this, path, window, cx| this.open_text_file(path, line, window, cx),
        );
    }

    fn open_text_file(
        &mut self,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_big_or(path, line, window, cx, move |this, path, window, cx| {
            this.read_text_file(path, line, window, cx)
        });
    }

    fn read_text_file(
        &mut self,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_bg(path.clone(), window, cx, move |this, text, window, cx| {
            match text {
                Ok(text) => {
                    // Opened twice before the first read ended.
                    let ix = this.entry_index(&path).unwrap_or_else(|| {
                        let entry = StackEntry::new(path, &text, window, cx);
                        this.entries.push(entry);
                        this.entries.len() - 1
                    });
                    this.activate(ix, window, cx);
                    this.go_to_line(line, window, cx);
                }
                Err(err) => this.notify_error(format!("Cannot open {path}: {err:#}"), cx),
            }
        });
    }

    /// Makes the document the current one and the most recent of the Stack.
    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get(ix) {
            self.stack.visit(&entry.path);
            self.show(ix, window, cx);
        }
    }

    fn show(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(ix);
        self.peek = None;
        self.doc = None;
        self.doc_tasks.clear();
        self.details.reset();
        self.sync_details_view();
        self.focus_page(window, cx);
        self.schedule_preview(Duration::ZERO, window, cx);
        self.refresh_panels(window, cx);
        cx.notify();
    }

    /// ⌃Tab / ⌃⇧Tab: the Stack in most-recent order, until ⌃ is released.
    fn cycle(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.stack.step(back).map(str::to_owned);
        if let Some(ix) = next.and_then(|path| self.entry_index(&path)) {
            self.show(ix, window, cx);
        }
    }

    /// The Page takes the keys; without an editor on screen, the window does.
    pub fn focus_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_entry() {
            Some(entry) if entry.mode != ModeChip::Live => entry.page.focus(window, cx),
            _ => self.focus.focus(window, cx),
        }
    }

    fn go_to_line(&mut self, line: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((line, ix)) = line.zip(self.active) else {
            return;
        };
        if let Some(entry) = self.entries.get_mut(ix)
            && entry.mode != ModeChip::Bytes
        {
            entry.mode = ModeChip::Text;
            entry.page.go_to_line(line, window, cx);
            cx.notify();
        }
    }

    pub fn toggle_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active.and_then(|ix| self.entries.get_mut(ix)) else {
            return;
        };
        if entry.kind.doc_format.is_none() {
            return;
        }
        entry.mode = match entry.mode {
            // Leave the Byte view first (⇧⌘B).
            ModeChip::Bytes => return,
            ModeChip::Text => ModeChip::Live,
            ModeChip::Live => ModeChip::Text,
        };
        self.focus_page(window, cx);
        cx.notify();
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
        let Some(ix) = self.entry_index(path) else {
            return;
        };
        let entry = &mut self.entries[ix];
        entry.version += 1;
        if !entry.dirty {
            entry.dirty = true;
            cx.notify();
        }
        if self.active == Some(ix) {
            self.schedule_preview(Duration::from_millis(150), window, cx);
        }
    }

    /// Parses the current note in the background after `delay`; a newer call cancels it.
    pub fn schedule_preview(
        &mut self,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(format) = self.active_entry().and_then(|e| e.kind.doc_format) else {
            self.preview_task = Task::ready(());
            return;
        };
        self.preview_task = cx.spawn_in(window, async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(Some(text)) =
                this.update(cx, |this, cx| this.active_entry().map(|e| e.page.text(cx)))
            else {
                return;
            };
            let (doc, tasks) = cx
                .background_executor()
                .spawn(async move {
                    let doc = tas_doc::parse(&text, format);
                    let tasks = doc
                        .tasks
                        .iter()
                        .map(|t| {
                            let line = details::line_of(&text, t.range.start);
                            (t.done, t.text.clone(), line)
                        })
                        .collect();
                    (doc, tasks)
                })
                .await;
            this.update(cx, |this, cx| {
                this.doc = Some(Arc::new(doc));
                this.doc_tasks = tasks;
                if this.details.open && this.details.view == DetailsView::Outline {
                    this.details.outline = this.note_outline(cx);
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// Reloads a clean document; a dirty one gets a PromptStrip.
    pub fn disk_changed(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A big-file Page watches its own file.
        if self.entry_index(path).is_none()
            || self.big_page(path).is_some()
            || self.bytes_disk_changed(path, cx)
        {
            return;
        }
        let path = path.to_owned();
        self.read_bg(path.clone(), window, cx, move |this, text, window, cx| {
            let Some(ix) = this.entry_index(&path) else {
                return;
            };
            let entry = &mut this.entries[ix];
            let on_disk = text.as_deref().ok().map(save::hash);
            let mut known = entry
                .disk_hash
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if entry.dirty {
                let changed = on_disk != Some(*known);
                drop(known);
                let asking = this.prompt.as_ref().map(|p| p.path.as_deref());
                match dirty_disk_change(changed, asking, &path) {
                    DirtyChange::Ask => this.ask_changed_on_disk(path, window, cx),
                    DirtyChange::Queue => {
                        if !this.pending_disk.contains(&path) {
                            this.pending_disk.push(path);
                        }
                    }
                    DirtyChange::Ignore => {}
                }
                return;
            }
            let (Ok(text), Some(on_disk)) = (text, on_disk) else {
                return;
            };
            *known = on_disk;
            drop(known);
            if entry.page.text(cx) != text {
                entry.encoding = crate::editor::EncodingChip::detect(&text);
                entry.page.set_text(text, window, cx);
                if this.active == Some(ix) {
                    this.schedule_preview(Duration::ZERO, window, cx);
                }
                cx.notify();
            }
        });
    }

    /// ⌘W.
    fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let path = entry.path.clone();
        if !entry.dirty {
            self.remove_entry(&path, window, cx);
            return;
        }
        let answer = self.ask(
            format!("Close {path} without saving?"),
            String::new(),
            &["Close", "Cancel"],
            Some(path.clone()),
            false,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.remove_entry(&path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub fn remove_entry(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.entry_index(path) else {
            return;
        };
        let current = self.active_entry().map(|e| e.path.clone());
        self.entries.remove(ix);
        self.stack.remove(path);
        if self
            .prompt
            .as_ref()
            .is_some_and(|p| p.path.as_deref() == Some(path))
        {
            self.prompt = None;
        }
        let next = current
            .filter(|c| c != path)
            .or_else(|| self.stack.recent().first().cloned())
            .and_then(|p| self.entry_index(&p));
        match next {
            Some(next) => self.activate(next, window, cx),
            None => {
                self.active = None;
                self.peek = None;
                self.doc = None;
                self.details.reset();
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// Follows a link of the Live view: wiki link, `sym:` link, URL or relative path.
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
                    Err(err) => this.notify_error(format!("Cannot create the note: {err:#}"), cx),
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
                    None => this.notify_error("Symbol not found", cx),
                },
            )
            .detach();
        } else if target.contains("://") || target.starts_with("mailto:") {
            cx.open_url(&target);
        } else if let Some(path) = self
            .active_entry()
            .and_then(|e| preview::resolve_relative(&e.path, &target))
        {
            self.open_file(&path, None, window, cx);
        }
    }

    // Command bar, Stack list and code navigation.

    fn open_command_bar(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = None;
        self.command_bar_open = true;
        let ws = self.ws.clone();
        self.command_bar
            .update(cx, |bar, cx| bar.open(ws, prefix, window, cx));
        cx.notify();
    }

    /// ⌘E.
    fn open_stack_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stack.commit();
        let items: Vec<Item> = self
            .stack
            .recent()
            .iter()
            .filter_map(|path| {
                let entry = &self.entries[self.entry_index(path)?];
                Some(Item {
                    badge: entry.dirty.then(|| "unsaved".to_owned()),
                    ..Item::from_path(path.clone())
                })
            })
            .collect();
        if items.is_empty() {
            return;
        }
        self.peek = None;
        self.command_bar_open = true;
        self.command_bar
            .update(cx, |bar, cx| bar.open_stack(items, window, cx));
        cx.notify();
    }

    /// F12: jumps to the definition of the word at the caret; lists them when none ranks first.
    fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let Some(word) = entry.page.word_at_caret(cx) else {
            return;
        };
        let from = entry.path.clone();
        self.bg(
            window,
            cx,
            move |ws| (ws.definitions(&word, Some(&from)), word, from),
            |this, (hits, word, from), window, cx| {
                let best = match hits.as_slice() {
                    [] => {
                        this.notify(Level::Info, format!("No definition of {word}"), cx);
                        return;
                    }
                    [only] => Some(only),
                    [first, second, ..] => {
                        (first.location.confidence > second.location.confidence).then_some(first)
                    }
                };
                if let Some(best) = best {
                    let (path, line) = (best.location.path.clone(), best.location.line);
                    this.open_file(&path, Some(line), window, cx);
                } else if let Some(ws) = this.ws.clone() {
                    this.peek = None;
                    this.command_bar_open = true;
                    this.command_bar.update(cx, |bar, cx| {
                        bar.open_definitions(ws, word, from, hits, window, cx)
                    });
                    cx.notify();
                }
            },
        )
        .detach();
    }

    /// ⇧F12: the usages of the word at the caret, in Details › References.
    fn find_usages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(word) = self.active_entry().and_then(|e| e.page.word_at_caret(cx)) else {
            return;
        };
        self.details.word = Some(word);
        self.details.heading = None;
        self.details.references.clear();
        self.details.open = true;
        self.set_details_view(DetailsView::References, window, cx);
    }

    fn on_command_bar_event(
        &mut self,
        _: &Entity<CommandBar>,
        event: &CommandBarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_bar_open = false;
        self.focus_page(window, cx);
        match event {
            CommandBarEvent::Open { path, line } => self.open_file(path, *line, window, cx),
            CommandBarEvent::Peek { name, path, line } => {
                self.peek_definition(name.clone(), path.clone(), *line, window, cx)
            }
            CommandBarEvent::References { heading, locations } => {
                // No word: the panel keeps this list instead of asking for usages again.
                self.details.word = None;
                self.details.heading = Some(heading.clone());
                self.details.references.clone_from(locations);
                self.details.open = true;
                self.set_details_view(DetailsView::References, window, cx);
            }
            &CommandBarEvent::Goto { line, column } => {
                if let Some(entry) = self.active.and_then(|ix| self.entries.get_mut(ix)) {
                    if entry.mode == ModeChip::Live {
                        entry.mode = ModeChip::Text;
                        entry.page.focus(window, cx);
                    }
                    entry.page.go_to(line, column, window, cx);
                }
            }
            &CommandBarEvent::Offset(offset) => {
                if let Some(entry) = self.active.and_then(|ix| self.entries.get_mut(ix)) {
                    if entry.mode == ModeChip::Live {
                        entry.mode = ModeChip::Text;
                        entry.page.focus(window, cx);
                    }
                    entry.page.goto_offset(offset, window, cx);
                }
            }
            CommandBarEvent::Tag(tag) => self.search_for(format!("#{tag}"), window, cx),
            CommandBarEvent::Command(action) => {
                window.dispatch_action(action.boxed_clone(), cx);
            }
            CommandBarEvent::Dismiss => {}
        }
        cx.notify();
    }

    // IndexState.

    pub fn pause_indexing(&mut self, pause: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.bg(
            window,
            cx,
            move |ws| {
                if pause {
                    ws.pause_indexing();
                } else {
                    ws.resume_indexing();
                }
                ws.index_state()
            },
            |this, state, _, cx| this.set_index_state(state, cx),
        )
        .detach();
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

    pub fn on_open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.pick(false, window, cx);
    }

    pub fn on_open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        self.pick(true, window, cx);
    }

    fn pick(&mut self, files: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories: !files,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                this.update_in(cx, |this, window, cx| this.open_chosen(path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// A new, empty folder for notes.
    pub fn on_new_vault(&mut self, _: &NewVault, window: &mut Window, cx: &mut Context<Self>) {
        let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
        let path = cx.prompt_for_new_path(&home.join("Documents"), Some("Vault"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = path.await {
                this.update_in(cx, |this, window, cx| {
                    match std::fs::create_dir_all(&path) {
                        Ok(()) => this.leave(Leave::Open(path), window, cx),
                        Err(err) => {
                            this.notify_error(format!("Cannot create the vault: {err}"), cx)
                        }
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn on_new_note(&mut self, _: &NewNote, window: &mut Window, cx: &mut Context<Self>) {
        if self.ws.is_none() {
            self.notify(Level::Info, "Open a folder or a vault to add a note", cx);
            return;
        }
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
                Err(err) => this.notify_error(format!("Cannot create the note: {err:#}"), cx),
            },
        )
        .detach();
    }

    fn on_open_external(&mut self, _: &OpenExternal, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let path = entry.path.clone();
        let (line, _) = entry.page.caret(cx);
        self.bg(
            window,
            cx,
            move |ws| ws.open_external(&path, line),
            |this, opened, _, cx| {
                if let Err(err) = opened {
                    this.notify_error(format!("Cannot open the external editor: {err:#}"), cx);
                }
            },
        )
        .detach();
    }

    /// Esc: the NoticeLog or index menu, Peek, then the PromptStrip (its last button cancels),
    /// then a task of the TaskMeter that the user started: indexing goes on.
    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.log_open || self.index_menu {
            self.log_open = false;
            self.index_menu = false;
            cx.notify();
        } else if self.peek.is_some() {
            self.close_peek(window, cx);
        } else if let Some(last) = self.prompt.as_ref().map(|p| p.buttons.len() - 1) {
            self.answer(last, window, cx);
        } else if let Some(cancel) = status_bar::escape_cancel(&self.meters) {
            cancel(self, window, cx);
        } else {
            cx.propagate();
        }
    }
}

impl Focusable for TasApp {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TasApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shelf = self.shelf.open.then(|| shelf::render(self, cx));
        let details = self.details.open.then(|| details::render(self, cx));
        let page = page::render(self, window, cx);
        let title_strip = title_strip::render(self, cx);
        let status_bar = status_bar::render(self, cx);
        let log = self.log_open.then(|| status_bar::render_log(self, cx));
        let index_menu = self
            .index_menu
            .then(|| status_bar::render_index_menu(self, cx));
        let peek = peek::render(self, window, cx);
        let theme = cx.theme();
        v_flex()
            .id("tasnote")
            .key_context("TasApp")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, _| {
                if !event.modifiers.control {
                    this.stack.commit();
                }
            }))
            .on_action(cx.listener(Self::on_open_folder))
            .on_action(cx.listener(Self::on_open_file))
            .on_action(cx.listener(Self::on_new_vault))
            .on_action(cx.listener(Self::on_new_note))
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save_active(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseDocument, window, cx| this.close_active(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenCommandBar, window, cx| {
                this.open_command_bar("", window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| {
                this.open_command_bar("@", window, cx)
            }))
            .on_action(cx.listener(|this, _: &PeekUsages, window, cx| this.peek_usages(window, cx)))
            .on_action(cx.listener(|this, _: &SearchText, window, cx| {
                if this.ws.is_some() {
                    this.shelf.open = true;
                    this.set_shelf_view(ShelfView::Search, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &StackList, window, cx| this.open_stack_list(window, cx)),
            )
            .on_action(cx.listener(|this, _: &StackNext, window, cx| this.cycle(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &StackPrevious, window, cx| this.cycle(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &GoToDefinition, window, cx| {
                    this.go_to_definition(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FindUsages, window, cx| this.find_usages(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleLive, window, cx| this.toggle_live(window, cx)))
            .on_action(
                cx.listener(|this, _: &ToggleBytes, window, cx| this.toggle_bytes(window, cx)),
            )
            .on_action(cx.listener(Self::on_toggle_shelf))
            .on_action(cx.listener(Self::on_toggle_details))
            .on_action(cx.listener(Self::on_dismiss))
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
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| settings::open(this, window, cx)),
            )
            .on_action(cx.listener(Self::on_open_external))
            .child(title_strip)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .children(shelf)
                    .child(page)
                    .children(details),
            )
            .child(status_bar)
            .children(peek)
            .children(log)
            .children(index_menu)
            .when(self.command_bar_open, |this| {
                this.child(div().absolute().inset_0().child(self.command_bar.clone()))
            })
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

/// What to do when a dirty document's file changed on disk.
#[derive(Debug, PartialEq, Eq)]
enum DirtyChange {
    Ask,
    /// Ask when the open PromptStrip is answered.
    Queue,
    Ignore,
}

/// `asking`: the path of the open PromptStrip's document, if a strip is open. A strip about this
/// document stays: saving checks the disk again.
fn dirty_disk_change(changed: bool, asking: Option<Option<&str>>, path: &str) -> DirtyChange {
    match asking {
        _ if !changed => DirtyChange::Ignore,
        None => DirtyChange::Ask,
        Some(Some(other)) if other == path => DirtyChange::Ignore,
        Some(_) => DirtyChange::Queue,
    }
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
    fn a_disk_change_waits_for_another_open_question() {
        use DirtyChange::*;
        assert_eq!(dirty_disk_change(true, None, "a.md"), Ask);
        assert_eq!(dirty_disk_change(false, None, "a.md"), Ignore);
        assert_eq!(dirty_disk_change(true, Some(Some("b.md")), "a.md"), Queue);
        assert_eq!(dirty_disk_change(true, Some(None), "a.md"), Queue);
        assert_eq!(dirty_disk_change(true, Some(Some("a.md")), "a.md"), Ignore);
        assert_eq!(dirty_disk_change(false, Some(Some("b.md")), "a.md"), Ignore);
    }

    #[test]
    fn state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/state.json");
        let state = AppState {
            last_folder: Some(PathBuf::from("/tmp/vault")),
            last_folder_bookmark: Some("Ym9vaw==".into()),
            sync_bookmarks: BTreeMap::from([("/Volumes/B".into(), "c3luYw==".into())]),
            theme: ThemePref::Light,
            recent: vec![Recent {
                path: "/tmp/vault".into(),
                bookmark: None,
            }],
        };
        state.save_to(&path).unwrap();
        assert_eq!(AppState::load_from(&path), state);
    }

    #[test]
    fn recent_is_newest_first_capped_and_keeps_bookmarks() {
        let mut state = AppState::default();
        state.remember("/a".into(), Some("A".into()));
        for i in 0..RECENT_CAP {
            state.remember(format!("/{i}").into(), None);
        }
        assert_eq!(state.recent.len(), RECENT_CAP);
        state.remember("/a".into(), Some("A".into()));
        state.remember("/x".into(), None);
        state.remember("/a".into(), None);
        assert_eq!(state.recent[0].path, PathBuf::from("/a"));
        assert_eq!(state.recent[0].bookmark.as_deref(), Some("A"));
        assert_eq!(state.recent[1].path, PathBuf::from("/x"));
        assert_eq!(state.recent.len(), RECENT_CAP);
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
