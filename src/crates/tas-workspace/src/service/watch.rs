//! The file watcher: debounced events keep the index and the UI current.
use super::*;
use notify::{RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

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

fn run(shared: &Shared, rx: &Receiver<notify::Result<notify::Event>>) {
    let mut paths = BTreeSet::new();
    let collect = |event: notify::Result<notify::Event>, paths: &mut BTreeSet<String>| {
        let Ok(event) = event else { return };
        if event.kind.is_access() {
            return;
        }
        paths.extend(event.paths.iter().filter_map(|p| relative(&shared.root, p)));
    };
    while let Ok(first) = rx.recv() {
        let start = Instant::now();
        collect(first, &mut paths);
        while start.elapsed() < MAX_BATCH {
            match rx.recv_timeout(QUIET) {
                Ok(event) => collect(event, &mut paths),
                Err(_) => break,
            }
        }
        let _writing = lock(&shared.writer);
        apply(shared, std::mem::take(&mut paths));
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

fn apply(shared: &Shared, paths: BTreeSet<String>) {
    if paths.is_empty() {
        return;
    }
    // Only the root ignore files; a nested .gitignore takes effect at the next scan.
    let mut rules = ignore::gitignore::GitignoreBuilder::new(&shared.root);
    rules.add(shared.root.join(".gitignore"));
    rules.add(shared.root.join(".git/info/exclude"));
    let ignored = rules.build().unwrap_or_else(|_| Gitignore::empty());
    let mut batch = Batch::default();
    for rel in paths {
        let abs = shared.root.join(&rel);
        if abs.is_dir() {
            // A folder that was moved in sends no events for its files.
            for entry in ignore::WalkBuilder::new(&abs)
                .filter_entry(|e| !HIDDEN.iter().any(|h| e.file_name() == *h))
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            {
                if let Some(rel) = relative(&shared.root, entry.path()) {
                    changed(shared, &ignored, &rel, &mut batch);
                }
            }
        } else if abs.exists() {
            changed(shared, &ignored, &rel, &mut batch);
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

fn changed(shared: &Shared, ignored: &Gitignore, rel: &str, batch: &mut Batch) {
    let Ok(bytes) = std::fs::read(shared.root.join(rel)) else {
        return;
    };
    let new = hash(&bytes);
    let old = lock(&shared.seen).insert(rel.to_owned(), new);
    if old == Some(new) {
        return;
    }
    let mut unchanged = false;
    // The index takes notes and code up to 2 MiB; for other files it has no old content.
    let indexable = file_kind(rel).doc_format.is_some()
        || Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| tas_syntax::Lang::from_extension(e).is_some());
    if indexable && !ignored.matched_path_or_any_parents(rel, false).is_ignore() {
        let mut index = lock(&shared.index);
        let result = match std::str::from_utf8(&bytes) {
            Ok(text) => index.update_file(rel, text),
            Err(_) => index.remove_file(rel).map(|()| true),
        };
        match result {
            Ok(true) => batch.indexed += 1,
            Ok(false) => unchanged = bytes.len() <= 2 * 1024 * 1024,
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
    let mut index = lock(&shared.index);
    let mut gone: BTreeSet<String> = index
        .files()
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f == rel || f.starts_with(&prefix))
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
