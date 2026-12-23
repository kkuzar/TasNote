use crate::{FileSymbols, Lang, RefKind, SymbolKind, SymbolKind::*, extract, words};

/// (name, kind, qualified_name, parent, line)
type Row<'a> = (&'a str, SymbolKind, &'a str, Option<usize>, u32);

#[track_caller]
fn check(lang: Lang, source: &str, symbols: &[Row], refs: &[(&str, RefKind)]) -> FileSymbols {
    let found = extract(lang, source);
    let rows: Vec<Row> = found
        .symbols
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.kind,
                s.qualified_name.as_str(),
                s.parent,
                s.line,
            )
        })
        .collect();
    assert_eq!(rows, symbols);
    for &(name, kind) in refs {
        assert!(
            found
                .references
                .iter()
                .any(|r| r.name == name && r.kind == kind),
            "no {kind:?} reference to {name}: {:?}",
            found.references
        );
    }
    for r in &found.references {
        assert_eq!(&source[r.name_range.clone()], r.name);
    }
    for s in &found.symbols {
        assert_eq!(&source[s.name_range.clone()], s.name);
    }
    found
}

#[test]
fn rust() {
    let found = check(
        Lang::Rust,
        r#"use std::{fs, path::PathBuf};

pub struct Index {
    root: PathBuf,
}

impl Index {
    pub fn open(root: PathBuf) -> Result<Self, Error> {
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }
}

mod util {
    pub const MAX: usize = 1;
    pub trait Walk {
        fn walk(&self);
    }
    impl<T> Walk for Wrapper<T> {
        fn walk(&self) { log!("x"); self.0.walk() }
    }
}
enum Kind { A }
type Id = u32;
macro_rules! log { () => {} }
"#,
        &[
            ("Index", Struct, "Index", None, 2),
            ("open", Method, "Index::open", Some(0), 7),
            ("util", Module, "util", None, 13),
            ("MAX", Constant, "util::MAX", Some(2), 14),
            ("Walk", Trait, "util::Walk", Some(2), 15),
            ("walk", Method, "util::Walk::walk", Some(4), 16),
            ("walk", Method, "util::Wrapper::walk", Some(2), 19),
            ("Kind", Enum, "Kind", None, 22),
            ("Id", Type, "Id", None, 23),
            ("log", Macro, "log", None, 24),
        ],
        &[
            ("fs", RefKind::Import),
            ("PathBuf", RefKind::Import),
            ("PathBuf", RefKind::Type),
            ("create_dir_all", RefKind::Call),
            ("Ok", RefKind::Call),
            ("Error", RefKind::Type),
            ("log", RefKind::Call),
            ("walk", RefKind::Call),
        ],
    );
    assert_eq!(
        found.symbols[1].signature,
        "pub fn open(root: PathBuf) -> Result<Self, Error> {"
    );
    assert!(
        !found
            .references
            .iter()
            .any(|r| r.name == "Index" && r.line == 2)
    );
}

#[test]
fn python() {
    check(
        Lang::Python,
        r#"import os.path
from typing import List as L

LIMIT = 10

class Cls(Base):
    @cached
    def m(self, x: int) -> str:
        def inner():
            pass
        return os.path.join(x)

def main():
    Cls().m(1)
"#,
        &[
            ("LIMIT", Constant, "LIMIT", None, 3),
            ("Cls", Class, "Cls", None, 5),
            ("m", Method, "Cls::m", Some(1), 7),
            ("inner", Function, "Cls::m::inner", Some(2), 8),
            ("main", Function, "main", None, 12),
        ],
        &[
            ("path", RefKind::Import),
            ("List", RefKind::Import),
            ("Base", RefKind::Type),
            ("int", RefKind::Type),
            ("cached", RefKind::Call),
            ("join", RefKind::Call),
            ("Cls", RefKind::Call),
            ("m", RefKind::Call),
        ],
    );
}

#[test]
fn javascript() {
    let found = check(
        Lang::JavaScript,
        r#"import React, { useState } from "react";

export const LIMIT = 5;
export const add = (a, b) => a + b;

export default class List extends Base {
  onClick = () => add(1, 2);
  render() {
    const local = useState(0);
    return <Item key={local} />;
  }
}

function* gen() { new Thing(); }
"#,
        &[
            ("LIMIT", Constant, "LIMIT", None, 2),
            ("add", Function, "add", None, 3),
            ("List", Class, "List", None, 5),
            ("onClick", Method, "List::onClick", Some(2), 6),
            ("render", Method, "List::render", Some(2), 7),
            ("gen", Function, "gen", None, 13),
        ],
        &[
            ("React", RefKind::Import),
            ("useState", RefKind::Import),
            ("useState", RefKind::Call),
            ("Base", RefKind::Type),
            ("Item", RefKind::Call),
            ("add", RefKind::Call),
            ("Thing", RefKind::Call),
        ],
    );
    assert_eq!(
        found.symbols[1].signature,
        "export const add = (a, b) => a + b"
    );
}

#[test]
fn typescript() {
    check(
        Lang::TypeScript,
        r#"import { Db } from "./db";

export interface Store {
  get(key: string): Item;
}
type Key = string;
enum Color { Red }
namespace app {
  export abstract class Repo extends Base implements Store {
    abstract flush(): void;
    get(key: Key): Item { return this.db.find(key); }
  }
}
"#,
        &[
            ("Store", Interface, "Store", None, 2),
            ("get", Method, "Store::get", Some(0), 3),
            ("Key", Type, "Key", None, 5),
            ("Color", Enum, "Color", None, 6),
            ("app", Module, "app", None, 7),
            ("Repo", Class, "app::Repo", Some(4), 8),
            ("flush", Method, "app::Repo::flush", Some(5), 9),
            ("get", Method, "app::Repo::get", Some(5), 10),
        ],
        &[
            ("Db", RefKind::Import),
            ("Item", RefKind::Type),
            ("Key", RefKind::Type),
            ("Base", RefKind::Type),
            ("Store", RefKind::Type),
            ("find", RefKind::Call),
        ],
    );
}

