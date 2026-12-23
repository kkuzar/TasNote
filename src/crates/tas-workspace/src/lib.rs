//! The service layer between the UI and the core crates (docs/plan/gpui-editor-plan.md, section 3).
//!
//! The UI sends commands (method calls) and reads [`Event`]s from [`Workspace::events`].
//! Indexing runs on a background thread; the UI thread never waits for it.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

pub use tas_index::{Location, SymbolHit, TaskHit};
pub use tas_sync::{BackendConfig, Credentials, SyncReport};

/// Notebook mode for a folder of notes; IDE mode when the folder looks like a code project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Notebook,
    Ide,
}

/// What the file is for the UI: which editor language and whether it has a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKind {
    /// Highlighter language name (`markdown`, `rust`, …) or `text`.
    pub language: String,
    pub doc_format: Option<tas_doc::Format>,
}

/// A file or folder of the tree. Paths are relative to the root, with `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
}

/// A child of one folder, from [`Workspace::list_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    /// A folder that has something in it. A hint: all of it may be ignored.
    pub has_children: bool,
}

/// Where the code index is. Queries answer in every state; see [`IndexState::is_partial`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexState {
    Building {
        done_files: usize,
        total_files_estimate: usize,
    },
    Ready {
        files: usize,
        lines: usize,
    },
    /// Outside changes are waiting to be indexed.
    Stale {
        pending: usize,
    },
    Paused,
    Error(String),
    /// Cancelled, or disabled in the config.
    Off,
}

impl IndexState {
    /// True when query results may miss files.
    pub fn is_partial(&self) -> bool {
        !matches!(self, Self::Ready { .. })
    }
}

/// The `[index]` table of the config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexConfig {
    pub enabled: bool,
    /// Larger files are listed but not indexed.
    pub max_file_bytes: u64,
    /// Gitignore-style patterns left out of the index. The Files view still lists them.
    pub exclude: Vec<String>,
}

impl Default for IndexConfig {
    fn default() -> Self {
        let limits = tas_index::IndexOptions::default();
        Self {
            enabled: true,
            max_file_bytes: limits.max_file_bytes,
            exclude: limits.exclude,
        }
    }
}

/// `.tasnote/config.toml` of the folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub sync: Option<BackendConfig>,
    /// Minutes between automatic syncs; 0 = only on request.
    #[serde(default)]
    pub sync_interval_minutes: u32,
    /// Command for "open in another IDE": `code`, `zed`, `xcode`, or a URL template with `{path}` and `{line}`.
    #[serde(default)]
    pub external_editor: Option<String>,
    /// Gitignore-style patterns (globs) of paths that do not sync.
    #[serde(default)]
    pub sync_exclude: Vec<String>,
    #[serde(default)]
    pub index: IndexConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The index changed (after a scan or a file event).
    IndexUpdated {
        indexed: usize,
        removed: usize,
        /// A report of a build that goes on; the build's last event has `false`.
        progress: bool,
        /// Files or folders may have appeared or gone: the tree is out of date.
        tree: bool,
    },
    /// A file changed on disk, outside the app.
    FileChangedOnDisk(String),
    SyncFinished(Result<SyncSummary, String>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub uploaded: usize,
    pub downloaded: usize,
    pub conflicts: Vec<String>,
}

/// Every method takes `&self` and locks only what it needs, so an `Arc<Workspace>` serves the
/// UI and background tasks at once: a save or a read never waits for a query.
pub struct Workspace {
    inner: service::Service,
}

