//! Runs the per-language tags query and builds the symbol tree.
//!
//! Query captures: `@definition.<kind>` with `@name` (and `@receiver` for Go methods),
//! `@scope` with `@name` (Rust `impl`), and `@reference.<kind>` on the used name.

use crate::{FileSymbols, Lang, RefKind, Reference, Symbol, SymbolKind};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator};

const SIGNATURE_CHARS: usize = 200;

fn grammar(lang: Lang) -> Language {
    match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::C => tree_sitter_c::LANGUAGE.into(),
    }
}

fn query(lang: Lang) -> &'static Query {
    static QUERIES: [OnceLock<Query>; 7] = [const { OnceLock::new() }; 7];
    QUERIES[lang as usize].get_or_init(|| {
        macro_rules! scm {
            ($name:literal) => {
                include_str!(concat!("queries/", $name, ".scm"))
            };
        }
        let source: &[&str] = match lang {
            Lang::Rust => &[scm!("rust")],
            Lang::Python => &[scm!("python")],
            Lang::JavaScript => &[scm!("ecmascript"), scm!("javascript"), scm!("jsx")],
            Lang::TypeScript => &[scm!("ecmascript"), scm!("typescript")],
            Lang::Tsx => &[scm!("ecmascript"), scm!("typescript"), scm!("jsx")],
            Lang::Go => &[scm!("go")],
            Lang::C => &[scm!("c")],
        };
        // The queries are built in, and the tests compile every one.
        Query::new(&grammar(lang), &source.concat()).expect("built-in tags query")
    })
}

/// A definition or a Rust `impl` block, before nesting.
struct Item<'t> {
    node: Node<'t>,
    name: Node<'t>,
    /// `None` for an `impl` block: it names its members but is not a symbol.
    kind: Option<SymbolKind>,
    receiver: Option<Node<'t>>,
    /// Query pattern index: the lowest wins when two patterns capture one name.
    pattern: usize,
}

/// An enclosing item while walking the items in source order.
struct Scope {
    end: usize,
    qualified_name: String,
    symbol: Option<usize>,
    /// Functions inside it are methods.
    holds_methods: bool,
}

