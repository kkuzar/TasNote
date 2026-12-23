//! The background build of the index, its state and its controls.
use super::*;
use std::sync::Condvar;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};
use tas_index::IndexOptions;

/// Time between two progress events of a long build.
const REPORT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Status {
    /// The build that may run; an older one stops at its next batch.
    run: u64,
    paused: bool,
    /// Cancelled, or indexing is disabled in the config.
    off: bool,
    building: bool,
    /// The watcher lost events during the build: scan once more when it ends.
    rescan: bool,
    done: usize,
    /// Files in the index when the build began, or counted by the side walk.
    expected: usize,
    /// Changes the watcher has seen and not yet indexed.
    pub(super) stale: usize,
    error: Option<String>,
}

impl Status {
    pub(super) fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }
}

#[derive(Default)]
pub(super) struct Control {
    status: Mutex<Status>,
    changed: Condvar,
}

impl Control {
    pub(super) fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut lock(&self.status));
        self.changed.notify_all();
    }

    /// Waits while paused; false when `run` is no longer the current build.
    fn proceed(&self, run: u64) -> bool {
        let mut status = lock(&self.status);
        while status.paused && status.run == run {
            status = self
                .changed
                .wait(status)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        status.run == run
    }

    fn current(&self, run: u64) -> bool {
        lock(&self.status).run == run
    }

    /// The current build and whether a rescan waits for it.
    #[cfg(test)]
    pub(super) fn run(&self) -> (u64, bool) {
        let status = lock(&self.status);
        (status.run, status.rescan)
    }

    pub(super) fn cancel(&self) {
        self.update(|s| {
            s.run += 1;
            s.off = true;
            s.building = false;
            s.paused = false;
        });
    }

    pub(super) fn state(&self, totals: impl FnOnce() -> (usize, usize)) -> IndexState {
        let status = lock(&self.status);
        if status.off {
            IndexState::Off
        } else if let Some(error) = &status.error {
            IndexState::Error(error.clone())
        } else if status.building && status.paused {
            IndexState::Paused
        } else if status.building {
            IndexState::Building {
                done_files: status.done,
                total_files_estimate: status.expected.max(status.done),
            }
        } else if status.stale > 0 {
            IndexState::Stale {
                pending: status.stale,
            }
        } else {
            drop(status);
            let (files, lines) = totals();
            IndexState::Ready { files, lines }
        }
    }
}

pub(super) fn options(config: &IndexConfig) -> IndexOptions {
    IndexOptions {
        max_file_bytes: config.max_file_bytes,
        exclude: config.exclude.clone(),
        ..IndexOptions::default()
    }
}

/// Starts a build on a background thread, replacing a running one. The state is `Building`
/// (or `Off`) when this returns.
pub(super) fn start(shared: &Arc<Shared>) {
    let config = lock(&shared.index_config).clone();
    let mut run = 0;
    shared.control.update(|s| {
        s.run += 1;
        run = s.run;
        s.off = !config.enabled;
        s.building = config.enabled;
        s.rescan = false;
        s.done = 0;
        s.expected = 0;
        s.error = None;
    });
    if !config.enabled {
        return;
    }
    let shared = Arc::clone(shared);
    std::thread::spawn(move || guarded(&shared, run, || build(&shared, run, &config)));
}

/// A scan from the start, or after the running build if there is one. Nothing while indexing
/// is off.
pub(super) fn rescan(shared: &Arc<Shared>) {
    let mut now = false;
    shared.control.update(|s| {
        if s.building {
            s.rescan = true;
        } else {
            now = !s.off;
        }
    });
    if now {
        start(shared);
    }
}

/// Runs the build `run` and ends its state: a panic is an error, so the state never stays
/// `Building`.
pub(super) fn guarded(
    shared: &Arc<Shared>,
    run: u64,
    build: impl FnOnce() -> anyhow::Result<(usize, usize)>,
) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("index build crashed")));
    let (mut current, mut again) = (false, false);
    shared.control.update(|s| {
        if s.run == run {
            current = true;
            s.building = false;
            s.error = result.as_ref().err().map(|e| format!("{e:#}"));
            again = std::mem::take(&mut s.rescan);
        }
    });
    if !current {
        return;
    }
    match result {
        Ok((indexed, removed)) => {
            let _ = shared.events.send(Event::IndexUpdated {
                indexed,
                removed,
                progress: false,
                tree: true,
            });
        }
        Err(e) => eprintln!("tasnote: scan failed: {e:#}"),
    }
    if again {
        start(shared);
    }
}

/// Returns the number of files indexed and removed since the last progress event.
fn build(shared: &Arc<Shared>, run: u64, config: &IndexConfig) -> anyhow::Result<(usize, usize)> {
    // Opening writes to the database too.
    let writing = lock(&shared.writer);
    let mut index = Index::open(&shared.root, &db_path(&shared.root))?;
    drop(writing);
    index.set_options(options(config));
    let expected = index.totals()?.0;
    shared.control.update(|s| s.expected = expected);
    if expected == 0 {
        count(shared, run, config.exclude.clone());
    }
    let mut scanner = None;
    let (mut reported, mut last) = ((0, 0), Instant::now());
    while shared.control.proceed(run) {
        let writing = lock(&shared.writer);
        let scanner = match &mut scanner {
            Some(s) => s,
            none => none.insert(index.scanner()?),
        };
        let finished = index.step(scanner)?;
        drop(writing);
        let (indexed, removed) = (scanner.report.indexed, scanner.report.removed);
        shared.control.update(|s| {
            if s.run == run {
                s.done = scanner.done_files();
            }
        });
        if finished {
            return Ok((indexed - reported.0, removed - reported.1));
        }
        if last.elapsed() >= REPORT {
            let _ = shared.events.send(Event::IndexUpdated {
                indexed: indexed - reported.0,
                removed: removed - reported.1,
                progress: true,
                tree: false,
            });
            (reported, last) = ((indexed, removed), Instant::now());
        }
        // Lets a waiting writer (the watcher) take the lock before the next batch.
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok((0, 0))
}

/// The total of the first build: a walk without reading, beside the build.
fn count(shared: &Arc<Shared>, run: u64, exclude: Vec<String>) {
    let shared = Arc::clone(shared);
    std::thread::spawn(move || {
        let found = AtomicUsize::new(0);
        let walk = tas_index::walker(&shared.root, &shared.root, &exclude).build();
        for entry in walk.flatten() {
            if entry.file_type().is_some_and(|t| t.is_file())
                && tas_index::is_indexable(&entry.path().to_string_lossy())
            {
                let n = found.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_multiple_of(1000) {
                    if !shared.control.current(run) {
                        return;
                    }
                    shared.control.update(|s| s.expected = n);
                }
            }
        }
        let n = found.into_inner();
        shared.control.update(|s| {
            if s.run == run {
                s.expected = n;
            }
        });
    });
}
