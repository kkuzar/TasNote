//! Live preview: draws the `tas_doc` block tree with GPUI elements.
//!
//! The document is parsed on the background executor (see `TasApp::schedule_preview`);
//! this module only lays out the result. Inline content is flattened into one string with
//! styled spans, so a paragraph is one `InteractiveText` with clickable link ranges.

use crate::app::TasApp;
use crate::mermaid;
use gpui::{
    AnyElement, App, Context, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveElement as _,
    InteractiveText, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, StyledText, UnderlineStyle,
    WeakEntity, Window, div, img, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, Theme, h_flex, v_flex};
use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use tas_doc::{Block, BlockKind, Callout, Inline, ListItem};

/// Style marks of a flattened text span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    pub math: bool,
    pub link: bool,
}

/// Inline content as one string: non-overlapping styled spans, link ranges and images.
#[derive(Debug, Default, PartialEq)]
pub struct Flat {
    pub text: String,
    pub spans: Vec<(Range<usize>, Marks)>,
    /// Range in `text`, target, wiki.
    pub links: Vec<(Range<usize>, String, bool)>,
    /// `src`, `alt`; drawn below the text.
    pub images: Vec<(String, String)>,
}

pub fn flatten(inlines: &[Inline]) -> Flat {
    let mut flat = Flat::default();
    push_inlines(&mut flat, inlines, Marks::default());
    flat
}

fn push_inlines(flat: &mut Flat, inlines: &[Inline], marks: Marks) {
    for inline in inlines {
        match inline {
            Inline::Text(text) => push_text(flat, text, marks),
            Inline::Code(code) => push_text(
                flat,
                code,
                Marks {
                    code: true,
                    ..marks
                },
            ),
            Inline::Math(math) => push_text(
                flat,
                math,
                Marks {
                    math: true,
                    ..marks
                },
            ),
            Inline::Emphasis(children) => push_inlines(
                flat,
                children,
                Marks {
                    emphasis: true,
                    ..marks
                },
            ),
            Inline::Strong(children) => push_inlines(
                flat,
                children,
                Marks {
                    strong: true,
                    ..marks
                },
            ),
            Inline::Strike(children) => push_inlines(
                flat,
                children,
                Marks {
                    strike: true,
                    ..marks
                },
            ),
            Inline::Link {
                target,
                wiki,
                children,
            } => {
                let start = flat.text.len();
                push_inlines(
                    flat,
                    children,
                    Marks {
                        link: true,
                        ..marks
                    },
                );
                if flat.text.len() == start {
                    push_text(
                        flat,
                        target,
                        Marks {
                            link: true,
                            ..marks
                        },
                    );
                }
                flat.links
                    .push((start..flat.text.len(), target.clone(), *wiki));
            }
            Inline::Image { src, alt } => flat.images.push((src.clone(), alt.clone())),
            Inline::LineBreak => flat.text.push('\n'),
        }
    }
}

fn push_text(flat: &mut Flat, text: &str, marks: Marks) {
    let start = flat.text.len();
    flat.text.push_str(text);
    if marks != Marks::default() && !text.is_empty() {
        flat.spans.push((start..flat.text.len(), marks));
    }
}

/// `sym:path::name` → (`path`, `name`).
pub fn parse_sym_link(target: &str) -> Option<(&str, &str)> {
    let rest = target.strip_prefix("sym:")?;
    rest.split_once("::")
        .filter(|(path, name)| !path.is_empty() && !name.is_empty())
}

