//! Text engine for huge files: a 100 GB file opens at once, a 20 million line file edits smoothly.
//!
//! - [`Buffer::open`] memory-maps the file and never reads it all. Edits go to a piece table over
//!   the mapping and an append-only add buffer. Offsets are bytes, as `u64`.
//! - A background thread builds a line index over the original bytes. Before it completes,
//!   [`Buffer::line_of`] estimates and says so ([`LinePos::exact`]).
//! - The UI reads only the visible window with [`Buffer::lines_at`]. Long lines come capped.
//! - [`Buffer::find`] streams over the edited view in [`FIND_CHUNK`] steps and can be canceled.
//! - [`Buffer::save`] writes a temp file, fsyncs it and renames it over the original;
//!   [`Buffer::write_to`] does the same for another file (Save As).
//!
//! # Undo memory rule
//! One undo step keeps only the pieces it replaced (32 bytes each), not text: inserted text lives once
//! in the add buffer, deleted original text stays in the mapping. [`Buffer::replace_all`] keeps the
//! piece list before and after (2 × pieces × 32 bytes). Typing at the end of the last insert extends
//! that piece instead of adding one. History is unbounded until [`Buffer::save`], which clears it and
//! the add buffer.
//!
//! # Contract with the UI
//! The mapping is shared with the file. If another process truncates or rewrites the file in place,
//! reads can return new bytes or crash the process (SIGBUS). The UI must poll
//! [`Buffer::disk_change`] (for example on focus and before save) and lock the buffer when it
//! returns a change; after [`DiskChange::InPlace`] it must not read the buffer again, only reload. Lines split on `\n`; a `\r` before it is not part of the line text.
#![warn(missing_docs)]

mod find;
mod index;
mod sniff;
mod sys;
#[cfg(test)]
mod tests;

pub use find::{FIND_CHUNK, MAX_MATCH_LEN, MAX_REPLACE, Query, Replaced};
pub use sniff::{Encoding, Kind, LineEnding, SNIFF_LEN, sniff};

use index::LineIndex;
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{self, BufWriter, Write},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::SystemTime,
};
use sys::Original;

const _: () = assert!(usize::BITS == 64, "tas-buffer needs a 64-bit target");

/// A line longer than this many bytes puts the UI in the long-line state (no wrap, no syntax colors).
pub const LONG_LINE: u64 = 10_000;
/// Line ends are first looked for this near; past it the line index is used when complete.
const LINE_SCAN: u64 = 1 << 20;
/// Save writes, checks cancel and reports progress in steps of this size.
const WRITE_CHUNK: usize = 8 << 20;
/// `Piece::nl` of an original piece whose count waits for the line index.
const UNKNOWN: u64 = u64::MAX;

fn newlines(bytes: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', bytes).count() as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    Orig,
    Add,
}

/// A span of the original mapping or the add buffer, with its newline count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    src: Src,
    start: u64,
    len: u64,
    nl: u64,
}

/// `pieces[at..at + old.len()]` became `new`.
#[derive(Debug)]
struct Change {
    at: usize,
    old: Vec<Piece>,
    new: Vec<Piece>,
}

#[derive(Debug, PartialEq, Eq)]
struct FileId {
    len: u64,
    mtime: Option<SystemTime>,
    dev: u64,
    ino: u64,
}

impl FileId {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            mtime: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

/// How the file on disk changed since it was mapped; see [`Buffer::disk_change`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskChange {
    /// Another file took the path (new inode, for example a save by rename). The mapping still
    /// shows the old file, so it stays safe to read and to save over the new one.
    Replaced,
    /// The mapped file itself was written or truncated: the mapping can show new bytes or fault.
    /// Do not read the buffer any more; only reload it.
    InPlace,
    /// Nothing is at the path any more.
    Gone,
}

/// `path` with symbolic links resolved, so a rename replaces the file and not the link.
/// A path that does not exist yet resolves its directory.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(p) => Ok(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let name = path
                .file_name()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
            let dir = match path.parent() {
                Some(d) if !d.as_os_str().is_empty() => d,
                _ => Path::new("."),
            };
            Ok(fs::canonicalize(dir)?.join(name))
        }
        Err(e) => Err(e),
    }
}

