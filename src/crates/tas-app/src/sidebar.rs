//! Left sidebar: file tree, outline, backlinks, tags and tasks.

use crate::app::TasApp;
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
    px, uniform_list,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use tas_doc::Document;
use tas_workspace::{Location, SymbolHit, TaskHit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarMode {
    Files,
    Outline,
    Backlinks,
    Tags,
    Tasks,
}

impl SidebarMode {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Files, "Files"),
        (Self::Outline, "Outline"),
        (Self::Backlinks, "Links"),
        (Self::Tags, "Tags"),
        (Self::Tasks, "Tasks"),
    ];
}

/// One outline row: a heading of a note or a symbol of a code file.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    pub label: String,
    pub kind: String,
    pub depth: usize,
    /// 0-based line.
    pub line: u32,
}

#[derive(Default)]
pub struct SidebarData {
    pub outline: Vec<OutlineItem>,
    pub backlinks: Vec<Location>,
    pub tags: Vec<(String, usize)>,
    pub tasks: Vec<TaskHit>,
}

/// Headings of a parsed note, with lines computed from their byte ranges in `source`.
pub fn note_outline(doc: &Document, source: &str) -> Vec<OutlineItem> {
    let min_level = doc.headings.iter().map(|h| h.level).min().unwrap_or(1);
    doc.headings
        .iter()
        .map(|h| OutlineItem {
            label: h.text.clone(),
            kind: format!("h{}", h.level),
            depth: usize::from(h.level - min_level),
            line: line_of(source, h.range.start),
        })
        .collect()
}

/// Symbols of a code file; depth from the `::` nesting of the qualified name.
pub fn code_outline(symbols: &[SymbolHit]) -> Vec<OutlineItem> {
    symbols
        .iter()
        .map(|s| OutlineItem {
            label: s.name.clone(),
            kind: s.kind.clone(),
            depth: s.qualified_name.matches("::").count(),
            line: s.location.line,
        })
        .collect()
}

fn line_of(source: &str, offset: usize) -> u32 {
    let end = offset.min(source.len());
    u32::try_from(
        source.as_bytes()[..end]
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
    )
    .unwrap_or(u32::MAX)
}

pub fn badge(text: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    div()
        .px_1p5()
        .rounded_sm()
        .text_xs()
        .border_1()
        .border_color(color.opacity(0.5))
        .text_color(color)
        .child(text.into())
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let theme = cx.theme().clone();
    let switcher = h_flex()
        .px_1()
        .py_1()
        .gap_0p5()
        .border_b_1()
        .border_color(theme.sidebar_border)
        .children(SidebarMode::ALL.iter().map(|&(mode, label)| {
            let active = app.sidebar_mode == mode;
            div()
                .id(label)
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .text_xs()
                .cursor_pointer()
                .when(active, |this| {
                    this.bg(theme.sidebar_accent)
                        .text_color(theme.sidebar_accent_foreground)
                })
                .when(!active, |this| this.text_color(theme.muted_foreground))
                .hover(|s| s.bg(theme.sidebar_accent))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.set_sidebar_mode(mode, window, cx)),
                )
                .child(label)
        }));
    let active = app.active_tab().map(|t| t.path.as_str());
    let page = match app.sidebar_mode {
        SidebarMode::Files => render_tree(app, cx),
        SidebarMode::Outline => render_rows(
            "outline",
            app.sidebar.outline.iter().map(|item| Row {
                label: item.label.clone(),
                detail: item.kind.clone(),
                indent: item.depth,
                path: None,
                line: item.line,
            }),
            "No outline",
            active,
            cx,
        ),
        SidebarMode::Backlinks => render_rows(
            "backlinks",
            app.sidebar.backlinks.iter().map(|l| Row {
                label: l.path.clone(),
                detail: l.preview.clone(),
                indent: 0,
                path: Some(l.path.clone()),
                line: l.line,
            }),
            "No backlinks",
            active,
            cx,
        ),
        SidebarMode::Tags => render_tags(app, cx),
        SidebarMode::Tasks => render_rows(
            "tasks",
            app.sidebar.tasks.iter().map(|t| Row {
                label: format!("{} {}", if t.done { "☑" } else { "☐" }, t.text),
                detail: t.location.path.clone(),
                indent: 0,
                path: Some(t.location.path.clone()),
                line: t.location.line,
            }),
            "No open tasks",
            active,
            cx,
        ),
    };
    v_flex()
        .size_full()
        .bg(theme.sidebar)
        .text_color(theme.sidebar_foreground)
        .child(switcher)
        .child(div().flex_1().min_h_0().child(page))
        .into_any_element()
}