/// The last `::` segment of a qualified name.
pub fn last_segment(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Resolves a relative link of the note at `from` (both relative to the root, `/`-separated).
/// `/x` is relative to the root. Returns `None` when the link leaves the root.
pub fn resolve_relative(from: &str, target: &str) -> Option<String> {
    let target = target.split('#').next()?.replace("%20", " ");
    if target.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = match target.strip_prefix('/') {
        Some(_) => Vec::new(),
        None => from.split('/').collect::<Vec<_>>().split_last()?.1.to_vec(),
    };
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

struct Ctx {
    app: WeakEntity<TasApp>,
    /// Folder of the active note, for relative image paths.
    base_dir: Option<PathBuf>,
    dark: bool,
    next_id: Cell<usize>,
}

impl Ctx {
    fn id(&self) -> usize {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }
}

pub fn render(app: &TasApp, window: &mut Window, cx: &mut Context<TasApp>) -> AnyElement {
    let theme = cx.theme().clone();
    let base_dir = app
        .active_tab()
        .zip(app.root())
        .and_then(|(tab, root)| root.join(&tab.path).parent().map(PathBuf::from));
    let ctx = Ctx {
        app: cx.weak_entity(),
        base_dir,
        dark: theme.is_dark(),
        next_id: Cell::new(0),
    };
    let blocks: Vec<AnyElement> = app
        .doc
        .iter()
        .flat_map(|doc| doc.blocks.iter())
        .map(|b| block(b, &ctx, &theme, window, cx))
        .collect();
    v_flex()
        .id("preview")
        .size_full()
        .overflow_y_scroll()
        .border_l_1()
        .border_color(theme.border)
        .p_4()
        .gap_3()
        .text_sm()
        .children(blocks)
        .into_any_element()
}

fn block(b: &Block, ctx: &Ctx, theme: &Theme, window: &mut Window, cx: &mut App) -> AnyElement {
    match &b.kind {
        BlockKind::Heading { level, content } => {
            let text = inline_text(content, ctx, theme);
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .map(|this| match level {
                    1 => this
                        .text_2xl()
                        .pb_1()
                        .border_b_1()
                        .border_color(theme.border),
                    2 => this
                        .text_xl()
                        .pb_1()
                        .border_b_1()
                        .border_color(theme.border),
                    3 => this.text_lg(),
                    _ => this.text_base(),
                })
                .child(text)
                .into_any_element()
        }
        BlockKind::Paragraph(content) => inline_text(content, ctx, theme),
        BlockKind::List { ordered, items } => v_flex()
            .gap_1()
            .children(
                items
                    .iter()
                    .enumerate()
                    .map(|(ix, item)| list_item(ix, *ordered, item, ctx, theme, window, cx)),
            )
            .into_any_element(),
        BlockKind::Quote(blocks) => v_flex()
            .gap_2()
            .pl_3()
            .border_l_4()
            .border_color(theme.border)
            .text_color(theme.muted_foreground)
            .children(blocks.iter().map(|b| block(b, ctx, theme, window, cx)))
            .into_any_element(),
        BlockKind::Callout { kind, blocks } => {
            let (title, color) = callout_style(*kind, theme);
            v_flex()
                .gap_2()
                .pl_3()
                .py_1()
                .border_l_4()
                .border_color(color)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(title),
                )
                .children(blocks.iter().map(|b| block(b, ctx, theme, window, cx)))
                .into_any_element()
        }
        BlockKind::Code { code, .. } | BlockKind::Html(code) => code_block(code, theme),
        BlockKind::Math(math) => code_block(math, theme),
        BlockKind::Mermaid { source } => mermaid::render(source, ctx.dark, theme, window, cx),
        BlockKind::Table { header, rows } => {
            let row = |cells: &[Vec<Inline>], head: bool| {
                h_flex()
                    .border_b_1()
                    .border_color(theme.border)
                    .when(head, |this| {
                        this.bg(theme.table_head).font_weight(FontWeight::SEMIBOLD)
                    })
                    .children(cells.iter().map(|cell| {
                        div()
                            .flex_1()
                            .px_2()
                            .py_1()
                            .child(inline_text(cell, ctx, theme))
                    }))
            };
            v_flex()
                .border_1()
                .border_color(theme.border)
                .rounded_md()
                .child(row(header, true))
                .children(rows.iter().map(|r| row(r, false)))
                .into_any_element()
        }
        BlockKind::Rule => div().h(px(1.)).bg(theme.border).into_any_element(),
    }
}

fn list_item(
    ix: usize,
    ordered: bool,
    item: &ListItem,
    ctx: &Ctx,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let marker: SharedString = match (item.checked, ordered) {
        (Some(true), _) => "☑".into(),
        (Some(false), _) => "☐".into(),
        (None, true) => format!("{}.", ix + 1).into(),
        (None, false) => "•".into(),
    };
    h_flex()
        .items_start()
        .gap_2()
        .child(
            div()
                .min_w(px(16.))
                .text_color(theme.muted_foreground)
                .child(marker),
        )
        .child(
            v_flex()
                .flex_1()
                .gap_1()
                .when(item.checked == Some(true), |this| {
                    this.text_color(theme.muted_foreground)
                })
                .children(item.blocks.iter().map(|b| block(b, ctx, theme, window, cx))),
        )
        .into_any_element()
}

fn callout_style(kind: Callout, theme: &Theme) -> (&'static str, Hsla) {
    match kind {
        Callout::Note => ("Note", theme.blue),
        Callout::Tip => ("Tip", theme.green),
        Callout::Important => ("Important", theme.magenta),
        Callout::Warning => ("Warning", theme.yellow),
        Callout::Caution => ("Caution", theme.red),
    }
}

pub fn code_block(code: &str, theme: &Theme) -> AnyElement {
    div()
        .p_3()
        .rounded_md()
        .bg(theme.muted)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .child(code.trim_end_matches('\n').to_owned())
        .into_any_element()
}

fn highlight(marks: Marks, theme: &Theme) -> HighlightStyle {
    let mut style = HighlightStyle::default();
    if marks.strong {
        style.font_weight = Some(FontWeight::BOLD);
    }
    if marks.emphasis || marks.math {
        style.font_style = Some(FontStyle::Italic);
    }
    if marks.strike {
        style.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: None,
        });
    }
    if marks.code || marks.math {
        style.background_color = Some(theme.muted);
        style.color = Some(theme.red);
    }
    if marks.link {
        style.color = Some(theme.link);
        style.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        });
    }
    style
}

