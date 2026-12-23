//! Peek (spec term 9): a block under the caret line with one definition or up to ten usages.
//! The editor cannot insert blocks, so it lies over the Page, below the caret line. One at a time.

use crate::app::TasApp;
use crate::command_bar::thousands;
use crate::details::DetailsView;
use crate::theme;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, KeyDownEvent, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use tas_index::Source;
use tas_workspace::Location;

/// The most rows of one Peek.
pub const ROWS: usize = 10;
/// What `Workspace::usages` returns at most.
const USAGES_CAP: usize = 5000;
const ROW_HEIGHT: f32 = 22.;
const BAR_HEIGHT: f32 = 28.;

pub struct Peek {
    pub title: String,
    pub rows: Vec<Location>,
    pub selected: usize,
    /// The word and all its usages, for "Show all in References".
    pub all: Option<(String, Vec<Location>)>,
}

impl Peek {
    pub fn usages(word: String, all: Vec<Location>) -> Self {
        let more = if all.len() >= USAGES_CAP { "+" } else { "" };
        Self {
            title: format!("Usages of {word} · {}{more} found", thousands(all.len())),
            rows: all.iter().take(ROWS).cloned().collect(),
            selected: 0,
            all: Some((word, all)),
        }
    }

    /// The source of `path` from the 0-based `line`.
    pub fn definition(name: &str, path: &str, line: u32, text: &str) -> Self {
        let rows = text
            .lines()
            .enumerate()
            .skip(line as usize)
            .take(ROWS)
            .map(|(n, source)| Location {
                path: path.to_owned(),
                range: 0..0,
                line: u32::try_from(n).unwrap_or(u32::MAX),
                preview: source.chars().take(160).collect(),
                source: Source::Syntax,
                confidence: 1.0,
            })
            .collect();
        Self {
            title: format!("Definition · {name}"),
            rows,
            selected: 0,
            all: None,
        }
    }

    fn step(&mut self, back: bool) {
        let count = self.rows.len();
        if count > 0 {
            let by = if back { count - 1 } else { 1 };
            self.selected = (self.selected + by) % count;
        }
    }

    fn height(&self) -> f32 {
        let bars = if self.all.is_some() { 2. } else { 1. };
        bars * BAR_HEIGHT + self.rows.len().max(1) as f32 * ROW_HEIGHT + 2.
    }
}

