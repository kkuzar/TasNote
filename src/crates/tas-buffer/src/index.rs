//! Line index over the ORIGINAL bytes, built on a background thread.
//!
//! It keeps one newline count for each [`CHECKPOINT`] bytes, so memory is 8 bytes per MiB of file
//! (100 GB → ~800 KB) whatever the line count. A lookup reads one count and scans at most one checkpoint.

use crate::{newlines, sys::Original};
use std::{
    io,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread::{self, JoinHandle},
};

/// Distance in bytes between two checkpoints, and the unit of background work.
pub(crate) const CHECKPOINT: u64 = 1 << 20;
/// Line length assumed by estimates before the first chunk is scanned.
const GUESS_LINE_LEN: u64 = 80;

pub(crate) struct LineIndex {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    orig: Arc<Original>,
    chunk: u64,
    /// `counts[k]` = newlines in `orig[..k * chunk]`. Valid for `k <= done`.
    counts: Box<[AtomicU64]>,
    /// Chunks scanned. Stored with `Release` after `counts[done]`.
    done: AtomicUsize,
    cancel: AtomicBool,
}

impl Shared {
    fn total(&self) -> u64 {
        self.orig.bytes().len() as u64
    }

    /// Scans the next chunk. Returns false when all are done. Only one thread calls it.
    fn step(&self) -> bool {
        let k = self.done.load(Relaxed);
        if k + 1 >= self.counts.len() {
            return false;
        }
        let from = k as u64 * self.chunk;
        let to = (from + self.chunk).min(self.total());
        // Read the next chunks ahead while this one is counted (page faults dominate otherwise).
        self.orig
            .prefetch(to as usize..(to + 4 * self.chunk) as usize);
        let n =
            self.counts[k].load(Relaxed) + newlines(&self.orig.bytes()[from as usize..to as usize]);
        self.counts[k + 1].store(n, Relaxed);
        self.done.store(k + 1, Release);
        true
    }
}

impl LineIndex {
    /// `spawn = false` leaves the scan to [`LineIndex::step`] (tests drive it by hand).
    pub(crate) fn new(orig: Arc<Original>, chunk: u64, spawn: bool) -> io::Result<Self> {
        let chunks = (orig.bytes().len() as u64).div_ceil(chunk) as usize;
        let shared = Arc::new(Shared {
            orig,
            chunk,
            counts: (0..=chunks).map(|_| AtomicU64::new(0)).collect(),
            done: AtomicUsize::new(0),
            cancel: AtomicBool::new(false),
        });
        let worker = if spawn {
            let s = Arc::clone(&shared);
            let scan = move || {
                while !s.cancel.load(Relaxed) {
                    if !s.step() {
                        break;
                    }
                }
            };
            Some(
                thread::Builder::new()
                    .name("tas-buffer-lines".into())
                    .spawn(scan)?,
            )
        } else {
            None
        };
        Ok(Self { shared, worker })
    }

    pub(crate) fn chunk(&self) -> u64 {
        self.shared.chunk
    }

    pub(crate) fn spawned(&self) -> bool {
        self.worker.is_some()
    }

    #[cfg(test)]
    pub(crate) fn step(&self) -> bool {
        self.shared.step()
    }

    fn done(&self) -> usize {
        self.shared.done.load(Acquire)
    }

    /// `(scanned bytes, total bytes)`.
    pub(crate) fn progress(&self) -> (u64, u64) {
        let total = self.shared.total();
        ((self.done() as u64 * self.shared.chunk).min(total), total)
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.done() + 1 == self.shared.counts.len()
    }

    /// Newlines in `orig[..off]` and whether the count is exact.
    /// Beyond the scanned prefix: the exact prefix count plus the prefix density times the rest,
    /// clamped to `[prefix count, prefix count + rest]`, so it is monotonic in `off`.
    pub(crate) fn newlines_before(&self, off: u64) -> (u64, bool) {
        let s = &*self.shared;
        let done = self.done();
        let scanned = (done as u64 * s.chunk).min(s.total());
        if off <= scanned {
            let k = (off / s.chunk) as usize;
            let from = k as u64 * s.chunk;
            let tail = newlines(&s.orig.bytes()[from as usize..off as usize]);
            return (s.counts[k].load(Relaxed) + tail, true);
        }
        let known = s.counts[done].load(Relaxed);
        let rest = off - scanned;
        let est = match scanned {
            0 => rest / GUESS_LINE_LEN,
            _ => (u128::from(rest) * u128::from(known) / u128::from(scanned)) as u64,
        };
        (known + est.min(rest), false)
    }

    /// Offset in the original bytes where line `line` (0-based) starts.
    /// `None` until the index is complete, or past the last line.
    pub(crate) fn line_start(&self, line: u64) -> Option<u64> {
        if !self.is_complete() {
            return None;
        }
        if line == 0 {
            return Some(0);
        }
        let s = &*self.shared;
        // First checkpoint with at least `line` newlines before it; the newline is in the chunk before.
        let j = s.counts.partition_point(|c| c.load(Relaxed) < line);
        if j == s.counts.len() {
            return None;
        }
        let from = (j - 1) as u64 * s.chunk;
        let to = (from + s.chunk).min(s.total());
        let nth = line - s.counts[j - 1].load(Relaxed) - 1;
        let pos = memchr::memchr_iter(b'\n', &s.orig.bytes()[from as usize..to as usize])
            .nth(nth as usize)?;
        Some(from + pos as u64 + 1)
    }
}

impl Drop for LineIndex {
    /// Cancels the scan; waits at most for the chunk in progress.
    fn drop(&mut self) {
        self.shared.cancel.store(true, Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
