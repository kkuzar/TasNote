//! The open documents (one [`StackEntry`] per file) and the content of the Page.

use crate::app::TasApp;
use crate::big_page::BigPage;
use crate::byte_view::ByteView;
use crate::save::{self, DiskHash};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement as _,
    Pixels, Styled as _, Subscription, Window, px,
};
use gpui_component::RopeExt as _;
use gpui_component::input::{Editor, EditorState, Position};
use tas_workspace::{FileKind, Workspace};

/// What the Page shows. The big-file engine (tas-buffer) plugs in as a second variant.
pub enum PageContent {
    Text(Entity<EditorState>),
    /// The ByteView; its text is not available.
    Bytes(Entity<ByteView>),
    /// The big-file Page (tas-buffer); `text` gives only its first MB.
    Big(Entity<BigPage>),
}

impl PageContent {
    /// A copy of the whole text.
    pub fn text(&self, cx: &App) -> String {
        match self {
            Self::Text(e) => e.read(cx).value().to_string(),
            Self::Bytes(_) => String::new(),
            Self::Big(v) => v.read(cx).head_text(),
        }
    }

    /// Size in bytes, without copying.
    pub fn len(&self, cx: &App) -> usize {
        match self {
            Self::Text(e) => e.read(cx).text().len(),
            Self::Bytes(v) => v.read(cx).len() as usize,
            Self::Big(v) => v.read(cx).len() as usize,
        }
    }

    pub fn set_text(&self, text: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Text(e) => e.update(cx, |e, cx| e.set_value(text, window, cx)),
            Self::Bytes(_) | Self::Big(_) => {}
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Text(e) => e.focus_handle(cx).focus(window, cx),
            Self::Bytes(v) => v.focus_handle(cx).focus(window, cx),
            Self::Big(v) => v.focus_handle(cx).focus(window, cx),
        }
    }

    /// 0-based line and column of the caret.
    pub fn caret(&self, cx: &App) -> (u32, u32) {
        match self {
            Self::Text(e) => {
                let pos = e.read(cx).cursor_position();
                (pos.line, pos.character)
            }
            Self::Bytes(_) => (0, 0),
            Self::Big(v) => v
                .read(cx)
                .caret_position()
                .map_or((0, 0), |(line, _, col)| {
                    (u32::try_from(line).unwrap_or(u32::MAX), col)
                }),
        }
    }

    /// Moves the caret to the start of the 0-based `line`.
    pub fn go_to_line(&self, line: u32, window: &mut Window, cx: &mut App) {
        match self {
            Self::Text(e) => e.update(cx, |e, cx| {
                e.set_cursor_position(Position::new(line, 0), window, cx)
            }),
            Self::Bytes(_) => {}
            Self::Big(v) => v.update(cx, |v, cx| v.goto_line(line.into(), cx)),
        }
    }

    /// The `:line:column` Jump, 0-based; a column past the end stops there.
    pub fn go_to(&self, line: u32, column: u32, window: &mut Window, cx: &mut App) {
        match self {
            Self::Text(e) => e.update(cx, |e, cx| {
                e.set_cursor_position(Position::new(line, column), window, cx)
            }),
            Self::Bytes(_) => {}
            Self::Big(v) => v.update(cx, |v, cx| v.go_to(line.into(), column, cx)),
        }
    }

    /// The `0x` Jump: the caret on byte `offset`, clamped to the text.
    pub fn goto_offset(&self, offset: u64, window: &mut Window, cx: &mut App) {
        match self {
            Self::Text(e) => e.update(cx, |e, cx| {
                let offset = usize::try_from(offset).unwrap_or(usize::MAX);
                let position = e.text().offset_to_position(offset.min(e.text().len()));
                e.set_cursor_position(position, window, cx)
            }),
            Self::Bytes(v) => v.update(cx, |v, cx| v.goto_offset(offset, cx)),
            Self::Big(v) => v.update(cx, |v, cx| v.goto_offset(offset, cx)),
        }
    }

    /// Where the caret was last drawn, in the window; `None` when it is out of view.
    pub fn caret_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        match self {
            Self::Text(e) => {
                let state = e.read(cx);
                state.range_to_bounds(&(state.cursor()..state.cursor()))
            }
            Self::Bytes(_) => None,
            Self::Big(v) => v.read(cx).caret_bounds(),
        }
    }

    pub fn word_at_caret(&self, cx: &App) -> Option<String> {
        match self {
            Self::Text(e) => {
                let state = e.read(cx);
                word_at(&state.value(), state.cursor())
            }
            Self::Bytes(_) => None,
            Self::Big(v) => v.read(cx).word_at_caret(),
        }
    }

    /// The Page element; `locked` blocks typing.
    pub fn element(&self, locked: bool) -> AnyElement {
        match self {
            Self::Text(e) => Editor::new(e)
                .bordered(false)
                .readonly(locked)
                .h_full()
                .line_height(px(crate::theme::PAGE_LINE_HEIGHT))
                .into_any_element(),
            Self::Bytes(v) => v.clone().into_any_element(),
            // The big-file Page keeps its own lock (changed on disk).
            Self::Big(v) => v.clone().into_any_element(),
        }
    }
}

