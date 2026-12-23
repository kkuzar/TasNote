use std::fs;
use std::path::Path;
use tas_index::{Index, IndexOptions, ScanReport, Source};
use tempfile::TempDir;

fn write(root: &Path, path: &str, content: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, content).unwrap();
}

fn vault(files: &[(&str, &str)]) -> (TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        write(dir.path(), path, content);
    }
    let mut index = Index::in_memory(dir.path()).unwrap();
    index.scan().unwrap();
    (dir, index)
}

fn report(indexed: usize, unchanged: usize, removed: usize) -> ScanReport {
    ScanReport {
        indexed,
        unchanged,
        removed,
    }
}

const NOTES: &[(&str, &str)] = &[
    (
        "Home.md",
        "# Home\n\n[[Rust Notes|the notes]] and [[Rust Notes#Traits]].\n\n[rel](sub/deep.md) #inbox\n\n- [ ] buy milk\n- [x] old chore\n",
    ),
    (
        "sub/deep.md",
        "# Deep\n\nSee [up](../Rust%20Notes.md), [web](https://example.com/Home.md) and [code](sym:src/lib.rs::helper). #inbox #deep\n",
    ),
    (
        "Rust Notes.md",
        "# Rust Notes\n\n## Traits\n\nOwnership and borrowing. [[home]]\n",
    ),
    ("a/dup.md", "a\n"),
    ("b/dup.md", "b\n"),
];

#[test]
fn scan_skips_ignored_binary_and_large_files() {
    let (dir, index) = vault(&[
        ("n.md", "# n\n"),
        ("doc.adoc", "= Doc\n"),
        ("src/a.rs", "fn a() {}\n"),
        ("target/x.rs", "fn x() {}\n"),
        ("node_modules/y.js", "function y() {}\n"),
        (".tasnote/z.md", "z\n"),
        ("ignored/i.md", "i\n"),
        (".gitignore", "ignored/\n"),
        ("data.bin", "?"),
        ("bin.md", "a\0b"),
    ]);
    write(dir.path(), "big.md", &"x".repeat(3 * 1024 * 1024));
    let mut index = index;
    assert_eq!(index.scan().unwrap(), report(0, 3, 0));
    assert_eq!(index.files().unwrap(), ["doc.adoc", "n.md", "src/a.rs"]);
}

#[test]
fn rescan_is_incremental_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.md", "- [ ] one\n");
    write(dir.path(), "b.md", "b\n");
    let db = dir.path().join(".tasnote/index.db");
    let mut index = Index::open(dir.path(), &db).unwrap();
    assert_eq!(index.scan().unwrap(), report(2, 0, 0));
    assert_eq!(index.scan().unwrap(), report(0, 2, 0));
    drop(index);
    let mut index = Index::open(dir.path(), &db).unwrap();
    assert_eq!(index.scan().unwrap(), report(0, 2, 0));
    // Same content, new mtime: the hash says unchanged.
    write(dir.path(), "b.md", "b\n");
    assert_eq!(index.scan().unwrap(), report(0, 2, 0));
    write(dir.path(), "a.md", "- [ ] one\n- [ ] two\n");
    assert_eq!(index.scan().unwrap(), report(1, 1, 0));
    assert_eq!(index.tasks(false).unwrap().len(), 2);
    fs::remove_file(dir.path().join("a.md")).unwrap();
    assert_eq!(index.scan().unwrap(), report(0, 1, 1));
    assert!(index.tasks(true).unwrap().is_empty());
    assert!(index.search("two", 10).unwrap().is_empty());
}

#[test]
fn update_and_remove_one_file() {
    let (_dir, mut index) = vault(&[]);
    assert!(index.update_file("n.md", "#old\n").unwrap());
    assert!(!index.update_file("n.md", "#old\n").unwrap());
    assert!(index.update_file("n.md", "#new\n").unwrap());
    assert_eq!(index.tags().unwrap(), [("new".to_string(), 1)]);
    assert!(!index.update_file("n.txt", "x").unwrap());
    index.remove_file("n.md").unwrap();
    assert!(index.files().unwrap().is_empty());
    assert!(index.tags().unwrap().is_empty());
}