impl Workspace {
    /// Opens `root`: reads `.tasnote/config.toml`, opens the index in `.tasnote/index.db`,
    /// starts the background scan and the file watcher.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        service::Service::open(root).map(|inner| Self { inner })
    }

    pub fn root(&self) -> &Path {
        self.inner.root()
    }

    pub fn mode(&self) -> Mode {
        self.inner.mode()
    }

    /// The receiver of background events. The first call gets it; the UI polls it.
    pub fn events(&self) -> Option<Receiver<Event>> {
        self.inner.take_events()
    }

    /// The visible tree: folders in `expanded` show their children. Sorted: folders first, then by name.
    pub fn tree(&self, expanded: &std::collections::HashSet<String>) -> Vec<TreeEntry> {
        self.inner.tree(expanded)
    }

    /// The children of one folder (`""` is the root), folders first, then by name. Reads only
    /// that folder. Never lists `.git`, `.tasnote`, `.DS_Store`, `target` and `node_modules`.
    /// In IDE mode (a Folder) leaves out what the ignore files leave out; in notebook mode (a
    /// Vault) lists all other files. `index.exclude` does not apply.
    pub fn list_dir(&self, dir: &str) -> anyhow::Result<Vec<DirEntry>> {
        self.inner.list_dir(dir)
    }

    pub fn index_state(&self) -> IndexState {
        self.inner.index_state()
    }

    /// Holds the background build at its next batch.
    pub fn pause_indexing(&self) {
        self.inner.set_paused(true)
    }

    pub fn resume_indexing(&self) {
        self.inner.set_paused(false)
    }

    /// Stops the background build; what is indexed stays.
    pub fn cancel_indexing(&self) {
        self.inner.cancel_indexing()
    }

    /// Scans the folder again, for example after a cancel.
    pub fn reindex(&self) {
        self.inner.reindex()
    }

    pub fn file_kind(path: &str) -> FileKind {
        service::file_kind(path)
    }

    pub fn read(&self, rel_path: &str) -> anyhow::Result<String> {
        self.inner.read(rel_path)
    }

    /// Writes the file. Updates the index for it before returning, or soon after when a scan
    /// or a query holds the index.
    pub fn save(&self, rel_path: &str, content: &str) -> anyhow::Result<()> {
        self.inner.save(rel_path, content)
    }

    /// Creates a note; for a bare name adds `.md`. Returns the relative path.
    pub fn create_note(&self, name: &str) -> anyhow::Result<String> {
        self.inner.create_note(name)
    }

    /// Absolute path of a relative path.
    pub fn abs(&self, rel_path: &str) -> PathBuf {
        self.root().join(rel_path)
    }

    pub fn config(&self) -> Config {
        self.inner.config()
    }

    pub fn set_config(&self, config: Config) -> anyhow::Result<()> {
        self.inner.set_config(config)
    }

    // Queries: each runs on the index (fast, < 20 ms budget). The UI may call them on a background task.

    pub fn quick_open(&self, query: &str, limit: usize) -> Vec<String> {
        self.inner.quick_open(query, limit)
    }

    pub fn find_symbols(&self, query: &str, limit: usize) -> Vec<SymbolHit> {
        self.inner.with_index(|i| i.find_symbols(query, limit))
    }

    pub fn definitions(&self, name: &str, from_path: Option<&str>) -> Vec<SymbolHit> {
        self.inner.with_index(|i| i.definitions(name, from_path))
    }

    pub fn usages(&self, name: &str) -> Vec<Location> {
        self.inner.with_index(|i| i.usages(name))
    }

    pub fn backlinks(&self, rel_path: &str) -> Vec<Location> {
        self.inner.with_index(|i| i.backlinks(rel_path))
    }

    pub fn resolve_wiki(&self, target: &str) -> Option<String> {
        self.inner.with_index(|i| i.resolve_wiki(target))
    }

    pub fn outline(&self, rel_path: &str) -> Vec<SymbolHit> {
        self.inner.with_index(|i| i.outline(rel_path))
    }

    pub fn search(&self, text: &str, limit: usize) -> Vec<Location> {
        self.inner.with_index(|i| i.search(text, limit))
    }

    pub fn tasks(&self, include_done: bool) -> Vec<TaskHit> {
        self.inner.with_index(|i| i.tasks(include_done))
    }

    pub fn tags(&self) -> Vec<(String, usize)> {
        self.inner.with_index(|i| i.tags())
    }

    /// Starts a sync on a background thread; the result comes as [`Event::SyncFinished`].
    pub fn sync_now(&self, credentials: Credentials, passphrase: String) {
        self.inner.sync_now(credentials, passphrase)
    }

    /// Opens the file at the line in the configured external editor (VS Code, Zed, Xcode, or a URL template).
    pub fn open_external(&self, rel_path: &str, line: u32) -> anyhow::Result<()> {
        self.inner.open_external(rel_path, line)
    }
}

mod service;
