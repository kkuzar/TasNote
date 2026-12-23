//! The CommandBar (⌘K): one input; its first characters (the Jump prefixes) say what to look for.
//! The Stack list (⌘E) and a list of definitions (F12) use the same overlay. Queries run on the
//! background executor; the newest wins.

use crate::app::{Ws, lock};
use crate::*;
use gpui::{
    Action, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, Render, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{
    Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp, Position,
};
use gpui_component::kbd::Kbd;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use tas_index::Source;
use tas_workspace::{Location, SymbolHit};

/// Rows shown.
const LIMIT: usize = 50;
/// Matches counted: more shows as "1,000+".
const CAP: usize = 1000;

const LEGEND: [(&str, &str); 6] = [
    ("@", "symbols"),
    ("/", "text"),
    (":", "line"),
    ("0x", "offset"),
    ("#", "tags"),
    (">", "commands"),
];

type MakeAction = fn() -> Box<dyn Action>;

/// The `>` list.
const COMMANDS: &[(&str, MakeAction)] = &[
    ("New Note", || Box::new(NewNote)),
    ("New Vault…", || Box::new(NewVault)),
    ("Open File…", || Box::new(OpenFile)),
    ("Open Folder…", || Box::new(OpenFolder)),
    ("Save", || Box::new(Save)),
    ("Close Document", || Box::new(CloseDocument)),
    ("Go to Symbol", || Box::new(GoToSymbol)),
    ("Go to Definition", || Box::new(GoToDefinition)),
    ("Peek Usages", || Box::new(PeekUsages)),
    ("Find Usages", || Box::new(FindUsages)),
    ("Search in Project", || Box::new(SearchText)),
    ("Stack List", || Box::new(StackList)),
    ("Toggle Shelf", || Box::new(ToggleShelf)),
    ("Toggle Details", || Box::new(ToggleDetails)),
    ("Toggle Live View", || Box::new(ToggleLive)),
    ("Toggle Bytes View", || Box::new(ToggleBytes)),
    ("Follow System Theme", || Box::new(ThemeSystem)),
    ("Dark Theme", || Box::new(ThemeDark)),
    ("Light Theme", || Box::new(ThemeLight)),
    ("Sync Now", || Box::new(SyncNow)),
    ("Settings…", || Box::new(OpenSettings)),
    ("Open in External IDE", || Box::new(OpenExternal)),
    ("Check for Updates…", || Box::new(CheckForUpdates)),
    ("Quit TasNote", || Box::new(Quit)),
];

/// What the input asks for, by its Jump prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump<'a> {
    Files(&'a str),
    Symbols(&'a str),
    Text(&'a str),
    /// 1-based line and column; `None` while what follows `:` is not a position.
    Line(Option<(u32, Option<u32>)>),
    /// `None` while what follows `0x` is not a hex offset.
    Offset(Option<u64>),
    Tags(&'a str),
    Commands(&'a str),
}

pub fn parse(input: &str) -> Jump<'_> {
    let input = input.trim();
    if let Some(hex) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        return Jump::Offset(parse_offset(hex));
    }
    let mut chars = input.chars();
    let first = chars.next();
    let rest = chars.as_str().trim_start();
    match first {
        Some('@') => Jump::Symbols(rest),
        Some('/') => Jump::Text(rest),
        Some(':') => Jump::Line(parse_line(rest)),
        Some('#') => Jump::Tags(rest),
        Some('>') => Jump::Commands(rest),
        _ => Jump::Files(input),
    }
}

/// `120` or `120:5`, both 1-based.
fn parse_line(text: &str) -> Option<(u32, Option<u32>)> {
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u32>().ok())
            .flatten()
            .filter(|&n| n > 0)
    };
    match text.split_once(':') {
        None => Some((number(text)?, None)),
        // `120:` is still line 120 while the column is typed.
        Some((line, "")) => Some((number(line)?, None)),
        Some((line, column)) => Some((number(line)?, Some(number(column)?))),
    }
}

fn parse_offset(hex: &str) -> Option<u64> {
    hex.bytes()
        .all(|b| b.is_ascii_hexdigit())
        .then(|| u64::from_str_radix(hex, 16).ok())
        .flatten()
}

/// `2481` → `2,481`.
pub fn thousands(n: usize) -> String {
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

/// "SYMBOLS · 6 of 2,481"; a total at the cap says "+".
fn header(group: &str, shown: usize, total: usize, cap: usize) -> String {
    let more = if total >= cap { "+" } else { "" };
    format!(
        "{group} · {} of {}{more}",
        thousands(shown),
        thousands(total)
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum BarMode {
    /// Jump prefixes.
    Jump,
    /// Definitions of a name, asked from a file.
    Definitions(String, String),
    /// The open documents, most recent first.
    Stack,
}

pub enum CommandBarEvent {
    Open {
        path: String,
        line: Option<u32>,
    },
    /// ⌥⏎: the result in a Peek.
    Peek {
        name: String,
        path: String,
        line: u32,
    },
    /// ⌘⏎: every result in Details › References.
    References {
        heading: String,
        locations: Vec<Location>,
    },
    /// 0-based, on the current Page.
    Goto {
        line: u32,
        column: u32,
    },
    Offset(u64),
    Tag(String),
    Command(Box<dyn Action>),
    Dismiss,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A file, at a place when the result has one.
    Place {
        path: String,
        location: Option<Location>,
    },
    Goto {
        line: u32,
        column: u32,
    },
    Offset(u64),
    Tag(String),
    /// Index into [`COMMANDS`].
    Command(usize),
}

/// One result row.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// `syntax 100%`, `function · index 70%`, …
    pub badge: Option<String>,
    pub target: Target,
}

impl Item {
    pub fn from_path(path: String) -> Self {
        Self {
            label: path.rsplit('/').next().unwrap_or(&path).to_owned(),
            detail: path.clone(),
            badge: None,
            target: Target::Place {
                path,
                location: None,
            },
        }
    }

    fn from_location(loc: Location) -> Self {
        Self {
            label: format!("{}:{}", loc.path, loc.line + 1),
            detail: loc.preview.clone(),
            badge: Some(source_badge(loc.source, loc.confidence)),
            target: Target::Place {
                path: loc.path.clone(),
                location: Some(loc),
            },
        }
    }

    fn from_symbol(hit: SymbolHit) -> Self {
        let mut item = Self::from_location(hit.location);
        item.badge = item.badge.map(|b| format!("{} · {b}", hit.kind));
        item.detail = format!("{} · {}", item.label, item.detail);
        item.label = hit.qualified_name;
        item
    }

    fn simple(label: String, detail: impl Into<String>, target: Target) -> Self {
        Self {
            label,
            detail: detail.into(),
            badge: None,
            target,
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

/// Whether `hay` contains every word of `query`, without case.
fn matches(hay: &str, query: &str) -> bool {
    let hay = hay.to_lowercase();
    query
        .split_whitespace()
        .all(|w| hay.contains(&w.to_lowercase()))
}

#[derive(Debug, Default)]
struct Results {
    header: String,
    items: Vec<Item>,
    /// The index may miss files.
    partial: bool,
}

impl Results {
    /// The first [`LIMIT`] of `items`, counted under `group`.
    fn group(group: &str, mut items: Vec<Item>, cap: usize) -> Self {
        let total = items.len();
        items.truncate(LIMIT);
        Self {
            header: header(group, items.len(), total, cap),
            items,
            partial: false,
        }
    }

    fn hint(text: &str) -> Self {
        Self {
            header: text.to_owned(),
            ..Self::default()
        }
    }
}

/// The results that need no index: positions and commands.
fn local(jump: Jump) -> Option<Results> {
    let one = |group: &str, item| Results {
        header: group.to_owned(),
        items: vec![item],
        partial: false,
    };
    Some(match jump {
        Jump::Line(None) => Results::hint("LINE · type :line or :line:column"),
        Jump::Line(Some((line, column))) => {
            let label = match column {
                Some(column) => format!("Go to line {line}, column {column}"),
                None => format!("Go to line {line}"),
            };
            let target = Target::Goto {
                line: line - 1,
                column: column.map_or(0, |c| c - 1),
            };
            one("LINE", Item::simple(label, "current document", target))
        }
        Jump::Offset(None) => Results::hint("OFFSET · type 0x and hex digits"),
        Jump::Offset(Some(offset)) => {
            let label = format!("Go to offset 0x{offset:X}");
            let detail = format!("byte {}", thousands(offset as usize));
            one(
                "OFFSET",
                Item::simple(label, detail, Target::Offset(offset)),
            )
        }
        Jump::Commands(query) => {
            let items = COMMANDS
                .iter()
                .enumerate()
                .filter(|(_, (name, _))| matches(name, query))
                .map(|(ix, (name, _))| Item::simple((*name).to_owned(), "", Target::Command(ix)))
                .collect();
            Results::group("COMMANDS", items, usize::MAX)
        }
        _ => return None,
    })
}

/// The results from the index. Runs on a background thread.
fn run_query(ws: &Ws, text: &str) -> Results {
    let jump = parse(text);
    if let Some(results) = local(jump) {
        return results;
    }
    let ws = lock(ws);
    let mut results = match jump {
        Jump::Files(query) => Results::group(
            "FILES",
            ws.quick_open(query, CAP)
                .into_iter()
                .map(Item::from_path)
                .collect(),
            CAP,
        ),
        Jump::Symbols("") => Results::hint("SYMBOLS · type a name"),
        Jump::Symbols(query) => Results::group(
            "SYMBOLS",
            ws.find_symbols(query, CAP)
                .into_iter()
                .map(Item::from_symbol)
                .collect(),
            CAP,
        ),
        Jump::Text("") => Results::hint("TEXT · type words to search"),
        // Only the first hits: the Shelf's Search view has the long list.
        Jump::Text(query) => Results::group(
            "TEXT",
            ws.search(query, LIMIT)
                .into_iter()
                .map(Item::from_location)
                .collect(),
            LIMIT,
        ),
        Jump::Tags(query) => Results::group(
            "TAGS",
            ws.tags()
                .into_iter()
                .filter(|(tag, _)| matches(tag, query))
                .map(|(tag, uses)| {
                    let detail = format!("{} uses", thousands(uses));
                    Item::simple(format!("#{tag}"), detail, Target::Tag(tag))
                })
                .collect(),
            usize::MAX,
        ),
        _ => Results::default(),
    };
    results.partial = ws.index_state().is_partial();
    results
}

pub struct CommandBar {
    ws: Option<Ws>,
    mode: BarMode,
    input: Entity<InputState>,
    /// All items of a fixed mode, filtered by the input.
    fixed: Vec<Item>,
    results: Results,
    selected: usize,
    scroll: ScrollHandle,
    query_task: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<CommandBarEvent> for CommandBar {}

impl CommandBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.query(window, cx);
            }
        });
        Self {
            ws: None,
            mode: BarMode::Jump,
            input,
            fixed: Vec::new(),
            results: Results::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            query_task: Task::ready(()),
            _subscription: subscription,
        }
    }

    fn reset(
        &mut self,
        ws: Option<Ws>,
        mode: BarMode,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let placeholder = match &mode {
            BarMode::Jump => "Files, or a prefix from below".to_owned(),
            BarMode::Definitions(name, _) => format!("Definitions of {name}"),
            BarMode::Stack => "Open documents".to_owned(),
        };
        self.ws = ws;
        self.mode = mode;
        self.fixed.clear();
        self.results = Results::default();
        self.selected = 0;
        self.query_task = Task::ready(());
        let end = u32::try_from(text.len()).unwrap_or(0);
        let text = text.to_owned();
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_placeholder(placeholder, window, cx);
            input.set_cursor_position(Position::new(0, end), window, cx);
        });
    }

    /// The folder finished opening while the bar was up.
    pub fn set_workspace(&mut self, ws: Ws, window: &mut Window, cx: &mut Context<Self>) {
        self.ws = Some(ws);
        self.query(window, cx);
    }

    /// Opens with `prefix` typed (`""` for files, `"@"` for symbols).
    pub fn open(
        &mut self,
        ws: Option<Ws>,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset(ws, BarMode::Jump, prefix, window, cx);
        self.query(window, cx);
    }

    /// The definitions of `name`, asked from the file `from`.
    pub fn open_definitions(
        &mut self,
        ws: Ws,
        name: String,
        from: String,
        hits: Vec<SymbolHit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = BarMode::Definitions(name, from);
        self.reset(Some(ws), mode, "", window, cx);
        self.fixed = hits.into_iter().map(Item::from_symbol).collect();
        self.apply_filter(cx);
    }

    /// The Stack list. The second row is selected, so ⌘E Enter goes back.
    pub fn open_stack(&mut self, items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(None, BarMode::Stack, "", window, cx);
        let second = usize::from(items.len() > 1);
        self.fixed = items;
        self.apply_filter(cx);
        self.selected = second;
    }

    fn query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != BarMode::Jump {
            self.apply_filter(cx);
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if let Some(results) = local(parse(&text)) {
            self.query_task = Task::ready(());
            self.show(results, cx);
            return;
        }
        let Some(ws) = self.ws.clone() else {
            self.query_task = Task::ready(());
            self.show(Results::hint("Open a folder or a vault to search"), cx);
            return;
        };
        // Enter must not act on a row of the previous prefix.
        if matches!(
            self.results.items.first().map(|i| &i.target),
            Some(Target::Goto { .. } | Target::Offset(_) | Target::Command(_))
        ) {
            self.results.items.clear();
        }
        self.query_task = cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { run_query(&ws, &text) })
                .await;
            this.update(cx, |this, cx| this.show(results, cx)).ok();
        });
    }

    fn show(&mut self, results: Results, cx: &mut Context<Self>) {
        self.results = results;
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value();
        let group = match self.mode {
            BarMode::Stack => "OPEN",
            _ => "DEFINITIONS",
        };
        let items = self
            .fixed
            .iter()
            .filter(|i| matches(&format!("{} {}", i.label, i.detail), &query))
            .cloned()
            .collect();
        let results = Results::group(group, items, usize::MAX);
        self.show(results, cx);
    }

    fn selected_item(&self) -> Option<&Item> {
        self.results.items.get(self.selected)
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.selected_item() else {
            return;
        };
        cx.emit(match &item.target {
            Target::Place { path, location } => CommandBarEvent::Open {
                path: path.clone(),
                line: location.as_ref().map(|l| l.line),
            },
            &Target::Goto { line, column } => CommandBarEvent::Goto { line, column },
            &Target::Offset(offset) => CommandBarEvent::Offset(offset),
            Target::Tag(tag) => CommandBarEvent::Tag(tag.clone()),
            &Target::Command(ix) => CommandBarEvent::Command(COMMANDS[ix].1()),
        });
    }

    fn peek(&mut self, cx: &mut Context<Self>) {
        if let Some(Item {
            label,
            target: Target::Place { path, location },
            ..
        }) = self.selected_item()
        {
            cx.emit(CommandBarEvent::Peek {
                name: label.clone(),
                path: path.clone(),
                line: location.as_ref().map_or(0, |l| l.line),
            });
        }
    }

    fn all_to_references(&mut self, cx: &mut Context<Self>) {
        let locations: Vec<Location> = self
            .results
            .items
            .iter()
            .filter_map(|i| match &i.target {
                Target::Place { location, .. } => location.clone(),
                _ => None,
            })
            .collect();
        if !locations.is_empty() {
            cx.emit(CommandBarEvent::References {
                heading: self.input.read(cx).value().to_string(),
                locations,
            });
        }
    }

    fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        let count = self.results.items.len();
        if count > 0 {
            let by = if back { count - 1 } else { 1 };
            self.selected = (self.selected + by) % count;
            self.scroll.scroll_to_item(self.selected);
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "enter" && event.keystroke.modifiers.alt {
            cx.stop_propagation();
            self.peek(cx);
        }
    }
}