#[test]
fn backlinks_by_alias_heading_name_and_relative_path() {
    let (_dir, index) = vault(NOTES);
    let back = index.backlinks("Rust Notes.md").unwrap();
    let from: Vec<_> = back.iter().map(|l| (l.path.as_str(), l.line)).collect();
    assert_eq!(from, [("Home.md", 2), ("Home.md", 2), ("sub/deep.md", 2)]);
    assert!(back[0].preview.starts_with("[[Rust Notes|the notes]]"));
    assert_eq!(index.backlinks("sub/deep.md").unwrap().len(), 1);
    assert_eq!(index.backlinks("Home.md").unwrap().len(), 1);
}

#[test]
fn resolve_wiki_cases() {
    let (_dir, index) = vault(NOTES);
    let resolve = |t: &str| index.resolve_wiki(t).unwrap();
    let is = |t: &str, p: &str| assert_eq!(resolve(t).as_deref(), Some(p), "{t}");
    is("Home.md", "Home.md");
    is("Home", "Home.md");
    is("home", "Home.md");
    is("rust notes#Traits", "Rust Notes.md");
    is("deep", "sub/deep.md");
    is("a/dup", "a/dup.md");
    for t in ["dup", "missing", "#Traits", ""] {
        assert_eq!(resolve(t), None, "{t}");
    }
}

#[test]
fn tags_tasks_and_graph() {
    let (_dir, index) = vault(NOTES);
    assert_eq!(
        index.tags().unwrap(),
        [("inbox".to_string(), 2), ("deep".to_string(), 1)]
    );
    let open = index.tasks(false).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].text, "buy milk");
    assert_eq!(open[0].location.line, 6);
    assert_eq!(open[0].location.preview, "- [ ] buy milk");
    assert_eq!(index.tasks(true).unwrap().len(), 2);
    let edges: Vec<_> = index
        .graph()
        .unwrap()
        .into_iter()
        .map(|e| format!("{} > {}", e.from, e.to))
        .collect();
    assert_eq!(
        edges,
        [
            "Home.md > Rust Notes.md",
            "Home.md > sub/deep.md",
            "Rust Notes.md > Home.md",
            "sub/deep.md > Rust Notes.md",
            "sub/deep.md > sym:src/lib.rs::helper",
        ]
    );
}

#[test]
fn search_notes_and_symbols() {
    let mut files = NOTES.to_vec();
    files.push(("src/lib.rs", "pub fn borrowing() {}\n"));
    let (_dir, index) = vault(&files);
    let hits = index.search("borrow", 10).unwrap();
    assert_eq!(hits[0].path, "Rust Notes.md");
    assert_eq!(hits[0].line, 4);
    assert!(hits[0].preview.starts_with("Ownership"));
    assert_eq!(hits[1].path, "src/lib.rs");
    assert_eq!(index.search("borrowing", 10).unwrap()[0].path, "src/lib.rs");
    assert_eq!(index.search("borrow", 1).unwrap().len(), 1);
    assert!(index.search("\"(*", 10).unwrap().is_empty());
    let outline = index.outline("Rust Notes.md").unwrap();
    let names: Vec<_> = outline.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Rust Notes", "Traits"]);
    assert_eq!(outline[1].qualified_name, "Rust Notes.md#traits");
}

#[test]
fn find_symbols_ranks_exact_then_prefix_then_subsequence() {
    let (_dir, index) = vault(&[(
        "a.rs",
        "fn open_index() {}\nfn open() {}\nfn reopen() {}\nfn other() {}\nstruct Store;\nimpl Store { fn opener(&self) {} }\n",
    )]);
    let names = |q: &str, limit| {
        let hits = index.find_symbols(q, limit).unwrap();
        hits.into_iter().map(|s| s.name).collect::<Vec<_>>()
    };
    assert_eq!(
        names("open", 10),
        ["open", "opener", "open_index", "reopen"]
    );
    assert_eq!(names("open", 1), ["open"]);
    assert_eq!(names("opidx", 10), ["open_index"]);
    assert_eq!(names("open_in", 10), ["open_index"]);
    assert!(names("Store", 10).contains(&"opener".to_string()));
    assert!(names("", 10).is_empty());
    assert!(names("zzz", 10).is_empty());
}