/// A line number (0-based) and whether it is exact or estimated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinePos {
    /// The line number, or the line count for [`Buffer::line_count`].
    pub line: u64,
    /// False while the line index is incomplete and the result is an estimate.
    pub exact: bool,
}

/// One visible line from [`Buffer::lines_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSlice {
    /// Offset of the first byte of the line.
    pub start: u64,
    /// Full length of the line in bytes, without `\n` or `\r\n`.
    pub len: u64,
    /// The first `min(len, max_line_bytes)` bytes. The cut can split a UTF-8 character.
    pub text: Vec<u8>,
}

impl LineSlice {
    /// Bytes of the line not in `text` (the "rest" the UI shows as a size).
    pub fn rest(&self) -> u64 {
        self.len - self.text.len() as u64
    }

    /// True for a line longer than [`LONG_LINE`].
    pub fn is_long(&self) -> bool {
        self.len > LONG_LINE
    }
}

/// An open file with its edits. See the crate docs for the contract with the UI.
pub struct Buffer {
    path: PathBuf,
    id: FileId,
    orig: Arc<Original>,
    index: LineIndex,
    add: Vec<u8>,
    pieces: Vec<Piece>,
    len: u64,
    undo: Vec<Vec<Change>>,
    redo: Vec<Vec<Change>>,
    group: Option<Vec<Change>>,
}

