//! The Command bar (⌘K): one input for files, symbols and definitions; the Stack list (⌘E) uses
//! the same overlay. Queries run on the background executor; the newest wins.

use crate::app::{Ws, lock};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, Render, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use tas_index::Source;
use tas_workspace::{Location, SymbolHit};

const LIMIT: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub enum PaletteMode {
    QuickOpen,
    Symbols,
    /// Definitions of a name, asked from a file.
    Definitions(String, String),
    /// The open documents, most recent first.
    Stack,
}

impl PaletteMode {
    /// The list is made once; the input then filters it.
    fn is_fixed(&self) -> bool {
        matches!(self, Self::Definitions(..) | Self::Stack)
    }
}

pub enum PaletteEvent {
    Open { path: String, line: Option<u32> },
    Dismiss,
}

/// One result row.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// `syntax 100%`, `function · index 70%`, …
    pub badge: Option<String>,
    pub path: String,
    pub line: Option<u32>,
    pub score: f32,
}

impl Item {
    pub fn from_path(path: String) -> Self {
        Self {
            label: path.rsplit('/').next().unwrap_or(&path).to_owned(),
            detail: path.clone(),
            badge: None,
            path,
            line: None,
            score: 0.,
        }
    }

    fn from_location(loc: &Location) -> Self {
        Self {
            label: format!("{}:{}", loc.path, loc.line + 1),
            detail: loc.preview.clone(),
            badge: Some(source_badge(loc.source, loc.confidence)),
            path: loc.path.clone(),
            line: Some(loc.line),
            score: loc.confidence,
        }
    }

    fn from_symbol(hit: &SymbolHit) -> Self {
        Self {
            badge: Some(format!(
                "{} · {}",
                hit.kind,
                source_badge(hit.location.source, hit.location.confidence)
            )),
            label: hit.qualified_name.clone(),
            detail: format!(
                "{}:{} · {}",
                hit.location.path,
                hit.location.line + 1,
                hit.location.preview
            ),
            ..Self::from_location(&hit.location)
        }
    }
}

pub fn source_badge(source: Source, confidence: f32) -> String {
    let name = match source {
        Source::Syntax => "syntax",
        Source::Index => "index",
    };
    format!("{name} {:.0}%", confidence.clamp(0., 1.) * 100.)
}