/// The ModeChip: how the Page shows the document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModeChip {
    #[default]
    Text,
    Bytes,
    /// Notes render in place (Markdown and AsciiDoc only).
    Live,
}

/// Line endings of a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
    Mixed,
}

/// "UTF-8 · LF": the character set, the BOM and the line ending. Only UTF-8 files are
/// editable; the big-file Page shows UTF-16 read-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodingChip {
    /// "UTF-8", or "UTF-16 LE" / "UTF-16 BE".
    pub charset: &'static str,
    pub bom: bool,
    pub ending: LineEnding,
}

/// Bytes scanned for line endings; enough to say what a file uses.
const SCAN: usize = 64 * 1024;

impl EncodingChip {
    pub fn detect(text: &str) -> Self {
        let head = &text.as_bytes()[..text.len().min(SCAN)];
        let (mut lf, mut crlf) = (false, false);
        let mut previous = 0;
        for &byte in head {
            if byte == b'\n' {
                if previous == b'\r' {
                    crlf = true;
                } else {
                    lf = true;
                }
            }
            previous = byte;
        }
        let ending = match (lf, crlf) {
            (true, true) => LineEnding::Mixed,
            (false, true) => LineEnding::CrLf,
            _ => LineEnding::Lf,
        };
        Self {
            charset: "UTF-8",
            bom: text.starts_with('\u{feff}'),
            ending,
        }
    }

    pub fn label(self) -> String {
        let bom = if self.bom { " BOM" } else { "" };
        let ending = match self.ending {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
            LineEnding::Mixed => "Mixed",
        };
        format!("{}{bom} · {ending}", self.charset)
    }
}

/// One document of the Stack.
pub struct StackEntry {
    /// Path relative to the root.
    pub path: String,
    pub kind: FileKind,
    pub page: PageContent,
    pub mode: ModeChip,
    pub encoding: EncodingChip,
    pub dirty: bool,
    /// Counts edits, so a save that finishes after a newer edit keeps the document dirty.
    pub version: u64,
    pub disk_hash: DiskHash,
    /// The text Page, kept while the document shows in Bytes.
    pub text_page: Option<PageContent>,
    /// The text is not the file (lossy decoding): no typing.
    pub read_only: bool,
    /// Follows the ByteView.
    pub bytes_subscription: Option<Subscription>,
    _subscription: Subscription,
}

