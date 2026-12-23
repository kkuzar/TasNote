//! The big-file Page: a file over [`BIG_FILE`], or one with very many or very long lines, opens
//! here on a tas-buffer [`Buffer`] instead of the gpui-component editor. Only the lines on screen
//! are read ([`Buffer::lines_at`]), so a 100 GB file paints at once.
//!
//! Long tasks (save, find, count, Replace all, go to line) run on the background executor with a
//! cancel flag and a progress counter; the Status bar shows them as Task meters and Esc stops them.
//! The buffer sits in an `RwLock`: the main thread only `try_read`s it and draws the last frame
//! while a writer (Replace all) holds it. Syntax colours are off on this Page.

use crate::Dismiss;
use crate::app::TasApp;
use crate::editor::{EncodingChip, LineEnding, PageContent, StackEntry};
use crate::status_bar::{Cancel, Level, TaskMeter, size_label};
use crate::theme;
use futures::channel::oneshot;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, HighlightStyle, InteractiveElement as _, IntoElement, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Render,
    ScrollEvent, Styled as _, StyledText, Subscription, Task, Window, actions, canvas, div, font,
    point, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex};
use std::cell::{Cell, RefCell};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use tas_buffer::{Buffer, DiskChange, Kind, LONG_LINE, LineSlice, MAX_REPLACE, Query, Replaced};

/// A file over this size opens in the big-file Page.
pub const BIG_FILE: u64 = 8 << 20;
/// A smaller file with more lines than this opens in the big-file Page too.
const HUGE_LINES: usize = 200_000;
const TAB: u32 = 4;
const FONT_SIZE: f32 = 13.;
const SEEK_WIDTH: f32 = 74.;
/// Height of the "0 B" and size labels above and below the Seek bar track.
const SEEK_LABEL: f32 = 18.;
const GUTTER_PAD: f32 = 12.;
/// Find hits kept for marks and Enter; the count goes on past it.
const MAX_HITS: usize = 1 << 20;
const MAX_MARKS: usize = 4096;
/// Copy and cut refuse a larger selection.
const CLIP_CAP: u64 = 64 << 20;
/// Progress and cancel step of the background loops that are not Buffer calls.
const STEP: usize = 8 << 20;
const TICK: Duration = Duration::from_millis(100);
const CONTEXT: &str = "BigPage";

actions!(
    big_page,
    [
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        LineStart,
        LineEnd,
        SelectLineStart,
        SelectLineEnd,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        Backspace,
        Delete,
        Newline,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        SelectAll,
        Find,
        ShowAll,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("left", MoveLeft, c),
        KeyBinding::new("right", MoveRight, c),
        KeyBinding::new("up", MoveUp, c),
        KeyBinding::new("down", MoveDown, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("home", LineStart, c),
        KeyBinding::new("cmd-left", LineStart, c),
        KeyBinding::new("end", LineEnd, c),
        KeyBinding::new("cmd-right", LineEnd, c),
        KeyBinding::new("shift-home", SelectLineStart, c),
        KeyBinding::new("cmd-shift-left", SelectLineStart, c),
        KeyBinding::new("shift-end", SelectLineEnd, c),
        KeyBinding::new("cmd-shift-right", SelectLineEnd, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("shift-pageup", SelectPageUp, c),
        KeyBinding::new("shift-pagedown", SelectPageDown, c),
        KeyBinding::new("cmd-up", DocStart, c),
        KeyBinding::new("cmd-down", DocEnd, c),
        KeyBinding::new("cmd-shift-up", SelectDocStart, c),
        KeyBinding::new("cmd-shift-down", SelectDocEnd, c),
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("enter", Newline, c),
        KeyBinding::new("cmd-c", Copy, c),
        KeyBinding::new("cmd-x", Cut, c),
        KeyBinding::new("cmd-v", Paste, c),
        KeyBinding::new("cmd-z", Undo, c),
        KeyBinding::new("cmd-shift-z", Redo, c),
        KeyBinding::new("cmd-a", SelectAll, c),
        KeyBinding::new("cmd-f", Find, c),
        KeyBinding::new("alt-enter", ShowAll, c),
    ]);
}

// ---- Pure logic ----

/// True when a text small enough for the editor still needs this Page: too many lines, or a
/// line in the long-line state.
pub fn needs_big_page(bytes: &[u8]) -> bool {
    let mut lines = 0;
    for line in bytes.split(|&b| b == b'\n') {
        lines += 1;
        if line.len() as u64 > LONG_LINE || lines > HUGE_LINES {
            return true;
        }
    }
    false
}

/// A Buffer for `path` when it belongs in the big-file Page.
pub fn open_if_big(path: &Path) -> Option<Buffer> {
    let len = std::fs::metadata(path).ok()?.len();
    let big = len > BIG_FILE || needs_big_page(&std::fs::read(path).ok()?);
    big.then(|| Buffer::open(path).ok()).flatten()
}

/// "412,330,116".
pub fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() * 4 / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Gutter and Status bar number of the 0-based `line`: 1-based, "~" while it is an estimate.
pub fn gutter_label(line: u64, exact: bool) -> String {
    let tilde = if exact { "" } else { "~" };
    format!("{tilde}{}", group_digits(line + 1))
}

/// The byte at height `y` of a Seek bar track `height` pixels high, for a text of `total` bytes.
pub fn seek_byte(y: f32, height: f32, total: u64) -> u64 {
    if height <= 0. {
        return 0;
    }
    let fraction = (y / height).clamp(0., 1.) as f64;
    ((fraction * total as f64) as u64).min(total)
}

/// The height of `byte` on the Seek bar track; the inverse of [`seek_byte`].
pub fn seek_y(byte: u64, height: f32, total: u64) -> f32 {
    if total == 0 {
        return 0.;
    }
    (byte.min(total) as f64 / total as f64 * height as f64) as f32
}

/// Moves marks after an edit of `range` that put `inserted` bytes in its place, and marks the edit.
fn shift_marks(marks: &mut Vec<Range<u64>>, range: Range<u64>, inserted: u64) {
    let map = |p: u64| {
        if p >= range.end {
            p - (range.end - range.start) + inserted
        } else {
            p.min(range.start)
        }
    };
    for m in marks.iter_mut() {
        *m = map(m.start)..map(m.end);
    }
    marks.push(range.start..range.start + inserted);
    if marks.len() > MAX_MARKS {
        marks.remove(0);
    }
}

/// A line as cells on screen: tabs expand, control characters and bad UTF-8 show one cell each.
/// Each cell is one `char`; the font is monospace.
struct DisplayLine {
    cells: Vec<char>,
    /// (byte, cell) of each source character, then (length, cell count).
    chars: Vec<(u32, u32)>,
}

impl DisplayLine {
    fn new(bytes: &[u8]) -> Self {
        let mut cells = Vec::with_capacity(bytes.len());
        let mut chars = Vec::with_capacity(bytes.len() + 1);
        let mut at = 0;
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                chars.push((at, cells.len() as u32));
                match c {
                    '\t' => {
                        let n = TAB - cells.len() as u32 % TAB;
                        cells.extend(std::iter::repeat_n(' ', n as usize));
                    }
                    c if c.is_control() => cells.push('·'),
                    c => cells.push(c),
                }
                at += c.len_utf8() as u32;
            }
            for _ in chunk.invalid() {
                chars.push((at, cells.len() as u32));
                cells.push('\u{FFFD}');
                at += 1;
            }
        }
        chars.push((at, cells.len() as u32));
        Self { cells, chars }
    }

    /// The cell of the character that holds `byte`.
    fn col_of(&self, byte: u32) -> u32 {
        let i = self.chars.partition_point(|c| c.0 <= byte);
        self.chars[i.saturating_sub(1)].1
    }

    /// The byte of the character in cell `col`; past the end, the length.
    fn byte_of(&self, col: u32) -> u32 {
        let i = self.chars.partition_point(|c| c.1 <= col);
        self.chars[i.saturating_sub(1)].0
    }

    /// Cells `from..to` as a string and the string offset of each cell (one more at the end).
    fn slice(&self, from: u32, to: u32) -> (String, Vec<usize>) {
        let n = self.cells.len();
        let cells = &self.cells[(from as usize).min(n)..(to as usize).min(n)];
        let mut text = String::with_capacity(cells.len());
        let mut offsets = Vec::with_capacity(cells.len() + 1);
        for &c in cells {
            offsets.push(text.len());
            text.push(c);
        }
        offsets.push(text.len());
        (text, offsets)
    }
}