pub(crate) fn extract(lang: Lang, source: &str) -> FileSymbols {
    let mut parser = Parser::new();
    if parser.set_language(&grammar(lang)).is_err() {
        return FileSymbols::default();
    }
    let Some(tree) = parser.parse(source, None) else {
        return FileSymbols::default();
    };
    let query = query(lang);
    let capture_names = query.capture_names();

    // Keyed by the start byte of the name.
    let mut items = BTreeMap::<usize, Item>::new();
    let mut refs = BTreeMap::<usize, (Node, RefKind)>::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(m) = matches.next() {
        let (mut name, mut receiver, mut item) = (None, None, None);
        for capture in m.captures() {
            let node = capture.node;
            match capture_names[capture.index as usize] {
                "name" => name = Some(node),
                "receiver" => receiver = Some(node),
                "scope" => item = Some((node, None)),
                other => {
                    if let Some(kind) = other.strip_prefix("definition.") {
                        item = Some((node, Some(symbol_kind(kind))));
                    } else if let Some(kind) = other.strip_prefix("reference.") {
                        let kind = ref_kind(kind);
                        let entry = refs.entry(node.start_byte()).or_insert((node, kind));
                        // A call or an import says more than a bare type use.
                        if entry.1 == RefKind::Type {
                            *entry = (node, kind);
                        }
                    }
                }
            }
        }
        let (Some(name), Some((node, kind))) = (name, item) else {
            continue;
        };
        let new = Item {
            node,
            name,
            kind,
            receiver,
            pattern: m.pattern_index,
        };
        match items.get(&name.start_byte()) {
            Some(old) if old.pattern <= new.pattern => {}
            _ => {
                items.insert(name.start_byte(), new);
            }
        }
    }

    let mut items: Vec<Item> = items.into_values().collect();
    items.sort_by_key(|i| (i.node.start_byte(), Reverse(i.node.end_byte())));

    let text = |node: Node| source.get(node.byte_range()).unwrap_or_default();
    let mut symbols: Vec<Symbol> = Vec::with_capacity(items.len());
    // Types by (enclosing symbol, name), to hang `impl` and receiver methods under them.
    let mut types = HashMap::<(Option<usize>, &str), usize>::new();
    let mut scopes: Vec<Scope> = Vec::new();
    let mut definitions = HashSet::new();
    for item in items {
        let name = text(item.name);
        if name.is_empty() {
            continue;
        }
        while scopes
            .last()
            .is_some_and(|s| s.end <= item.node.start_byte())
        {
            scopes.pop();
        }
        let outer = scopes.last();
        let mut parent = outer.and_then(|s| s.symbol);
        let prefix = outer.map(|s| s.qualified_name.as_str());
        let join = |prefix: Option<&str>, name: &str| match prefix {
            Some(prefix) => format!("{prefix}::{name}"),
            None => name.to_string(),
        };

        let Some(mut kind) = item.kind else {
            scopes.push(Scope {
                end: item.node.end_byte(),
                qualified_name: join(prefix, name),
                symbol: types.get(&(parent, name)).copied().or(parent),
                holds_methods: true,
            });
            continue;
        };
        if kind == SymbolKind::Function && outer.is_some_and(|s| s.holds_methods) {
            kind = SymbolKind::Method;
        }
        let qualified_name = match item.receiver.map(text) {
            Some(receiver) => {
                let qualified = join(Some(&join(prefix, receiver)), name);
                parent = types.get(&(parent, receiver)).copied().or(parent);
                qualified
            }
            None => join(prefix, name),
        };

        let index = symbols.len();
        use SymbolKind::*;
        if matches!(kind, Struct | Class | Enum | Interface | Trait | Type) {
            types.insert((parent, name), index);
        }
        // Types, constants and macros are not namespaces (`typedef struct A {} B;`).
        if !matches!(kind, Type | Constant | Variable | Macro) {
            scopes.push(Scope {
                end: item.node.end_byte(),
                qualified_name: qualified_name.clone(),
                symbol: Some(index),
                holds_methods: matches!(kind, Struct | Class | Enum | Interface | Trait),
            });
        }
        definitions.insert(item.name.start_byte());
        symbols.push(Symbol {
            name: name.to_string(),
            kind,
            qualified_name,
            range: item.node.byte_range(),
            name_range: item.name.byte_range(),
            line: line(item.name),
            signature: signature(source, item.node),
            parent,
        });
    }

    let references = refs
        .into_values()
        .filter(|(node, _)| !definitions.contains(&node.start_byte()))
        .filter_map(|(node, kind)| {
            // `<stdio.h>` keeps its brackets in the syntax tree.
            let raw = text(node);
            let name = raw.trim_start_matches('<').trim_end_matches('>');
            let start = node.start_byte() + (raw.len() - raw.trim_start_matches('<').len());
            (!name.is_empty()).then(|| Reference {
                name: name.to_string(),
                kind,
                name_range: start..start + name.len(),
                line: line(node),
            })
        })
        .collect();

    FileSymbols {
        symbols,
        references,
    }
}

fn line(node: Node) -> u32 {
    node.start_position().row as u32
}

/// The first line of the definition, with leading words such as `export` or `pub`.
fn signature(source: &str, node: Node) -> String {
    let start = node.start_byte();
    let before = source.get(..start).unwrap_or_default();
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    // Other code before the definition on the same line is not part of it.
    let from = if before[line_start..].contains(['{', '}', ';']) {
        start
    } else {
        line_start
    };
    let rest = source.get(from..node.end_byte()).unwrap_or_default();
    let first = rest.lines().next().unwrap_or_default().trim();
    first.chars().take(SIGNATURE_CHARS).collect()
}

fn symbol_kind(capture: &str) -> SymbolKind {
    match capture {
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "struct" => SymbolKind::Struct,
        "class" => SymbolKind::Class,
        "enum" => SymbolKind::Enum,
        "interface" => SymbolKind::Interface,
        "trait" => SymbolKind::Trait,
        "module" => SymbolKind::Module,
        "constant" => SymbolKind::Constant,
        "type" => SymbolKind::Type,
        "macro" => SymbolKind::Macro,
        "field" => SymbolKind::Field,
        _ => SymbolKind::Variable,
    }
}

fn ref_kind(capture: &str) -> RefKind {
    match capture {
        "call" => RefKind::Call,
        "type" => RefKind::Type,
        "import" => RefKind::Import,
        _ => RefKind::Other,
    }
}

#[cfg(test)]
mod tests;
