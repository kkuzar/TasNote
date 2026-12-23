//! Maps the `markdown` crate's mdast to the block tree.

use crate::common::{self, MAX_DEPTH};
use crate::{Block, BlockKind, Callout, Document, Inline, Link, ListItem, Task};
use markdown::mdast::Node;
use markdown::{Constructs, ParseOptions};
use std::collections::HashMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(crate) fn parse(source: &str) -> Document {
    let mut doc = Document::default();
    // markdown 1.0.0 panics on some inputs where an unclosed `---` looks like frontmatter;
    // without that construct they parse as the rule they are.
    let Some(root) = mdast(source, true).or_else(|| mdast(source, false)) else {
        let range = 0..source.len();
        doc.blocks.push(Block {
            kind: BlockKind::Paragraph(vec![Inline::Text(source.to_string())]),
            range,
        });
        return doc;
    };
    let mut mapper = Mapper {
        source,
        definitions: definitions(&root),
        doc: &mut doc,
    };
    let blocks = mapper.blocks(children(&root), 0);
    doc.blocks = blocks;
    doc
}

/// The syntax tree, or `None` if the parser fails.
fn mdast(source: &str, frontmatter: bool) -> Option<Node> {
    let options = ParseOptions {
        constructs: Constructs {
            frontmatter,
            math_flow: true,
            math_text: true,
            ..Constructs::gfm()
        },
        ..ParseOptions::gfm()
    };
    // Only MDX, which is off, makes `to_mdast` return an error.
    catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(source, &options).ok()
    }))
    .ok()
    .flatten()
}

fn children(node: &Node) -> &[Node] {
    node.children().map_or(&[], Vec::as_slice)
}

fn range(node: &Node) -> Range<usize> {
    node.position()
        .map_or(0..0, |p| p.start.offset..p.end.offset)
}

/// Reference link targets by identifier.
fn definitions(root: &Node) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Node::Definition(d) = node {
            found.insert(d.identifier.clone(), d.url.clone());
        }
        stack.extend(children(node));
    }
    found
}

struct Mapper<'a> {
    source: &'a str,
    definitions: HashMap<String, String>,
    doc: &'a mut Document,
}

