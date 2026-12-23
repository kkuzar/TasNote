//! The ByteView: the Page in Bytes mode (Offset, Hex, Text) for a file of any size. Only the
//! rows on screen are read from the tas-buffer [`Buffer`]. Typing hex digits overwrites bytes, so
//! the size never changes.

use crate::app::TasApp;
use crate::details::DetailsView;
use crate::editor::{ModeChip, PageContent, StackEntry};
use crate::status_bar::{Level, TaskMeter, size_label};
use crate::theme;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable,
    HighlightStyle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent,
    Styled as _, StyledText, Subscription, Task, Window, canvas, div, font, px,
};
use gpui_component::ActiveTheme as _;
use std::cell::Cell;
use std::fmt::Write as _;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;
use tas_buffer::{Buffer, DiskChange};

/// Bytes in one row.
const ROW: u64 = 16;
const FONT_SIZE: f32 = 13.;
const PADDING: f32 = 12.;

/// Hex digits of the Offset column for a file of `len` bytes: 8, or more in groups of 4.
pub fn offset_digits(len: u64) -> usize {
    let digits = (64 - len.saturating_sub(1).leading_zeros()).div_ceil(4) as usize;
    digits.next_multiple_of(4).max(8)
}

/// "0x0000_0010": at least `digits` hex digits, `_` every four from the right.
pub fn format_offset(offset: u64, digits: usize) -> String {
    let hex = format!("{offset:0digits$X}");
    let mut out = String::from("0x");
    for (i, c) in hex.chars().enumerate() {
        if i > 0 && (hex.len() - i).is_multiple_of(4) {
            out.push('_');
        }
        out.push(c);
    }
    out
}

/// What the first bytes say the file is.
pub fn file_kind_hint(head: &[u8]) -> Option<&'static str> {
    const MAGIC: &[(&[u8], &str)] = &[
        (b"SQLite format 3\0", "SQLite 3 database"),
        (b"\x89PNG\r\n\x1a\n", "PNG image"),
        (b"\xFF\xD8\xFF", "JPEG image"),
        (b"GIF87a", "GIF image"),
        (b"GIF89a", "GIF image"),
        (b"%PDF-", "PDF document"),
        (b"PK\x03\x04", "ZIP archive"),
        (b"\x1F\x8B", "gzip data"),
        (b"\x7FELF", "ELF binary"),
        (b"\xCF\xFA\xED\xFE", "Mach-O binary"),
        (b"\xCE\xFA\xED\xFE", "Mach-O binary"),
        (b"\xCA\xFE\xBA\xBE", "Mach-O universal binary"),
    ];
    MAGIC
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|&(_, name)| name)
}

/// The text of one row and where each byte is in it (ranges of the string).
struct RowText {
    text: String,
    hex: Vec<Range<usize>>,
    ascii: Vec<Range<usize>>,
}

/// Column of the first hex digit and of the first Text character, in characters.
fn columns(digits: usize) -> (usize, usize) {
    let hex = format_offset(0, digits).len() + 3;
    // 16 × "XX " minus the last space, one more space after 8, then a gap of 3.
    (hex, hex + 16 * 3 + 3)
}

fn row_text(offset: u64, bytes: &[u8], digits: usize) -> RowText {
    let (hex_at, ascii_at) = columns(digits);
    let mut text = format_offset(offset, digits);
    let mut hex = Vec::with_capacity(bytes.len());
    while text.len() < hex_at {
        text.push(' ');
    }
    for (i, byte) in bytes.iter().enumerate() {
        if i == 8 {
            text.push(' ');
        }
        let at = text.len();
        hex.push(at..at + 2);
        let _ = write!(text, "{byte:02X} ");
    }
    while text.len() < ascii_at {
        text.push(' ');
    }
    let ascii = bytes
        .iter()
        .map(|&b| {
            let at = text.len();
            text.push(if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '·'
            });
            at..text.len()
        })
        .collect();
    RowText { text, hex, ascii }
}

/// The byte of a row under the character column `col`.
fn hit_column(col: f32, digits: usize) -> usize {
    let (hex_at, ascii_at) = columns(digits);
    // The middle of the gap before the Text column splits the two areas.
    if col >= ascii_at as f32 - 1.5 {
        return ((col - ascii_at as f32).max(0.) as usize).min(15);
    }
    let mut rel = (col - hex_at as f32 + 0.5).max(0.);
    if rel >= 8. * 3. + 1. {
        rel -= 1.;
    }
    ((rel / 3.) as usize).min(15)
}