impl Render for CommandBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let faint = crate::theme::faint(cx);
        let rows: Vec<_> = self
            .results
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let keys = match item.target {
                    Target::Command(c) => {
                        Kbd::binding_for_action(COMMANDS[c].1().as_ref(), None, window)
                    }
                    _ => None,
                };
                h_flex()
                    .id(("item", ix))
                    .flex_none()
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
                            .when(!item.detail.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(muted)
                                        .child(item.detail.clone()),
                                )
                            }),
                    )
                    .children(keys)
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
            })
            .collect();
        let legend = (self.mode == BarMode::Jump).then(|| {
            h_flex()
                .flex_none()
                .px_3()
                .pb_1p5()
                .gap_3()
                .text_xs()
                .text_color(faint)
                .children(LEGEND.map(|(prefix, what)| {
                    h_flex()
                        .gap_1()
                        .child(div().text_color(theme.primary).child(prefix))
                        .child(what)
                }))
        });
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .bg(theme.overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(CommandBarEvent::Dismiss)),
            )
            .child(
                v_flex()
                    .id("command-bar")
                    .w(px(680.))
                    .max_h(px(520.))
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_lg()
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // The input binds these keys and keeps them; take them first.
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        cx.stop_propagation();
                        this.step(true, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        cx.stop_propagation();
                        this.step(false, cx);
                    }))
                    .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                        cx.stop_propagation();
                        cx.emit(CommandBarEvent::Dismiss);
                    }))
                    .capture_action(cx.listener(|this, enter: &Enter, _, cx| {
                        cx.stop_propagation();
                        if enter.secondary {
                            this.all_to_references(cx);
                        } else {
                            this.confirm(cx);
                        }
                    }))
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(div().p_2().child(Input::new(&self.input)))
                    .children(legend)
                    .child(
                        h_flex()
                            .flex_none()
                            .px_3()
                            .py_1()
                            .justify_between()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(muted)
                            .child(self.results.header.clone())
                            .when(self.results.partial, |this| {
                                this.child(div().text_color(theme.warning).child("partial"))
                            }),
                    )
                    .child(
                        v_flex()
                            .id("command-bar-items")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(faint)
                            .child("⏎ open · ⌥⏎ open in Peek · ⌘⏎ all in Details › References"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seven_prefixes() {
        assert_eq!(parse("main.rs"), Jump::Files("main.rs"));
        assert_eq!(parse("@resolve"), Jump::Symbols("resolve"));
        assert_eq!(parse("/ fn open"), Jump::Text("fn open"));
        assert_eq!(parse(":120"), Jump::Line(Some((120, None))));
        assert_eq!(parse("0x1aF"), Jump::Offset(Some(0x1af)));
        assert_eq!(parse("#todo"), Jump::Tags("todo"));
        assert_eq!(parse(">save"), Jump::Commands("save"));
    }

    #[test]
    fn prefix_edges() {
        assert_eq!(parse(""), Jump::Files(""));
        assert_eq!(parse("@"), Jump::Symbols(""));
        assert_eq!(parse("/"), Jump::Text(""));
        assert_eq!(parse("  @x  "), Jump::Symbols("x"));
        // Only the first character is a prefix; `0` alone is a file name.
        assert_eq!(parse("a@b"), Jump::Files("a@b"));
        assert_eq!(parse("0"), Jump::Files("0"));
        assert_eq!(parse("src/a.rs"), Jump::Files("src/a.rs"));
        assert_eq!(parse("été"), Jump::Files("été"));
        assert_eq!(parse("0x"), Jump::Offset(None));
        assert_eq!(parse("0xZZ"), Jump::Offset(None));
        assert_eq!(parse("0x+1"), Jump::Offset(None));
        assert_eq!(parse("0XFF"), Jump::Offset(Some(255)));
        assert_eq!(parse("0xffffffffffffffff"), Jump::Offset(Some(u64::MAX)));
        assert_eq!(parse("0x10000000000000000"), Jump::Offset(None));
    }

    #[test]
    fn line_and_column() {
        assert_eq!(parse(":120:5"), Jump::Line(Some((120, Some(5)))));
        assert_eq!(parse(":120:"), Jump::Line(Some((120, None))));
        for bad in [":", ":abc", ":0", ":1:0", ":1:2:3", ":-1", ":+1", "::5"] {
            assert_eq!(parse(bad), Jump::Line(None), "{bad}");
        }
        assert_eq!(parse(":99999999999"), Jump::Line(None));
        // The row carries 0-based numbers for the Page.
        let goto = local(parse(":120:5")).unwrap();
        assert_eq!(
            goto.items[0].target,
            Target::Goto {
                line: 119,
                column: 4
            }
        );
        assert!(local(parse(":abc")).unwrap().items.is_empty());
        assert!(local(parse("@x")).is_none());
    }

    #[test]
    fn commands_filter_and_count() {
        let all = local(Jump::Commands("")).unwrap();
        assert_eq!(all.items.len(), COMMANDS.len());
        let theme = local(Jump::Commands("theme DARK")).unwrap();
        assert_eq!(theme.items.len(), 1);
        assert_eq!(theme.header, "COMMANDS · 1 of 1");
    }

    #[test]
    fn group_header_counts() {
        assert_eq!(header("SYMBOLS", 6, 2481, CAP * 5), "SYMBOLS · 6 of 2,481");
        let items = (0..CAP).map(|i| Item::from_path(i.to_string())).collect();
        let group = Results::group("FILES", items, CAP);
        assert_eq!(group.items.len(), LIMIT);
        assert_eq!(group.header, "FILES · 50 of 1,000+");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn badges() {
        assert_eq!(source_badge(Source::Syntax, 1.0), "syntax 100%");
        assert_eq!(source_badge(Source::Index, 0.704), "index 70%");
        assert_eq!(source_badge(Source::Index, 3.0), "index 100%");
    }
}
