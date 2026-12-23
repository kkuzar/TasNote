//! Implementation of Workspace.
use crate::*;
use anyhow::{Context, bail, ensure};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher, RandomState};
use std::path::Component;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use tas_index::Index;

mod indexing;
mod watch;

/// The app's own folder inside the root.
const DOT: &str = ".tasnote";
/// Never shown in the tree and never watched.
const HIDDEN: [&str; 5] = [".git", DOT, "target", "node_modules", ".DS_Store"];

/// State shared with the background threads.
struct Shared {
    root: PathBuf,
    /// The connection for queries and single-file updates.
    index: Mutex<Index>,
    /// Held by whoever writes the database. A scan holds it on its own connection, so queries
    /// on `index` never wait for a scan.
    writer: Mutex<()>,
    events: Sender<Event>,
    /// Content hash of each file as the app last saw it: separates own saves from outside changes.
    seen: Mutex<HashMap<String, u64>>,
    /// The `[index]` table now in force.
    index_config: Mutex<IndexConfig>,
    control: indexing::Control,
    syncing: AtomicBool,
}

pub(crate) struct Service {
    shared: Arc<Shared>,
    mode: Mode,
    device: String,
    config: Mutex<Config>,
    receiver: Mutex<Option<Receiver<Event>>>,
    _watcher: Option<notify::RecommendedWatcher>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The guard if nobody holds the lock.
fn try_lock<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

fn hash(content: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    content.hash(&mut h);
    h.finish()
}

fn db_path(root: &Path) -> PathBuf {
    root.join(DOT).join("index.db")
}

/// `root/rel`, refusing absolute paths and `..` so that no command leaves the folder.
fn resolve(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let inside = Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    ensure!(
        !rel.is_empty() && inside,
        "not a path inside the folder: {rel:?}"
    );
    Ok(root.join(rel))
}

/// Writes through a temporary file and a rename; keeps the permissions and a symlink at `path`.
fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}.tas-tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let written = std::fs::write(&tmp, content).and_then(|()| {
        if let Ok(meta) = std::fs::metadata(&path) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn device_id(path: &Path) -> anyhow::Result<String> {
    if let Ok(id) = std::fs::read_to_string(path)
        && !id.trim().is_empty()
    {
        return Ok(id.trim().to_owned());
    }
    // RandomState is seeded from the OS random source.
    let id = format!(
        "{:016x}",
        RandomState::new().hash_one(std::time::SystemTime::now())
    );
    write_atomic(path, id.as_bytes())?;
    Ok(id)
}

fn write_config(root: &Path, config: &Config) -> anyhow::Result<()> {
    let text = toml::to_string_pretty(config)?;
    write_atomic(&root.join(DOT).join("config.toml"), text.as_bytes())?;
    Ok(())
}

fn load_config(root: &Path) -> anyhow::Result<Config> {
    let path = root.join(DOT).join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("invalid {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            write_config(root, &config)?;
            Ok(config)
        }
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// IDE mode when the root has a build manifest or an Xcode project, or when it is a git
/// repository with more code files than notes (first 5000 entries, 6 levels, so code under
/// `src/crates/x/src` counts). Else notebook.
fn detect_mode(root: &Path) -> Mode {
    const MANIFESTS: [&str; 6] = [
        "Cargo.toml",
        "package.json",
        "go.mod",
        "pyproject.toml",
        "setup.py",
        "CMakeLists.txt",
    ];
    let has_xcodeproj = std::fs::read_dir(root).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "xcodeproj"))
    });
    if has_xcodeproj
        || MANIFESTS
            .iter()
            .chain(&["Makefile"])
            .any(|m| root.join(m).is_file())
    {
        return Mode::Ide;
    }
    if !root.join(".git").exists() {
        return Mode::Notebook;
    }
    let (mut code, mut notes) = (0, 0);
    let walk = ignore::WalkBuilder::new(root)
        .max_depth(Some(6))
        .filter_entry(|e| !HIDDEN.iter().any(|h| e.file_name() == *h))
        .build();
    for entry in walk.flatten().take(5000) {
        if entry.file_type().is_some_and(|t| t.is_file()) {
            let kind = file_kind(&entry.path().to_string_lossy());
            if kind.doc_format.is_some() {
                notes += 1;
            } else if !matches!(
                kind.language.as_str(),
                "text" | "json" | "toml" | "yaml" | "html" | "css"
            ) {
                code += 1;
            }
        }
    }
    if code > notes {
        Mode::Ide
    } else {
        Mode::Notebook
    }
}