#[test]
fn tsx() {
    check(
        Lang::Tsx,
        r#"type Props = { n: number };

export function App({ n }: Props) {
  return <div><Counter start={n} /></div>;
}
"#,
        &[
            ("Props", Type, "Props", None, 0),
            ("App", Function, "App", None, 2),
        ],
        &[("Props", RefKind::Type), ("Counter", RefKind::Call)],
    );
}

#[test]
fn go() {
    check(
        Lang::Go,
        r#"package main

import "net/http"

const Max = 3

var debug bool

type Server struct {
	mux *http.ServeMux
}

type Handler interface {
	Serve(r Request)
}

type ID int

func (s *Server) Start() error {
	return http.ListenAndServe(":80", s.mux)
}

func main() {
	new(Server).Start()
}
"#,
        &[
            ("Max", Constant, "Max", None, 4),
            ("debug", Variable, "debug", None, 6),
            ("Server", Struct, "Server", None, 8),
            ("Handler", Interface, "Handler", None, 12),
            ("Serve", Method, "Handler::Serve", Some(3), 13),
            ("ID", Type, "ID", None, 16),
            ("Start", Method, "Server::Start", Some(2), 18),
            ("main", Function, "main", None, 22),
        ],
        &[
            ("net/http", RefKind::Import),
            ("ServeMux", RefKind::Type),
            ("Request", RefKind::Type),
            ("ListenAndServe", RefKind::Call),
            ("Start", RefKind::Call),
        ],
    );
}

#[test]
fn c() {
    check(
        Lang::C,
        r#"#include <stdio.h>
#include "list.h"
#define MAX 10
#define SQ(x) ((x) * (x))

typedef struct node {
    struct node *next;
} Node;

enum color { RED };

static void visit(Node *n);

char *name_of(Node *n) {
    printf("%d", SQ(MAX));
    return 0;
}
"#,
        &[
            ("MAX", Macro, "MAX", None, 2),
            ("SQ", Macro, "SQ", None, 3),
            ("Node", Type, "Node", None, 7),
            ("node", Struct, "node", None, 5),
            ("color", Enum, "color", None, 9),
            ("visit", Function, "visit", None, 11),
            ("name_of", Function, "name_of", None, 13),
        ],
        &[
            ("stdio.h", RefKind::Import),
            ("list.h", RefKind::Import),
            ("Node", RefKind::Type),
            ("printf", RefKind::Call),
            ("SQ", RefKind::Call),
        ],
    );
}

#[test]
fn word_list() {
    assert_eq!(
        words("let foo_1 = bar(foo_1, x, 42abc, _y); // Ünï héllo"),
        ["_y", "bar", "foo_1", "let", "llo"]
    );
    assert!(words("").is_empty());
    assert_eq!(words("ab"), ["ab"]);
}

#[test]
fn extensions() {
    for (ext, lang) in [
        ("rs", Lang::Rust),
        ("PY", Lang::Python),
        ("jsx", Lang::JavaScript),
        ("mjs", Lang::JavaScript),
        ("cts", Lang::TypeScript),
        ("tsx", Lang::Tsx),
        ("go", Lang::Go),
        ("h", Lang::C),
    ] {
        assert_eq!(Lang::from_extension(ext), Some(lang), "{ext}");
    }
    assert_eq!(Lang::from_extension("md"), None);
}

const LANGS: [Lang; 7] = [
    Lang::Rust,
    Lang::Python,
    Lang::JavaScript,
    Lang::TypeScript,
    Lang::Tsx,
    Lang::Go,
    Lang::C,
];

#[test]
fn broken_input_does_not_panic() {
    let inputs = [
        "",
        "\0\u{fffd}é",
        "}}}} ))) ;;; <<<",
        "fn (",
        "class {",
        "impl<",
        "def f(:\n  class",
        "func (s *",
        "#include <",
        "const = => {",
        "\"unterminated é",
        &"(".repeat(5_000),
        &"mod m { fn é() { ".repeat(300),
    ];
    for lang in LANGS {
        for input in inputs {
            extract(lang, input);
        }
    }
    let found = extract(Lang::Rust, "fn ok() {}\nstruct {{{\n");
    assert!(found.symbols.iter().any(|s| s.name == "ok"));
}

#[test]
fn long_signature_is_cut() {
    let source = format!("fn f(a: &str /* {} */) {{}}", "é".repeat(500));
    let found = extract(Lang::Rust, &source);
    assert_eq!(found.symbols[0].signature.chars().count(), 200);
}

#[test]
fn large_file_is_fast() {
    let source: String = (0..1_000)
        .map(|i| {
            format!("struct S{i};\nimpl S{i} {{\n    fn f(&self) {{ g{i}(Vec::new()) }}\n}}\n\n")
        })
        .collect();
    extract(Lang::Rust, ""); // compile the query outside the timing
    let start = std::time::Instant::now();
    let found = extract(Lang::Rust, &source);
    let elapsed = start.elapsed();
    assert_eq!(found.symbols.len(), 2_000);
    assert!(elapsed.as_secs_f64() < 2.0, "{elapsed:?}");
    println!("5000 lines: {elapsed:?}");
}
