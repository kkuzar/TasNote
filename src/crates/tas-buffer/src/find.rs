//! Streaming find, count and replace-all over the edited view.

use crate::Buffer;
use regex::bytes::{Regex, RegexBuilder};
use std::{
    ops::Range,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

/// Bytes searched per step. Cancel and progress are checked once per step.
pub const FIND_CHUNK: u64 = 4 << 20;
/// Overlap between steps: a match that starts in a step and is at most this long is found whole.
/// A longer match can be cut at the overlap end.
pub const MAX_MATCH_LEN: u64 = 64 << 10;
/// [`Buffer::replace_all`] refuses more matches than this: their ranges are held in memory
/// (16 bytes each, so 160 MB at the cap).
pub const MAX_REPLACE: u64 = 10_000_000;

/// What [`Buffer::replace_all`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replaced {
    /// This many matches were replaced (0: none found).
    Done(u64),
    /// Canceled; the buffer is unchanged.
    Canceled,
    /// More than [`MAX_REPLACE`] matches; the buffer is unchanged.
    TooMany,
}

/// A compiled search: a literal or a regex, case sensitive or not.
/// `^` and `$` match at line starts and ends (`\n` or `\r\n`). Empty matches are skipped.
#[derive(Clone, Debug)]
pub struct Query(Regex);

impl Query {
    /// Compiles `pattern`; a literal when `regex` is false.
    pub fn new(pattern: &str, regex: bool, case_sensitive: bool) -> Result<Self, regex::Error> {
        let pattern = if regex {
            pattern.to_owned()
        } else {
            regex::escape(pattern)
        };
        RegexBuilder::new(&pattern)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .crlf(true)
            .build()
            .map(Self)
    }
}

impl Buffer {
    /// Calls `on_match` for each match from `from` to the end, in order, until it returns false.
    /// `progress` gets the offset searched up to after each step.
    /// Returns true when the search reached the end; false when canceled or stopped by `on_match`.
    pub fn find(
        &self,
        query: &Query,
        from: u64,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
        on_match: impl FnMut(Range<u64>) -> bool,
    ) -> bool {
        self.find_chunked(
            query,
            from,
            FIND_CHUNK,
            MAX_MATCH_LEN,
            cancel,
            progress,
            on_match,
        )
    }

    #[allow(clippy::too_many_arguments)] // `chunk` and `overlap` are parameters only for tests.
    pub(crate) fn find_chunked(
        &self,
        query: &Query,
        from: u64,
        chunk: u64,
        overlap: u64,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
        mut on_match: impl FnMut(Range<u64>) -> bool,
    ) -> bool {
        let len = self.len();
        let mut pos = from.min(len);
        while pos < len {
            if cancel.load(Relaxed) {
                return false;
            }
            let end = (pos + chunk).min(len);
            // One byte before `pos` gives `^` and `\b` their real context.
            let base = pos.saturating_sub(1);
            let hay = self.read(base..(end + overlap).min(len));
            let mut at = (pos - base) as usize;
            let mut next = end;
            while at <= hay.len() {
                let Some(m) = query.0.find_at(&hay, at) else {
                    break;
                };
                let start = base + m.start() as u64;
                if start >= end {
                    break;
                }
                if m.is_empty() {
                    at = m.end() + 1;
                    continue;
                }
                let stop = base + m.end() as u64;
                // A chunk can hold millions of matches: cancel is checked before each one too.
                if cancel.load(Relaxed) || !on_match(start..stop) {
                    return false;
                }
                next = next.max(stop);
                at = m.end();
            }
            progress(next);
            pos = next;
        }
        true
    }

    /// Counts all matches, for the "count before Replace all" rule. `None` when canceled.
    pub fn count_matches(
        &self,
        query: &Query,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> Option<u64> {
        let mut n = 0;
        self.find(query, 0, cancel, progress, |_| {
            n += 1;
            true
        })
        .then_some(n)
    }

    /// Replaces every match with the literal `replacement` as ONE undo step and returns the count.
    /// Holds the match ranges in memory (16 bytes each) until the edit is applied, so it refuses
    /// more than [`MAX_REPLACE`] matches. On cancel or refusal the buffer is unchanged.
    pub fn replace_all(
        &mut self,
        query: &Query,
        replacement: &str,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> Replaced {
        self.replace_all_capped(query, replacement, MAX_REPLACE, cancel, progress)
    }

    /// [`Buffer::replace_all`] with the cap as a parameter, for tests.
    pub(crate) fn replace_all_capped(
        &mut self,
        query: &Query,
        replacement: &str,
        cap: u64,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> Replaced {
        let mut ranges = Vec::new();
        let mut too_many = false;
        let finished = self.find(query, 0, cancel, progress, |r| {
            too_many = ranges.len() as u64 >= cap;
            if !too_many {
                ranges.push(r);
            }
            !too_many
        });
        if too_many {
            return Replaced::TooMany;
        }
        if !finished {
            return Replaced::Canceled;
        }
        if !ranges.is_empty() {
            self.replace_ranges(&ranges, replacement.as_bytes());
        }
        Replaced::Done(ranges.len() as u64)
    }
}
