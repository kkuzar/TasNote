//! Markdown (GitHub Flavored Markdown) and AsciiDoc into one block tree.
//!
//! The UI draws [`Document::blocks`]; the index reads links, tags, tasks and headings.
//! Every block and link keeps its byte range in the source, so the preview can map back to the editor.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::ops::Range;

/// The source format of a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Markdown,
    AsciiDoc,
}

impl Format {
    /// `md`, `markdown` → Markdown; `adoc`, `asciidoc` → AsciiDoc; else `None`.
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Markdown),
            "adoc" | "asciidoc" => Some(Self::AsciiDoc),
            _ => None,
        }
    }
}

/// Inline content of a block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Inline {
    Text(String),
    Code(String),
    Emphasis(Vec<Inline>),
    Strong(Vec<Inline>),
    Strike(Vec<Inline>),
    /// A URL link or a wiki link. `target` is the URL or the wiki target (`note` in `[[note|alias]]`).
    Link {
        target: String,
        wiki: bool,
        children: Vec<Inline>,
    },
    Image {
        src: String,
        alt: String,
    },
    Math(String),
    LineBreak,
}

/// GitHub alert kinds (`> [!NOTE]`) and AsciiDoc admonitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Callout {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BlockKind {
    Heading {
        level: u8,
        content: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    /// `checked` is `Some` for a task list item.
    List {
        ordered: bool,
        items: Vec<ListItem>,
    },
    Quote(Vec<Block>),
    Callout {
        kind: Callout,
        blocks: Vec<Block>,
    },
    Code {
        lang: Option<String>,
        code: String,
    },
    /// A ```mermaid fence or an AsciiDoc `[mermaid]` block.
    Mermaid {
        source: String,
    },
    /// A ```math fence or `$$` block.
    Math(String),
    Table {
        header: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
    /// Raw HTML is kept as text; the preview shows it as code.
    Html(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListItem {
    pub checked: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub kind: BlockKind,
    /// Byte range in the source.
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// URL, relative path, wiki target, or `sym:path::name` for a symbol link.
    pub target: String,
    pub wiki: bool,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub text: String,
    pub done: bool,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    /// GitHub-style anchor id: lower case, spaces to `-`, punctuation removed.
    pub anchor: String,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub headings: Vec<Heading>,
    pub links: Vec<Link>,
    /// `#tag` words in text (not in code) and `tags:` from frontmatter, without `#`, deduplicated, in order.
    pub tags: Vec<String>,
    pub tasks: Vec<Task>,
    /// YAML frontmatter (`---` block) or AsciiDoc header attributes, as flat key → value strings.
    pub frontmatter: Vec<(String, String)>,
}

/// Parses `source` in `format`. Never fails: bad input gives the best tree it can.
pub fn parse(source: &str, format: Format) -> Document {
    match format {
        Format::Markdown => markdown::parse(source),
        Format::AsciiDoc => asciidoc::parse(source),
    }
}

mod asciidoc;
mod common;
mod markdown;