const CODE: &[(&str, &str)] = &[
    (
        "src/store.rs",
        "pub fn helper() {}\npub fn twice() {}\n\nfn local() {\n    helper();\n}\n",
    ),
    (
        "src/main.rs",
        "mod store;\nuse crate::store::helper;\n\nfn main() {\n    helper();\n    store::twice();\n    String::from(\"x\");\n    only();\n}\n",
    ),
    ("src/other.rs", "pub fn only() {}\npub fn twice() {}\n"),
    ("web/app.py", "def run():\n    helper()\n"),
];

#[test]
fn definitions_across_files() {
    let (_dir, index) = vault(CODE);
    let defs = index.definitions("twice", Some("src/other.rs")).unwrap();
    assert_eq!(defs[0].location.path, "src/other.rs");
    assert_eq!(defs[0].location.confidence, 1.0);
    assert_eq!(defs[0].location.source, Source::Syntax);
    assert_eq!(defs[1].location.confidence, 0.5);
    assert_eq!(defs[1].location.source, Source::Index);
    let defs = index.definitions("twice", Some("src/main.rs")).unwrap();
    assert_eq!(defs[0].location.path, "src/store.rs");
    assert_eq!(defs[0].location.confidence, 0.9);
    let only = index.definitions("only", None).unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].location.confidence, 0.8);
    assert_eq!(only[0].location.preview, "pub fn only() {}");
    assert!(index.definitions("from", None).unwrap().is_empty());
}

#[test]
fn usages_carry_confidence_and_external_names_are_dropped() {
    let mut files = CODE.to_vec();
    files.push(("n.md", "[h](sym:src/store.rs::helper)\n"));
    let (_dir, index) = vault(&files);
    let found = |name: &str| {
        let hits = index.usages(name).unwrap();
        hits.into_iter()
            .map(|l| (l.path, l.line, l.confidence))
            .collect::<Vec<_>>()
    };
    let helper = found("helper");
    assert!(helper.contains(&("src/store.rs".into(), 4, 1.0)));
    assert!(helper.contains(&("src/main.rs".into(), 4, 0.9)));
    assert!(helper.contains(&("n.md".into(), 0, 1.0)));
    // Python cannot call into Rust.
    assert!(helper.iter().all(|h| h.0 != "web/app.py"));
    assert_eq!(found("only"), [("src/main.rs".to_string(), 7, 0.8)]);
    assert!(found("from").is_empty());
    assert!(found("String").is_empty());
}

#[test]
fn references_follow_their_targets() {
    let (dir, mut index) = vault(&[("a.rs", "fn main() {\n    later();\n}\n")]);
    assert!(index.usages("later").unwrap().is_empty());
    write(dir.path(), "b.rs", "pub fn later() {}\n");
    assert_eq!(index.scan().unwrap(), report(1, 1, 0));
    assert_eq!(index.usages("later").unwrap().len(), 1);
    // An edit of the target keeps one usage.
    write(dir.path(), "b.rs", "// moved\npub fn later() {}\n");
    index.scan().unwrap();
    assert_eq!(index.usages("later").unwrap().len(), 1);
    index.remove_file("b.rs").unwrap();
    assert!(index.usages("later").unwrap().is_empty());
}

#[test]
fn indexes_300_files_quickly() {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..150 {
        let next = (n + 1) % 150;
        let mut code = String::new();
        for f in 0..10 {
            code.push_str(&format!(
                "pub fn item_{n}_{f}(x: u32) -> u32 {{\n    item_{next}_{f}(x) + 1\n}}\n\n"
            ));
        }
        write(dir.path(), &format!("src/m{n}.rs"), &code);
        let note = format!("# Note {n}\n\n[[note{next}]] #t\n\n- [ ] task\n\nsome words here\n");
        write(dir.path(), &format!("notes/note{n}.md"), &note);
    }
    let start = std::time::Instant::now();
    let mut index = Index::open(dir.path(), &dir.path().join(".tasnote/index.db")).unwrap();
    assert_eq!(index.scan().unwrap(), report(300, 0, 0));
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    assert_eq!(index.usages("item_0_0").unwrap().len(), 1);
    assert_eq!(index.backlinks("notes/note1.md").unwrap().len(), 1);
}

