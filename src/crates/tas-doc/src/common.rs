//! What both formats share: plain text, headings, tags and metadata.

use crate::{Block, BlockKind, Document, Heading, Inline};
use std::ops::Range;

/// Containers nested deeper than this are dropped, so that no input can overflow the stack.
pub(crate) const MAX_DEPTH: usize = 64;

pub(crate) fn plain(inlines: &[Inline]) -> String {
    let mut out = String::new();
    push_plain(inlines, &mut out);
    out
}

fn push_plain(inlines: &[Inline], out: &mut String) {
    for inline in inlines {
        match inline {
            Inline::Text(s) | Inline::Code(s) | Inline::Math(s) => out.push_str(s),
            Inline::Image { alt, .. } => out.push_str(alt),
            Inline::Emphasis(c) | Inline::Strong(c) | Inline::Strike(c) => push_plain(c, out),
            Inline::Link { children, .. } => push_plain(children, out),
            Inline::LineBreak => out.push(' '),
        }
    }
}

/// Makes a heading block and records it, with a GitHub anchor (`-1`, `-2`… for repeats).
pub(crate) fn heading(
    doc: &mut Document,
    level: u8,
    content: Vec<Inline>,
    range: Range<usize>,
) -> Block {
    let text = plain(&content).trim().to_string();
    let base: String = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    let mut anchor = base.clone();
    let mut n = 0;
    while doc.headings.iter().any(|h| h.anchor == anchor) {
        n += 1;
        anchor = format!("{base}-{n}");
    }
    doc.headings.push(Heading {
        level,
        text,
        anchor,
        range: range.clone(),
    });
    Block {
        kind: BlockKind::Heading { level, content },
        range,
    }
}

fn tag(doc: &mut Document, name: &str) {
    if !name.is_empty() && !doc.tags.iter().any(|t| t == name) {
        doc.tags.push(name.to_string());
    }
}

/// Records the `#tag` words of a text run.
pub(crate) fn scan_tags(doc: &mut Document, text: &str) {
    for (i, _) in text.match_indices('#') {
        let boundary = text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "([{\"',;:".contains(c));
        let rest = &text[i + 1..];
        if !boundary || !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '/' | '-')))
            .unwrap_or(rest.len());
        // `#word#` is AsciiDoc highlighting, not a tag.
        if !rest[end..].starts_with('#') {
            tag(doc, &rest[..end]);
        }
    }
}

/// Records one frontmatter entry or header attribute; `tags` also feeds [`Document::tags`].
pub(crate) fn metadata(doc: &mut Document, key: &str, value: String) {
    if key == "tags" {
        for name in value.split(',') {
            tag(doc, unquote(name).trim_start_matches('#'));
        }
    }
    doc.frontmatter.push((key.to_string(), value));
}

pub(crate) fn unquote(value: &str) -> &str {
    let value = value.trim();
    ['"', '\'']
        .iter()
        .find_map(|&q| value.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(value)
}