impl Buffer {
    /// Maps the file and starts the line index. Time does not depend on the file size.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with(path.as_ref(), index::CHECKPOINT, true)
    }

    /// [`Buffer::open`] without the background line index, for a view that shows bytes only: a
    /// 100 GB file is then read only where it is looked at. Line numbers stay estimates.
    pub fn open_without_lines(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_with(path.as_ref(), index::CHECKPOINT, false)
    }

    fn open_with(path: &Path, chunk: u64, spawn: bool) -> io::Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let orig = Arc::new(Original::map(&file)?);
        let len = orig.bytes().len() as u64;
        let index = LineIndex::new(Arc::clone(&orig), chunk, spawn)?;
        let whole = Piece {
            src: Src::Orig,
            start: 0,
            len,
            nl: UNKNOWN,
        };
        Ok(Self {
            path: path.to_path_buf(),
            id: FileId::of(&meta),
            orig,
            index,
            add: Vec::new(),
            pieces: if len == 0 { Vec::new() } else { vec![whole] },
            len,
            undo: Vec::new(),
            redo: Vec::new(),
            group: None,
        })
    }

    /// The file path given to [`Buffer::open`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Length of the edited text in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// True when the edited text is empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// True when there are edits that are not undone (and not saved).
    pub fn edited(&self) -> bool {
        let n = self.orig.bytes().len() as u64;
        match self.pieces.as_slice() {
            [] => n != 0,
            [p] => !(p.src == Src::Orig && p.start == 0 && p.len == n),
            _ => true,
        }
    }

    /// [`sniff`] of the first bytes of the edited text.
    pub fn kind(&self) -> Kind {
        sniff(&self.read(0..SNIFF_LEN as u64))
    }

    /// The bytes of `range` (clamped to the text) as borrowed slices, in order. No copy.
    pub fn chunks(&self, range: Range<u64>) -> impl Iterator<Item = &[u8]> + '_ {
        let end = range.end.min(self.len);
        let start = range.start.min(end);
        self.pieces
            .iter()
            .scan(0, |acc, p| {
                let at = *acc;
                *acc += p.len;
                Some((at, p))
            })
            .skip_while(move |(at, p)| at + p.len <= start)
            .take_while(move |(at, _)| *at < end)
            .map(move |(at, p)| {
                let from = start.max(at) - at;
                let to = end.min(at + p.len) - at;
                &self.bytes(p)[from as usize..to as usize]
            })
    }

    /// The bytes of `range` (clamped). Borrowed when the range is inside one piece.
    pub fn read(&self, range: Range<u64>) -> Cow<'_, [u8]> {
        let mut parts = self.chunks(range);
        let Some(first) = parts.next() else {
            return Cow::Borrowed(&[]);
        };
        match parts.next() {
            None => Cow::Borrowed(first),
            Some(second) => {
                let mut out = [first, second].concat();
                parts.for_each(|p| out.extend_from_slice(p));
                Cow::Owned(out)
            }
        }
    }

    fn bytes(&self, p: &Piece) -> &[u8] {
        let (s, e) = (p.start as usize, (p.start + p.len) as usize);
        match p.src {
            Src::Orig => &self.orig.bytes()[s..e],
            Src::Add => &self.add[s..e],
        }
    }

    // ---- Edits and undo ----

    /// Inserts `text` at `offset`. Panics if `offset > len()`.
    pub fn insert(&mut self, offset: u64, text: &str) {
        self.splice(offset..offset, text.as_bytes());
    }

    /// Deletes `range`. Panics if it is out of `0..=len()`.
    pub fn delete(&mut self, range: Range<u64>) {
        self.splice(range, b"");
    }

    /// Replaces `range` with `text`. Panics if `range` is out of `0..=len()`.
    pub fn replace(&mut self, range: Range<u64>, text: &str) {
        self.splice(range, text.as_bytes());
    }

    /// [`Buffer::replace`] with any bytes (for the byte view).
    pub fn replace_bytes(&mut self, range: Range<u64>, bytes: &[u8]) {
        self.splice(range, bytes);
    }

    /// Runs `f`; all its edits become one undo step. Nested calls join the outer step.
    pub fn transaction<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.group.is_some() {
            return f(self);
        }
        self.group = Some(Vec::new());
        let result = f(self);
        if let Some(group) = self.group.take().filter(|g| !g.is_empty()) {
            self.undo.push(group);
        }
        result
    }

    /// Undoes the last step. Returns false when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo.pop() else {
            return false;
        };
        for c in group.iter().rev() {
            self.apply(c.at, c.new.len(), &c.old);
        }
        self.redo.push(group);
        true
    }

    /// Redoes the last undone step. Returns false when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo.pop() else {
            return false;
        };
        for c in &group {
            self.apply(c.at, c.old.len(), &c.new);
        }
        self.undo.push(group);
        true
    }

    fn splice(&mut self, range: Range<u64>, text: &[u8]) {
        let Range { start, end } = range;
        assert!(
            start <= end && end <= self.len,
            "edit {start}..{end} out of 0..{}",
            self.len
        );
        if start == end && text.is_empty() {
            return;
        }
        let (mut i, mut acc) = (0, 0);
        while i < self.pieces.len() && acc + self.pieces[i].len <= start {
            acc += self.pieces[i].len;
            i += 1;
        }
        // Typing: grow the last inserted piece instead of adding one piece per key.
        if start == end && start == acc && i > 0 {
            let prev = self.pieces[i - 1];
            if prev.src == Src::Add && prev.start + prev.len == self.add.len() as u64 {
                self.add.extend_from_slice(text);
                let grown = Piece {
                    len: prev.len + text.len() as u64,
                    nl: prev.nl + newlines(text),
                    ..prev
                };
                return self.commit(Change {
                    at: i - 1,
                    old: vec![prev],
                    new: vec![grown],
                });
            }
        }
        let mut new = Vec::with_capacity(3);
        if start > acc {
            new.push(self.sub(self.pieces[i], 0, start - acc));
        }
        if !text.is_empty() {
            new.push(self.append(text));
        }
        let (mut j, mut cur) = (i, acc);
        while j < self.pieces.len() && cur + self.pieces[j].len <= end {
            cur += self.pieces[j].len;
            j += 1;
        }
        if j < self.pieces.len() && cur < end {
            let p = self.pieces[j];
            new.push(self.sub(p, end - cur, p.len));
            j += 1;
        }
        self.commit(Change {
            at: i,
            old: self.pieces[i..j].to_vec(),
            new,
        });
    }

    /// Replaces sorted, disjoint `ranges` with `text` in one pass and one undo step.
    /// The text is stored once in the add buffer and shared by all its pieces.
    fn replace_ranges(&mut self, ranges: &[Range<u64>], text: &[u8]) {
        let ins = (!text.is_empty()).then(|| self.append(text));
        let mut new = Vec::with_capacity(self.pieces.len() + 2 * ranges.len() + 1);
        let mut cursor = (0, 0);
        let mut pos = 0;
        for r in ranges {
            self.copy_span(&mut new, &mut cursor, pos, r.start);
            new.extend(ins);
            pos = r.end;
        }
        self.copy_span(&mut new, &mut cursor, pos, self.len);
        self.commit(Change {
            at: 0,
            old: self.pieces.clone(),
            new,
        });
    }

    /// Pushes the pieces of `from..to` to `out`. `cursor` is (piece index, its offset) and only moves forward.
    fn copy_span(&self, out: &mut Vec<Piece>, cursor: &mut (usize, u64), mut from: u64, to: u64) {
        while from < to {
            let (i, at) = *cursor;
            let p = self.pieces[i];
            if at + p.len <= from {
                *cursor = (i + 1, at + p.len);
                continue;
            }
            let (s, e) = (from - at, (to - at).min(p.len));
            out.push(if s == 0 && e == p.len {
                p
            } else {
                self.sub(p, s, e)
            });
            from = at + e;
        }
    }

    fn append(&mut self, text: &[u8]) -> Piece {
        let start = self.add.len() as u64;
        self.add.extend_from_slice(text);
        Piece {
            src: Src::Add,
            start,
            len: text.len() as u64,
            nl: newlines(text),
        }
    }

    /// `p[from..to]` with its newline count. Cost is O(min(len, 2 checkpoints)).
    fn sub(&self, p: Piece, from: u64, to: u64) -> Piece {
        let q = Piece {
            start: p.start + from,
            len: to - from,
            ..p
        };
        let nl = match q.src {
            Src::Add => newlines(self.bytes(&q)),
            Src::Orig => match self.orig_newlines(q.start, q.start + q.len) {
                (n, true) => n,
                _ => UNKNOWN,
            },
        };
        Piece { nl, ..q }
    }

    fn commit(&mut self, change: Change) {
        self.apply(change.at, change.old.len(), &change.new);
        self.redo.clear();
        match &mut self.group {
            Some(group) => group.push(change),
            None => self.undo.push(vec![change]),
        }
    }

    fn apply(&mut self, at: usize, remove: usize, insert: &[Piece]) {
        let removed: u64 = self
            .pieces
            .splice(at..at + remove, insert.iter().copied())
            .map(|p| p.len)
            .sum();
        self.len = self.len - removed + insert.iter().map(|p| p.len).sum::<u64>();
    }

    // ---- Lines ----

    /// `(scanned bytes, total bytes)` of the background line index.
    pub fn lines_progress(&self) -> (u64, u64) {
        self.index.progress()
    }

    /// True when the line index is complete and line results are exact.
    pub fn lines_complete(&self) -> bool {
        self.index.is_complete()
    }

    /// Newlines in `orig[a..b]`. Short spans are counted directly, long ones from the index.
    fn orig_newlines(&self, a: u64, b: u64) -> (u64, bool) {
        if b - a < self.index.chunk() {
            return (newlines(&self.orig.bytes()[a as usize..b as usize]), true);
        }
        let (x, ex) = self.index.newlines_before(a);
        let (y, ey) = self.index.newlines_before(b);
        (y.saturating_sub(x), ex && ey)
    }

    fn piece_newlines(&self, p: &Piece) -> (u64, bool) {
        match p.nl {
            UNKNOWN => self.orig_newlines(p.start, p.start + p.len),
            n => (n, true),
        }
    }

    /// The line (0-based) that contains `offset` (clamped to `len()`). Estimated, with
    /// `exact = false`, while the index has not reached an original span that comes before `offset`.
    /// Cost: O(pieces) plus at most two checkpoint scans.
    pub fn line_of(&self, offset: u64) -> LinePos {
        let offset = offset.min(self.len);
        let (mut line, mut exact, mut acc) = (0, true, 0);
        for p in &self.pieces {
            let take = (offset - acc).min(p.len);
            if take == 0 {
                break;
            }
            let (n, e) = match (take == p.len, p.src) {
                (true, _) => self.piece_newlines(p),
                (false, Src::Add) => (newlines(&self.bytes(p)[..take as usize]), true),
                (false, Src::Orig) => self.orig_newlines(p.start, p.start + take),
            };
            line += n;
            exact &= e;
            acc += take;
        }
        LinePos { line, exact }
    }

    /// Number of lines: newlines + 1 (an empty text has one empty line).
    pub fn line_count(&self) -> LinePos {
        let last = self.line_of(self.len);
        LinePos {
            line: last.line + 1,
            ..last
        }
    }

    /// Offset where line `line` (0-based) starts. `None` until the index is complete, or past the end.
    pub fn offset_of_line(&self, line: u64) -> Option<u64> {
        if !self.index.is_complete() {
            return None;
        }
        if line == 0 {
            return Some(0);
        }
        let (mut before, mut acc) = (0, 0);
        for p in &self.pieces {
            let (n, _) = self.piece_newlines(p);
            if before + n >= line {
                // The line starts after the k-th newline of this piece.
                let k = line - before;
                let rel = match p.src {
                    Src::Add => {
                        memchr::memchr_iter(b'\n', self.bytes(p)).nth(k as usize - 1)? as u64 + 1
                    }
                    Src::Orig => {
                        self.index
                            .line_start(self.index.newlines_before(p.start).0 + k)?
                            - p.start
                    }
                };
                return Some(acc + rel);
            }
            before += n;
            acc += p.len;
        }
        None
    }

    /// The visible window: up to `max_lines` lines from the line that contains `offset`.
    /// Each line carries at most `max_line_bytes` of text and its full length, so a 2 MB line
    /// costs `max_line_bytes`, not 2 MB, to show.
    pub fn lines_at(&self, offset: u64, max_lines: usize, max_line_bytes: u64) -> Vec<LineSlice> {
        let mut out = Vec::with_capacity(max_lines.min(1024));
        let mut start = self.line_start(offset.min(self.len));
        while out.len() < max_lines {
            let newline = self.line_end(start);
            let mut end = newline.unwrap_or(self.len);
            if newline.is_some() && end > start && self.read(end - 1..end)[..] == *b"\r" {
                end -= 1;
            }
            let len = end - start;
            let text = self
                .read(start..start + len.min(max_line_bytes))
                .into_owned();
            out.push(LineSlice { start, len, text });
            match newline {
                Some(p) => start = p + 1,
                None => break,
            }
        }
        out
    }

    /// Start of the line that contains `offset`. A line start more than [`LINE_SCAN`] back is
    /// found with the complete line index; before that, `offset - LINE_SCAN` stands in for it, so
    /// the scan never reads more than [`LINE_SCAN`] bytes.
    fn line_start(&self, offset: u64) -> u64 {
        let near = offset.saturating_sub(LINE_SCAN);
        if let Some(p) = self.rfind_newline(near..offset) {
            return p + 1;
        }
        if near == 0 {
            return 0;
        }
        self.offset_of_line(self.line_of(offset).line)
            .unwrap_or(near)
    }

    /// Offset of the `\n` that ends the line starting at `start`, if any. A line end more than
    /// [`LINE_SCAN`] away is found with the complete line index; before that it is unknown and
    /// the line runs to the end of the text, so the scan never reads more than [`LINE_SCAN`] bytes.
    fn line_end(&self, start: u64) -> Option<u64> {
        let near = (start + LINE_SCAN).min(self.len);
        if let Some(p) = self.find_newline(start..near) {
            return Some(p);
        }
        if near == self.len {
            return None;
        }
        self.offset_of_line(self.line_of(start).line + 1)
            .map(|s| s - 1)
    }

    fn find_newline(&self, range: Range<u64>) -> Option<u64> {
        let mut at = range.start;
        for part in self.chunks(range) {
            if let Some(i) = memchr::memchr(b'\n', part) {
                return Some(at + i as u64);
            }
            at += part.len() as u64;
        }
        None
    }

    fn rfind_newline(&self, range: Range<u64>) -> Option<u64> {
        let parts: Vec<&[u8]> = self.chunks(range.clone()).collect();
        let mut end = range.end.min(self.len);
        for part in parts.iter().rev() {
            end -= part.len() as u64;
            if let Some(i) = memchr::memrchr(b'\n', part) {
                return Some(end + i as u64);
            }
        }
        None
    }

    // ---- File ----

    /// True when the file on disk is no longer the one mapped at open (or last save):
    /// its length, mtime, device or inode changed, or it is gone. The UI must then lock the buffer.
    pub fn changed_on_disk(&self) -> bool {
        self.disk_change().is_some()
    }

    /// How the file on disk differs from the one mapped at open (or last save); `None` when it
    /// is the same. Only [`DiskChange::InPlace`] makes the mapping unsafe to read.
    pub fn disk_change(&self) -> Option<DiskChange> {
        let Ok(meta) = fs::metadata(&self.path) else {
            return Some(DiskChange::Gone);
        };
        let now = FileId::of(&meta);
        if (now.dev, now.ino) != (self.id.dev, self.id.ino) {
            Some(DiskChange::Replaced)
        } else if now != self.id {
            Some(DiskChange::InPlace)
        } else {
            None
        }
    }

    /// Writes the edited text to the file. Without edits, it does nothing.
    ///
    /// Checks free space on the target volume, writes a temp file in the same directory, fsyncs it,
    /// copies the permissions, renames it over the file, fsyncs the directory and remaps.
    /// On error or cancel (`ErrorKind::Interrupted`) the original file is untouched and the temp file
    /// is removed. After success the history and the add buffer are cleared.
    /// `progress` gets the bytes written so far. Owner, extended attributes and hard links are not kept.
    /// A symbolic link stays a link: the file it points to is replaced.
    pub fn save(&mut self, cancel: &AtomicBool, progress: impl FnMut(u64)) -> io::Result<()> {
        if !self.edited() {
            return Ok(());
        }
        self.write_back(cancel, progress)?;
        self.reload()
    }

    /// The first half of [`Buffer::save`]: writes the file and leaves the buffer as it is, so
    /// other readers can use it meanwhile. Call [`Buffer::reload`] after it succeeds.
    pub fn write_back(&self, cancel: &AtomicBool, progress: impl FnMut(u64)) -> io::Result<()> {
        self.write_file(&self.path, cancel, progress)
    }

    /// Writes the edited text to another file `path` (Save As) the way [`Buffer::write_back`]
    /// does: temp file and rename, so a file that exists is never truncated. The buffer is not
    /// changed. Refuses (`ErrorKind::InvalidInput`) a `path` that is the mapped file itself
    /// (same device and inode): use [`Buffer::save`] for it.
    pub fn write_to(
        &self,
        path: impl AsRef<Path>,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> io::Result<()> {
        let path = path.as_ref();
        if let Ok(meta) = fs::metadata(path)
            && (meta.dev(), meta.ino()) == (self.id.dev, self.id.ino)
        {
            let msg = "the target is the open file itself; save it instead";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
        }
        self.write_file(path, cancel, progress)
    }

    /// Writes the text to a temp file next to `target` (after symbolic links) and renames it over.
    fn write_file(
        &self,
        target: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(u64),
    ) -> io::Result<()> {
        let target = resolve(target)?;
        let dir = match target.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let free = sys::available_space(&dir)?;
        if free < self.len {
            let msg = format!("{} bytes needed, {free} free", self.len);
            return Err(io::Error::new(io::ErrorKind::StorageFull, msg));
        }
        // An existing target keeps its permissions; a new one takes those of the open file.
        let permissions = fs::metadata(&target)
            .or_else(|_| fs::metadata(&self.path))
            .map(|m| m.permissions());
        let mut tmp = tempfile::Builder::new()
            .prefix(".tasnote-save-")
            .tempfile_in(&dir)?;
        let mut out = BufWriter::with_capacity(1 << 20, tmp.as_file_mut());
        let mut written = 0;
        for chunk in self.chunks(0..self.len) {
            for part in chunk.chunks(WRITE_CHUNK) {
                if cancel.load(Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "save canceled"));
                }
                out.write_all(part)?;
                written += part.len() as u64;
                progress(written);
            }
        }
        out.flush()?;
        drop(out);
        if let Ok(permissions) = permissions {
            tmp.as_file().set_permissions(permissions)?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist(&target).map_err(|e| e.error)?;
        File::open(&dir)?.sync_all()
    }

    /// Maps the file again and drops the edits and the history.
    pub fn reload(&mut self) -> io::Result<()> {
        *self = Self::open_with(&self.path, self.index.chunk(), self.index.spawned())?;
        Ok(())
    }
}
