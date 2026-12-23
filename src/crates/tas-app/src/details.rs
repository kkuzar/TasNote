//! Details (right drawer, ⌘2), about the current document. DetailsViews: Outline, References,
//! Backlinks and Info.

use crate::app::TasApp;
use crate::shelf::{Row, hint, list, rows, segmented};
use crate::status_bar::size_label;
use crate::theme;
use gpui::{
    AnyElement, Context, IntoElement as _, ParentElement as _, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use tas_doc::Document;
use tas_workspace::{Location, SymbolHit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailsView {
    Outline,
    References,
    Backlinks,
    Inspector,
    Info,
}

/// The views of a document in Bytes.
const BYTE_VIEWS: &[(DetailsView, &str)] = &[
    (DetailsView::Inspector, "Inspector"),
    (DetailsView::Info, "Info"),
];

const VIEWS: &[(DetailsView, &str)] = &[
    (DetailsView::Outline, "Outline"),
    (DetailsView::References, "References"),
    (DetailsView::Backlinks, "Backlinks"),
    (DetailsView::Info, "Info"),
];

/// One outline row: a heading of a note or a symbol of a code file.
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    pub label: String,
    pub kind: String,
    pub depth: usize,
    /// 0-based line.
    pub line: u32,
}

pub struct Details {
    pub open: bool,
    pub view: DetailsView,
    pub outline: Vec<OutlineItem>,
    /// The word of the References view.
    pub word: Option<String>,
    /// The CommandBar input, when References holds its results.
    pub heading: Option<String>,
    pub references: Vec<Location>,
    pub backlinks: Vec<Location>,
}

impl Default for Details {
    fn default() -> Self {
        Self {
            open: false,
            view: DetailsView::Outline,
            outline: Vec::new(),
            word: None,
            heading: None,
            references: Vec::new(),
            backlinks: Vec::new(),
        }
    }
}

impl Details {
    /// Forgets the data of the last document.
    pub fn reset(&mut self) {
        self.outline.clear();
        self.backlinks.clear();
    }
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

pub fn line_of(source: &str, offset: usize) -> u32 {
    let end = offset.min(source.len());
    u32::try_from(
        source.as_bytes()[..end]
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
    )
    .unwrap_or(u32::MAX)
}

fn field(name: &'static str, value: String, cx: &Context<TasApp>) -> AnyElement {
    h_flex()
        .flex_none()
        .items_start()
        .px_3()
        .py_0p5()
        .gap_2()
        .text_size(px(12.))
        .child(
            div()
                .w(px(72.))
                .flex_none()
                .text_color(theme::faint(cx))
                .child(name),
        )
        .child(div().flex_1().min_w_0().child(value))
        .into_any_element()
}

fn info(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let Some(entry) = app.active_entry() else {
        return hint("No document", cx);
    };
    let mut children = vec![
        field("Path", entry.path.clone(), cx),
        field("Language", entry.kind.language.clone(), cx),
        field("Size", size_label(entry.page.len(cx) as u64), cx),
    ];
    if entry.mode != crate::editor::ModeChip::Bytes {
        children.push(field("Encoding", entry.encoding.label(), cx));
    }
    if let Some(doc) = &app.doc {
        if !doc.tags.is_empty() {
            let tags: Vec<_> = doc.tags.iter().map(|t| format!("#{t}")).collect();
            children.push(field("Tags", tags.join(" "), cx));
        }
        if !doc.tasks.is_empty() {
            let done = doc.tasks.iter().filter(|t| t.done).count();
            children.push(field(
                "Tasks",
                format!("{done} of {} done", doc.tasks.len()),
                cx,
            ));
            children.extend(rows(
                "doc-task",
                app.doc_tasks.iter().map(|(done, text, line)| Row {
                    label: format!("{} {text}", if *done { "☑" } else { "☐" }),
                    detail: String::new(),
                    indent: 0,
                    path: None,
                    line: *line,
                }),
                Some(&entry.path),
                cx,
            ));
        }
    }
    list("info", children, "", cx)
}

pub fn render(app: &TasApp, cx: &mut Context<TasApp>) -> AnyElement {
    let views = match app.active_entry().map(|e| e.mode) {
        Some(crate::editor::ModeChip::Bytes) => BYTE_VIEWS,
        _ => VIEWS,
    };
    let switch = segmented(views, app.details.view, TasApp::set_details_view, cx);
    let current = app.active_entry().map(|e| e.path.clone());
    let view = match app.details.view {
        DetailsView::Outline => {
            let items = rows(
                "outline",
                app.details.outline.iter().map(|item| Row {
                    label: item.label.clone(),
                    detail: item.kind.clone(),
                    indent: item.depth,
                    path: None,
                    line: item.line,
                }),
                current.as_deref(),
                cx,
            );
            list("outline", items, "No outline", cx)
        }
        DetailsView::References => {
            let items = rows(
                "reference",
                app.details.references.iter().map(Row::from_location),
                None,
                cx,
            );
            let title = app.details.word.clone().or(app.details.heading.clone());
            let empty = if title.is_some() {
                "No references"
            } else {
                "⇧F12 on a word lists its references"
            };
            v_flex()
                .size_full()
                .when_some(title, |this, word| {
                    this.child(
                        div()
                            .px_3()
                            .pt_2()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child(word),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(list("references", items, empty, cx)),
                )
                .into_any_element()
        }
        DetailsView::Backlinks => {
            let items = rows(
                "backlink",
                app.details.backlinks.iter().map(Row::from_location),
                None,
                cx,
            );
            list("backlinks", items, "No backlinks", cx)
        }
        DetailsView::Inspector => crate::inspector::render(app, cx),
        DetailsView::Info => info(app, cx),
    };
    v_flex()
        .w(px(theme::DETAILS_WIDTH))
        .h_full()
        .flex_none()
        .bg(cx.theme().sidebar)
        .border_l_1()
        .border_color(cx.theme().border)
        .child(switch)
        .child(div().flex_1().min_h_0().child(view))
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