impl StackEntry {
    pub fn new(path: String, text: &str, window: &mut Window, cx: &mut Context<TasApp>) -> Self {
        let kind = Workspace::file_kind(&path);
        let prose = kind.doc_format.is_some();
        let language = kind.language.clone();
        let disk_hash = DiskHash::new(save::hash(text).into());
        let encoding = EncodingChip::detect(text);
        let text = text.to_owned();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(prose)
                .default_value(text)
        });
        let watched = path.clone();
        let subscription = cx.subscribe_in(&editor, window, move |this, _, event, window, cx| {
            this.on_editor_event(&watched, event, window, cx)
        });
        Self {
            path,
            kind,
            page: PageContent::Text(editor),
            mode: ModeChip::Text,
            encoding,
            dirty: false,
            version: 0,
            disk_hash,
            text_page: None,
            read_only: false,
            bytes_subscription: None,
            _subscription: subscription,
        }
    }

    /// A document that opens straight in Bytes (a binary file).
    pub fn bytes(path: String, view: Entity<ByteView>, subscription: Subscription) -> Self {
        Self {
            kind: Workspace::file_kind(&path),
            path,
            page: PageContent::Bytes(view),
            mode: ModeChip::Bytes,
            encoding: EncodingChip {
                charset: "UTF-8",
                bom: false,
                ending: LineEnding::Lf,
            },
            dirty: false,
            version: 0,
            disk_hash: DiskHash::new(save::hash("").into()),
            text_page: None,
            read_only: false,
            bytes_subscription: Some(subscription),
            _subscription: Subscription::new(|| {}),
        }
    }

    /// A document in the big-file Page.
    pub fn big(
        path: String,
        view: Entity<BigPage>,
        encoding: EncodingChip,
        subscription: Subscription,
    ) -> Self {
        Self {
            kind: Workspace::file_kind(&path),
            path,
            page: PageContent::Big(view),
            mode: ModeChip::Text,
            encoding,
            dirty: false,
            version: 0,
            disk_hash: DiskHash::new(save::hash("").into()),
            text_page: None,
            read_only: false,
            bytes_subscription: None,
            _subscription: subscription,
        }
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// The identifier (`[A-Za-z0-9_]`, not starting with a digit) at byte `offset`, if any.
pub fn word_at(text: &str, offset: usize) -> Option<String> {
    let is_ident = |c: char| c == '_' || c.is_alphanumeric();
    let offset = offset.min(text.len());
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident(c))
        .last()
        .map_or(offset, |(i, _)| i);
    let end = text[offset..]
        .char_indices()
        .find(|&(_, c)| !is_ident(c))
        .map_or(text.len(), |(i, _)| offset + i);
    let word = &text[start..end];
    (!word.is_empty() && !word.starts_with(|c: char| c.is_ascii_digit())).then(|| word.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_under_cursor() {
        let text = "let total = sum_all(x1);";
        assert_eq!(word_at(text, 0).as_deref(), Some("let"));
        assert_eq!(word_at(text, 6).as_deref(), Some("total"));
        assert_eq!(word_at(text, 9).as_deref(), Some("total"));
        assert_eq!(word_at(text, 15).as_deref(), Some("sum_all"));
        assert_eq!(word_at(text, 20).as_deref(), Some("x1"));
        assert_eq!(word_at(text, 11), None);
        assert_eq!(word_at("a 42", 3), None);
        assert_eq!(word_at("été", 2).as_deref(), Some("été"));
        assert_eq!(word_at("x", 99).as_deref(), Some("x"));
    }

    #[test]
    fn encoding_and_line_endings() {
        let label = |text| EncodingChip::detect(text).label();
        assert_eq!(label(""), "UTF-8 · LF");
        assert_eq!(label("a\nb\n"), "UTF-8 · LF");
        assert_eq!(label("a\r\nb\r\n"), "UTF-8 · CRLF");
        assert_eq!(label("a\r\nb\n"), "UTF-8 · Mixed");
        assert_eq!(label("\u{feff}a\r\n"), "UTF-8 BOM · CRLF");
        // Only the head is scanned.
        let long = format!("{}\r\n", "a\n".repeat(SCAN));
        assert_eq!(EncodingChip::detect(&long).ending, LineEnding::Lf);
    }
}