impl TasApp {
    /// ⌥F12: the usages of the word at the caret.
    pub fn peek_usages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(word) = self.active_entry().and_then(|e| e.page.word_at_caret(cx)) else {
            return;
        };
        self.bg(
            window,
            cx,
            move |ws| (ws.usages(&word), word),
            |this, (all, word), window, cx| {
                this.show_peek(Peek::usages(word, all), window, cx);
            },
        )
        .detach();
    }

    /// One definition, from a CommandBar result. With no document to lie on, the file opens.
    pub fn peek_definition(
        &mut self,
        name: String,
        path: String,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_entry().is_none() {
            self.open_file(&path, Some(line), window, cx);
            return;
        }
        self.read_bg(
            path.clone(),
            window,
            cx,
            move |this, text, window, cx| match text {
                Ok(text) => {
                    let peek = Peek::definition(&name, &path, line, &text);
                    this.show_peek(peek, window, cx);
                }
                Err(err) => this.notify_error(format!("Cannot open {path}: {err:#}"), cx),
            },
        );
    }

    fn show_peek(&mut self, peek: Peek, window: &mut Window, cx: &mut Context<Self>) {
        self.peek = Some(peek);
        self.peek_focus.focus(window, cx);
        cx.notify();
    }

    pub fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.peek.take().is_some() {
            self.focus_page(window, cx);
            cx.notify();
        }
    }

    fn open_peek_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.peek.as_ref().and_then(|p| p.rows.get(ix)) else {
            return;
        };
        let (path, line) = (row.path.clone(), row.line);
        self.close_peek(window, cx);
        self.open_file(&path, Some(line), window, cx);
    }

    fn peek_to_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((word, all)) = self.peek.take().and_then(|p| p.all) else {
            return;
        };
        self.details.word = Some(word);
        self.details.heading = None;
        self.details.references = all;
        self.details.open = true;
        self.focus_page(window, cx);
        self.set_details_view(DetailsView::References, window, cx);
    }

    fn on_peek_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(peek) = &mut self.peek else { return };
        match event.keystroke.key.as_str() {
            "up" => peek.step(true),
            "down" => peek.step(false),
            "enter" if event.keystroke.modifiers.platform => self.peek_to_references(window, cx),
            "enter" => {
                let ix = peek.selected;
                self.open_peek_row(ix, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

/// `…/src/service.rs:62`: the file name and the line stay readable in the column.
fn short_place(path: &str, line: u32) -> String {
    let line = line + 1;
    match path.rmatch_indices('/').nth(1) {
        Some((cut, _)) => format!("…{}:{line}", &path[cut..]),
        None => format!("{path}:{line}"),
    }
}

/// The overlay, positioned in the window from where the caret was last drawn.
pub fn render(app: &TasApp, window: &Window, cx: &mut Context<TasApp>) -> Option<AnyElement> {
    let peek = app.peek.as_ref()?;
    let height = peek.height();
    let window_bottom = f32::from(window.viewport_size().height) - theme::STATUS_BAR_HEIGHT;
    let caret = app.active_entry().and_then(|e| e.page.caret_bounds(cx));
    let top = match caret {
        Some(caret) => {
            let below = f32::from(caret.bottom());
            // No room below: above the caret line.
            if below + height > window_bottom {
                (f32::from(caret.top()) - height).max(theme::TITLE_STRIP_HEIGHT)
            } else {
                below
            }
        }
        // The caret is scrolled out of view, or the Page cannot tell where it is.
        None => theme::TITLE_STRIP_HEIGHT + 8.,
    };
    let left = if app.shelf.open {
        theme::SHELF_WIDTH
    } else {
        0.
    };
    let right = if app.details.open {
        theme::DETAILS_WIDTH
    } else {
        0.
    };
    let colors = cx.theme().clone();
    let faint = theme::faint(cx);
    let bar = |text: String| {
        h_flex()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .px_3()
            .text_size(px(12.))
            .text_color(colors.muted_foreground)
            .child(text)
    };
    let rows = peek.rows.iter().enumerate().map(|(ix, row)| {
        h_flex()
            .id(("peek-row", ix))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px_3()
            .gap_3()
            .cursor_pointer()
            .when(ix == peek.selected, |this| this.bg(colors.list_active))
            .hover(|s| s.bg(colors.list_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_peek_row(ix, window, cx)))
            .child(
                div()
                    .w(px(220.))
                    .flex_none()
                    .truncate()
                    .text_color(faint)
                    .child(short_place(&row.path, row.line)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(colors.mono_font_family.clone())
                    .child(row.preview.clone()),
            )
    });
    let show_all = peek.all.as_ref().map(|(_, all)| {
        bar(format!("Show all {} in References", thousands(all.len())))
            .id("peek-all")
            .cursor_pointer()
            .text_color(colors.link)
            .on_click(cx.listener(|this, _, window, cx| this.peek_to_references(window, cx)))
    });
    Some(
        v_flex()
            .id("peek")
            .track_focus(&app.peek_focus)
            .absolute()
            .top(px(top))
            .left(px(left + 24.))
            .right(px(right + 24.))
            .bg(colors.popover)
            .border_1()
            .border_color(colors.border)
            .rounded_md()
            .shadow_lg()
            .overflow_hidden()
            .text_size(px(12.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(TasApp::on_peek_key))
            .child(bar(peek.title.clone()))
            .children(rows)
            .when(peek.rows.is_empty(), |this| {
                this.child(bar("No usages".into()))
            })
            .children(show_all)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(line: u32) -> Location {
        Location {
            path: "a.rs".into(),
            range: 0..0,
            line,
            preview: String::new(),
            source: Source::Index,
            confidence: 1.0,
        }
    }

    #[test]
    fn usages_show_ten_and_keep_all() {
        let peek = Peek::usages("open".into(), (0..1234).map(location).collect());
        assert_eq!(peek.rows.len(), ROWS);
        assert_eq!(peek.rows[9].line, 9);
        assert_eq!(peek.title, "Usages of open · 1,234 found");
        assert_eq!(peek.all.unwrap().1.len(), 1234);
        let few = Peek::usages("x".into(), vec![location(3)]);
        assert_eq!(few.rows.len(), 1);
        let capped = Peek::usages("x".into(), (0..5000).map(location).collect());
        assert_eq!(capped.title, "Usages of x · 5,000+ found");
    }

    #[test]
    fn definition_takes_the_lines_from_its_start() {
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let peek = Peek::definition("f", "a.rs", 25, &text);
        assert_eq!(peek.rows.len(), 5);
        assert_eq!(peek.rows[0].line, 25);
        assert_eq!(peek.rows[0].preview, "line 25");
        assert_eq!(Peek::definition("f", "a.rs", 0, &text).rows.len(), ROWS);
        assert!(Peek::definition("f", "a.rs", 99, &text).rows.is_empty());
    }

    #[test]
    fn places_keep_the_name_and_line() {
        assert_eq!(short_place("a.rs", 0), "a.rs:1");
        assert_eq!(short_place("src/a.rs", 4), "src/a.rs:5");
        assert_eq!(short_place("src/crates/x/src/a.rs", 61), "…/src/a.rs:62");
    }

    #[test]
    fn selection_wraps() {
        let mut peek = Peek::usages("x".into(), (0..3).map(location).collect());
        peek.step(true);
        assert_eq!(peek.selected, 2);
        peek.step(false);
        assert_eq!(peek.selected, 0);
    }
}