fn inline_text(content: &[Inline], ctx: &Ctx, theme: &Theme) -> AnyElement {
    let flat = flatten(content);
    let styled = StyledText::new(flat.text.clone()).with_highlights(
        flat.spans
            .iter()
            .map(|(r, m)| (r.clone(), highlight(*m, theme))),
    );
    let ranges = flat.links.iter().map(|(r, _, _)| r.clone()).collect();
    let targets: Vec<(String, bool)> = flat.links.iter().map(|(_, t, w)| (t.clone(), *w)).collect();
    let app = ctx.app.clone();
    let text = InteractiveText::new(("inline", ctx.id()), styled).on_click(
        ranges,
        move |ix, window, cx| {
            let (target, wiki) = targets[ix].clone();
            app.update(cx, |app, cx| app.follow_link(target, wiki, window, cx))
                .ok();
        },
    );
    if flat.images.is_empty() {
        return text.into_any_element();
    }
    v_flex()
        .gap_2()
        .when(!flat.text.is_empty(), |this| this.child(text))
        .children(
            flat.images
                .iter()
                .map(|(src, alt)| image(src, alt, ctx, theme)),
        )
        .into_any_element()
}

fn image(src: &str, alt: &str, ctx: &Ctx, theme: &Theme) -> AnyElement {
    match &ctx.base_dir {
        Some(dir) if !src.contains("://") => img(dir.join(src.replace("%20", " ")))
            .flex_none()
            .max_w_full()
            .id(("img", ctx.id()))
            .into_any_element(),
        _ => div()
            .text_color(theme.muted_foreground)
            .child(format!("[image: {alt}] {src}"))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Inline {
        Inline::Text(s.into())
    }

    #[test]
    fn flatten_styles_links_and_images() {
        let flat = flatten(&[
            text("a "),
            Inline::Strong(vec![text("b "), Inline::Emphasis(vec![text("c")])]),
            Inline::Link {
                target: "Note".into(),
                wiki: true,
                children: vec![],
            },
            Inline::Code("x".into()),
            Inline::LineBreak,
            Inline::Image {
                src: "p.png".into(),
                alt: "pic".into(),
            },
        ]);
        assert_eq!(flat.text, "a b cNotex\n");
        let strong = Marks {
            strong: true,
            ..Marks::default()
        };
        assert_eq!(flat.spans[0], (2..4, strong));
        assert_eq!(
            flat.spans[1],
            (
                4..5,
                Marks {
                    emphasis: true,
                    ..strong
                }
            )
        );
        assert_eq!(flat.links, vec![(5..9, "Note".to_owned(), true)]);
        assert!(flat.spans[2].1.link);
        assert!(flat.spans[3].1.code);
        assert_eq!(flat.images, vec![("p.png".to_owned(), "pic".to_owned())]);
    }

    #[test]
    fn sym_links() {
        assert_eq!(
            parse_sym_link("sym:src/lib.rs::Index::open"),
            Some(("src/lib.rs", "Index::open"))
        );
        assert_eq!(parse_sym_link("sym:::x"), None);
        assert_eq!(parse_sym_link("https://x"), None);
        assert_eq!(last_segment("Index::open"), "open");
        assert_eq!(last_segment("main"), "main");
    }

    #[test]
    fn relative_links() {
        assert_eq!(
            resolve_relative("notes/a.md", "b.md").as_deref(),
            Some("notes/b.md")
        );
        assert_eq!(
            resolve_relative("notes/a.md", "../code/x.rs#L3").as_deref(),
            Some("code/x.rs")
        );
        assert_eq!(
            resolve_relative("notes/a.md", "/top.md").as_deref(),
            Some("top.md")
        );
        assert_eq!(
            resolve_relative("a.md", "My%20Note.md").as_deref(),
            Some("My Note.md")
        );
        assert_eq!(resolve_relative("a.md", "../../x.md"), None);
        assert_eq!(resolve_relative("a.md", "#anchor"), None);
    }
}