#[test]
fn an_index_of_another_schema_version_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(".tasnote/index.db");
    std::fs::write(dir.path().join("a.md"), "# A\n").unwrap();
    tas_index::Index::open(dir.path(), &db)
        .unwrap()
        .scan()
        .unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();
    let mut index = tas_index::Index::open(dir.path(), &db).unwrap();
    assert!(index.files().unwrap().is_empty(), "old index dropped");
    assert_eq!(index.scan().unwrap().indexed, 1);
}

#[test]
fn a_scan_in_batches_answers_with_partial_results() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.rs", "pub fn alpha() {\n    beta();\n}\n");
    write(dir.path(), "b.rs", "pub fn beta() {\n    alpha();\n}\n");
    write(dir.path(), "c.rs", "pub fn gamma() {}\n");
    let mut index = Index::in_memory(dir.path()).unwrap();
    index.set_options(IndexOptions {
        batch_files: 1,
        ..IndexOptions::default()
    });
    let mut scanner = index.scanner().unwrap();
    assert!(!index.step(&mut scanner).unwrap());
    // One file is in, searchable, and counts as half done: its references are open.
    assert_eq!(index.totals().unwrap().0, 1);
    assert_eq!(index.files().unwrap().len(), 1);
    assert_eq!(scanner.done_files(), 0);
    let mut done = 0;
    while !index.step(&mut scanner).unwrap() {
        assert!(scanner.done_files() >= done);
        done = scanner.done_files();
    }
    assert_eq!(scanner.done_files(), 3);
    assert_eq!(scanner.report, report(3, 0, 0));
    assert_eq!(index.totals().unwrap(), (3, 7));
    // References across batches are resolved, in both directions.
    assert_eq!(index.usages("alpha").unwrap().len(), 1);
    assert_eq!(index.usages("beta").unwrap().len(), 1);
}

#[test]
fn an_interrupted_scan_resolves_its_references_later() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.rs", "fn main() {\n    later();\n}\n");
    write(dir.path(), "b.rs", "pub fn later() {}\n");
    let mut index = Index::in_memory(dir.path()).unwrap();
    let mut scanner = index.scanner().unwrap();
    // Stores the files; the references are still open when the scan is dropped.
    assert!(!index.step(&mut scanner).unwrap());
    assert!(index.usages("later").unwrap().is_empty());
    drop(scanner);
    assert_eq!(index.scan().unwrap(), report(0, 2, 0));
    assert_eq!(index.usages("later").unwrap().len(), 1);
}

#[test]
fn limits_and_binary_files_come_from_the_options() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "small.rs", "fn small() {}\n");
    write(dir.path(), "big.rs", &"fn big() {}\n".repeat(100));
    // A NUL in the first 8 KB, and one after it.
    write(dir.path(), "bin.rs", "fn bin() {}\0");
    write(dir.path(), "tail.rs", &format!("{}\0", "/".repeat(9000)));
    write(dir.path(), "gen/g.rs", "fn g() {}\n");
    let mut index = Index::in_memory(dir.path()).unwrap();
    index.set_options(IndexOptions {
        max_file_bytes: 10_000,
        exclude: vec!["gen/".into()],
        ..IndexOptions::default()
    });
    index.scan().unwrap();
    assert_eq!(index.files().unwrap(), ["big.rs", "small.rs"]);
    index.set_options(IndexOptions {
        max_file_bytes: 100,
        ..IndexOptions::default()
    });
    assert_eq!(index.scan().unwrap(), report(1, 1, 1));
    assert_eq!(index.files().unwrap(), ["gen/g.rs", "small.rs"]);
    assert!(index.find_symbols("big", 5).unwrap().is_empty());
}

#[test]
fn a_large_index_finds_files_without_listing_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut index = Index::in_memory(dir.path()).unwrap();
    for n in 0..20_001 {
        index.update_file(&format!("src/m{n:05}.rs"), "").unwrap();
    }
    index.update_file("lib/Needle.rs", "").unwrap();
    let found = |q: &str| index.path_candidates(q, 100).unwrap();
    assert_eq!(found("needle"), ["lib/Needle.rs"]);
    assert_eq!(found("ne"), ["lib/Needle.rs"]);
    assert_eq!(found("lib/nee"), ["lib/Needle.rs"]);
    assert_eq!(found("lbndl"), ["lib/Needle.rs"]);
    assert_eq!(found("").len(), 100);
    assert!(found("qqq").is_empty());
    assert_eq!(index.paths_under("lib").unwrap(), ["lib/Needle.rs"]);
}