pub(crate) fn file_kind(path: &str) -> FileKind {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let doc_format = tas_doc::Format::from_extension(&ext);
    let language = if let Some(lang) = tas_syntax::Lang::from_extension(&ext) {
        lang.name()
    } else {
        match ext.as_str() {
            "md" | "markdown" => "markdown",
            "json" => "json",
            "toml" => "toml",
            "yaml" | "yml" => "yaml",
            "html" | "htm" => "html",
            "css" => "css",
            "sh" | "bash" | "zsh" => "bash",
            "swift" => "swift",
            "java" => "java",
            "kt" | "kts" => "kotlin",
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
            "sql" => "sql",
            "lua" => "lua",
            "zig" => "zig",
            _ => "text",
        }
    };
    FileKind {
        language: language.to_owned(),
        doc_format,
    }
}

fn list(root: &Path, dir: &str, depth: usize, open: &HashSet<String>, out: &mut Vec<TreeEntry>) {
    let Ok(read) = std::fs::read_dir(root.join(dir)) else {
        return;
    };
    let mut entries: Vec<(bool, String)> = read
        .flatten()
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (e.path().is_dir(), name)
        })
        .filter(|(_, name)| !HIDDEN.contains(&name.as_str()))
        .collect();
    entries.sort_by_cached_key(|(is_dir, name)| (!is_dir, name.to_lowercase(), name.clone()));
    for (is_dir, name) in entries {
        let path = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        out.push(TreeEntry {
            path: path.clone(),
            name,
            depth,
            is_dir,
        });
        if is_dir && open.contains(&path) {
            list(root, &path, depth + 1, open, out);
        }
    }
}

/// Whether a folder holds anything. APFS counts every entry of a folder in its link count, so
/// this is one `stat`, not an open of each of hundreds of folders.
fn has_entries(dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir).is_ok_and(|m| m.nlink() != 2)
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_dir(dir).is_ok_and(|mut read| read.next().is_some())
    }
}

/// Subsequence score of `query` (lower case) in `text`; consecutive letters and word starts
/// count more, longer texts less. `None` if not all letters appear in order.
fn fuzzy(query: &str, text: &str) -> Option<i64> {
    let mut wanted = query.chars().peekable();
    let (mut score, mut run, mut previous) = (0, false, '/');
    for c in text.chars() {
        let hit = wanted.peek().is_some_and(|&q| c.to_lowercase().eq([q]));
        if hit {
            wanted.next();
            let word_start = !previous.is_alphanumeric();
            score += 10 + if run { 15 } else { 0 } + if word_start { 10 } else { 0 };
        }
        run = hit;
        previous = c;
    }
    wanted
        .peek()
        .is_none()
        .then(|| score - text.chars().count() as i64)
}