impl Mapper<'_> {
    fn blocks(&mut self, nodes: &[Node], depth: usize) -> Vec<Block> {
        let mut out = Vec::new();
        if depth > MAX_DEPTH {
            return out;
        }
        for node in nodes {
            let range = range(node);
            let kind = match node {
                Node::Heading(h) => {
                    let content = self.inlines(&h.children, depth, false);
                    out.push(common::heading(self.doc, h.depth, content, range));
                    continue;
                }
                Node::Paragraph(p) => BlockKind::Paragraph(self.inlines(&p.children, depth, false)),
                Node::List(list) => BlockKind::List {
                    ordered: list.ordered,
                    items: list
                        .children
                        .iter()
                        .map(|item| self.item(item, depth + 1))
                        .collect(),
                },
                Node::Blockquote(quote) => self.quote(&quote.children, depth + 1),
                Node::Code(c) => match c.lang.as_deref() {
                    Some("mermaid") => BlockKind::Mermaid {
                        source: c.value.clone(),
                    },
                    Some("math") => BlockKind::Math(c.value.clone()),
                    _ => BlockKind::Code {
                        lang: c.lang.clone(),
                        code: c.value.clone(),
                    },
                },
                Node::Math(m) => BlockKind::Math(m.value.clone()),
                Node::Table(table) => {
                    let mut rows = table.children.iter().map(|row| {
                        children(row)
                            .iter()
                            .map(|cell| self.inlines(children(cell), depth, false))
                            .collect::<Vec<_>>()
                    });
                    BlockKind::Table {
                        header: rows.next().unwrap_or_default(),
                        rows: rows.collect(),
                    }
                }
                Node::ThematicBreak(_) => BlockKind::Rule,
                Node::Html(h) => BlockKind::Html(h.value.clone()),
                Node::Yaml(y) => {
                    self.frontmatter(&y.value);
                    continue;
                }
                Node::FootnoteDefinition(f) => {
                    let mut blocks = self.blocks(&f.children, depth + 1);
                    if let Some(BlockKind::Paragraph(content)) =
                        blocks.first_mut().map(|b| &mut b.kind)
                    {
                        content.insert(0, Inline::Text(format!("[^{}]: ", f.identifier)));
                    }
                    out.append(&mut blocks);
                    continue;
                }
                _ => continue,
            };
            out.push(Block { kind, range });
        }
        out
    }

    fn item(&mut self, node: &Node, depth: usize) -> ListItem {
        let checked = match node {
            Node::ListItem(item) => item.checked,
            _ => None,
        };
        // A task comes before the tasks nested in it.
        let at = self.doc.tasks.len();
        let blocks = self.blocks(children(node), depth);
        if let Some(done) = checked {
            let text = match blocks.first().map(|b| &b.kind) {
                Some(BlockKind::Paragraph(content)) => common::plain(content).trim().to_string(),
                _ => String::new(),
            };
            let task = Task {
                text,
                done,
                range: range(node),
            };
            self.doc.tasks.insert(at, task);
        }
        ListItem { checked, blocks }
    }

    /// A blockquote, or a GitHub alert when it starts with `[!NOTE]` and friends.
    fn quote(&mut self, nodes: &[Node], depth: usize) -> BlockKind {
        let Some((kind, nodes)) = alert(nodes) else {
            return BlockKind::Quote(self.blocks(nodes, depth));
        };
        BlockKind::Callout {
            kind,
            blocks: self.blocks(&nodes, depth),
        }
    }

    fn inlines(&mut self, nodes: &[Node], depth: usize, in_link: bool) -> Vec<Inline> {
        let mut out = Vec::new();
        if depth > MAX_DEPTH {
            return out;
        }
        let depth = depth + 1;
        for node in nodes {
            out.push(match node {
                Node::Text(t) => {
                    self.text(&t.value, range(node), in_link, &mut out);
                    continue;
                }
                Node::InlineCode(c) => Inline::Code(c.value.clone()),
                Node::InlineMath(m) => Inline::Math(m.value.clone()),
                Node::Emphasis(e) => Inline::Emphasis(self.inlines(&e.children, depth, in_link)),
                Node::Strong(s) => Inline::Strong(self.inlines(&s.children, depth, in_link)),
                Node::Delete(d) => Inline::Strike(self.inlines(&d.children, depth, in_link)),
                Node::Link(l) => self.link(l.url.clone(), &l.children, range(node), depth),
                Node::LinkReference(l) => {
                    let url = self.definitions.get(&l.identifier).cloned();
                    self.link(url.unwrap_or_default(), &l.children, range(node), depth)
                }
                Node::Image(i) => Inline::Image {
                    src: i.url.clone(),
                    alt: i.alt.clone(),
                },
                Node::ImageReference(i) => Inline::Image {
                    src: self
                        .definitions
                        .get(&i.identifier)
                        .cloned()
                        .unwrap_or_default(),
                    alt: i.alt.clone(),
                },
                Node::Break(_) => Inline::LineBreak,
                Node::Html(h) => Inline::Code(h.value.clone()),
                Node::FootnoteReference(f) => Inline::Text(format!("[^{}]", f.identifier)),
                _ => continue,
            });
        }
        out
    }

    fn link(&mut self, url: String, nodes: &[Node], range: Range<usize>, depth: usize) -> Inline {
        self.doc.links.push(Link {
            target: url.clone(),
            wiki: false,
            range,
        });
        Inline::Link {
            target: url,
            wiki: false,
            children: self.inlines(nodes, depth, true),
        }
    }

    /// A text node: splits out `[[wiki links]]` and records tags.
    ///
    /// Links are found in the source, which gives their exact ranges and skips escaped `\[[`.
    fn text(&mut self, value: &str, range: Range<usize>, in_link: bool, out: &mut Vec<Inline>) {
        let raw = self.source.get(range.clone()).unwrap_or_default();
        let mut rest = value;
        let mut from = 0;
        while !in_link && let Some(open) = raw[from..].find("[[").map(|i| from + i) {
            let Some(close) = raw[open + 2..].find("]]").map(|i| open + 2 + i) else {
                break;
            };
            // The innermost `[[` before the `]]`.
            let open = raw[..close].rfind("[[").unwrap_or(open);
            from = close + 2;
            // Table cells write the alias separator as `\|`.
            let literal = raw[open..from].replace("\\|", "|");
            let inner = &literal[2..literal.len() - 2];
            let (target, alias) = inner.split_once('|').unwrap_or((inner, inner));
            let target = target.trim();
            if raw[..open].ends_with('\\') || target.is_empty() || inner.contains('\n') {
                continue;
            }
            let Some((before, after)) = rest.split_once(&literal) else {
                continue;
            };
            self.plain_text(before, out);
            rest = after;
            self.doc.links.push(Link {
                target: target.to_string(),
                wiki: true,
                range: range.start + open..range.start + from,
            });
            out.push(Inline::Link {
                target: target.to_string(),
                wiki: true,
                children: vec![Inline::Text(alias.trim().to_string())],
            });
        }
        self.plain_text(rest, out);
    }

    fn plain_text(&mut self, text: &str, out: &mut Vec<Inline>) {
        if !text.is_empty() {
            common::scan_tags(self.doc, text);
            out.push(Inline::Text(text.to_string()));
        }
    }

    /// Flattens top-level `key: value` lines; block and flow lists are joined with `, `.
    fn frontmatter(&mut self, yaml: &str) {
        let mut entries: Vec<(&str, Vec<&str>)> = Vec::new();
        for line in yaml.lines() {
            let item = line.trim_start();
            if let Some(item) = item.strip_prefix("- ") {
                if let Some((_, values)) = entries.last_mut() {
                    values.push(common::unquote(item));
                }
            } else if item == line
                && !line.starts_with('#')
                && let Some((key, value)) = line.split_once(':')
            {
                let value = value.trim();
                let values = match value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                    Some(list) => list.split(',').map(common::unquote).collect(),
                    None if value.is_empty() => Vec::new(),
                    None => vec![common::unquote(value)],
                };
                entries.push((key.trim(), values));
            }
        }
        for (key, values) in entries {
            common::metadata(self.doc, key, values.join(", "));
        }
    }
}

