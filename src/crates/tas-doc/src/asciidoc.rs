//! A small line-based AsciiDoc parser: the subset a notebook needs, with exact byte ranges.
//!
//! `asciidork` is not used: it is large, has many panicking paths and its AST does not map
//! cheaply to the block tree. Not supported: `include::`, conditionals, attribute references.

use crate::common::{self, MAX_DEPTH};
use crate::{Block, BlockKind, Callout, Document, Inline, Link, ListItem, Task};
use std::ops::Range;

pub(crate) fn parse(source: &str) -> Document {
    let body = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut offset = source.len() - body.len();
    let lines: Vec<Line> = body
        .split_inclusive('\n')
        .map(|raw| {
            let start = offset;
            offset += raw.len();
            Line {
                start,
                text: raw.trim_end(),
            }
        })
        .collect();
    let mut doc = Document::default();
    let mut parser = Parser {
        source,
        lines: &lines,
        pos: 0,
        depth: 0,
        doc: &mut doc,
    };
    let mut blocks = parser.header();
    blocks.append(&mut parser.blocks());
    doc.blocks = blocks;
    doc
}

#[derive(Clone, Copy)]
struct Line<'a> {
    start: usize,
    /// Without the line ending and trailing spaces.
    text: &'a str,
}

impl Line<'_> {
    fn end(&self) -> usize {
        self.start + self.text.len()
    }
}

/// The `[...]` line before a block.
#[derive(Default)]
struct Attrs<'a> {
    start: Option<usize>,
    style: &'a str,
    lang: Option<&'a str>,
    header: bool,
}

struct Parser<'a, 'd> {
    source: &'a str,
    lines: &'d [Line<'a>],
    pos: usize,
    depth: usize,
    doc: &'d mut Document,
}

fn admonition(name: &str) -> Option<Callout> {
    Some(match name {
        "NOTE" => Callout::Note,
        "TIP" => Callout::Tip,
        "IMPORTANT" => Callout::Important,
        "WARNING" => Callout::Warning,
        "CAUTION" => Callout::Caution,
        _ => return None,
    })
}

/// `:key: value`, the header attribute form.
fn attribute(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.strip_prefix(':')?.split_once(':')?;
    let named = !key.is_empty() && !key.contains(' ');
    (named && (value.is_empty() || value.starts_with(' '))).then(|| (key, value.trim()))
}

/// `== Title` → level 2 and the title.
fn section(line: &str) -> Option<(u8, &str)> {
    let title = line.trim_start_matches('=');
    let level = line.len() - title.len();
    let title = title.strip_prefix(' ')?.trim_start();
    (1..=6).contains(&level).then_some((level as u8, title))
}

/// A list line: its marker (which identifies the nesting level) and its text.
fn list_item(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (marker, text) = line.split_once(' ')?;
    let repeated =
        |c: char| !marker.is_empty() && marker.len() <= 6 && marker.chars().all(|m| m == c);
    let number = marker
        .strip_suffix('.')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let marker = if number {
        "1."
    } else if marker == "-" || repeated('*') || repeated('.') {
        marker
    } else {
        return None;
    };
    Some((marker, text.trim_start()))
}

/// Whether the line opens (and therefore closes) a delimited block.
fn delimiter(line: &str) -> bool {
    line == "--"
        || line == "|==="
        || (line.len() >= 4
            && ['-', '.', '=', '_', '*', '+', '/']
                .iter()
                .any(|&d| line.chars().all(|c| c == d)))
}

fn block_attribute(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']')
}