fn utf8_len(lead: u8) -> usize {
    match lead {
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

/// The caret stop before `at`: one character back, `\r\n` as one.
fn prev_boundary(b: &Buffer, at: u64) -> u64 {
    let at = at.min(b.len());
    if at == 0 {
        return 0;
    }
    let from = at.saturating_sub(4);
    let bytes = b.read(from..at);
    if bytes.ends_with(b"\r\n") {
        return at - 2;
    }
    let mut i = bytes.len() - 1;
    while i > 0 && bytes[i] & 0xC0 == 0x80 {
        i -= 1;
    }
    if utf8_len(bytes[i]) == bytes.len() - i && std::str::from_utf8(&bytes[i..]).is_ok() {
        from + i as u64
    } else {
        at - 1
    }
}

/// The caret stop after `at`.
fn next_boundary(b: &Buffer, at: u64) -> u64 {
    if at >= b.len() {
        return b.len();
    }
    let bytes = b.read(at..at + 4);
    if bytes.starts_with(b"\r\n") {
        return at + 2;
    }
    let n = utf8_len(bytes[0]);
    let whole = n <= bytes.len() && std::str::from_utf8(&bytes[..n]).is_ok();
    at + if whole { n as u64 } else { 1 }
}

/// Drops a character that the cap of a long line cut in two, so the text ends on a character
/// boundary: End, clicks and the caret never land inside a character.
fn cut_to_char(line: &mut LineSlice) {
    if line.len == line.text.len() as u64 {
        return;
    }
    let text = &line.text;
    let tail = text.len().saturating_sub(3);
    if let Some(i) = (tail..text.len()).rev().find(|&i| text[i] & 0xC0 != 0x80)
        && text[i] >= 0xC0
        && utf8_len(text[i]) > text.len() - i
    {
        line.text.truncate(i);
    }
}

/// The line that holds `offset`, with at most `cap` bytes of text (cut on a character boundary).
fn line_at(b: &Buffer, offset: u64, cap: u64) -> LineSlice {
    let mut line = b.lines_at(offset, 1, cap).pop().unwrap_or(LineSlice {
        start: 0,
        len: 0,
        text: Vec::new(),
    });
    cut_to_char(&mut line);
    line
}

/// The start of the line `n` lines after (or before, when negative) the line that starts at
/// `top`, and the number of lines actually moved (fewer at the ends of the text).
fn step_lines(b: &Buffer, top: u64, n: i64) -> (u64, i64) {
    if n >= 0 {
        let lines = b.lines_at(top, n as usize + 1, 0);
        let moved = lines.len() as i64 - 1;
        (lines.last().map_or(top, |l| l.start), moved)
    } else {
        let mut at = top;
        let mut moved = 0;
        while moved > n && at > 0 {
            at = line_at(b, at - 1, 0).start;
            moved -= 1;
        }
        (at, moved)
    }
}

/// Scrolls the view (first line `top`, its top `dy` pixels hidden) by `delta` pixels; positive
/// goes toward the end. The view stops at the first line and with the last line on top.
fn scroll(b: &Buffer, top: u64, dy: f32, delta: f32, line_height: f32) -> (u64, f32) {
    let total = dy + delta;
    let n = (total / line_height).floor().clamp(-1e5, 1e5);
    let (top, moved) = step_lines(b, top, n as i64);
    let rest = if moved == n as i64 {
        total - n * line_height
    } else {
        0.
    };
    (top, rest)
}

/// The caret `n` lines away from `caret`, at display column `goal` (else the caret's column).
/// Returns the new caret and the goal column to keep for the next vertical move.
fn vertical(b: &Buffer, caret: u64, n: i64, goal: Option<u32>) -> (u64, u32) {
    let line = line_at(b, caret, LONG_LINE);
    let goal =
        goal.unwrap_or_else(|| DisplayLine::new(&line.text).col_of((caret - line.start) as u32));
    let (start, moved) = step_lines(b, line.start, n);
    if moved == 0 {
        return (if n < 0 { 0 } else { b.len() }, goal);
    }
    let target = line_at(b, start, LONG_LINE);
    let byte = DisplayLine::new(&target.text).byte_of(goal);
    (start + byte as u64, goal)
}

/// Start of the 0-based `line`, by counting newlines from the start. `None` when canceled; the
/// text end when there are fewer lines.
fn scan_line_start(b: &Buffer, line: u64, cancel: &AtomicBool, done: &AtomicU64) -> Option<u64> {
    if line == 0 {
        return Some(0);
    }
    let (mut seen, mut at) = (0, 0);
    for chunk in b.chunks(0..b.len()) {
        for part in chunk.chunks(STEP) {
            if cancel.load(Relaxed) {
                return None;
            }
            let n = part.iter().filter(|&&c| c == b'\n').count() as u64;
            if seen + n >= line {
                let k = (line - seen) as usize;
                let i = part
                    .iter()
                    .enumerate()
                    .filter(|&(_, &c)| c == b'\n')
                    .nth(k - 1)
                    .map_or(0, |(i, _)| i);
                return Some(at + i as u64 + 1);
            }
            seen += n;
            at += part.len() as u64;
            done.store(at, Relaxed);
        }
    }
    Some(b.len())
}

/// Stores a hit streamed by a Find job; false (stop) once the job is canceled.
fn collect_hit(
    hits: &Mutex<Vec<Range<u64>>>,
    count: &AtomicU64,
    cancel: &AtomicBool,
    hit: Range<u64>,
) -> bool {
    if cancel.load(Relaxed) {
        return false;
    }
    if count.fetch_add(1, Relaxed) < MAX_HITS as u64 {
        lock(hits).push(hit);
    }
    true
}

/// The Notice for more matches than Replace all takes.
fn too_many(n: u64) -> String {
    format!("Too many matches ({}); narrow the search", group_digits(n))
}

/// The hits that touch `range`, from a list sorted by start.
fn visible_hits(hits: &[Range<u64>], range: Range<u64>) -> Vec<Range<u64>> {
    let first = hits.partition_point(|h| h.end <= range.start);
    hits[first..]
        .iter()
        .take_while(|h| h.start < range.end)
        .cloned()
        .collect()
}

/// UTF-16 text shows as bytes read two at a time would corrupt it when typed into: read-only.
fn opens_read_only(kind: Kind) -> bool {
    use tas_buffer::Encoding::{Utf16Be, Utf16Le};
    matches!(
        kind,
        Kind::Text {
            encoding: Utf16Le | Utf16Be,
            ..
        }
    )
}

fn encoding_chip(kind: Kind) -> EncodingChip {
    use tas_buffer::Encoding;
    match kind {
        Kind::Text {
            encoding,
            line_ending,
        } => EncodingChip {
            charset: match encoding {
                Encoding::Utf16Le => "UTF-16 LE",
                Encoding::Utf16Be => "UTF-16 BE",
                _ => "UTF-8",
            },
            bom: encoding == Encoding::Utf8Bom,
            ending: match line_ending {
                tas_buffer::LineEnding::Crlf => LineEnding::CrLf,
                tas_buffer::LineEnding::Mixed => LineEnding::Mixed,
                _ => LineEnding::Lf,
            },
        },
        Kind::Binary => EncodingChip {
            charset: "UTF-8",
            bom: false,
            ending: LineEnding::Lf,
        },
    }
}

// ---- The Page ----

type Shared = Arc<RwLock<Buffer>>;

fn read(buf: &Shared) -> RwLockReadGuard<'_, Buffer> {
    buf.read().unwrap_or_else(PoisonError::into_inner)
}

fn write(buf: &Shared) -> RwLockWriteGuard<'_, Buffer> {
    buf.write().unwrap_or_else(PoisonError::into_inner)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub enum BigPageEvent {
    /// The text or its saved state changed: the unsaved dot follows `edited`.
    Edited,
    Notice(Level, String),
    /// The file changed on disk; typing waits for Reload, or Save As when `save_as` (the mapping
    /// still shows the old file; after a change in place it does not).
    ChangedOnDisk {
        save_as: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    Save,
    SaveAs,
    Find,
    Count,
    Replace,
    Goto,
}

impl JobKind {
    /// Jobs that write or need the text to stay as it is: typing waits for them.
    fn blocks_typing(self) -> bool {
        matches!(self, Self::Save | Self::SaveAs | Self::Replace)
    }
}

/// The running long task: one at a time.
struct Job {
    kind: JobKind,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: u64,
    _task: Task<()>,
}

struct FindStrip {
    query: Entity<InputState>,
    replace: Entity<InputState>,
    regex: bool,
    case: bool,
    error: Option<String>,
    /// The last search reached the end.
    finished: bool,
    /// Counted hits that Replace all waits to replace.
    confirm: Option<u64>,
    _subscriptions: [Subscription; 2],
}

#[derive(Clone, Default)]
struct Row {
    start: u64,
    /// Full length; `text` may be shorter (a long line).
    len: u64,
    text: Vec<u8>,
    label: String,
    marked: bool,
}

#[derive(Default)]
struct Frame {
    rows: Vec<Row>,
    gutter_chars: usize,
    hits: Vec<Range<u64>>,
}

pub struct BigPage {
    buf: Shared,
    path: PathBuf,
    focus: FocusHandle,
    encoding: EncodingChip,
    newline: &'static str,
    /// Start of the first visible line, and how many pixels of it are scrolled off.
    top: u64,
    dy: f32,
    scroll_x: f32,
    caret: u64,
    anchor: u64,
    /// Display column kept over vertical moves.
    goal: Option<u32>,
    /// Long-line show-all: (line start, length) shown wrapped and read-only, and its first row.
    wrap: Option<(u64, u64)>,
    wrap_row: u64,
    /// Byte ranges of unsaved edits, for the Edit marks.
    marks: Vec<Range<u64>>,
    undo_carets: Vec<u64>,
    redo_carets: Vec<u64>,
    find: Option<FindStrip>,
    hits: Arc<Mutex<Vec<Range<u64>>>>,
    hit_count: Arc<AtomicU64>,
    /// Seek bar rows of the hits: (hits counted, track height, rows).
    hit_rows: RefCell<(usize, f32, Vec<f32>)>,
    job: Option<Job>,
    /// Changed on disk: no reads of the mapping, no typing.
    locked: bool,
    /// How it changed; Save As needs a mapping that still shows the old file.
    change: Option<DiskChange>,
    /// UTF-16 text: no typing.
    read_only: bool,
    area: Rc<Cell<Bounds<Pixels>>>,
    track: Rc<Cell<Bounds<Pixels>>>,
    /// Where the caret was drawn, in the window.
    caret_box: Option<Bounds<Pixels>>,
    cell: f32,
    rows: usize,
    text_width: f32,
    gutter_width: f32,
    selecting: bool,
    seeking: bool,
    frame: Frame,
    status: RefCell<Vec<String>>,
    rendered: Instant,
    opened: Option<Instant>,
    ticks: u64,
    counting: bool,
    _ticker: Task<()>,
    _activation: Subscription,
}

impl EventEmitter<BigPageEvent> for BigPage {}

impl Focusable for BigPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BigPage {
    pub fn new(buf: Buffer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kind = buf.kind();
        let newline = match kind {
            Kind::Text {
                line_ending: tas_buffer::LineEnding::Crlf,
                ..
            } => "\r\n",
            _ => "\n",
        };
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_disk(cx);
            }
        });
        Self {
            path: buf.path().to_path_buf(),
            buf: Arc::new(RwLock::new(buf)),
            focus: cx.focus_handle(),
            encoding: encoding_chip(kind),
            newline,
            top: 0,
            dy: 0.,
            scroll_x: 0.,
            caret: 0,
            anchor: 0,
            goal: None,
            wrap: None,
            wrap_row: 0,
            marks: Vec::new(),
            undo_carets: Vec::new(),
            redo_carets: Vec::new(),
            find: None,
            hits: Arc::default(),
            hit_count: Arc::default(),
            hit_rows: RefCell::default(),
            job: None,
            locked: false,
            change: None,
            read_only: opens_read_only(kind),
            area: Rc::default(),
            track: Rc::default(),
            caret_box: None,
            cell: 8.,
            rows: 40,
            text_width: 800.,
            gutter_width: 60.,
            selecting: false,
            seeking: false,
            frame: Frame::default(),
            status: RefCell::default(),
            rendered: Instant::now(),
            opened: Some(Instant::now()),
            ticks: 0,
            counting: true,
            _ticker: ticker,
            _activation: activation,
        }
    }

    pub fn encoding(&self) -> EncodingChip {
        self.encoding
    }

    /// UTF-16 text opens read-only.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Unsaved edits; `None` while a writer holds the buffer.
    pub fn edited(&self) -> Option<bool> {
        Some(self.buf.try_read().ok()?.edited())
    }

    pub fn len(&self) -> u64 {
        self.buf.try_read().map_or(0, |b| b.len())
    }

    /// The first MB of the text, for callers that want "the text" (outline, preview).
    pub fn head_text(&self) -> String {
        if self.locked {
            return String::new();
        }
        self.buf.try_read().map_or_else(
            |_| String::new(),
            |b| String::from_utf8_lossy(&b.read(0..1 << 20)).into_owned(),
        )
    }

    /// Where the caret was last drawn, in the window.
    pub fn caret_bounds(&self) -> Option<Bounds<Pixels>> {
        self.caret_box
    }

    /// 0-based line (maybe estimated) and display column of the caret.
    pub fn caret_position(&self) -> Option<(u64, bool, u32)> {
        let b = self.buf.try_read().ok()?;
        let pos = b.line_of(self.caret);
        let line = line_at(&b, self.caret, LONG_LINE);
        let col = DisplayLine::new(&line.text).col_of((self.caret - line.start) as u32);
        Some((pos.line, pos.exact, col))
    }

    pub fn word_at_caret(&self) -> Option<String> {
        if self.locked {
            return None;
        }
        let b = self.buf.try_read().ok()?;
        let line = line_at(&b, self.caret, LONG_LINE);
        let text = String::from_utf8_lossy(&line.text);
        crate::editor::word_at(&text, (self.caret - line.start) as usize)
    }

    /// Status bar parts: position, offset, size, encoding, syntax.
    pub fn status(&self) -> Vec<String> {
        if !self.locked
            && let Some((line, exact, col)) = self.caret_position()
        {
            *self.status.borrow_mut() = vec![
                format!("Ln {} · Col {}", gutter_label(line, exact), col + 1),
                format!("@ 0x{:X}", self.caret),
                size_label(self.len()),
                self.encoding.label(),
                "Syntax: off".into(),
            ];
        }
        self.status.borrow().clone()
    }

    /// Task meters: (id, label, progress, stoppable).
    pub fn meters(&self) -> Vec<(&'static str, String, Option<f32>, bool)> {
        let mut out = Vec::new();
        if let Ok(b) = self.buf.try_read()
            && !b.lines_complete()
        {
            let (done, total) = b.lines_progress();
            let p = done as f32 / total.max(1) as f32;
            out.push((
                "big-lines",
                format!("Counting lines {:.0}%", p * 100.),
                Some(p),
                false,
            ));
        }
        if let Some(job) = &self.job {
            let done = job.done.load(Relaxed);
            let (id, what) = match job.kind {
                JobKind::Save => ("big-save", "Saving"),
                JobKind::SaveAs => ("big-save", "Saving a copy"),
                JobKind::Find => ("big-find", "Finding"),
                JobKind::Count => ("big-count", "Counting hits"),
                JobKind::Replace => ("big-replace", "Replacing"),
                JobKind::Goto => ("big-goto", "Going to line"),
            };
            let label = format!("{what} {} of {}", size_label(done), size_label(job.total));
            let p = done as f32 / job.total.max(1) as f32;
            out.push((id, label, Some(p), true));
        }
        out
    }

    fn job_kind(&self) -> Option<JobKind> {
        self.job.as_ref().map(|j| j.kind)
    }

    fn busy_writing(&self) -> bool {
        self.job_kind().is_some_and(JobKind::blocks_typing)
    }

    fn notice(&self, level: Level, text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(BigPageEvent::Notice(level, text.into()));
    }

    /// Typing waits while the file is locked, saved or replaced, and in show-all; never in UTF-16.
    fn can_type(&self, cx: &mut Context<Self>) -> bool {
        if self.read_only {
            let text = "UTF-16 text opens read-only here; ⇧⌘B shows its bytes";
            self.notice(Level::Info, text, cx);
            return false;
        }
        if self.locked {
            let text = "The file changed on disk: Reload or Save As first";
            self.notice(Level::Info, text, cx);
            return false;
        }
        if self.busy_writing() {
            let text = "Typing is paused until the task in the Status bar ends (Esc stops it)";
            self.notice(Level::Info, text, cx);
            return false;
        }
        self.wrap.is_none()
    }

    // ---- Background ----

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticks += 1;
        if self.ticks.is_multiple_of(10) {
            self.check_disk(cx);
        }
        if self.rendered.elapsed() > Duration::from_secs(1) {
            return;
        }
        let counting = self.buf.try_read().is_ok_and(|b| !b.lines_complete());
        let lines_changed = counting != self.counting || (counting && self.ticks.is_multiple_of(2));
        self.counting = counting;
        if self.job.is_some() || lines_changed {
            cx.notify();
        }
    }

    fn check_disk(&mut self, cx: &mut Context<Self>) {
        if self.locked || self.busy_writing() {
            return;
        }
        if let Some(change) = self.buf.try_read().ok().and_then(|b| b.disk_change()) {
            self.locked = true;
            self.change = Some(change);
            self.stop_job(cx);
            self.ask_changed(cx);
            cx.notify();
        }
    }

    fn ask_changed(&self, cx: &mut Context<Self>) {
        let save_as = self.change != Some(DiskChange::InPlace);
        cx.emit(BigPageEvent::ChangedOnDisk { save_as });
    }

    /// Runs `work` on the background executor as the one Job; `then` gets its result.
    fn run<T: Send + 'static>(
        &mut self,
        kind: JobKind,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Shared, &AtomicBool, &AtomicU64) -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        // A save or Replace all is never stopped by another task.
        if self.busy_writing() {
            let text = "Wait for the task in the Status bar, or stop it with Esc";
            return self.notice(Level::Info, text, cx);
        }
        self.stop_job(cx);
        let total = self.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicU64::new(0));
        let (buf, stop, progress) = (self.buf.clone(), cancel.clone(), done.clone());
        let task = cx.spawn(async move |this, cx| {
            let out = cx
                .background_executor()
                .spawn(async move { work(&buf, &stop, &progress) })
                .await;
            this.update(cx, |this, cx| {
                this.job = None;
                then(this, out, cx);
                cx.notify();
            })
            .ok();
        });
        self.job = Some(Job {
            kind,
            cancel,
            done,
            total,
            _task: task,
        });
        cx.notify();
    }

    /// Stops the Job. Its result is dropped; a save leaves the file as it was.
    pub fn stop_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Relaxed);
            if job.kind.blocks_typing() {
                self.notice(Level::Info, "Stopped; the file is unchanged", cx);
            }
            cx.notify();
        }
    }

    /// Stops a job that only reads, so that an edit can take the buffer.
    fn stop_reader(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() && !self.busy_writing() {
            self.stop_job(cx);
        }
    }

    // ---- Save ----

    /// ⌘S: writes on the background executor; the receiver gets true when the file is saved.
    pub fn save(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<bool> {
        let (send, receive) = oneshot::channel();
        if self.edited() == Some(false) {
            let _ = send.send(true);
        } else if self.locked {
            let text = "The file changed on disk: Reload or Save As";
            self.notice(Level::Info, text, cx);
            let _ = send.send(false);
        } else if self.busy_writing() || self.edited().is_none() {
            let text = "Wait for the task in the Status bar, or stop it with Esc";
            self.notice(Level::Info, text, cx);
            let _ = send.send(false);
        } else if self.buf.try_read().is_ok_and(|b| b.changed_on_disk()) {
            self.check_disk(cx);
            let _ = send.send(false);
        } else {
            self.run(
                JobKind::Save,
                cx,
                |buf, cancel, done| read(buf).write_back(cancel, |n| done.store(n, Relaxed)),
                move |this, written, cx| {
                    let ok = match written.and_then(|()| write(&this.buf).reload()) {
                        Ok(()) => {
                            this.after_reload(cx);
                            true
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => false,
                        Err(err) => {
                            let text = format!("Cannot save {}: {err}", this.path.display());
                            this.notice(Level::Error, text, cx);
                            false
                        }
                    };
                    let _ = send.send(ok);
                },
            );
        }
        receive
    }

    /// The buffer maps the file again: no edits, no history.
    fn after_reload(&mut self, cx: &mut Context<Self>) {
        self.marks.clear();
        self.undo_carets.clear();
        self.redo_carets.clear();
        lock(&self.hits).clear();
        self.hit_count.store(0, Relaxed);
        self.clamp();
        cx.emit(BigPageEvent::Edited);
        cx.notify();
    }

    /// The answer to the "changed on disk" Prompt strip: 0 Reload, 1 Save As, `None` replaced.
    pub fn answer_changed(&mut self, answer: Option<usize>, cx: &mut Context<Self>) {
        match answer {
            Some(0) => self.reload_from_disk(cx),
            Some(1) if self.change != Some(DiskChange::InPlace) => self.save_as(cx),
            // Another Prompt strip took its place: ask again at the next check.
            _ => self.locked = false,
        }
    }

    fn reload_from_disk(&mut self, cx: &mut Context<Self>) {
        self.stop_job(cx);
        match Buffer::open(&self.path) {
            Ok(buf) => {
                *write(&self.buf) = buf;
                self.locked = false;
                self.change = None;
                self.after_reload(cx);
            }
            Err(err) => {
                let text = format!("Cannot reload {}: {err}", self.path.display());
                self.notice(Level::Error, text, cx);
            }
        }
    }

    /// Writes the edited text to a new file, then shows the file on disk again.
    fn save_as(&mut self, cx: &mut Context<Self>) {
        let dir = self.path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        let picked = cx.prompt_for_new_path(&dir, name.as_deref());
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(path))) => Some(path),
                _ => None,
            };
            this.update(cx, |this, cx| match path {
                Some(path) => this.write_copy(path, cx),
                None => this.ask_changed(cx),
            })
            .ok();
        })
        .detach();
    }

    fn write_copy(&mut self, to: PathBuf, cx: &mut Context<Self>) {
        let target = to.clone();
        self.run(
            JobKind::SaveAs,
            cx,
            move |buf, cancel, done| {
                read(buf).write_to(&target, cancel, |n| done.store(n, Relaxed))
            },
            move |this, written, cx| match written {
                Ok(()) => {
                    this.notice(Level::Info, format!("Your text is in {}", to.display()), cx);
                    this.reload_from_disk(cx);
                }
                Err(err) => {
                    let text = format!("Cannot write {}: {err}", to.display());
                    this.notice(Level::Error, text, cx);
                    this.ask_changed(cx);
                }
            },
        );
    }

    // ---- Moving ----

    fn clamp(&mut self) {
        let Ok(b) = self.buf.try_read() else {
            return;
        };
        let len = b.len();
        self.caret = self.caret.min(len);
        self.anchor = self.anchor.min(len);
        self.top = line_at(&b, self.top.min(len), 0).start;
    }

    fn selection(&self) -> Range<u64> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// Scrolls so that the caret line is on screen, and the caret column too.
    fn reveal(&mut self) {
        let buf = self.buf.clone();
        let Ok(b) = buf.try_read() else {
            return;
        };
        let line = line_at(&b, self.caret, LONG_LINE);
        let full = self.rows.saturating_sub(2).max(1);
        if line.start < self.top || (line.start == self.top && self.dy > 0.) {
            self.top = line.start;
            self.dy = 0.;
        } else if !b
            .lines_at(self.top, full, 0)
            .iter()
            .any(|l| l.start == line.start)
        {
            self.top = step_lines(&b, line.start, 1 - full as i64).0;
            self.dy = 0.;
        }
        if !line.is_long() {
            let col = DisplayLine::new(&line.text).col_of((self.caret - line.start) as u32);
            let x = col as f32 * self.cell;
            let width = (self.text_width - 2. * self.cell).max(self.cell);
            if x < self.scroll_x {
                self.scroll_x = (x - 4. * self.cell).max(0.);
            } else if x > self.scroll_x + width {
                self.scroll_x = x - width + 4. * self.cell;
            }
        }
    }

    /// Puts the caret at `offset` (selecting from the anchor when `select`) and shows it.
    fn move_to(&mut self, offset: u64, select: bool, cx: &mut Context<Self>) {
        self.caret = offset.min(self.len());
        if !select {
            self.anchor = self.caret;
        }
        self.reveal();
        cx.notify();
    }

    fn motion(&mut self, motion: Motion, select: bool, cx: &mut Context<Self>) {
        if self.locked || self.wrap.is_some() {
            return;
        }
        let buf = self.buf.clone();
        let Ok(b) = buf.try_read() else {
            return;
        };
        let sel = self.selection();
        let page = self.rows.saturating_sub(2).max(1) as i64;
        let mut goal = None;
        let target = match motion {
            Motion::Left if !select && !sel.is_empty() => sel.start,
            Motion::Right if !select && !sel.is_empty() => sel.end,
            Motion::Left => prev_boundary(&b, self.caret),
            Motion::Right => next_boundary(&b, self.caret),
            Motion::Lines(n) => {
                let n = match n {
                    i64::MIN => -page,
                    i64::MAX => page,
                    n => n,
                };
                let (to, col) = vertical(&b, self.caret, n, self.goal);
                goal = Some(col);
                if n.abs() > 1 {
                    self.top = step_lines(&b, self.top, n).0;
                    self.dy = 0.;
                }
                to
            }
            Motion::LineStart => line_at(&b, self.caret, 0).start,
            Motion::LineEnd => {
                let line = line_at(&b, self.caret, LONG_LINE);
                line.start + line.text.len() as u64
            }
            Motion::DocStart => 0,
            Motion::DocEnd => b.len(),
        };
        drop(b);
        self.move_to(target, select, cx);
        self.goal = goal;
    }

    /// Jumps the view to the line that holds `offset` (Seek bar); the caret stays.
    fn seek(&mut self, offset: u64, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        if let Ok(b) = self.buf.try_read() {
            self.top = line_at(&b, offset, 0).start;
            self.dy = 0.;
            self.wrap = None;
            cx.notify();
        }
    }

    /// Caret to `offset` (then `column` display cells into its line), with the line a third
    /// down the screen.
    fn jump(&mut self, offset: u64, column: u32, cx: &mut Context<Self>) {
        let Ok(b) = self.buf.try_read() else {
            return;
        };
        let line = line_at(&b, offset.min(b.len()), LONG_LINE);
        self.caret = if column == 0 {
            offset.min(b.len())
        } else {
            line.start + DisplayLine::new(&line.text).byte_of(column) as u64
        };
        self.anchor = self.caret;
        self.goal = None;
        self.top = step_lines(&b, line.start, -((self.rows / 3) as i64)).0;
        self.dy = 0.;
        self.wrap = None;
        cx.notify();
    }

    /// Caret to the start of the 0-based `line`. Before the line index is complete it counts
    /// lines from the start in the background, with a Task meter.
    pub fn goto_line(&mut self, line: u64, cx: &mut Context<Self>) {
        self.go_to(line, 0, cx);
    }

    /// Caret to the 0-based `line` and display `column` (stops at the line end).
    pub fn go_to(&mut self, line: u64, column: u32, cx: &mut Context<Self>) {
        let Ok(b) = self.buf.try_read() else {
            return;
        };
        let known = b
            .offset_of_line(line)
            .or_else(|| b.lines_complete().then(|| b.len()));
        drop(b);
        match known {
            Some(offset) => self.jump(offset, column, cx),
            None => self.run(
                JobKind::Goto,
                cx,
                move |buf, cancel, done| scan_line_start(&read(buf), line, cancel, done),
                move |this, found, cx| {
                    if let Some(offset) = found {
                        this.jump(offset, column, cx);
                    }
                },
            ),
        }
    }

    /// Caret to byte `offset` (clamped to the text).
    pub fn goto_offset(&mut self, offset: u64, cx: &mut Context<Self>) {
        self.jump(offset, 0, cx);
    }

    // ---- Editing ----

    /// Replaces `range` with `text` as one undo step.
    fn edit(&mut self, range: Range<u64>, text: &str, cx: &mut Context<Self>) {
        if !self.can_type(cx) || (range.is_empty() && text.is_empty()) {
            return;
        }
        self.stop_reader(cx);
        write(&self.buf).replace(range.clone(), text);
        self.undo_carets.push(self.caret);
        self.redo_carets.clear();
        shift_marks(&mut self.marks, range.clone(), text.len() as u64);
        self.after_edit(range.start + text.len() as u64, cx);
    }

    fn after_edit(&mut self, caret: u64, cx: &mut Context<Self>) {
        self.caret = caret;
        self.anchor = caret;
        self.goal = None;
        self.clamp();
        self.reveal();
        cx.emit(BigPageEvent::Edited);
        if self.find.is_some() {
            self.restart_find(cx);
        } else {
            lock(&self.hits).clear();
            self.hit_count.store(0, Relaxed);
        }
        cx.notify();
    }

    fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit(self.selection(), text, cx);
    }

    fn delete(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut range = self.selection();
        if range.is_empty() {
            let Ok(b) = self.buf.try_read() else {
                return;
            };
            range = if forward {
                self.caret..next_boundary(&b, self.caret)
            } else {
                prev_boundary(&b, self.caret)..self.caret
            };
        }
        self.edit(range, "", cx);
    }

    fn undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        if !self.can_type(cx) {
            return;
        }
        self.stop_reader(cx);
        let done = {
            let mut b = write(&self.buf);
            if redo { b.redo() } else { b.undo() }
        };
        if !done {
            return;
        }
        let (from, to) = if redo {
            (&mut self.redo_carets, &mut self.undo_carets)
        } else {
            (&mut self.undo_carets, &mut self.redo_carets)
        };
        let caret = from.pop().unwrap_or(self.caret);
        to.push(self.caret);
        // Edit marks do not follow undo.
        self.marks.clear();
        self.after_edit(caret, cx);
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let range = self.selection();
        if range.is_empty() {
            return;
        }
        if range.end - range.start > CLIP_CAP {
            let text = format!("Copy takes at most {}", size_label(CLIP_CAP));
            return self.notice(Level::Info, text, cx);
        }
        let Ok(b) = self.buf.try_read() else {
            return;
        };
        let text = String::from_utf8_lossy(&b.read(range.clone())).into_owned();
        drop(b);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if cut {
            self.edit(range, "", cx);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.type_text(&text, cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let m = keys.modifiers;
        if !self.focus.is_focused(window) || m.platform || m.control || m.function {
            return;
        }
        let Some(text) = keys.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(|c| c.is_control() && c != '\t') {
            return;
        }
        cx.stop_propagation();
        self.type_text(text, cx);
    }

    /// ⌥⏎: the caret line wrapped and read-only, or back.
    fn show_all(&mut self, cx: &mut Context<Self>) {
        if self.wrap.take().is_none()
            && let Ok(b) = self.buf.try_read()
        {
            let line = line_at(&b, self.caret, 0);
            self.wrap = Some((line.start, line.len));
            self.wrap_row = 0;
            self.dy = 0.;
        }
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked {
            return cx.propagate();
        }
        if self.wrap.is_some() {
            self.wrap = None;
        } else if self.job.is_some() {
            self.stop_job(cx);
        } else if self.find.take().is_some() {
            self.focus.focus(window, cx);
        } else {
            return cx.propagate();
        }
        cx.notify();
    }

    // ---- Find strip ----

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
            let replace = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with"));
            let on_query = cx.subscribe_in(&query, window, |this, _, event, _, cx| match event {
                InputEvent::Change => this.restart_find(cx),
                InputEvent::PressEnter { .. } => this.next_hit(cx),
                _ => {}
            });
            let on_replace = cx.subscribe_in(&replace, window, |this, _, event, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.count_for_replace(cx);
                }
            });
            self.find = Some(FindStrip {
                query,
                replace,
                regex: false,
                case: false,
                error: None,
                finished: false,
                confirm: None,
                _subscriptions: [on_query, on_replace],
            });
        }
        if let Some(find) = &self.find {
            find.query.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// The regex (`true`) or case toggle; the keys stay in the Find field.
    fn toggle_find(&mut self, regex: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = &mut self.find {
            if regex {
                f.regex = !f.regex;
            } else {
                f.case = !f.case;
            }
            f.query.update(cx, |s, cx| s.focus(window, cx));
        }
        self.restart_find(cx);
    }

    fn query(&mut self, cx: &mut Context<Self>) -> Option<Query> {
        let find = self.find.as_mut()?;
        let pattern = find.query.read(cx).value().to_string();
        find.error = None;
        if pattern.is_empty() {
            return None;
        }
        match Query::new(&pattern, find.regex, find.case) {
            Ok(q) => Some(q),
            Err(err) => {
                let msg = err.to_string();
                find.error = Some(msg.lines().last().unwrap_or("bad regex").to_owned());
                None
            }
        }
    }

    /// Searches from the start again, streaming hits.
    fn restart_find(&mut self, cx: &mut Context<Self>) {
        self.stop_reader(cx);
        // New lists: a stopped search that is still in its step pushes into its own.
        self.hits = Arc::default();
        self.hit_count = Arc::default();
        *self.hit_rows.borrow_mut() = Default::default();
        if let Some(find) = &mut self.find {
            find.finished = false;
            find.confirm = None;
        }
        let Some(query) = self.query(cx) else {
            return cx.notify();
        };
        if self.busy_writing() {
            return;
        }
        let (hits, count) = (self.hits.clone(), self.hit_count.clone());
        self.run(
            JobKind::Find,
            cx,
            move |buf, cancel, done| {
                read(buf).find(
                    &query,
                    0,
                    cancel,
                    |p| done.store(p, Relaxed),
                    |r| collect_hit(&hits, &count, cancel, r),
                )
            },
            |this, finished, _| {
                if let Some(find) = &mut this.find {
                    find.finished = finished;
                }
            },
        );
    }

    /// Enter: selects the first hit after the caret; after the last one, the first.
    fn next_hit(&mut self, cx: &mut Context<Self>) {
        let after = self.selection().end;
        let hit = {
            let hits = lock(&self.hits);
            let i = hits.partition_point(|h| h.start < after);
            let wrap = self.find.as_ref().is_some_and(|f| f.finished);
            hits.get(i).or(hits.first().filter(|_| wrap)).cloned()
        };
        match hit {
            Some(hit) => {
                self.jump(hit.end, 0, cx);
                self.anchor = hit.start;
            }
            None => self.notice(Level::Info, "No hit after the caret yet", cx),
        }
    }

    fn count_for_replace(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.query(cx) else {
            return;
        };
        self.run(
            JobKind::Count,
            cx,
            move |buf, cancel, done| {
                read(buf).count_matches(&query, cancel, |p| done.store(p, Relaxed))
            },
            |this, counted, cx| match counted {
                Some(n) if n > MAX_REPLACE => this.notice(Level::Info, too_many(n), cx),
                Some(n) => {
                    if let Some(find) = &mut this.find {
                        find.confirm = Some(n);
                    }
                }
                None => {}
            },
        );
    }

    fn replace_all(&mut self, cx: &mut Context<Self>) {
        if !self.can_type(cx) {
            return;
        }
        let Some(query) = self.query(cx) else {
            return;
        };
        let Some(find) = &mut self.find else {
            return;
        };
        find.confirm = None;
        let replacement = find.replace.read(cx).value().to_string();
        let caret = self.caret;
        self.run(
            JobKind::Replace,
            cx,
            move |buf, cancel, done| {
                write(buf).replace_all(&query, &replacement, cancel, |p| done.store(p, Relaxed))
            },
            move |this, replaced, cx| match replaced {
                Replaced::Done(n) => {
                    if n > 0 {
                        this.undo_carets.push(caret);
                        this.redo_carets.clear();
                        this.marks.clear();
                        this.after_edit(caret, cx);
                    }
                    let text = format!("Replaced {} hits (one ⌘Z step)", group_digits(n));
                    this.notice(Level::Info, text, cx);
                }
                Replaced::TooMany => {
                    let text = format!(
                        "Too many matches (over {}); narrow the search",
                        group_digits(MAX_REPLACE)
                    );
                    this.notice(Level::Info, text, cx);
                }
                Replaced::Canceled => {}
            },
        );
    }

    // ---- Rendering ----

    /// The rows on screen, read from the buffer; the last frame while the buffer is busy or locked.
    fn build_frame(&mut self) {
        if self.locked {
            return;
        }
        let Ok(b) = self.buf.try_read() else {
            return;
        };
        if let Some((start, len)) = self.wrap {
            let width = ((self.text_width / self.cell) as u64).max(16);
            let rows = len.div_ceil(width).max(1);
            self.wrap_row = self.wrap_row.min(rows - 1);
            let label = |r: u64| format!("+{}", group_digits(r * width));
            self.frame = Frame {
                gutter_chars: label(rows - 1).len(),
                rows: (self.wrap_row..rows.min(self.wrap_row + self.rows as u64))
                    .map(|r| {
                        let from = start + r * width;
                        let to = (from + width).min(start + len);
                        Row {
                            start: from,
                            len: to - from,
                            text: b.read(from..to).into_owned(),
                            label: label(r),
                            marked: false,
                        }
                    })
                    .collect(),
                hits: Vec::new(),
            };
            return;
        }
        let lines = b.lines_at(self.top, self.rows, LONG_LINE);
        let first = b.line_of(self.top);
        let count = b.line_count();
        let end = lines.last().map_or(self.top, |l| l.start + l.len) + 1;
        let hits = visible_hits(&lock(&self.hits), self.top..end);
        let marks = &self.marks;
        self.frame = Frame {
            gutter_chars: gutter_label(count.line.saturating_sub(1), count.exact).len(),
            rows: lines
                .into_iter()
                .zip(first.line..)
                .map(|(mut l, n)| {
                    cut_to_char(&mut l);
                    (l, n)
                })
                .map(|(l, n)| Row {
                    label: gutter_label(n, first.exact),
                    marked: marks
                        .iter()
                        .any(|m| m.start <= l.start + l.len && m.end >= l.start),
                    start: l.start,
                    len: l.len,
                    text: l.text,
                })
                .collect(),
            hits,
        };
    }

    /// The x of the caret in its row's text area when the caret is in `row`.
    fn caret_x(&self, row: &Row, line: &DisplayLine) -> Option<f32> {
        let text_end = row.start + row.text.len() as u64;
        if self.wrap.is_some() || self.caret < row.start || self.caret > text_end {
            return None;
        }
        let col = line.col_of((self.caret - row.start) as u32);
        let scroll = if row.len > LONG_LINE {
            0.
        } else {
            self.scroll_x
        };
        Some(col as f32 * self.cell - scroll)
    }

    fn row_element(&self, i: usize, row: &Row, focused: bool, cx: &Context<Self>) -> AnyElement {
        let lh = theme::PAGE_LINE_HEIGHT;
        let cw = self.cell;
        let line = DisplayLine::new(&row.text);
        let long = row.len > LONG_LINE;
        let visible = (self.text_width / cw).ceil() as u32 + 1;
        // A long line shows from its start, as many cells as leave room for the fold label.
        let (from, to, shift) = if long {
            (0, visible.saturating_sub(44).max(16), 0.)
        } else {
            let from = (self.scroll_x / cw).floor() as u32;
            (from, from + visible, from as f32 * cw - self.scroll_x)
        };
        let (text, offsets) = line.slice(from, to);
        let shown = offsets.len() as u32 - 1;
        let text_end = row.start + row.text.len() as u64;
        // Absolute byte range to a string range of the slice.
        let to_slice = |r: &Range<u64>| -> Option<Range<usize>> {
            if r.end < row.start || r.start > text_end || self.wrap.is_some() {
                return None;
            }
            let a = line.col_of((r.start.max(row.start) - row.start) as u32);
            let b = line.col_of((r.end.min(text_end) - row.start) as u32);
            let a = a.clamp(from, from + shown) - from;
            let b = b.clamp(from, from + shown) - from;
            (a < b).then(|| offsets[a as usize]..offsets[b as usize])
        };
        let hit = HighlightStyle {
            background_color: Some(cx.theme().selection),
            ..Default::default()
        };
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = self
            .frame
            .hits
            .iter()
            .filter_map(|h| Some((to_slice(h)?, hit)))
            .collect();
        let sel = self.selection();
        if let Some(r) = to_slice(&sel).filter(|_| !sel.is_empty()) {
            highlights.retain(|(h, _)| h.end <= r.start || h.start >= r.end);
            highlights.push((
                r,
                HighlightStyle {
                    background_color: Some(cx.theme().primary.opacity(0.35)),
                    ..Default::default()
                },
            ));
            highlights.sort_by_key(|(r, _)| r.start);
        }
        let caret = self.caret_x(row, &line).filter(|_| focused).map(|x| {
            div()
                .absolute()
                .top(px(3.))
                .left(px(x))
                .w(px(2.))
                .h(px(lh - 6.))
                .bg(cx.theme().caret)
        });
        let rest = row.len - line.byte_of(from + shown) as u64;
        let fold = (long && rest > 0).then(|| {
            div()
                .absolute()
                .left(px((shown + 1) as f32 * cw))
                .text_color(theme::faint(cx))
                .child(format!("+ {} on this line · ⌥⏎ show all", size_label(rest)))
        });
        h_flex()
            .absolute()
            .top(px(i as f32 * lh - self.dy))
            .left_0()
            .right_0()
            .h(px(lh))
            .child(
                h_flex()
                    .flex_none()
                    .w(px(self.gutter_width))
                    .h_full()
                    .justify_end()
                    .pr(px(GUTTER_PAD))
                    .text_color(theme::faint(cx))
                    .when(row.marked, |this| {
                        this.border_l_2().border_color(cx.theme().primary)
                    })
                    .child(row.label.clone()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .absolute()
                            .left(px(shift))
                            .child(StyledText::new(text).with_highlights(highlights)),
                    )
                    .children(fold)
                    .children(caret),
            )
            .into_any_element()
    }

    fn seek_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.len();
        let track = self.track.clone();
        let height = self.track.get().size.height.as_f32();
        let accent = cx.theme().primary;
        let at = self.wrap.map_or(self.top, |w| w.0);
        let marks = self.hit_marks(height, total);
        let edits: Vec<f32> = self
            .marks
            .iter()
            .map(|m| seek_y(m.start, height, total))
            .collect();
        let thumb = seek_y(at, height, total);
        let tick = |y: f32, left: bool, w: f32| {
            div()
                .absolute()
                .top(px(y))
                .when(left, |this| this.left(px(2.)))
                .when(!left, |this| this.right(px(2.)))
                .w(px(w))
                .h(px(2.))
                .bg(accent)
        };
        div()
            .id("seek-bar")
            .relative()
            .flex_none()
            .w(px(SEEK_WIDTH))
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().title_bar)
            .text_size(px(10.))
            .text_color(theme::faint(cx))
            .child(div().absolute().top(px(3.)).left(px(6.)).child("0 B"))
            .child(
                div()
                    .absolute()
                    .bottom(px(3.))
                    .left(px(6.))
                    .child(size_label(total)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(SEEK_LABEL))
                    .bottom(px(SEEK_LABEL))
                    .left_0()
                    .right_0()
                    .child(
                        canvas(move |b, _, _| track.set(b), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .children(marks.into_iter().map(|y| tick(y, false, 8.)))
                    .children(edits.into_iter().map(|y| tick(y, true, 3.)))
                    .child(
                        div()
                            .absolute()
                            .top(px(thumb - 1.))
                            .left_0()
                            .right_0()
                            .h(px(3.))
                            .bg(cx.theme().foreground.opacity(0.6)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px((thumb - 14.).max(0.)))
                            .right(px(12.))
                            .text_color(cx.theme().foreground)
                            .child(size_label(at)),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.seeking = true;
                    this.seek_at(event.position.y.as_f32(), cx);
                }),
            )
            .into_any_element()
    }

    fn seek_at(&mut self, y: f32, cx: &mut Context<Self>) {
        let track = self.track.get();
        let offset = seek_byte(
            y - track.origin.y.as_f32(),
            track.size.height.as_f32(),
            self.len(),
        );
        self.seek(offset, cx);
    }

    /// Seek bar heights of the stored hits, one per pixel row; cached by count and height.
    fn hit_marks(&self, height: f32, total: u64) -> Vec<f32> {
        let mut cache = self.hit_rows.borrow_mut();
        let hits = lock(&self.hits);
        if cache.0 != hits.len() || cache.1 != height {
            let mut rows: Vec<f32> = hits
                .iter()
                .map(|h| seek_y(h.start, height, total).floor())
                .collect();
            rows.dedup();
            *cache = (hits.len(), height, rows);
        }
        cache.2.clone()
    }

    fn find_strip(&self, find: &FindStrip, cx: &mut Context<Self>) -> AnyElement {
        let running = self.job.as_ref().filter(|j| j.kind == JobKind::Find);
        let n = self.hit_count.load(Relaxed);
        let hits = match (n, running.is_some()) {
            (1, false) => "1 hit".to_owned(),
            (n, false) => format!("{} hits", group_digits(n)),
            (n, true) => format!("{} hits so far", group_digits(n)),
        };
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id).ghost().xsmall().label(label).selected(on)
        };
        let muted = cx.theme().muted_foreground;
        h_flex()
            .flex_none()
            .px_3()
            .py_1p5()
            .gap_2()
            .bg(cx.theme().popover)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(12.))
            .child(div().w(px(240.)).child(Input::new(&find.query).small()))
            .child(
                toggle("find-regex", ".*", find.regex).on_click(
                    cx.listener(|this, _, window, cx| this.toggle_find(true, window, cx)),
                ),
            )
            .child(
                toggle("find-case", "Aa", find.case).on_click(
                    cx.listener(|this, _, window, cx| this.toggle_find(false, window, cx)),
                ),
            )
            .child(match &find.error {
                Some(err) => div().text_color(cx.theme().danger).child(err.clone()),
                None => div().text_color(muted).child(hits),
            })
            .children(running.map(|job| {
                let done = job.done.load(Relaxed);
                let bar = div()
                    .h_full()
                    .rounded_full()
                    .bg(cx.theme().primary)
                    .w(relative(done as f32 / job.total.max(1) as f32));
                h_flex()
                    .gap_1p5()
                    .text_color(muted)
                    .child(
                        div()
                            .w(px(90.))
                            .h(px(3.))
                            .rounded_full()
                            .bg(cx.theme().secondary)
                            .child(bar),
                    )
                    .child(format!("{} of {}", size_label(done), size_label(job.total)))
                    .child(
                        Button::new("find-stop")
                            .ghost()
                            .xsmall()
                            .label("Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.stop_job(cx))),
                    )
            }))
            .child(div().flex_1())
            .child(div().w(px(180.)).child(Input::new(&find.replace).small()))
            .child(match find.confirm {
                Some(n) => h_flex()
                    .gap_1()
                    .child(format!("Replace {} hits?", group_digits(n)))
                    .child(
                        Button::new("replace-run")
                            .primary()
                            .xsmall()
                            .label("Replace")
                            .on_click(cx.listener(|this, _, _, cx| this.replace_all(cx))),
                    )
                    .child(
                        Button::new("replace-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(f) = &mut this.find {
                                    f.confirm = None;
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
                None => Button::new("replace-all")
                    .ghost()
                    .xsmall()
                    .label("Replace all…")
                    .on_click(cx.listener(|this, _, _, cx| this.count_for_replace(cx)))
                    .into_any_element(),
            })
            .child(
                Button::new("find-close")
                    .ghost()
                    .xsmall()
                    .label("×")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.find = None;
                        this.stop_reader(cx);
                        this.focus.focus(window, cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
        if let Some(offset) = self.offset_at(x, y) {
            self.selecting = true;
            self.goal = None;
            self.caret = offset;
            if !event.modifiers.shift {
                self.anchor = offset;
            }
            cx.notify();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            self.seeking = false;
            return;
        }
        let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
        if self.seeking {
            self.seek_at(y, cx);
        } else if self.selecting
            && let Some(offset) = self.offset_at(x, y)
        {
            self.caret = offset;
            cx.notify();
        }
    }

    /// The caret offset at a window position over the lines.
    fn offset_at(&self, x: f32, y: f32) -> Option<u64> {
        if self.wrap.is_some() || self.locked {
            return None;
        }
        let area = self.area.get();
        let (x, y) = (x - area.origin.x.as_f32(), y - area.origin.y.as_f32());
        let ix = ((y + self.dy) / theme::PAGE_LINE_HEIGHT).floor().max(0.) as usize;
        let row = self.frame.rows.get(ix).or(self.frame.rows.last())?;
        let scroll = if row.len > LONG_LINE {
            0.
        } else {
            self.scroll_x
        };
        let col = ((x - self.gutter_width + scroll) / self.cell)
            .round()
            .max(0.) as u32;
        Some(row.start + DisplayLine::new(&row.text).byte_of(col) as u64)
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let lh = theme::PAGE_LINE_HEIGHT;
        let delta = event.delta.pixel_delta(px(lh));
        let (dx, dy) = (delta.x.as_f32(), delta.y.as_f32());
        if self.locked {
            return;
        }
        if let Some((_, len)) = self.wrap {
            let width = ((self.text_width / self.cell) as u64).max(16);
            let total = self.dy - dy;
            let n = (total / lh).floor();
            let row = self.wrap_row as i64 + n as i64;
            let last = len.div_ceil(width).max(1) as i64 - 1;
            self.wrap_row = row.clamp(0, last) as u64;
            self.dy = if (0..=last).contains(&row) {
                total - n * lh
            } else {
                0.
            };
        } else if let Ok(b) = self.buf.try_read() {
            (self.top, self.dy) = scroll(&b, self.top, self.dy, -dy, lh);
            self.scroll_x = (self.scroll_x - dx).clamp(0., LONG_LINE as f32 * self.cell);
        }
        cx.notify();
    }
}

#[derive(Clone, Copy)]
enum Motion {
    Left,
    Right,
    /// Lines down (negative up); `i64::MIN` / `i64::MAX` are a page up / down.
    Lines(i64),
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

impl Render for BigPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered = Instant::now();
        let family = cx.theme().mono_font_family.clone();
        let text = window.text_system();
        let id = text.resolve_font(&font(family.clone()));
        if let Ok(width) = text.ch_advance(id, px(FONT_SIZE)) {
            self.cell = width.as_f32();
        }
        let lh = theme::PAGE_LINE_HEIGHT;
        let bounds = self.area.get();
        let height = Some(bounds.size.height.as_f32())
            .filter(|h| *h > 0.)
            .unwrap_or(900.);
        let width = Some(bounds.size.width.as_f32())
            .filter(|w| *w > 0.)
            .unwrap_or(1000.);
        self.rows = (height / lh).ceil() as usize + 1;
        self.build_frame();
        self.gutter_width = (self.frame.gutter_chars.max(2) as f32) * self.cell + 2. * GUTTER_PAD;
        self.text_width = (width - self.gutter_width).max(self.cell);
        if let Some(opened) = self.opened.take()
            && cfg!(debug_assertions)
        {
            let frame = self.rendered.elapsed();
            eprintln!(
                "big page: first frame {:?} after open (frame {frame:?})",
                opened.elapsed()
            );
        }
        self.caret_box = self.frame.rows.iter().enumerate().find_map(|(i, row)| {
            let x = self.caret_x(row, &DisplayLine::new(&row.text))?;
            let origin =
                bounds.origin + point(px(self.gutter_width + x), px(i as f32 * lh - self.dy));
            Some(Bounds::new(origin, size(px(2.), px(lh))))
        });

        let focused = self.focus.is_focused(window);
        let rows: Vec<_> = self
            .frame
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| self.row_element(i, row, focused, cx))
            .collect();
        let find = self.find.as_ref().map(|f| self.find_strip(f, cx));
        let wrap_header = self.wrap.map(|(start, len)| {
            let line = self.buf.try_read().map(|b| b.line_of(start)).ok();
            let line = line.map_or_else(String::new, |l| {
                format!("Line {} · ", gutter_label(l.line, l.exact))
            });
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .bg(cx.theme().popover)
                .border_b_1()
                .border_color(cx.theme().border)
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "{line}{} shown wrapped, read-only · ⌥⏎ or Esc to go back",
                    size_label(len)
                ))
        });
        let area = self.area.clone();
        let seek = self.seek_bar(cx);

        div()
            .id("big-page")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .on_action(
                cx.listener(|this, _: &MoveLeft, _, cx| this.motion(Motion::Left, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveRight, _, cx| this.motion(Motion::Right, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveUp, _, cx| this.motion(Motion::Lines(-1), false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveDown, _, cx| this.motion(Motion::Lines(1), false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectLeft, _, cx| this.motion(Motion::Left, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectRight, _, cx| this.motion(Motion::Right, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectUp, _, cx| this.motion(Motion::Lines(-1), true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectDown, _, cx| this.motion(Motion::Lines(1), true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LineStart, _, cx| this.motion(Motion::LineStart, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LineEnd, _, cx| this.motion(Motion::LineEnd, false, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectLineStart, _, cx| {
                this.motion(Motion::LineStart, true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectLineEnd, _, cx| {
                    this.motion(Motion::LineEnd, true, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.motion(Motion::Lines(i64::MIN), false, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.motion(Motion::Lines(i64::MAX), false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| {
                this.motion(Motion::Lines(i64::MIN), true, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, _, cx| {
                this.motion(Motion::Lines(i64::MAX), true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &DocStart, _, cx| this.motion(Motion::DocStart, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &DocEnd, _, cx| this.motion(Motion::DocEnd, false, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectDocStart, _, cx| {
                this.motion(Motion::DocStart, true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectDocEnd, _, cx| this.motion(Motion::DocEnd, true, cx)),
            )
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.delete(false, cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete(true, cx)))
            .on_action(cx.listener(|this, _: &Newline, _, cx| this.type_text(this.newline, cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.copy(true, cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.undo(false, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.undo(true, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.anchor = 0;
                this.caret = this.len();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &ShowAll, _, cx| this.show_all(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.dismiss(window, cx)))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.selecting = false;
                    this.seeking = false;
                }),
            )
            .children(find)
            .children(wrap_header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("big-lines")
                            .relative()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .cursor_text()
                            .font_family(family)
                            .text_size(px(FONT_SIZE))
                            .line_height(px(lh))
                            .text_color(cx.theme().foreground)
                            .child(
                                canvas(move |b, _, _| area.set(b), |_, _, _, _| {})
                                    .absolute()
                                    .size_full(),
                            )
                            .children(rows)
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                            .on_scroll(
                                cx.listener(|this, e: &ScrollEvent, _, cx| {
                                    this.scroll_wheel(e, cx)
                                }),
                            ),
                    )
                    .child(seek),
            )
    }
}

// ---- The Stack and the Status bar ----

impl TasApp {
    /// The big-file Page of `path`, if it shows in one.
    pub fn big_page(&self, path: &str) -> Option<Entity<BigPage>> {
        match &self.entries.get(self.entry_index(path)?)?.page {
            PageContent::Big(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Opens `path` in the big-file Page when it needs one, else calls `text`.
    pub fn open_big_or(
        &mut self,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
        text: impl FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(file) = self.root().map(|root| root.join(&path)) else {
            return text(self, path, window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let big = cx
                .background_executor()
                .spawn(async move { open_if_big(&file) })
                .await;
            this.update_in(cx, |this, window, cx| match big {
                Some(buf) if this.entry_index(&path).is_none() => {
                    this.add_big(path, buf, line, window, cx)
                }
                _ => text(this, path, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Adds `buf` to the Stack in a big-file Page and shows it.
    pub fn add_big(
        &mut self,
        path: String,
        buf: Buffer,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = self.big_entry(path, buf, window, cx);
        let view = self.big_view(&entry);
        self.entries.push(entry);
        self.activate(self.entries.len() - 1, window, cx);
        if let (Some(line), Some(view)) = (line, view) {
            view.update(cx, |view, cx| view.goto_line(line.into(), cx));
        }
    }

    /// A Stack entry for `path` in a big-file Page on `buf`.
    pub fn big_entry(
        &mut self,
        path: String,
        buf: Buffer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> StackEntry {
        let view = cx.new(|cx| BigPage::new(buf, window, cx));
        let watched = path.clone();
        let subscription = cx.subscribe_in(&view, window, move |this, view, event, window, cx| {
            this.on_big_event(&watched, view, event, window, cx)
        });
        let (encoding, read_only) = (view.read(cx).encoding(), view.read(cx).read_only());
        let mut entry = StackEntry::big(path, view, encoding, subscription);
        entry.read_only = read_only;
        entry
    }

    fn big_view(&self, entry: &StackEntry) -> Option<Entity<BigPage>> {
        match &entry.page {
            PageContent::Big(view) => Some(view.clone()),
            _ => None,
        }
    }

    fn on_big_event(
        &mut self,
        path: &str,
        view: &Entity<BigPage>,
        event: &BigPageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BigPageEvent::Edited => {
                if let Some(ix) = self.entry_index(path) {
                    let entry = &mut self.entries[ix];
                    entry.version += 1;
                    entry.dirty = view.read(cx).edited().unwrap_or(entry.dirty);
                }
                cx.notify();
            }
            BigPageEvent::Notice(level, text) => self.notify(*level, text.clone(), cx),
            BigPageEvent::ChangedOnDisk { save_as } => {
                let (detail, buttons): (&str, &'static [&'static str]) = if *save_as {
                    let detail = "Reload it, or first save your version to another file.";
                    (detail, &["Reload", "Save As…"])
                } else {
                    let detail = "Another program wrote into it, so your version cannot be \
                                  saved: reload it.";
                    (detail, &["Reload"])
                };
                let answer = self.ask(
                    format!("{path} changed on disk"),
                    detail.into(),
                    buttons,
                    Some(path.to_owned()),
                    true,
                    cx,
                );
                let view = view.clone();
                cx.spawn_in(window, async move |_, cx| {
                    let answer = answer.await.ok();
                    view.update(cx, |view, cx| view.answer_changed(answer, cx));
                })
                .detach();
            }
        }
    }

    /// Saves a big-file Page; true when the file is written.
    pub fn save_big(&mut self, view: Entity<BigPage>, cx: &mut Context<Self>) -> Task<bool> {
        let saved = view.update(cx, |view, cx| view.save(cx));
        cx.spawn(async move |_, _| saved.await.unwrap_or(false))
    }

    /// Status bar parts of a big-file Page.
    pub fn big_status(&self, cx: &App) -> Option<Vec<String>> {
        let PageContent::Big(view) = &self.active_entry()?.page else {
            return None;
        };
        Some(view.read(cx).status())
    }

    /// Task meters of the current big-file Page.
    pub fn big_meters(&self, cx: &App) -> Vec<TaskMeter> {
        let Some(PageContent::Big(view)) = self.active_entry().map(|e| &e.page) else {
            return Vec::new();
        };
        view.read(cx)
            .meters()
            .into_iter()
            .map(|(id, label, progress, stoppable)| TaskMeter {
                id,
                label,
                progress,
                cancel: stoppable.then(|| {
                    let view = view.clone();
                    Rc::new(
                        move |_: &mut TasApp, _: &mut Window, cx: &mut Context<TasApp>| {
                            view.update(cx, |view, cx| view.stop_job(cx))
                        },
                    ) as Cancel
                }),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> (tempfile::TempDir, Buffer) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.txt");
        std::fs::write(&path, text).unwrap();
        let b = Buffer::open(&path).unwrap();
        (dir, b)
    }

    #[test]
    fn digits_and_gutter_labels() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1000), "1,000");
        assert_eq!(group_digits(412_330_116), "412,330,116");
        assert_eq!(gutter_label(0, true), "1");
        assert_eq!(gutter_label(412_330_115, false), "~412,330,116");
    }

    #[test]
    fn seek_bar_maps_bytes_and_pixels() {
        let total = 100 << 30;
        assert_eq!(seek_byte(0., 500., total), 0);
        assert_eq!(seek_byte(500., 500., total), total);
        assert_eq!(seek_byte(250., 500., total), total / 2);
        assert_eq!(seek_byte(-5., 500., total), 0);
        assert_eq!(seek_byte(900., 500., total), total);
        assert_eq!(seek_byte(10., 0., total), 0);
        assert_eq!(seek_y(total / 4, 400., total), 100.);
        assert_eq!(seek_y(5, 400., 0), 0.);
        for y in [0., 1., 123., 399.] {
            let back = seek_y(seek_byte(y, 400., total), 400., total);
            assert!((back - y).abs() < 0.01, "{y} -> {back}");
        }
    }

    #[test]
    fn display_line_maps_bytes_and_cells() {
        let line = DisplayLine::new("a\tbé\u{1}x".as_bytes());
        // a | 3 spaces | b | é (2 bytes) | · | x
        assert_eq!(line.cells.len(), 8);
        assert_eq!(line.col_of(0), 0);
        assert_eq!(line.col_of(1), 1);
        assert_eq!(line.col_of(2), 4);
        assert_eq!(line.col_of(3), 5);
        assert_eq!(line.col_of(4), 5, "inside é");
        assert_eq!(line.col_of(5), 6);
        assert_eq!(line.col_of(7), 8, "end");
        assert_eq!(line.byte_of(0), 0);
        assert_eq!(line.byte_of(2), 1, "inside the tab");
        assert_eq!(line.byte_of(5), 3);
        assert_eq!(line.byte_of(99), 7);
        let (text, offsets) = line.slice(4, 7);
        assert_eq!(text, "bé·");
        assert_eq!(offsets, vec![0, 1, 3, 5]);
        let bad = DisplayLine::new(b"a\xFFb");
        assert_eq!(bad.slice(0, 9).0, "a\u{FFFD}b");
        assert_eq!(bad.byte_of(2), 2);
    }

    #[test]
    fn big_page_rules() {
        assert!(!needs_big_page(b"short\nlines\n"));
        assert!(needs_big_page(&vec![b'x'; LONG_LINE as usize + 1]));
        assert!(needs_big_page(&vec![b'\n'; HUGE_LINES + 1]));
        assert!(!needs_big_page(&vec![b'\n'; HUGE_LINES - 2]));
    }

    #[test]
    fn marks_follow_edits() {
        let mut marks = vec![10..12, 50..50];
        shift_marks(&mut marks, 20..30, 4);
        assert_eq!(marks, vec![10..12, 44..44, 20..24]);
        shift_marks(&mut marks, 0..11, 0);
        assert_eq!(marks, vec![0..1, 33..33, 9..13, 0..0]);
    }

    #[test]
    fn caret_moves_over_characters_and_lines() {
        // "ab" 0..2, \r\n, "é\tx" 4..8, \n, "longer line" 9..20, \n, "" 21, \n, "end" 22..25.
        let (_dir, b) = buffer("ab\r\né\tx\nlonger line\n\nend");
        assert_eq!(next_boundary(&b, 0), 1);
        assert_eq!(next_boundary(&b, 2), 4, "\\r\\n is one stop");
        assert_eq!(prev_boundary(&b, 4), 2);
        assert_eq!(next_boundary(&b, 4), 6, "é is two bytes");
        assert_eq!(prev_boundary(&b, 6), 4);
        assert_eq!(prev_boundary(&b, 0), 0);
        assert_eq!(next_boundary(&b, b.len()), b.len());
        // Down from col 1 of "ab": after "é".
        assert_eq!(vertical(&b, 1, 1, None), (6, 1));
        // Col 2 is inside the tab (cells 1..4): the caret goes before the tab.
        assert_eq!(vertical(&b, 2, 1, None), (6, 2));
        // From "longer line" col 10 up to "é\tx" (6 cells): its end.
        assert_eq!(vertical(&b, 19, -1, None), (8, 10));
        // Through the blank line with the goal kept.
        let (blank, goal) = vertical(&b, 12, 1, None);
        assert_eq!((blank, goal), (21, 3));
        assert_eq!(vertical(&b, blank, 1, Some(goal)).0, 25, "end has 3 cells");
        assert_eq!(vertical(&b, 1, -1, None).0, 0, "up from the first line");
        assert_eq!(
            vertical(&b, 23, 1, None).0,
            b.len(),
            "down from the last line"
        );
    }

    #[test]
    fn scrolling_steps_lines_and_stops_at_the_ends() {
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let (_dir, b) = buffer(&text);
        let start = |n: usize| {
            text.lines()
                .take(n)
                .map(|l| l.len() as u64 + 1)
                .sum::<u64>()
        };
        assert_eq!(step_lines(&b, 0, 3), (start(3), 3));
        assert_eq!(step_lines(&b, start(3), -2), (start(1), -2));
        assert_eq!(step_lines(&b, start(1), -5), (0, -1));
        assert_eq!(step_lines(&b, start(98), 5).1, 2);
        // 2.5 lines down: line 2, half of it hidden.
        let (top, dy) = scroll(&b, 0, 0., 55., 22.);
        assert_eq!((top, dy), (start(2), 11.));
        let (top, dy) = scroll(&b, top, dy, -22., 22.);
        assert_eq!((top, dy), (start(1), 11.));
        assert_eq!(scroll(&b, top, dy, -1000., 22.), (0, 0.));
        let (top, dy) = scroll(&b, 0, 0., 1e6, 22.);
        assert_eq!((top, dy), (start(100), 0.), "the last (empty) line on top");
    }

    #[test]
    fn goto_scan_counts_lines_without_the_index() {
        let text: String = (0..1000).map(|i| format!("{i}\n")).collect();
        let (_dir, b) = buffer(&text);
        let (cancel, done) = (AtomicBool::new(false), AtomicU64::new(0));
        let start_of = |n: u64| scan_line_start(&b, n, &cancel, &done);
        assert_eq!(start_of(0), Some(0));
        assert_eq!(start_of(1), Some(2));
        assert_eq!(start_of(10), Some(20));
        assert_eq!(start_of(500), Some(text.find("500\n").unwrap() as u64));
        assert_eq!(start_of(5000), Some(b.len()));
        cancel.store(true, Relaxed);
        assert_eq!(start_of(10), None);
    }

    #[test]
    fn caret_past_the_end_steps_back_without_a_panic() {
        let (_dir, b) = buffer("abé");
        assert_eq!(
            prev_boundary(&b, b.len() + 10),
            2,
            "clamped to the end, then before é"
        );
        assert_eq!(prev_boundary(&b, b.len() + 1), 2);
    }

    #[test]
    fn long_lines_are_cut_on_a_character_boundary() {
        // é (2 bytes) straddles the cap: the text stops before it.
        let mut text = "a".repeat(LONG_LINE as usize - 1);
        text.push('é');
        text.push_str(&"b".repeat(50));
        let (_dir, b) = buffer(&text);
        let line = line_at(&b, 0, LONG_LINE);
        assert_eq!(line.text.len() as u64, LONG_LINE - 1);
        assert_eq!(line.len, text.len() as u64);
        // A whole character at the cap stays, and a short line is never cut.
        let (_dir, b) = buffer(&"a".repeat(LONG_LINE as usize + 5));
        assert_eq!(line_at(&b, 0, LONG_LINE).text.len() as u64, LONG_LINE);
        let (_dir, b) = buffer("aé");
        assert_eq!(line_at(&b, 0, LONG_LINE).text, "aé".as_bytes());
        // A 4-byte character cut after 1, 2 or 3 bytes.
        for keep in 1..4 {
            let mut text = "a".repeat(LONG_LINE as usize - keep);
            text.push('😀');
            text.push('z');
            let (_dir, b) = buffer(&text);
            let line = line_at(&b, 0, LONG_LINE);
            assert_eq!(line.text.len(), LONG_LINE as usize - keep, "keep {keep}");
        }
    }

    #[test]
    fn utf16_opens_read_only_with_its_name_on_the_chip() {
        let le = tas_buffer::sniff(b"\xFF\xFEa\0\n\0");
        assert!(opens_read_only(le));
        assert_eq!(encoding_chip(le).label(), "UTF-16 LE · LF");
        let be = tas_buffer::sniff(b"\xFE\xFF\0a");
        assert!(opens_read_only(be));
        assert!(encoding_chip(be).label().starts_with("UTF-16 BE"));
        let utf8 = tas_buffer::sniff(b"plain\r\n");
        assert!(!opens_read_only(utf8));
        assert_eq!(encoding_chip(utf8).label(), "UTF-8 · CRLF");
        assert!(!opens_read_only(Kind::Binary));
    }

    #[test]
    fn a_canceled_find_stores_no_more_hits() {
        let (hits, count, cancel) = (Mutex::default(), AtomicU64::new(0), AtomicBool::new(false));
        assert!(collect_hit(&hits, &count, &cancel, 0..1));
        cancel.store(true, Relaxed);
        assert!(!collect_hit(&hits, &count, &cancel, 2..3));
        assert_eq!(lock(&hits).len(), 1, "only the hit before the cancel");
        assert_eq!(lock(&hits)[0], 0..1);
        assert_eq!(count.load(Relaxed), 1);
        assert_eq!(
            too_many(12_000_000),
            "Too many matches (12,000,000); narrow the search"
        );
    }

    #[test]
    fn hits_on_screen() {
        let hits = vec![0..2, 5..8, 10..12, 30..31];
        assert_eq!(visible_hits(&hits, 6..11), vec![5..8, 10..12]);
        assert_eq!(visible_hits(&hits, 12..30), Vec::<Range<u64>>::new());
        assert_eq!(visible_hits(&hits, 0..100).len(), 4);
    }
}