/// Keeps the items whose label or detail contains every word of `query` (case-insensitive),
/// best score first; ties keep their order.
pub fn filter_items(items: &[Item], query: &str) -> Vec<Item> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut kept: Vec<Item> = items
        .iter()
        .filter(|item| {
            let hay = format!("{} {}", item.label, item.detail).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .cloned()
        .collect();
    kept.sort_by(|a, b| b.score.total_cmp(&a.score));
    kept
}

fn run_query(ws: &Ws, mode: &PaletteMode, text: &str) -> Vec<Item> {
    let ws = lock(ws);
    match mode {
        PaletteMode::QuickOpen => ws
            .quick_open(text, LIMIT)
            .into_iter()
            .map(Item::from_path)
            .collect(),
        PaletteMode::Symbols => ws
            .find_symbols(text, LIMIT)
            .iter()
            .map(Item::from_symbol)
            .collect(),
        PaletteMode::Definitions(name, from) => ws
            .definitions(name, Some(from))
            .iter()
            .map(Item::from_symbol)
            .collect(),
        PaletteMode::Stack => Vec::new(),
    }
}

pub struct Palette {
    ws: Option<Ws>,
    mode: PaletteMode,
    input: Entity<InputState>,
    /// All results of a fixed-mode query, filtered by the input.
    fixed: Vec<Item>,
    items: Vec<Item>,
    selected: usize,
    query_task: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<PaletteEvent> for Palette {}

impl Palette {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.query(window, cx),
                InputEvent::PressEnter { .. } => this.confirm(cx),
                _ => {}
            });
        Self {
            ws: None,
            mode: PaletteMode::QuickOpen,
            input,
            fixed: Vec::new(),
            items: Vec::new(),
            selected: 0,
            query_task: Task::ready(()),
            _subscription: subscription,
        }
    }

    pub fn set_workspace(&mut self, ws: Ws) {
        self.ws = Some(ws);
    }

    pub fn open(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match &mode {
            PaletteMode::QuickOpen => "Open a file by name".to_owned(),
            PaletteMode::Symbols => "Go to symbol".to_owned(),
            PaletteMode::Definitions(name, _) => format!("Definitions of {name}"),
            PaletteMode::Stack => "Open documents".to_owned(),
        };
        self.mode = mode;
        self.fixed.clear();
        self.items.clear();
        self.selected = 0;
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(placeholder, window, cx);
            input.focus(window, cx);
        });
        if self.mode == PaletteMode::Stack {
            self.query_task = Task::ready(());
        } else if self.mode.is_fixed() {
            self.fetch(String::new(), window, cx);
        } else {
            self.query(window, cx);
        }
    }

    /// The Stack list. The second row is selected, so ⌘E Enter goes back.
    pub fn open_stack(&mut self, items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) {
        self.open(PaletteMode::Stack, window, cx);
        self.selected = usize::from(items.len() > 1);
        self.items.clone_from(&items);
        self.fixed = items;
        cx.notify();
    }

    fn query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode.is_fixed() {
            self.apply_filter(cx);
            return;
        }
        let text = self.input.read(cx).value().trim().to_owned();
        if text.is_empty() && self.mode != PaletteMode::QuickOpen {
            self.items.clear();
            cx.notify();
            return;
        }
        self.fetch(text, window, cx);
    }

    /// Runs the query of the current mode in the background; replaces any running one.
    fn fetch(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.clone() else { return };
        let mode = self.mode.clone();
        self.query_task = cx.spawn_in(window, async move |this, cx| {
            let items = cx
                .background_executor()
                .spawn(async move { run_query(&ws, &mode, &text) })
                .await;
            this.update(cx, |this, cx| {
                if this.mode.is_fixed() {
                    this.fixed = items;
                    this.apply_filter(cx);
                } else {
                    this.items = items;
                    this.selected = 0;
                    cx.notify();
                }
            })
            .ok();
        });
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        self.items = filter_items(&self.fixed, &query);
        self.selected = 0;
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(item) = self.items.get(self.selected) {
            cx.emit(PaletteEvent::Open {
                path: item.path.clone(),
                line: item.line,
            });
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.items.len();
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PaletteEvent::Dismiss),
            "down" if count > 0 => self.selected = (self.selected + 1) % count,
            "up" if count > 0 => self.selected = (self.selected + count - 1) % count,
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rows = self.items.iter().enumerate().map(|(ix, item)| {
            h_flex()
                .id(("item", ix))
                .px_3()
                .py_1()
                .gap_2()
                .justify_between()
                .cursor_pointer()
                .when(ix == self.selected, |this| this.bg(theme.list_active))
                .hover(|s| s.bg(theme.list_hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = ix;
                    this.confirm(cx);
                }))
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(item.label.clone()))
                        .child(
                            div()
                                .text_xs()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .child(item.detail.clone()),
                        ),
                )
                .children(item.badge.clone().map(|badge| {
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded_sm()
                        .text_xs()
                        .bg(theme.secondary)
                        .text_color(theme.secondary_foreground)
                        .child(badge)
                }))
        });
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(72.))
            .bg(theme.overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismiss)),
            )
            .child(
                v_flex()
                    .id("palette")
                    .w(px(680.))
                    .max_h(px(480.))
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_lg()
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(div().p_2().child(Input::new(&self.input)))
                    .child(
                        v_flex()
                            .id("palette-items")
                            .flex_1()
                            .overflow_y_scroll()
                            .pb_1()
                            .children(rows),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, detail: &str, score: f32) -> Item {
        Item {
            label: label.into(),
            detail: detail.into(),
            badge: None,
            path: label.into(),
            line: None,
            score,
        }
    }

    #[test]
    fn filter_matches_all_words_and_ranks_by_score() {
        let items = [
            item("src/a.rs:3", "fn open()", 0.5),
            item("src/b.rs:9", "Index::open(root)", 1.0),
            item("notes/x.md:1", "close", 0.9),
        ];
        let kept = filter_items(&items, "OPEN");
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].label, "src/b.rs:9");
        assert_eq!(filter_items(&items, "src open").len(), 2);
        assert_eq!(filter_items(&items, "").len(), 3);
        assert!(filter_items(&items, "nothing").is_empty());
    }

    #[test]
    fn badges() {
        assert_eq!(source_badge(Source::Syntax, 1.0), "syntax 100%");
        assert_eq!(source_badge(Source::Index, 0.704), "index 70%");
        assert_eq!(source_badge(Source::Index, 3.0), "index 100%");
    }
}