impl<'a> Parser<'a, '_> {
    fn peek(&self) -> Option<Line<'a>> {
        self.lines.get(self.pos).copied()
    }

    fn skip_blank(&mut self) {
        while self.peek().is_some_and(|l| l.text.is_empty()) {
            self.pos += 1;
        }
    }

    /// The end offset of the last consumed line.
    fn end(&self) -> usize {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.lines.get(i))
            .map_or(0, Line::end)
    }

    /// The document title and `:key: value` attributes, which run up to the first blank line.
    fn header(&mut self) -> Vec<Block> {
        let mut blocks = Vec::new();
        while self
            .peek()
            .is_some_and(|l| l.text.is_empty() || l.text.starts_with("//") && !delimiter(l.text))
        {
            self.pos += 1;
        }
        if let Some(line) = self.peek()
            && let Some((1, title)) = section(line.text)
        {
            let content = self.inlines(line.end() - title.len()..line.end());
            blocks.push(common::heading(
                self.doc,
                1,
                content,
                line.start..line.end(),
            ));
            self.pos += 1;
        }
        let titled = !blocks.is_empty();
        while let Some(line) = self.peek() {
            if let Some((key, value)) = attribute(line.text) {
                common::metadata(self.doc, key, value.to_string());
            } else if !titled || line.text.is_empty() {
                // Other header lines under a title are the author and the revision.
                break;
            }
            self.pos += 1;
        }
        blocks
    }

    fn blocks(&mut self) -> Vec<Block> {
        let mut out = Vec::new();
        let mut attrs = Attrs::default();
        loop {
            self.skip_blank();
            let Some(line) = self.peek() else { break };
            if let Some(list) = block_attribute(line.text) {
                self.pos += 1;
                attrs.start.get_or_insert(line.start);
                // `[[id]]` and `[#id]` are anchors and carry no style.
                if !list.starts_with(['[', '#', '.']) {
                    let mut parts = list.split(',').map(str::trim);
                    attrs.style = parts.next().unwrap_or_default();
                    attrs.lang = parts.next().filter(|l| !l.is_empty() && !l.contains('='));
                    attrs.header |= list.contains("header");
                }
            } else if line.text.starts_with("//") && !delimiter(line.text) {
                self.pos += 1;
            } else if let Some((key, value)) = attribute(line.text) {
                self.pos += 1;
                common::metadata(self.doc, key, value.to_string());
            } else {
                out.extend(self.block(std::mem::take(&mut attrs)));
            }
        }
        out
    }

    /// One block, starting at a non-blank line.
    fn block(&mut self, attrs: Attrs<'a>) -> Option<Block> {
        let line = self.peek()?;
        let start = attrs.start.unwrap_or(line.start);
        let kind = if delimiter(line.text) {
            self.delimited(line.text, &attrs)?
        } else if let Some((level, title)) = section(line.text) {
            self.pos += 1;
            let content = self.inlines(line.end() - title.len()..line.end());
            let range = start..line.end();
            return Some(common::heading(self.doc, level, content, range));
        } else if line.text == "'''" {
            self.pos += 1;
            BlockKind::Rule
        } else if list_item(line.text).is_some() {
            let mut block = self.list(&mut Vec::new());
            block.range.start = start;
            return Some(block);
        } else if attrs.style == "mermaid" {
            BlockKind::Mermaid {
                source: self.paragraph_lines().join("\n"),
            }
        } else {
            self.paragraph(&attrs)
        };
        Some(Block {
            kind,
            range: start..self.end(),
        })
    }

    fn paragraph_lines(&mut self) -> Vec<&'a str> {
        let mut lines = Vec::new();
        while let Some(line) = self.peek()
            && !line.text.is_empty()
            && (lines.is_empty() || !delimiter(line.text) && block_attribute(line.text).is_none())
        {
            lines.push(line.text);
            self.pos += 1;
        }
        lines
    }

    fn paragraph(&mut self, attrs: &Attrs) -> BlockKind {
        let first = self.peek().map_or((0, ""), |l| (l.start, l.text));
        let label = first.1.split_once(": ").and_then(|(name, rest)| {
            admonition(name).map(|kind| (kind, first.1.len() - rest.len()))
        });
        let (callout, skip) = match label {
            Some((kind, skip)) => (Some(kind), skip),
            None => (admonition(attrs.style), 0),
        };
        self.paragraph_lines();
        let range = first.0 + skip..self.end();
        let content = self.inlines(range.clone());
        match callout {
            Some(kind) => BlockKind::Callout {
                kind,
                blocks: vec![Block {
                    kind: BlockKind::Paragraph(content),
                    range,
                }],
            },
            None => BlockKind::Paragraph(content),
        }
    }

    /// A block between two equal delimiter lines; an unclosed one runs to the end.
    fn delimited(&mut self, fence: &str, attrs: &Attrs) -> Option<BlockKind> {
        self.pos += 1;
        let lines = self.lines;
        let rest = &lines[self.pos..];
        let len = rest.iter().position(|l| l.text == fence);
        let inner = &rest[..len.unwrap_or(rest.len())];
        self.pos += inner.len() + usize::from(len.is_some());

        let verbatim = || inner.iter().map(|l| l.text).collect::<Vec<_>>().join("\n");
        Some(match (fence.as_bytes()[0], attrs.style) {
            (b'/', _) => return None,
            (b'|', _) => self.table(inner, attrs.header),
            (_, "mermaid") => BlockKind::Mermaid { source: verbatim() },
            (_, "source") if attrs.lang == Some("mermaid") => {
                BlockKind::Mermaid { source: verbatim() }
            }
            (_, "stem" | "latexmath" | "asciimath") => BlockKind::Math(verbatim()),
            (b'+', _) => BlockKind::Html(verbatim()),
            (b'.', _) => BlockKind::Code {
                lang: None,
                code: verbatim(),
            },
            (b'-', style) if fence != "--" || style == "source" => BlockKind::Code {
                lang: attrs.lang.map(str::to_string),
                code: verbatim(),
            },
            (_, style) => {
                let blocks = self.nested(inner);
                match admonition(style) {
                    Some(kind) => BlockKind::Callout { kind, blocks },
                    None => BlockKind::Quote(blocks),
                }
            }
        })
    }

    fn nested(&mut self, lines: &[Line<'a>]) -> Vec<Block> {
        if self.depth >= MAX_DEPTH {
            return Vec::new();
        }
        Parser {
            source: self.source,
            lines,
            pos: 0,
            depth: self.depth + 1,
            doc: self.doc,
        }
        .blocks()
    }

    /// A list and the lists nested in it. `markers` holds the markers of the enclosing lists.
    fn list(&mut self, markers: &mut Vec<&'a str>) -> Block {
        let first = self.peek().and_then(|l| Some((l, list_item(l.text)?.0)));
        let (start, marker) = first.map_or((0, ""), |(l, m)| (l.start, m));
        markers.push(marker);
        let mut items = Vec::new();
        let mut end = start;
        while let Some(line) = self.peek()
            && let Some((m, text)) = list_item(line.text)
            && m == marker
        {
            self.pos += 1;
            items.push(self.item(line, text, markers));
            end = self.end();
            self.skip_blank();
        }
        markers.pop();
        Block {
            kind: BlockKind::List {
                ordered: marker.ends_with('.'),
                items,
            },
            range: start..end,
        }
    }

    fn item(&mut self, line: Line<'a>, text: &str, markers: &mut Vec<&'a str>) -> ListItem {
        let (checked, text) = match text.split_at_checked(4) {
            Some(("[ ] ", rest)) => (Some(false), rest),
            Some(("[x] " | "[*] ", rest)) => (Some(true), rest),
            _ => (None, text),
        };
        while let Some(next) = self.peek()
            && !next.text.is_empty()
            && next.text != "+"
            && list_item(next.text).is_none()
            && !delimiter(next.text)
            && block_attribute(next.text).is_none()
        {
            self.pos += 1;
        }
        let range = line.end() - text.len()..self.end();
        // A task comes before the tasks nested in it.
        let at = self.doc.tasks.len();
        let content = self.inlines(range.clone());
        let task = checked.map(|done| (common::plain(&content), done));
        let mut blocks = vec![Block {
            kind: BlockKind::Paragraph(content),
            range,
        }];
        let mut end = self.end();
        loop {
            self.skip_blank();
            let Some(next) = self.peek() else { break };
            if next.text == "+" {
                self.pos += 1;
                self.skip_blank();
                let mut attrs = Attrs::default();
                if let Some(line) = self.peek()
                    && let Some(list) = block_attribute(line.text)
                {
                    self.pos += 1;
                    let mut parts = list.split(',').map(str::trim);
                    attrs.start = Some(line.start);
                    attrs.style = parts.next().unwrap_or_default();
                    attrs.lang = parts.next();
                }
                // A list after `+` is bounded by `markers` like any nested list.
                match self.peek() {
                    Some(l) if list_item(l.text).is_none() => blocks.extend(self.block(attrs)),
                    _ => {}
                }
            } else if list_item(next.text).is_some_and(|(m, _)| !markers.contains(&m)) {
                blocks.push(self.list(markers));
            } else {
                break;
            }
            end = self.end();
        }
        if let Some((text, done)) = task {
            self.doc.tasks.insert(
                at,
                Task {
                    text,
                    done,
                    range: line.start..end,
                },
            );
        }
        ListItem { checked, blocks }
    }

    /// `|===` rows. The first line gives the column count; a blank line after it marks a header.
    fn table(&mut self, lines: &[Line<'a>], mut has_header: bool) -> BlockKind {
        let mut cells: Vec<Range<usize>> = Vec::new();
        let mut columns = 0;
        for line in lines {
            if line.text.is_empty() {
                has_header |= !cells.is_empty() && cells.len() == columns;
                continue;
            }
            let bars: Vec<usize> = line
                .text
                .match_indices('|')
                .map(|(i, _)| i)
                .filter(|&i| !line.text[..i].ends_with('\\'))
                .collect();
            // Text before the first `|` continues the previous cell.
            let head = bars.first().copied().unwrap_or(line.text.len());
            if head > 0
                && let Some(cell) = cells.last_mut()
            {
                cell.end = line.start + head;
            }
            let ends = bars.iter().skip(1).copied().chain([line.text.len()]);
            cells.extend(
                bars.iter()
                    .zip(ends)
                    .map(|(&a, b)| line.start + a + 1..line.start + b),
            );
            if columns == 0 {
                columns = cells.len();
            }
        }
        let cells: Vec<Vec<Inline>> = cells.into_iter().map(|c| self.inlines(c)).collect();
        let mut rows = cells.chunks(columns.max(1)).map(<[_]>::to_vec);
        BlockKind::Table {
            header: has_header
                .then(|| rows.next())
                .flatten()
                .unwrap_or_default(),
            rows: rows.collect(),
        }
    }

    /// Parses the inline content of a source range.
    fn inlines(&mut self, range: Range<usize>) -> Vec<Inline> {
        let text = self.source.get(range.clone()).unwrap_or_default();
        let trimmed = text.trim_start();
        let offset = range.start + text.len() - trimmed.len();
        inlines(self.doc, trimmed.trim_end(), offset, 0)
    }
}

/// An inline construct found at the start of `rest`, and the number of bytes it takes.
fn construct(
    doc: &mut Document,
    rest: &str,
    offset: usize,
    before: Option<char>,
    depth: usize,
) -> Option<(Inline, usize)> {
    if let Some(body) = rest.strip_prefix('`') {
        let end = body.find('`').filter(|&n| n > 0)?;
        let code = body[..end].trim_matches('`');
        let code = code
            .strip_prefix('+')
            .and_then(|c| c.strip_suffix('+'))
            .unwrap_or(code);
        return Some((Inline::Code(code.to_string()), end + 2));
    }
    if let Some(body) = rest.strip_prefix("<<") {
        let end = body.find(">>")?;
        let (target, label) = body[..end]
            .split_once(',')
            .unwrap_or((&body[..end], &body[..end]));
        let target = target.trim();
        if target.is_empty() || target.contains('\n') {
            return None;
        }
        let len = end + 4;
        return Some((
            link(doc, target, label.trim(), offset..offset + len, depth),
            len,
        ));
    }
    if let Some(mark @ ('*' | '_')) = rest.chars().next() {
        let (inner, len) = formatted(rest, mark, before)?;
        let marks = (len - inner.len()) / 2;
        let children = inlines(doc, inner, offset + marks, depth + 1);
        let inline = if mark == '*' {
            Inline::Strong(children)
        } else {
            Inline::Emphasis(children)
        };
        return Some((inline, len));
    }
    if before.is_some_and(char::is_alphanumeric) {
        return None;
    }

    // Macros: `name:target[text]`, and bare URLs.
    let url = rest.starts_with("https://") || rest.starts_with("http://");
    let (name, body) = if url {
        ("", rest)
    } else {
        rest.split_once(':')
            .filter(|(n, _)| matches!(*n, "link" | "xref" | "image" | "stem" | "latexmath"))?
    };
    let target_end = body
        .find(|c: char| c.is_whitespace() || c == '[' || url && "<>".contains(c))
        .unwrap_or(body.len());
    let mut target = &body[..target_end];
    let mut len = rest.len() - body.len() + target_end;
    let mut label = None;
    if let Some(inside) = body[target_end..].strip_prefix('[') {
        let end = inside.find(']')?;
        label = Some(&inside[..end]);
        len += end + 2;
    } else if url {
        target = target.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        len = target.len();
    } else {
        return None;
    }
    let inline = match name {
        "stem" | "latexmath" => Inline::Math(label?.to_string()),
        _ if target.is_empty() => return None,
        "image" => Inline::Image {
            src: target.to_string(),
            alt: label?.to_string(),
        },
        _ => {
            let label = label.filter(|l| !l.is_empty()).unwrap_or(target);
            link(doc, target, label, offset..offset + len, depth)
        }
    };
    Some((inline, len))
}

fn link(
    doc: &mut Document,
    target: &str,
    label: &str,
    range: Range<usize>,
    depth: usize,
) -> Inline {
    doc.links.push(Link {
        target: target.to_string(),
        wiki: false,
        range,
    });
    // The label's own offset is not tracked: it holds formatting and tags, rarely links.
    let children = if label == target {
        vec![Inline::Text(label.to_string())]
    } else {
        inlines(doc, label, 0, depth + 1)
    };
    Inline::Link {
        target: target.to_string(),
        wiki: false,
        children,
    }
}

/// `*x*` (at word boundaries) or `**x**` (anywhere): the inner text and the total length.
fn formatted(rest: &str, mark: char, before: Option<char>) -> Option<(&str, usize)> {
    let double = rest[1..].starts_with(mark);
    let marks = if double { 2 } else { 1 };
    let body = &rest[marks..];
    let word = |c: char| c.is_alphanumeric();
    if !double && (before.is_some_and(word) || body.starts_with(char::is_whitespace)) {
        return None;
    }
    let close = &rest[..marks];
    let end = body.match_indices(close).map(|(i, _)| i).find(|&i| {
        i > 0
            && (double
                || !body[..i].ends_with(char::is_whitespace) && !body[i + 1..].starts_with(word))
    })?;
    Some((&body[..end], end + 2 * marks))
}

fn inlines(doc: &mut Document, text: &str, offset: usize, depth: usize) -> Vec<Inline> {
    let mut out = Vec::new();
    if depth > MAX_DEPTH {
        return out;
    }
    let mut run = String::new();
    let flush = |doc: &mut Document, run: &mut String, out: &mut Vec<Inline>| {
        if !run.is_empty() {
            common::scan_tags(doc, run);
            out.push(Inline::Text(std::mem::take(run)));
        }
    };
    let mut i = 0;
    let mut before = None;
    while let Some(c) = text[i..].chars().next() {
        let rest = &text[i..];
        // ` +` at the end of a line is a hard break.
        if let Some(tail) = rest.strip_prefix(" +")
            && (tail.starts_with('\n') || tail.starts_with('\r'))
        {
            flush(doc, &mut run, &mut out);
            out.push(Inline::LineBreak);
            i += text[i..].find('\n').map_or(rest.len(), |n| n + 1);
            before = Some('\n');
        } else if let Some((inline, len)) = construct(doc, rest, offset + i, before, depth) {
            flush(doc, &mut run, &mut out);
            out.push(inline);
            i += len;
            before = text[..i].chars().next_back();
        } else {
            run.push(c);
            i += c.len_utf8();
            before = Some(c);
        }
    }
    flush(doc, &mut run, &mut out);
    out
}