/// The byte at character column `col` and `y` pixels below the first row on screen (row `top`).
/// A drag above the rows gives negative `y`. The result can be past the end of the file.
fn offset_under(col: f32, y: f32, top: u64, digits: usize) -> u64 {
    let rows = (y / theme::PAGE_LINE_HEIGHT).floor() as i64;
    top.saturating_add_signed(rows) * ROW + hit_column(col, digits) as u64
}

/// The caret, the other end of the selection and whether the first nibble is already typed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caret {
    pub pos: u64,
    pub anchor: u64,
    pub low: bool,
}

impl Caret {
    /// The selected bytes; one byte when nothing else is selected. Empty for an empty file.
    pub fn selection(self, len: u64) -> Range<u64> {
        let end = (self.pos.max(self.anchor) + 1).min(len);
        self.pos.min(self.anchor).min(end)..end
    }

    /// Moves to `pos` (clamped); `extend` keeps the anchor.
    pub fn go(&mut self, pos: u64, extend: bool, len: u64) {
        self.pos = pos.min(len.saturating_sub(1));
        if !extend {
            self.anchor = self.pos;
        }
        self.low = false;
    }

    /// Types one hex digit (0..16): the high nibble first, then the low one, which moves on.
    /// Both nibbles of a byte are one undo step.
    pub fn type_hex(&mut self, buf: &mut Buffer, digit: u8) {
        if buf.is_empty() {
            return;
        }
        let at = self.selection(buf.len()).start;
        if at != self.pos || at != self.anchor {
            self.go(at, false, buf.len());
        }
        let old = buf.read(at..at + 1)[0];
        if self.low {
            buf.undo();
            buf.replace_bytes(at..at + 1, &[old & 0xF0 | digit]);
            self.go(at + 1, false, buf.len());
        } else {
            buf.replace_bytes(at..at + 1, &[digit << 4 | old & 0x0F]);
            self.low = true;
        }
    }
}

pub struct ByteView {
    buf: Arc<RwLock<Buffer>>,
    pub caret: Caret,
    /// The Inspector's byte order.
    pub big_endian: bool,
    pub hint: Option<&'static str>,
    /// A save runs or asks a question: no typing.
    pub saving: bool,
    /// The file changed in place on disk ([`DiskChange::InPlace`]): the mapping is stale, so
    /// nothing reads it and nothing is typed until a reload.
    pub stale: bool,
    /// First row on screen.
    top: u64,
    /// Scroll distance that is not yet a whole row.
    scroll: f32,
    /// The area of the rows, measured at the last frame.
    area: Rc<Cell<Bounds<Pixels>>>,
    char_width: Pixels,
    focus: FocusHandle,
}

impl ByteView {
    pub fn new(buf: Buffer, cx: &mut Context<Self>) -> Self {
        let hint = file_kind_hint(&buf.read(0..16));
        Self {
            buf: Arc::new(RwLock::new(buf)),
            caret: Caret::default(),
            big_endian: false,
            hint,
            saving: false,
            stale: false,
            top: 0,
            scroll: 0.,
            area: Rc::default(),
            char_width: px(FONT_SIZE * 0.6),
            focus: cx.focus_handle(),
        }
    }

    /// The buffer; a save holds a second read lock, so this never waits for the file.
    pub fn buffer(&self) -> RwLockReadGuard<'_, Buffer> {
        self.buf.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn buffer_mut(&self) -> RwLockWriteGuard<'_, Buffer> {
        self.buf.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn len(&self) -> u64 {
        self.buffer().len()
    }

    pub fn edited(&self) -> bool {
        self.buffer().edited()
    }

    /// Maps the file again, after it changed on disk and there is nothing to keep.
    pub fn reload(&mut self, cx: &mut Context<Self>) -> std::io::Result<()> {
        self.buffer_mut().reload()?;
        self.stale = false;
        let len = self.len();
        self.caret.go(self.caret.pos, false, len);
        let hint = file_kind_hint(&self.buffer().read(0..16));
        self.hint = hint;
        cx.notify();
        Ok(())
    }

