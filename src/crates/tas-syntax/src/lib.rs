//! Tree-sitter symbols and references for code files (tier T0 of docs/plan/code-intelligence-plan.md).
//!
//! Pure and synchronous: callers run it on a background thread.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    C,
}

impl Lang {
    /// From a file extension: rs, py, js/mjs/cjs/jsx, ts/mts/cts, tsx, go, c/h.
    pub fn from_extension(ext: &str) -> Option<Self> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "rs" => Self::Rust,
            "py" => Self::Python,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "go" => Self::Go,
            "c" | "h" => Self::C,
            _ => return None,
        })
    }

    /// The language name the editor's highlighter uses (gpui-component names).
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Go => "go",
            Self::C => "c",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Class,
    Enum,
    Interface,
    Trait,
    Module,
    Constant,
    Type,
    Macro,
    Field,
    Variable,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Class => "class",
            Self::Enum => "enum",
            Self::Interface => "interface",
            Self::Trait => "trait",
            Self::Module => "module",
            Self::Constant => "constant",
            Self::Type => "type",
            Self::Macro => "macro",
            Self::Field => "field",
            Self::Variable => "variable",
        }
    }
}

/// A definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Names of enclosing symbols joined with `::`, then the name (`Index::open`).
    pub qualified_name: String,
    /// Byte range of the whole definition.
    pub range: Range<usize>,
    /// Byte range of the name.
    pub name_range: Range<usize>,
    /// 0-based line of the name.
    pub line: u32,
    /// The first line of the definition, trimmed, at most 200 chars.
    pub signature: String,
    /// Index of the enclosing symbol in [`FileSymbols::symbols`], for the outline tree.
    pub parent: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    Call,
    Type,
    Import,
    Other,
}

/// A use of a name (not resolved: tas-index resolves it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub name: String,
    pub kind: RefKind,
    pub name_range: Range<usize>,
    pub line: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSymbols {
    /// In source order.
    pub symbols: Vec<Symbol>,
    pub references: Vec<Reference>,
}

/// Extracts definitions and references with the language's tags query.
pub fn extract(lang: Lang, source: &str) -> FileSymbols {
    tags::extract(lang, source)
}

/// Identifier-like words of `source` (for the word index): `[A-Za-z_][A-Za-z0-9_]*`, length ≥ 2, deduplicated.
pub fn words(source: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut start = None;
    for (i, c) in source
        .char_indices()
        .chain(std::iter::once((source.len(), ' ')))
    {
        let ident = c == '_' || c.is_ascii_alphanumeric();
        match (start, ident) {
            (None, true) if !c.is_ascii_digit() => start = Some(i),
            (Some(s), false) => {
                if i - s >= 2 {
                    seen.insert(&source[s..i]);
                }
                start = None;
            }
            _ => {}
        }
    }
    seen.into_iter().map(String::from).collect()
}

mod tags;