/// Best first; a match inside the file name beats any match that needs the folders.
fn rank(files: Vec<String>, query: &str, limit: usize) -> Vec<String> {
    let query = query.trim().to_lowercase();
    let mut scored: Vec<(i64, String)> = files
        .into_iter()
        .filter_map(|path| {
            let name = path.rsplit('/').next().unwrap_or(&path);
            let score = match fuzzy(&query, name) {
                Some(s) => s + 10_000,
                None => fuzzy(&query, &path)?,
            };
            Some((if query.is_empty() { 0 } else { score }, path))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(limit).map(|(_, p)| p).collect()
}

fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Program and arguments that open `abs` at the 0-based `line` in the configured editor.
/// The config comes with the folder, so a template must be a non-`file:` URL, never a path or flag.
fn external_command(
    editor: Option<&str>,
    abs: &Path,
    line: u32,
) -> anyhow::Result<(&'static str, Vec<String>)> {
    let path = abs.to_str().context("the path is not UTF-8")?;
    let line = line.saturating_add(1);
    Ok(match editor {
        // `-t`: a text editor, so an executable file (`.command`, `.app`) is never run.
        None => ("open", vec!["-t".to_owned(), path.to_owned()]),
        Some("xcode") => (
            "xed",
            vec!["--line".to_owned(), line.to_string(), path.to_owned()],
        ),
        Some(scheme @ ("code" | "zed")) => {
            let scheme = if scheme == "code" { "vscode" } else { "zed" };
            let url = format!("{scheme}://file{}:{line}", percent_encode(path));
            ("open", vec![url])
        }
        Some(template) => {
            let is_url = template.split_once("://").is_some_and(|(scheme, _)| {
                scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                    && !scheme.eq_ignore_ascii_case("file")
            });
            ensure!(
                is_url && template.contains("{path}"),
                "external_editor must be code, zed, xcode or a URL with {{path}}: {template:?}"
            );
            let url = template
                .replace("{line}", &line.to_string())
                .replace("{path}", &percent_encode(path));
            ("open", vec![url])
        }
    })
}

/// The file is saved already, so an index problem must not look like a lost save.
fn index_saved(shared: &Shared, index: &mut Index, rel: &str, content: &str) {
    let config = lock(&shared.index_config).clone();
    if !config.enabled || tas_index::Rules::new(&shared.root, &config.exclude).excluded(rel, false)
    {
        return;
    }
    if let Err(e) = index.update_file(rel, content) {
        eprintln!("tasnote: cannot index {rel}: {e:#}");
    }
}

fn sync_options(device: String, config: &Config) -> tas_sync::SyncOptions {
    tas_sync::SyncOptions {
        device,
        exclude: config.sync_exclude.clone(),
    }
}

fn run_sync(
    shared: &Arc<Shared>,
    backend: &BackendConfig,
    options: tas_sync::SyncOptions,
    credentials: &Credentials,
    passphrase: &str,
) -> Result<SyncSummary, String> {
    let report = tas_sync::Vault::connect(backend, credentials, passphrase)
        .and_then(|vault| vault.sync(&shared.root, &options))
        .map_err(|e| e.to_string())?;
    let changed: BTreeSet<String> = report
        .downloaded
        .iter()
        .chain(&report.deleted_local)
        .cloned()
        .collect();
    watch::apply(shared, changed);
    // Conflicts leave new copies behind.
    if !report.conflicts.is_empty() {
        indexing::rescan(shared);
    }
    Ok(SyncSummary {
        uploaded: report.uploaded.len(),
        downloaded: report.downloaded.len(),
        conflicts: report.conflicts,
    })
}

impl Service {
    pub(crate) fn open(root: &Path) -> anyhow::Result<Self> {
        Self::open_paused(root, false)
    }

    /// `paused`: the first build waits for a resume.
    pub(crate) fn open_paused(root: &Path, paused: bool) -> anyhow::Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("cannot open {}", root.display()))?;
        ensure!(root.is_dir(), "not a folder: {}", root.display());
        let dot = root.join(DOT);
        std::fs::create_dir_all(&dot)?;
        if !dot.join(".gitignore").exists() {
            std::fs::write(dot.join(".gitignore"), "*\n")?;
        }
        let config = load_config(&root)?;
        let device = device_id(&dot.join("device"))?;
        let mut index = Index::open(&root, &db_path(&root))?;
        index.set_options(indexing::options(&config.index));
        let (events, receiver) = channel();
        let shared = Arc::new(Shared {
            root,
            index: Mutex::new(index),
            writer: Mutex::default(),
            events,
            seen: Mutex::default(),
            index_config: Mutex::new(config.index.clone()),
            control: indexing::Control::default(),
            syncing: AtomicBool::new(false),
        });
        // Without a watcher the folder is still usable, so this is not fatal.
        let watcher = watch::start(&shared)
            .map_err(|e| eprintln!("tasnote: no file watcher: {e:#}"))
            .ok();
        if paused {
            shared.control.update(|s| s.set_paused(true));
        }
        indexing::start(&shared);
        Ok(Self {
            mode: detect_mode(&shared.root),
            shared,
            device,
            config: Mutex::new(config),
            receiver: Mutex::new(Some(receiver)),
            _watcher: watcher,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.shared.root
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn take_events(&self) -> Option<Receiver<Event>> {
        lock(&self.receiver).take()
    }

    pub(crate) fn tree(&self, expanded: &HashSet<String>) -> Vec<TreeEntry> {
        let mut out = Vec::new();
        list(self.root(), "", 0, expanded, &mut out);
        out
    }

    pub(crate) fn list_dir(&self, dir: &str) -> anyhow::Result<Vec<DirEntry>> {
        let abs = if dir.is_empty() {
            self.root().to_path_buf()
        } else {
            resolve(self.root(), dir)?
        };
        ensure!(abs.is_dir(), "not a folder: {dir:?}");
        // A Folder (IDE mode) follows its ignore files; a Vault shows every file. The
        // `index.exclude` patterns are for the index only.
        let mut walk = ignore::WalkBuilder::new(&abs);
        walk.max_depth(Some(1)).hidden(false).require_git(false);
        if self.mode == Mode::Notebook {
            walk.standard_filters(false);
        }
        let mut out: Vec<DirEntry> = walk
            .build()
            .filter_map(Result::ok)
            .filter(|e| e.depth() == 1)
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                if HIDDEN.contains(&name.as_str()) {
                    return None;
                }
                // The entry's type does not follow a link.
                let is_dir = e.file_type().is_some_and(|t| t.is_dir())
                    || e.path_is_symlink() && e.path().is_dir();
                let has_children = is_dir && has_entries(e.path());
                let path = if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                };
                Some(DirEntry {
                    path,
                    name,
                    is_dir,
                    has_children,
                })
            })
            .collect();
        out.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
        Ok(out)
    }

    pub(crate) fn index_state(&self) -> IndexState {
        self.shared.control.state(|| self.with_index(Index::totals))
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.shared.control.update(|s| s.set_paused(paused));
    }

    pub(crate) fn cancel_indexing(&self) {
        self.shared.control.cancel();
    }

    pub(crate) fn reindex(&self) {
        self.set_paused(false);
        indexing::start(&self.shared);
    }

    pub(crate) fn read(&self, rel: &str) -> anyhow::Result<String> {
        let path = resolve(self.root(), rel)?;
        std::fs::read_to_string(path).with_context(|| format!("cannot read {rel}"))
    }

    pub(crate) fn save(&self, rel: &str, content: &str) -> anyhow::Result<()> {
        let path = resolve(self.root(), rel)?;
        // Recorded before the write, so the watcher cannot see the file first.
        lock(&self.shared.seen).insert(rel.to_owned(), hash(content.as_bytes()));
        write_atomic(&path, content.as_bytes()).with_context(|| format!("cannot save {rel}"))?;
        let free = try_lock(&self.shared.writer)
            .and_then(|writing| Some((writing, try_lock(&self.shared.index)?)));
        match free {
            Some((_writing, mut index)) => index_saved(&self.shared, &mut index, rel, content),
            // A scan writes or a query runs. Do not stop the UI: index what is on disk later.
            None => {
                let shared = Arc::clone(&self.shared);
                let rel = rel.to_owned();
                std::thread::spawn(move || {
                    let _writing = lock(&shared.writer);
                    if let Ok(content) = std::fs::read_to_string(shared.root.join(&rel)) {
                        index_saved(&shared, &mut lock(&shared.index), &rel, &content);
                        let _ = shared.events.send(Event::IndexUpdated {
                            indexed: 1,
                            removed: 0,
                            progress: false,
                            tree: false,
                        });
                    }
                });
            }
        }
        Ok(())
    }

    pub(crate) fn create_note(&self, name: &str) -> anyhow::Result<String> {
        let name = name.trim();
        ensure!(
            !name.is_empty() && !name.ends_with('/'),
            "the name is empty"
        );
        let mut rel = name.to_owned();
        // "v1.2" is a bare name too: an extension is short and has a letter.
        let has_extension = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                e.len() <= 8
                    && e.chars().all(|c| c.is_ascii_alphanumeric())
                    && e.chars().any(|c| c.is_ascii_alphabetic())
            });
        if !has_extension {
            rel.push_str(".md");
        }
        let path = resolve(self.root(), &rel)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if path.symlink_metadata().is_ok() {
            bail!("{rel} already exists");
        }
        self.save(&rel, "")?;
        Ok(rel)
    }

    pub(crate) fn config(&self) -> Config {
        lock(&self.config).clone()
    }

    pub(crate) fn set_config(&self, config: Config) -> anyhow::Result<()> {
        let mut current = lock(&self.config);
        write_config(self.root(), &config)?;
        if current.index != config.index {
            *lock(&self.shared.index_config) = config.index.clone();
            lock(&self.shared.index).set_options(indexing::options(&config.index));
            indexing::start(&self.shared);
        }
        *current = config;
        Ok(())
    }

    pub(crate) fn quick_open(&self, query: &str, limit: usize) -> Vec<String> {
        let cap = limit.max(2000);
        rank(
            self.with_index(|i| i.path_candidates(query, cap)),
            query,
            limit,
        )
    }

    pub(crate) fn with_index<T: Default>(&self, f: impl FnOnce(&Index) -> anyhow::Result<T>) -> T {
        f(&lock(&self.shared.index)).unwrap_or_else(|e| {
            eprintln!("tasnote: index query failed: {e:#}");
            T::default()
        })
    }

    pub(crate) fn sync_now(&self, credentials: Credentials, passphrase: String) {
        let shared = Arc::clone(&self.shared);
        let config = self.config();
        let options = sync_options(self.device.clone(), &config);
        let backend = config.sync;
        std::thread::spawn(move || {
            let result = match backend {
                None => Err("sync is not configured".to_owned()),
                Some(_) if shared.syncing.swap(true, Ordering::SeqCst) => {
                    Err("a sync is already running".to_owned())
                }
                Some(backend) => {
                    let result = run_sync(&shared, &backend, options, &credentials, &passphrase);
                    shared.syncing.store(false, Ordering::SeqCst);
                    result
                }
            };
            let _ = shared.events.send(Event::SyncFinished(result));
        });
    }

    pub(crate) fn open_external(&self, rel: &str, line: u32) -> anyhow::Result<()> {
        let abs = resolve(self.root(), rel)?;
        let editor = self.config().external_editor;
        let (program, args) = external_command(editor.as_deref(), &abs, line)?;
        let mut child = Command::new(program)
            .args(args)
            .spawn()
            .with_context(|| format!("cannot start {program}"))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

impl Drop for Service {
    /// The build thread must not outlive the folder.
    fn drop(&mut self) {
        self.shared.control.cancel();
    }
}

#[cfg(test)]
mod tests;