    /// Puts the caret on byte `offset` (clamped) and shows it. The Command bar's `0x` prefix.
    pub fn goto_offset(&mut self, offset: u64, cx: &mut Context<Self>) {
        let len = self.len();
        self.caret.go(offset, false, len);
        let row = self.caret.pos / ROW;
        let visible = self.visible_rows();
        if row < self.top || row >= self.top + visible {
            self.top = row.saturating_sub(visible / 3);
        }
        cx.notify();
    }

    /// Whole rows that fit in the Page.
    fn visible_rows(&self) -> u64 {
        let height = f32::from(self.area.get().size.height);
        ((height / theme::PAGE_LINE_HEIGHT) as u64).max(1)
    }

    fn move_to(&mut self, pos: u64, extend: bool, cx: &mut Context<Self>) {
        let len = self.len();
        self.caret.go(pos, extend, len);
        let row = self.caret.pos / ROW;
        let visible = self.visible_rows();
        if row < self.top {
            self.top = row;
        } else if row >= self.top + visible {
            self.top = row + 1 - visible;
        }
        cx.notify();
    }

    fn scroll_rows(&mut self, rows: i64, cx: &mut Context<Self>) {
        let last = (self.len().div_ceil(ROW)).saturating_sub(self.visible_rows());
        self.top = self.top.saturating_add_signed(rows).min(last);
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line = px(theme::PAGE_LINE_HEIGHT);
        self.scroll -= f32::from(event.delta.pixel_delta(line).y);
        let rows = (self.scroll / theme::PAGE_LINE_HEIGHT).trunc();
        self.scroll -= rows * theme::PAGE_LINE_HEIGHT;
        if rows != 0. {
            self.scroll_rows(rows as i64, cx);
        }
    }