#[test]
fn remove_files_drops_many_files_in_one_call() {
    let (_dir, mut index) = vault(NOTES);
    let gone = ["a/dup.md", "b/dup.md", "not/indexed.md"].map(String::from);
    index.remove_files(&gone).unwrap();
    assert_eq!(
        index.files().unwrap(),
        ["Home.md", "Rust Notes.md", "sub/deep.md"]
    );
    assert_eq!(index.totals().unwrap().0, 3);
    // Gone from the name lookups too.
    assert_eq!(index.resolve_wiki("dup").unwrap(), None);
    index.remove_files(&[]).unwrap();
    assert_eq!(index.files().unwrap().len(), 3);
}

#[test]
fn links_resolve_by_lookups_with_case_and_non_ascii_names() {
    let (_dir, index) = vault(&[
        ("Über Notes.md", "# Ü\n"),
        ("x/Case.md", "case\n"),
        ("a.b.md", "dots\n"),
        (
            "from.md",
            "[[über notes]] [[ÜBER NOTES#h]] [[X/CASE]] [[a.b]] [[a]] [t](Über%20Notes.md)\n",
        ),
    ]);
    let resolve = |t: &str| index.resolve_wiki(t).unwrap();
    assert_eq!(resolve("über notes").as_deref(), Some("Über Notes.md"));
    assert_eq!(resolve("X/CASE").as_deref(), Some("x/Case.md"));
    assert_eq!(resolve("a.b").as_deref(), Some("a.b.md"));
    assert_eq!(resolve("a"), None);
    let back = index.backlinks("Über Notes.md").unwrap();
    assert_eq!(back.len(), 3, "{back:?}");
    assert!(back.iter().all(|l| l.path == "from.md"));
    assert_eq!(index.backlinks("x/Case.md").unwrap().len(), 1);
    assert_eq!(index.backlinks("a.b.md").unwrap().len(), 1);
}

#[test]
fn symbol_search_sorts_a_bounded_set_and_keeps_the_exact_name() {
    let mut code: String = (0..5001).map(|n| format!("fn a{n}() {{}}\n")).collect();
    code.push_str("fn a() {}\nfn xqz() {}\n");
    let (_dir, index) = vault(&[("lib.rs", &code)]);
    let names = |q: &str, limit| -> Vec<String> {
        let hits = index.find_symbols(q, limit).unwrap();
        hits.into_iter().map(|s| s.name).collect()
    };
    // The exact name is found even when more prefix matches exist than are sorted.
    assert_eq!(names("a", 1), ["a"]);
    assert_eq!(names("a", 3).len(), 3);
    // One letter never falls back to a subsequence pass over every symbol.
    assert!(names("q", 5).is_empty());
    assert_eq!(names("qz", 5), ["xqz"]);
}

#[test]
fn rules_apply_ignore_files_above_the_root_as_the_walk_does() {
    let outer = tempfile::tempdir().unwrap();
    write(outer.path(), ".gitignore", "*.gen.rs\n");
    let root = outer.path().join("inner");
    write(&root, "a.gen.rs", "fn a() {}\n");
    write(&root, "b.rs", "fn b() {}\n");
    let mut rules = tas_index::Rules::new(&root, &[]);
    assert!(rules.excluded("a.gen.rs", false));
    assert!(!rules.excluded("b.rs", false));
    let mut index = Index::in_memory(&root).unwrap();
    index.scan().unwrap();
    assert_eq!(index.files().unwrap(), ["b.rs"]);
    // A repository at the root does not stop them in the walk either.
    fs::create_dir(root.join(".git")).unwrap();
    let mut rules = tas_index::Rules::new(&root, &[]);
    assert!(rules.excluded("a.gen.rs", false));
    let mut index = Index::in_memory(&root).unwrap();
    index.scan().unwrap();
    assert_eq!(index.files().unwrap(), ["b.rs"]);
}
