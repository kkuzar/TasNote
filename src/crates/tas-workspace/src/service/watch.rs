//! The file watcher: debounced events keep the index and the UI current.
use super::*;
use notify::EventKind;
use notify::event::ModifyKind;
use notify::{RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tas_index::Rules;

/// Quiet time that ends a batch, and the longest a batch may grow.
const QUIET: Duration = Duration::from_millis(300);
const MAX_BATCH: Duration = Duration::from_secs(2);

/// Watches the root. The thread ends when the returned watcher is dropped.
pub(super) fn start(shared: &Arc<Shared>) -> anyhow::Result<notify::RecommendedWatcher> {
    let (tx, rx) = channel();
    let mut watcher = notify::recommended_watcher(tx)?;
    watcher.watch(&shared.root, RecursiveMode::Recursive)?;
    let shared = Arc::clone(shared);
    std::thread::spawn(move || run(&shared, &rx));
    Ok(watcher)
}

fn run(shared: &Arc<Shared>, rx: &Receiver<notify::Result<notify::Event>>) {
    // The value: a folder must be walked, because it arrived whole.
    let mut paths: BTreeMap<String, bool> = BTreeMap::new();
    let mut lost = false;
    let collect = |event: notify::Result<notify::Event>,
                   paths: &mut BTreeMap<String, bool>,
                   lost: &mut bool| {
        let Ok(event) = event else { return };
        if event.kind.is_access() {
            return;
        }
        *lost |= event.need_rescan();
        let arrived = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        for rel in event.paths.iter().filter_map(|p| relative(&shared.root, p)) {
            *paths.entry(rel).or_default() |= arrived;
        }
        shared.control.update(|s| s.stale = paths.len());
    };
    while let Ok(first) = rx.recv() {
        let start = Instant::now();
        collect(first, &mut paths, &mut lost);
        while start.elapsed() < MAX_BATCH {
            match rx.recv_timeout(QUIET) {
                Ok(event) => collect(event, &mut paths, &mut lost),
                Err(_) => break,
            }
        }
        apply_events(shared, std::mem::take(&mut paths));
        shared.control.update(|s| s.stale = 0);
        // The system dropped events: only a scan can tell what changed.
        if std::mem::take(&mut lost) {
            indexing::start(shared);
        }
    }
}

/// The path relative to the root, or `None` for hidden folders and temporary files of saves.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?.to_str()?;
    let skip = rel.is_empty()
        || rel.ends_with(".tas-tmp")
        || rel.split('/').any(|part| HIDDEN.contains(&part));
    (!skip).then(|| rel.to_owned())
}

#[derive(Default)]
struct Batch {
    indexed: usize,
    removed: usize,
}

/// Indexes the given paths: changed, new or gone.
pub(super) fn apply(shared: &Shared, paths: BTreeSet<String>) {
    apply_events(shared, paths.into_iter().map(|p| (p, true)).collect());
}

fn apply_events(shared: &Shared, paths: BTreeMap<String, bool>) {
    if paths.is_empty() {
        return;
    }
    let config = lock(&shared.index_config).clone();
    let mut rules = Rules::new(&shared.root, &config.exclude);
    let mut batch = Batch::default();
    for (rel, arrived) in paths {
        let abs = shared.root.join(&rel);
        if abs.is_dir() {
            // A folder that was moved in sends no events for its files.
            if !arrived || rules.excluded(&rel, true) {
                continue;
            }
            for entry in tas_index::walker(&shared.root, &abs, &config.exclude)
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            {
                if let Some(rel) = relative(&shared.root, entry.path()) {
                    changed(shared, &config, &mut rules, &rel, &mut batch);
                }
            }
        } else if abs.exists() {
            changed(shared, &config, &mut rules, &rel, &mut batch);
        } else {
            removed(shared, &rel, &mut batch);
        }
    }
    if batch.indexed + batch.removed > 0 {
        let _ = shared.events.send(Event::IndexUpdated {
            indexed: batch.indexed,
            removed: batch.removed,
        });
    }
}

fn changed(shared: &Shared, config: &IndexConfig, rules: &mut Rules, rel: &str, batch: &mut Batch) {
    let path = shared.root.join(rel);
    // A file over the limit is not read: its size and time stand for its content.
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    let small = meta.len() <= config.max_file_bytes;
    let bytes = if small {
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        bytes
    } else {
        format!("{} {:?}", meta.len(), meta.modified().ok()).into_bytes()
    };
    // One file at a time, so a build does not wait for a long batch of changes.
    let _writing = lock(&shared.writer);
    let new = hash(&bytes);
    let old = lock(&shared.seen).insert(rel.to_owned(), new);
    if old == Some(new) {
        return;
    }
    let mut unchanged = false;
    if config.enabled && tas_index::is_indexable(rel) && !rules.excluded(rel, false) {
        let mut index = lock(&shared.index);
        let result = match std::str::from_utf8(&bytes) {
            Ok(text) if small => index.update_file(rel, text),
            _ => index.remove_file(rel).map(|()| true),
        };
        match result {
            Ok(true) => batch.indexed += 1,
            Ok(false) => unchanged = true,
            Err(e) => eprintln!("tasnote: cannot index {rel}: {e:#}"),
        }
    }
    // A first sighting with the indexed content is an old or metadata-only event.
    if old.is_some() || !unchanged {
        let _ = shared.events.send(Event::FileChangedOnDisk(rel.to_owned()));
    }
}

/// A file or a whole folder is gone.
fn removed(shared: &Shared, rel: &str, batch: &mut Batch) {
    let prefix = format!("{rel}/");
    let _writing = lock(&shared.writer);
    let mut index = lock(&shared.index);
    let mut gone: BTreeSet<String> = index
        .paths_under(rel)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut seen = lock(&shared.seen);
    gone.extend(
        seen.keys()
            .filter(|f| *f == rel || f.starts_with(&prefix))
            .cloned(),
    );
    for path in gone {
        seen.remove(&path);
        match index.remove_file(&path) {
            Ok(()) => batch.removed += 1,
            Err(e) => eprintln!("tasnote: cannot remove {path}: {e:#}"),
        }
        let _ = shared.events.send(Event::FileChangedOnDisk(path));
    }
}