/// The alert kind of a blockquote, and its nodes without the `[!KIND]` marker.
fn alert(nodes: &[Node]) -> Option<(Callout, Vec<Node>)> {
    let Some(Node::Paragraph(first)) = nodes.first() else {
        return None;
    };
    let Some(Node::Text(text)) = first.children.first() else {
        return None;
    };
    let (name, rest) = text.value.strip_prefix("[!")?.split_once(']')?;
    let kind = match name.to_ascii_uppercase().as_str() {
        "NOTE" => Callout::Note,
        "TIP" => Callout::Tip,
        "IMPORTANT" => Callout::Important,
        "WARNING" => Callout::Warning,
        "CAUTION" => Callout::Caution,
        _ => return None,
    };
    let rest = rest.trim_start().to_string();
    let mut paragraph = first.clone();
    if rest.is_empty() {
        paragraph.children.remove(0);
        if matches!(paragraph.children.first(), Some(Node::Break(_))) {
            paragraph.children.remove(0);
        }
    } else if let Some(Node::Text(text)) = paragraph.children.first_mut() {
        text.value = rest;
    }
    let mut nodes = nodes[1..].to_vec();
    if !paragraph.children.is_empty() {
        nodes.insert(0, Node::Paragraph(paragraph));
    }
    Some((kind, nodes))
}