fn render_tree(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let entries = app.tree.clone();
    let active = app.active_tab().map(|t| t.path.clone());
    let expanded = app.expanded.clone();
    uniform_list(
        "tree",
        entries.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            let theme = cx.theme().clone();
            range
                .map(|ix| {
                    let entry = &entries[ix];
                    let selected = active.as_deref() == Some(entry.path.as_str());
                    let icon = match (entry.is_dir, expanded.contains(&entry.path)) {
                        (true, true) => "▾",
                        (true, false) => "▸",
                        (false, _) => " ",
                    };
                    let path = entry.path.clone();
                    let is_dir = entry.is_dir;
                    h_flex()
                        .id(("entry", ix))
                        .w_full()
                        .h(px(24.))
                        .pl(px(8. + 14. * entry.depth as f32))
                        .gap_1()
                        .text_sm()
                        .cursor_pointer()
                        .when(selected, |this| this.bg(theme.list_active))
                        .hover(|s| s.bg(theme.list_hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if is_dir {
                                this.toggle_folder(&path, window, cx);
                            } else {
                                this.open_file(&path, None, window, cx);
                            }
                        }))
                        .child(
                            div()
                                .w(px(10.))
                                .text_color(theme.muted_foreground)
                                .child(icon),
                        )
                        .child(entry.name.clone())
                })
                .collect()
        }),
    )
    .size_full()
    .into_any_element()
}

struct Row {
    label: String,
    detail: String,
    indent: usize,
    /// Target file; `None` means the active file.
    path: Option<String>,
    line: u32,
}

fn render_rows(
    id: &'static str,
    rows: impl Iterator<Item = Row>,
    empty: &'static str,
    active: Option<&str>,
    cx: &mut Context<TasApp>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let rows: Vec<_> = rows
        .enumerate()
        .filter_map(|(ix, row)| {
            let path = row.path.or_else(|| active.map(str::to_owned))?;
            let line = row.line;
            Some(
                v_flex()
                    .id((id, ix))
                    .px_2()
                    .py_0p5()
                    .pl(px(8. + 12. * row.indent as f32))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.list_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_file(&path, Some(line), window, cx)
                    }))
                    .child(div().text_sm().truncate().child(row.label))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(row.detail),
                    ),
            )
        })
        .collect();
    if rows.is_empty() {
        return empty_page(empty, theme.muted_foreground);
    }
    v_flex()
        .id(id)
        .size_full()
        .overflow_y_scroll()
        .children(rows)
        .into_any_element()
}

fn render_tags(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let theme = cx.theme().clone();
    if app.sidebar.tags.is_empty() {
        return empty_page("No tags", theme.muted_foreground);
    }
    h_flex()
        .id("tags")
        .p_2()
        .gap_1()
        .flex_wrap()
        .overflow_y_scroll()
        .children(
            app.sidebar
                .tags
                .iter()
                .map(|(tag, count)| badge(format!("#{tag} {count}"), theme.primary)),
        )
        .into_any_element()
}

fn empty_page(text: &'static str, color: Hsla) -> AnyElement {
    div()
        .p_3()
        .text_sm()
        .text_color(color)
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tas_doc::Heading;

    #[test]
    fn note_outline_lines_and_depth() {
        let source = "# Title\n\ntext\n\n## Part\n";
        let doc = Document {
            headings: vec![
                Heading {
                    level: 1,
                    text: "Title".into(),
                    anchor: "title".into(),
                    range: 0..7,
                },
                Heading {
                    level: 2,
                    text: "Part".into(),
                    anchor: "part".into(),
                    range: 15..22,
                },
            ],
            ..Document::default()
        };
        let outline = note_outline(&doc, source);
        assert_eq!(outline[0].line, 0);
        assert_eq!(outline[1].line, 4);
        assert_eq!((outline[0].depth, outline[1].depth), (0, 1));
        assert_eq!(outline[1].kind, "h2");
    }
}