    fn offset_at(&self, position: Point<Pixels>) -> u64 {
        let area = self.area.get();
        let x = f32::from(position.x - area.origin.x) - PADDING;
        let y = f32::from(position.y - area.origin.y);
        let col = x / f32::from(self.char_width);
        offset_under(col, y, self.top, offset_digits(self.len()))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let offset = self.offset_at(event.position);
        self.move_to(offset, event.modifiers.shift, cx);
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button == Some(MouseButton::Left) {
            let offset = self.offset_at(event.position);
            self.move_to(offset, true, cx);
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let len = self.len();
        let pos = self.caret.pos;
        let page = self.visible_rows() * ROW;
        let row_start = pos - pos % ROW;
        let target = match key {
            "left" => Some(pos.saturating_sub(1)),
            "right" => Some(pos + 1),
            "up" if mods.platform => Some(0),
            "down" if mods.platform => Some(len),
            "up" => Some(pos.checked_sub(ROW).unwrap_or(pos)),
            "down" => Some(if pos + ROW < len { pos + ROW } else { pos }),
            "pageup" => Some(pos.saturating_sub(page)),
            "pagedown" => Some(pos + page),
            "home" if mods.platform => Some(0),
            "end" if mods.platform => Some(len),
            "home" => Some(row_start),
            "end" => Some(row_start + ROW - 1),
            _ => None,
        };
        if let Some(target) = target {
            self.move_to(target, mods.shift, cx);
        } else if mods.platform && key == "a" {
            self.caret = Caret {
                pos: len.saturating_sub(1),
                anchor: 0,
                low: false,
            };
            cx.notify();
        } else if mods.platform && key == "z" && self.can_edit() {
            let done = if mods.shift {
                self.buffer_mut().redo()
            } else {
                self.buffer_mut().undo()
            };
            if done {
                self.caret.low = false;
                cx.notify();
            }
        } else if !mods.platform
            && !mods.control
            && !mods.alt
            && self.can_edit()
            && let [c] = key.as_bytes()
            && let Some(digit) = char::from(*c).to_digit(16)
        {
            let mut caret = self.caret;
            caret.type_hex(&mut self.buffer_mut(), digit as u8);
            let low = caret.low;
            self.move_to(caret.pos, false, cx);
            self.caret.low = low;
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn can_edit(&self) -> bool {
        !self.saving && !self.stale
    }

    fn row(&self, row: u64, bytes: &[u8], digits: usize, cx: &App) -> AnyElement {
        let start = row * ROW;
        let line = row_text(start, bytes, digits);
        let selection = self.caret.selection(self.len());
        let theme = cx.theme();
        let hit = HighlightStyle {
            background_color: Some(theme.selection),
            ..HighlightStyle::default()
        };
        let caret = HighlightStyle {
            background_color: Some(theme.primary),
            color: Some(theme.primary_foreground),
            ..HighlightStyle::default()
        };
        let offset_len = format_offset(start, digits).len();
        let mut marks = vec![(
            0..offset_len,
            HighlightStyle {
                color: Some(theme::faint(cx)),
                ..HighlightStyle::default()
            },
        )];
        let selected = |i: usize| selection.contains(&(start + i as u64));
        for (i, cell) in line.hex.iter().enumerate().filter(|&(i, _)| selected(i)) {
            // The space up to the next selected byte belongs to the selection.
            let next = (i + 1 < line.hex.len() && selected(i + 1)).then(|| line.hex[i + 1].start);
            if start + i as u64 != self.caret.pos {
                marks.push((cell.start..next.unwrap_or(cell.end), hit));
                continue;
            }
            // After the first nibble only the second digit waits.
            if self.caret.low {
                marks.push((cell.start..cell.start + 1, hit));
                marks.push((cell.start + 1..cell.end, caret));
            } else {
                marks.push((cell.clone(), caret));
            }
            if let Some(next) = next {
                marks.push((cell.end..next, hit));
            }
        }
        for (i, cell) in line.ascii.iter().enumerate().filter(|&(i, _)| selected(i)) {
            let style = if start + i as u64 == self.caret.pos {
                caret
            } else {
                hit
            };
            marks.push((cell.clone(), style));
        }
        div()
            .h(px(theme::PAGE_LINE_HEIGHT))
            .whitespace_nowrap()
            .child(StyledText::new(line.text).with_highlights(marks))
            .into_any_element()
    }
}

impl Focusable for ByteView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ByteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let family = cx.theme().mono_font_family.clone();
        let text = window.text_system();
        let id = text.resolve_font(&font(family.clone()));
        if let Ok(width) = text.ch_advance(id, px(FONT_SIZE)) {
            self.char_width = width;
        }
        let len = self.len();
        let digits = offset_digits(len);
        // One more row than fits, for the cut one at the bottom.
        let first = self.top * ROW;
        let shown = (self.visible_rows() + 1) * ROW;
        let rows: Vec<_> = if self.stale {
            Vec::new()
        } else {
            let buf = self.buffer();
            let bytes = buf.read(first..first.saturating_add(shown));
            bytes
                .chunks(ROW as usize)
                .zip(self.top..)
                .map(|(chunk, row)| (row, chunk.to_vec()))
                .collect()
        };
        let rows: Vec<_> = rows
            .iter()
            .map(|(row, bytes)| self.row(*row, bytes, digits, cx))
            .collect();

        let (hex_at, ascii_at) = columns(digits);
        let mut header = format!("{:<hex_at$}", "Offset");
        for i in 0..ROW {
            if i == 8 {
                header.push(' ');
            }
            let _ = write!(header, "{i:02X} ");
        }
        while header.len() < ascii_at {
            header.push(' ');
        }
        header.push_str("Text");

        let area = self.area.clone();
        let view = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, window, cx| {
                if area.replace(bounds) != bounds {
                    // The row count follows the size: draw once more.
                    window.defer(cx, move |_, cx| {
                        view.update(cx, |_, cx| cx.notify()).ok();
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();

        div()
            .id("byte-view")
            .key_context("ByteView")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_scroll))
            .size_full()
            .flex()
            .flex_col()
            .font_family(family)
            .text_size(px(FONT_SIZE))
            .line_height(px(theme::PAGE_LINE_HEIGHT))
            .child(
                div()
                    .flex_none()
                    .px(px(PADDING))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .whitespace_nowrap()
                    .text_color(theme::faint(cx))
                    .child(header),
            )
            .child(
                div()
                    .id("byte-rows")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .child(measure)
                    .child(div().px(px(PADDING)).children(rows))
                    .children(self.stale.then(|| {
                        div()
                            .px(px(PADDING))
                            .text_color(theme::faint(cx))
                            .child("The file changed on disk. Reload it to see its bytes.")
                    })),
            )
    }
}

impl TasApp {
    /// ⌘S of a Bytes document: writes in the background with a TaskMeter. `false` if it did not
    /// save.
    pub fn save_bytes(
        &mut self,
        path: String,
        view: Entity<ByteView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if !view.read(cx).edited() {
            return Task::ready(true);
        }
        if view.read(cx).saving || self.meters.iter().any(|m| m.id == METER) {
            self.notify(Level::Info, "A save is already running", cx);
            return Task::ready(false);
        }
        let change = view.read(cx).buffer().disk_change();
        if change == Some(DiskChange::InPlace) {
            // The mapping is stale: writing it would mix old and new bytes.
            self.ask_reload_bytes(path, view, cx);
            return Task::ready(false);
        }
        let answer = change.is_some().then(|| {
            self.ask(
                format!("{path} changed on disk"),
                "Another program or a sync changed or removed this file.".into(),
                &["Overwrite", "Cancel"],
                Some(path.clone()),
                true,
                cx,
            )
        });
        view.update(cx, |view, _| view.saving = true);
        cx.spawn_in(window, async move |this, cx| {
            let go = match answer {
                Some(answer) => answer.await == Ok(0),
                None => true,
            };
            let saved = go && write(&this, &path, &view, cx).await;
            view.update(cx, |view, cx| {
                view.saving = false;
                cx.notify();
            });
            saved
        })
    }
}

const METER: &str = "save-bytes";

/// Writes the file under a read lock, so the view keeps scrolling, then maps the new file.
async fn write(
    this: &gpui::WeakEntity<TasApp>,
    path: &str,
    view: &Entity<ByteView>,
    cx: &mut gpui::AsyncWindowContext,
) -> bool {
    let cancel = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let buf = view.read_with(cx, |view, _| view.buf.clone());
    let total = view.read_with(cx, |view, _| view.len()).max(1);
    let flag = cancel.clone();
    this.update(cx, |this, cx| {
        this.meters.push(TaskMeter {
            id: METER,
            label: "Saving".into(),
            progress: Some(0.),
            cancel: Some(Rc::new(move |_, _, _| flag.store(true, Relaxed))),
        });
        cx.notify();
    })
    .ok();
    let task = cx.background_executor().spawn({
        let (buf, cancel, written, done) =
            (buf.clone(), cancel.clone(), written.clone(), done.clone());
        async move {
            let buf = buf.read().unwrap_or_else(PoisonError::into_inner);
            let result = buf.write_back(&cancel, |n| written.store(n, Relaxed));
            done.store(true, Relaxed);
            result
        }
    });
    while !done.load(Relaxed) {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        this.update(cx, |this, cx| {
            if let Some(meter) = this.meters.iter_mut().find(|m| m.id == METER) {
                meter.progress = Some(written.load(Relaxed) as f32 / total as f32);
                cx.notify();
            }
        })
        .ok();
    }
    let result = task.await;
    let result = result.and_then(|()| view.update(cx, |view, cx| view.reload(cx)));
    this.update(cx, |this, cx| {
        this.meters.retain(|m| m.id != METER);
        match &result {
            Ok(()) => this.bytes_saved(path, cx),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                this.notify(Level::Info, "Save canceled", cx)
            }
            Err(err) => this.notify_error(format!("Cannot save {path}: {err}"), cx),
        }
        cx.notify();
    })
    .ok();
    result.is_ok()
}

/// The largest file that "Open as Text" loads into the text editor.
const TEXT_LIMIT: u64 = 8 << 20;

/// The Page of the current document, between Text and Bytes.
impl TasApp {
    fn absolute(&self, path: &str) -> Option<PathBuf> {
        Some(self.root()?.join(path))
    }

    /// The ByteView of `path`, if that document shows in Bytes.
    pub fn byte_view(&self, path: &str) -> Option<Entity<ByteView>> {
        match &self.entries.get(self.entry_index(path)?)?.page {
            PageContent::Bytes(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// A ByteView on `buf` for the document `path`, and the watch that keeps its dirty dot.
    fn new_byte_view(
        path: String,
        buf: Buffer,
        cx: &mut Context<Self>,
    ) -> (Entity<ByteView>, Subscription) {
        let view = cx.new(|cx| ByteView::new(buf, cx));
        let subscription = cx.observe(&view, move |this, view, cx| {
            let dirty = view.read(cx).edited();
            if let Some(ix) = this.entry_index(&path) {
                this.entries[ix].dirty = dirty;
            }
            cx.notify();
        });
        (view, subscription)
    }

    /// Adds a binary file to the Stack in Bytes and says why.
    pub fn add_binary(
        &mut self,
        path: String,
        buf: Buffer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (view, subscription) = Self::new_byte_view(path.clone(), buf, cx);
        self.entries
            .push(StackEntry::bytes(path.clone(), view, subscription));
        self.activate(self.entries.len() - 1, window, cx);
        let answer = self.ask(
            "This file looks binary, so it opened in Bytes.".into(),
            String::new(),
            &["Open as Text", "Keep Bytes"],
            Some(path.clone()),
            false,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.open_as_text(path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Opens `path` in Bytes if it looks binary, else calls `text`.
    pub fn open_binary_or(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        text: impl FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(file) = self.absolute(&path) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let binary = cx
                .background_executor()
                .spawn(async move { open_if_binary(&file) })
                .await;
            this.update_in(cx, |this, window, cx| match binary {
                Some(buf) if this.entry_index(&path).is_none() => {
                    this.add_binary(path, buf, window, cx)
                }
                _ => text(this, path, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// ⇧⌘B.
    pub fn toggle_bytes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.active_entry() else {
            return;
        };
        let path = entry.path.clone();
        if entry.mode == ModeChip::Bytes {
            return self.open_as_text(path, window, cx);
        }
        if entry.dirty {
            return self.notify(
                Level::Info,
                "Save the changes before switching to Bytes",
                cx,
            );
        }
        // The Byte view starts at the text caret.
        let caret = match &entry.page {
            PageContent::Text(editor) => editor.read(cx).cursor() as u64,
            _ => 0,
        };
        let Some(file) = self.absolute(&path) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move { Buffer::open_without_lines(file) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let Some(ix) = this.entry_index(&path) else {
                    return;
                };
                // Typed or switched in the meantime.
                if this.entries[ix].dirty || this.entries[ix].mode == ModeChip::Bytes {
                    return;
                }
                match opened {
                    Ok(buf) => {
                        let (view, subscription) = Self::new_byte_view(path, buf, cx);
                        let entry = &mut this.entries[ix];
                        let page = PageContent::Bytes(view.clone());
                        entry.text_page = Some(std::mem::replace(&mut entry.page, page));
                        entry.mode = ModeChip::Bytes;
                        entry.bytes_subscription = Some(subscription);
                        this.activate(ix, window, cx);
                        view.update(cx, |view, cx| view.goto_offset(caret, cx));
                    }
                    Err(err) => this.notify_error(format!("Cannot open: {err}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Leaves Bytes: back to the kept text Page, or the file read as text. Text that is not
    /// UTF-8 opens read-only, so a save cannot destroy it.
    fn open_as_text(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.entry_index(&path) else {
            return;
        };
        let entry = &mut self.entries[ix];
        if entry.dirty {
            return self.notify(
                Level::Info,
                "Save (⌘S) or undo (⌘Z) the byte changes before leaving Bytes",
                cx,
            );
        }
        if let Some(page) = entry.text_page.take() {
            entry.page = page;
            entry.mode = ModeChip::Text;
            entry.bytes_subscription = None;
            self.activate(ix, window, cx);
            // The file may have changed while it showed in Bytes.
            return self.disk_changed(&path, window, cx);
        }
        let Some(file) = self.absolute(&path) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    // Larger files open in the big-file Page.
                    if std::fs::metadata(&file)?.len() > TEXT_LIMIT {
                        return Buffer::open(&file).map(Err);
                    }
                    Ok(Ok(match String::from_utf8(std::fs::read(&file)?) {
                        Ok(text) => (text, false),
                        Err(err) => (String::from_utf8_lossy(err.as_bytes()).into_owned(), true),
                    }))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let Some(ix) = this.entry_index(&path) else {
                    return;
                };
                match read {
                    Ok(Ok((text, lossy))) => {
                        let mut entry = StackEntry::new(path, &text, window, cx);
                        entry.read_only = lossy;
                        this.entries[ix] = entry;
                        this.activate(ix, window, cx);
                    }
                    Ok(Err(buf)) => {
                        this.entries[ix] = this.big_entry(path, buf, window, cx);
                        this.activate(ix, window, cx);
                    }
                    Err(err) => this.notify_error(format!("Cannot open {path}: {err}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The file is new: a kept text Page is stale.
    fn bytes_saved(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.entry_index(path) {
            self.entries[ix].text_page = None;
        }
        cx.notify();
    }

    /// Handles a change on disk of a Bytes document; `false` for any other.
    pub fn bytes_disk_changed(&mut self, path: &str, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.byte_view(path) else {
            return false;
        };
        let change = view.read(cx).buffer().disk_change();
        // A stale view already waits for its Reload answer.
        if view.read(cx).saving || view.read(cx).stale || change.is_none() {
            return true;
        }
        if change == Some(DiskChange::InPlace) && view.read(cx).edited() {
            self.ask_reload_bytes(path.to_owned(), view, cx);
        } else if view.read(cx).edited() {
            self.notify(
                Level::Warning,
                format!("{path} changed on disk; ⌘S asks before it overwrites"),
                cx,
            );
        } else if let Err(err) = view.update(cx, |view, cx| view.reload(cx)) {
            self.notify_error(format!("Cannot reload {path}: {err}"), cx);
        } else {
            self.bytes_saved(path, cx);
        }
        true
    }

    /// The file of a Bytes document with edits changed in place: the view stops reading the stale
    /// mapping and the only way on is Reload, which drops the edits.
    fn ask_reload_bytes(&mut self, path: String, view: Entity<ByteView>, cx: &mut Context<Self>) {
        view.update(cx, |view, cx| {
            view.stale = true;
            cx.notify();
        });
        let answer = self.ask(
            format!("{path} changed on disk"),
            "Another program wrote into this file, so your byte changes cannot be saved over it. \
             Reload shows the file as it is now; your changes are lost."
                .into(),
            &["Reload"],
            Some(path.clone()),
            true,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let reloaded = view.update(cx, |view, cx| view.reload(cx));
            this.update(cx, |this, cx| match reloaded {
                Ok(()) => this.bytes_saved(&path, cx),
                Err(err) => this.notify_error(format!("Cannot reload {path}: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The Details view that fits the Page.
    pub fn sync_details_view(&mut self) {
        let bytes = self
            .active_entry()
            .is_some_and(|e| e.mode == ModeChip::Bytes);
        if bytes {
            self.details.view = DetailsView::Inspector;
        } else if self.details.view == DetailsView::Inspector {
            self.details.view = DetailsView::Outline;
        }
    }

    /// StatusBar parts of a Bytes document: position, "Overwrite", size and kind.
    pub fn bytes_status(&self, cx: &App) -> Option<Vec<String>> {
        let PageContent::Bytes(view) = &self.active_entry()?.page else {
            return None;
        };
        let view = view.read(cx);
        let len = view.len();
        let selection = view.caret.selection(len);
        let mut position = format!("@ {}", format_offset(view.caret.pos, offset_digits(len)));
        if selection.end - selection.start > 1 {
            let _ = write!(position, " · sel {}", selection.end - selection.start);
        }
        let mut parts = vec![position, "Overwrite".into(), size_label(len)];
        parts.extend(view.hint.map(str::to_owned));
        Some(parts)
    }
}

/// Opens the buffer of `path` if it looks binary. For the background executor.
pub fn open_if_binary(path: &Path) -> Option<Buffer> {
    let buf = Buffer::open_without_lines(path).ok()?;
    (buf.kind() == tas_buffer::Kind::Binary).then_some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets() {
        assert_eq!(offset_digits(0), 8);
        assert_eq!(offset_digits(1 << 32), 8);
        assert_eq!(offset_digits((1 << 32) + 1), 12);
        assert_eq!(offset_digits(100 << 30), 12);
        assert_eq!(format_offset(0x10, 8), "0x0000_0010");
        assert_eq!(format_offset(0x17_4876_E800, 12), "0x0017_4876_E800");
        assert_eq!(format_offset(0x1_0000_0000, 8), "0x1_0000_0000");
    }

    #[test]
    fn rows_and_hits() {
        let bytes: Vec<u8> = (0x3E..0x4E).collect();
        let row = row_text(0x10, &bytes, 8);
        assert_eq!(
            row.text,
            "0x0000_0010   3E 3F 40 41 42 43 44 45  46 47 48 49 4A 4B 4C 4D   >?@ABCDEFGHIJKLM"
        );
        for i in 0..16 {
            assert_eq!(&row.text[row.hex[i].clone()], format!("{:02X}", bytes[i]));
            // All ASCII here, so a byte index is a column.
            assert_eq!(hit_column(row.hex[i].start as f32 + 0.3, 8), i);
            assert_eq!(hit_column(row.hex[i].start as f32 + 1.9, 8), i);
            assert_eq!(hit_column(row.ascii[i].start as f32 + 0.5, 8), i);
        }
        assert_eq!(hit_column(0., 8), 0);
        assert_eq!(hit_column(500., 8), 15);
        let dots = row_text(0, &[0, 0x7F, b'a'], 8);
        assert_eq!(&dots.text[dots.ascii[0].start..], "··a");
        // The Text column stays where it is in a short last row.
        assert_eq!(dots.ascii[0].start, row.ascii[0].start);
    }

    #[test]
    fn mouse_positions() {
        let (hex_at, _) = columns(8);
        let col = hex_at as f32 + 3. * 3.;
        assert_eq!(offset_under(col, 0., 0, 8), 3);
        assert_eq!(offset_under(col, 45., 100, 8), 102 * 16 + 3);
        assert_eq!(offset_under(col, -1., 100, 8), 99 * 16 + 3);
        assert_eq!(offset_under(col, -500., 1, 8), 3);
    }

    #[test]
    fn selection() {
        let mut caret = Caret::default();
        caret.go(10, false, 100);
        assert_eq!(caret.selection(100), 10..11);
        caret.go(7, true, 100);
        assert_eq!(caret.selection(100), 7..11);
        caret.go(500, true, 100);
        assert_eq!(caret.selection(100), 10..100);
        assert_eq!(Caret::default().selection(0), 0..0);
    }

    #[test]
    fn nibbles_overwrite_and_keep_the_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, [0x12, 0x34, 0x56]).unwrap();
        let mut buf = Buffer::open(&path).unwrap();
        let mut caret = Caret::default();
        caret.type_hex(&mut buf, 0xF);
        assert_eq!(
            (&buf.read(0..3)[..], caret.pos, caret.low),
            (&[0xF2, 0x34, 0x56][..], 0, true)
        );
        caret.type_hex(&mut buf, 0xF);
        assert_eq!(
            (&buf.read(0..3)[..], caret.pos, caret.low),
            (&[0xFF, 0x34, 0x56][..], 1, false)
        );
        // One undo step for the two nibbles.
        assert!(buf.undo());
        assert_eq!(&buf.read(0..3)[..], [0x12, 0x34, 0x56]);
        assert!(!buf.edited());
        assert!(buf.redo());
        // A selection is typed over from its start; the last byte keeps the caret.
        caret.go(2, false, 3);
        caret.go(1, true, 3);
        for digit in [0, 1, 0xA, 0xB, 0xC, 0xD] {
            caret.type_hex(&mut buf, digit);
        }
        assert_eq!(&buf.read(0..3)[..], [0xFF, 0x01, 0xCD]);
        assert_eq!((buf.len(), caret.pos), (3, 2));
        buf.save(&AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), [0xFF, 0x01, 0xCD]);
    }

    #[test]
    fn magic_bytes() {
        assert_eq!(
            file_kind_hint(b"SQLite format 3\0\x10"),
            Some("SQLite 3 database")
        );
        assert_eq!(file_kind_hint(b"\x89PNG\r\n\x1a\n"), Some("PNG image"));
        assert_eq!(
            file_kind_hint(b"\xCF\xFA\xED\xFE\x0c"),
            Some("Mach-O binary")
        );
        assert_eq!(file_kind_hint(b"plain"), None);
        assert_eq!(file_kind_hint(b""), None);
    }

    #[test]
    fn binary_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, text) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&bin, b"ab\0c").unwrap();
        std::fs::write(&text, b"abc").unwrap();
        assert!(open_if_binary(&bin).is_some());
        assert!(open_if_binary(&text).is_none());
    }
}
