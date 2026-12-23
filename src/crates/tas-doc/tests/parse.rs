use tas_doc::{Block, BlockKind, Callout, Document, Format, Inline, parse};

fn md(source: &str) -> Document {
    parse(source, Format::Markdown)
}

fn adoc(source: &str) -> Document {
    parse(source, Format::AsciiDoc)
}

fn text(s: &str) -> Inline {
    Inline::Text(s.into())
}

fn kinds(blocks: &[Block]) -> Vec<&BlockKind> {
    blocks.iter().map(|b| &b.kind).collect()
}

/// (target, wiki, source text) of every link.
fn links<'a>(doc: &'a Document, source: &'a str) -> Vec<(&'a str, bool, &'a str)> {
    doc.links
        .iter()
        .map(|l| (l.target.as_str(), l.wiki, &source[l.range.clone()]))
        .collect()
}

fn tasks(doc: &Document) -> Vec<(&str, bool)> {
    doc.tasks
        .iter()
        .map(|t| (t.text.as_str(), t.done))
        .collect()
}

fn frontmatter(doc: &Document) -> Vec<(&str, &str)> {
    doc.frontmatter
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

#[test]
fn markdown_blocks_and_ranges() {
    let source = "# Title\n\nSome *em* **strong** ~~gone~~ `code` $x^2$\n\n---\n\n```rust\nfn a() {}\n```\n\n$$\ny\n$$\n\n```math\nz\n```\n\n<div>raw</div>\n";
    let doc = md(source);
    let slices: Vec<_> = doc
        .blocks
        .iter()
        .map(|b| &source[b.range.clone()])
        .collect();
    assert_eq!(slices[0], "# Title");
    assert_eq!(slices[2], "---");
    assert_eq!(slices[3], "```rust\nfn a() {}\n```");
    assert_eq!(
        kinds(&doc.blocks)[1..],
        [
            &BlockKind::Paragraph(vec![
                text("Some "),
                Inline::Emphasis(vec![text("em")]),
                text(" "),
                Inline::Strong(vec![text("strong")]),
                text(" "),
                Inline::Strike(vec![text("gone")]),
                text(" "),
                Inline::Code("code".into()),
                text(" "),
                Inline::Math("x^2".into()),
            ]),
            &BlockKind::Rule,
            &BlockKind::Code {
                lang: Some("rust".into()),
                code: "fn a() {}".into()
            },
            &BlockKind::Math("y".into()),
            &BlockKind::Math("z".into()),
            &BlockKind::Html("<div>raw</div>".into()),
        ]
    );
}

#[test]
fn markdown_table_footnote_image_and_break() {
    let doc = md(
        "| a | b |\n|---|---|\n| 1 | [[n\\|alias]] |\n\ntext[^1]  \n![alt](i.png)\n\n[^1]: note\n",
    );
    let BlockKind::Table { header, rows } = &doc.blocks[0].kind else {
        panic!("{:?}", doc.blocks[0]);
    };
    assert_eq!(header, &[vec![text("a")], vec![text("b")]]);
    assert!(matches!(&rows[0][1][0], Inline::Link { target, wiki: true, .. } if target == "n"));
    assert_eq!(
        doc.blocks[1].kind,
        BlockKind::Paragraph(vec![
            text("text"),
            text("[^1]"),
            Inline::LineBreak,
            Inline::Image {
                src: "i.png".into(),
                alt: "alt".into()
            },
        ])
    );
    assert_eq!(
        doc.blocks[2].kind,
        BlockKind::Paragraph(vec![text("[^1]: "), text("note")])
    );
}

#[test]
fn mermaid_in_both_formats() {
    let expected = BlockKind::Mermaid {
        source: "graph TD\n  A-->B".into(),
    };
    for doc in [
        md("```mermaid\ngraph TD\n  A-->B\n```\n"),
        adoc("[mermaid]\n----\ngraph TD\n  A-->B\n----\n"),
        adoc("[mermaid]\n....\ngraph TD\n  A-->B\n....\n"),
        adoc("[source,mermaid]\n----\ngraph TD\n  A-->B\n----\n"),
        adoc("[mermaid]\ngraph TD\n  A-->B\n"),
    ] {
        assert_eq!(kinds(&doc.blocks), [&expected]);
    }
}

#[test]
fn github_alerts() {
    for (name, kind) in [
        ("NOTE", Callout::Note),
        ("TIP", Callout::Tip),
        ("IMPORTANT", Callout::Important),
        ("WARNING", Callout::Warning),
        ("CAUTION", Callout::Caution),
    ] {
        for source in [
            format!("> [!{name}]\n> body\n"),
            format!("> [!{name}]\n>\n> body\n"),
            format!("> [!{name}]  \n> body\n"),
        ] {
            let doc = md(&source);
            let BlockKind::Callout {
                kind: found,
                blocks,
            } = &doc.blocks[0].kind
            else {
                panic!("{source}: {:?}", doc.blocks);
            };
            assert_eq!(*found, kind);
            assert_eq!(kinds(blocks), [&BlockKind::Paragraph(vec![text("body")])]);
        }
    }
    let doc = md("> plain [!NOTE]\n\n> [!OTHER]\n");
    assert!(matches!(doc.blocks[0].kind, BlockKind::Quote(_)));
    assert!(matches!(doc.blocks[1].kind, BlockKind::Quote(_)));
}

#[test]
fn markdown_links_and_wiki_links() {
    let source = "é [[note]] and [[b|Alias]], [[c#Part two]], [[sym:src/a.rs::Foo]]\n\n> [web](https://x.dev/a) [ref][r] https://y.dev\n> [[quoted]]\n\n`[[code]]` \\[[escaped]] [[]] [[open\n\n```\n[[fenced]]\n```\n\n[r]: ./rel.md\n";
    let doc = md(source);
    assert_eq!(
        links(&doc, source),
        [
            ("note", true, "[[note]]"),
            ("b", true, "[[b|Alias]]"),
            ("c#Part two", true, "[[c#Part two]]"),
            ("sym:src/a.rs::Foo", true, "[[sym:src/a.rs::Foo]]"),
            ("https://x.dev/a", false, "[web](https://x.dev/a)"),
            ("./rel.md", false, "[ref][r]"),
            ("https://y.dev", false, "https://y.dev"),
            ("quoted", true, "[[quoted]]"),
        ]
    );
    let BlockKind::Paragraph(content) = &doc.blocks[0].kind else {
        panic!();
    };
    assert_eq!(content[0], text("é "));
    assert_eq!(
        content[3],
        Inline::Link {
            target: "b".into(),
            wiki: true,
            children: vec![text("Alias")]
        }
    );
    assert!(doc.tags.is_empty(), "{:?}", doc.tags);
}

#[test]
fn markdown_tags() {
    let source = "---\ntags: [rust, \"#ui\"]\n---\n# Head #work\n\n#a/b-c_d (#paren) #rust #1 a#no C# [x](u.md#frag) https://x.dev/#top https://x.dev/p#sec\n\n`#code` <!-- #html -->\n\n```\n#fenced\n```\n\n[[note#heading]]\n";
    assert_eq!(md(source).tags, ["rust", "ui", "work", "a/b-c_d", "paren"]);
}

#[test]
fn markdown_frontmatter() {
    let doc = md(
        "---\ntitle: \"A: b\"\ntags:\n  - x\n  - 'y'\nstatus: done\n# comment\nempty:\n---\nbody\n",
    );
    assert_eq!(
        frontmatter(&doc),
        [
            ("title", "A: b"),
            ("tags", "x, y"),
            ("status", "done"),
            ("empty", "")
        ]
    );
    assert_eq!(doc.tags, ["x", "y"]);
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(md("---\ntags: a, b\n---\n").tags, ["a", "b"]);
}

#[test]
fn markdown_tasks() {
    let source =
        "- [ ] write **docs** for [[x|the x]]\n  - [x] nested\n- plain\n\n1. [x] ordered\n";
    let doc = md(source);
    assert_eq!(
        tasks(&doc),
        [
            ("write docs for the x", false),
            ("nested", true),
            ("ordered", true)
        ]
    );
    assert_eq!(&source[doc.tasks[1].range.clone()], "- [x] nested");
    let BlockKind::List { ordered, items } = &doc.blocks[0].kind else {
        panic!();
    };
    assert!(!ordered);
    assert_eq!(items[0].checked, Some(false));
    assert_eq!(items[1].checked, None);
}

#[test]
fn markdown_rule_that_looks_like_frontmatter() {
    // markdown 1.0.0 panics on this input with frontmatter enabled.
    let doc = md("---\n\n+");
    assert_eq!(doc.blocks[0].kind, BlockKind::Rule);
    assert!(matches!(doc.blocks[1].kind, BlockKind::List { .. }));
}

#[test]
fn headings_and_anchors() {
    let source = "# Hello, World!\n\n## `a_b` - *c*?\n\n> ## Hello World\n\nÜber\n---\n";
    let doc = md(source);
    let found: Vec<_> = doc
        .headings
        .iter()
        .map(|h| (h.level, h.text.as_str(), h.anchor.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (1, "Hello, World!", "hello-world"),
            (2, "a_b - c?", "a_b---c"),
            (2, "Hello World", "hello-world-1"),
            (2, "Über", "über"),
        ]
    );
    assert_eq!(&source[doc.headings[0].range.clone()], "# Hello, World!");
}

#[test]
fn asciidoc_header_sections_and_inlines() {
    let source = "// comment\n= The Title\nAn Author\n:status: done\n:tags: a, b\n\n== Part #work\n\nSome *bold* _it_ **un**bounded `#code` stem:[x] snake_case 2*3 +\nimage:i.png[pic] #mark#\n\n'''\n";
    let doc = adoc(source);
    assert_eq!(frontmatter(&doc), [("status", "done"), ("tags", "a, b")]);
    assert_eq!(doc.tags, ["a", "b", "work"]);
    let headings: Vec<_> = doc
        .headings
        .iter()
        .map(|h| (h.level, h.anchor.as_str(), &source[h.range.clone()]))
        .collect();
    assert_eq!(
        headings,
        [
            (1, "the-title", "= The Title"),
            (2, "part-work", "== Part #work")
        ]
    );
    assert_eq!(
        doc.blocks[2].kind,
        BlockKind::Paragraph(vec![
            text("Some "),
            Inline::Strong(vec![text("bold")]),
            text(" "),
            Inline::Emphasis(vec![text("it")]),
            text(" "),
            Inline::Strong(vec![text("un")]),
            text("bounded "),
            Inline::Code("#code".into()),
            text(" "),
            Inline::Math("x".into()),
            text(" snake_case 2*3"),
            Inline::LineBreak,
            Inline::Image {
                src: "i.png".into(),
                alt: "pic".into()
            },
            text(" #mark#"),
        ])
    );
    assert_eq!(doc.blocks[3].kind, BlockKind::Rule);
}

#[test]
fn asciidoc_links() {
    let source = "See xref:other.adoc[the *other*], <<anchor>>, <<a,Label>>,\nlink:u.html#frag[U] and https://x.dev/#top. `<<code>>`\n";
    let doc = adoc(source);
    assert_eq!(
        links(&doc, source),
        [
            ("other.adoc", false, "xref:other.adoc[the *other*]"),
            ("anchor", false, "<<anchor>>"),
            ("a", false, "<<a,Label>>"),
            ("u.html#frag", false, "link:u.html#frag[U]"),
            ("https://x.dev/#top", false, "https://x.dev/#top"),
        ]
    );
    assert!(doc.tags.is_empty(), "{:?}", doc.tags);
}

#[test]
fn asciidoc_lists_and_tasks() {
    let source =
        "* [ ] open\n** [x] child\n* [*] shut\n+\n----\nattached\n----\n\n//\n. one\n. two\n";
    let doc = adoc(source);
    assert_eq!(
        tasks(&doc),
        [("open", false), ("child", true), ("shut", true)]
    );
    assert_eq!(&source[doc.tasks[1].range.clone()], "** [x] child");
    let [first, second] = &doc.blocks[..] else {
        panic!("{:?}", doc.blocks);
    };
    let BlockKind::List { ordered, items } = &first.kind else {
        panic!();
    };
    assert!(!ordered);
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0].blocks[1].kind, BlockKind::List { .. }));
    assert!(matches!(&items[1].blocks[1].kind, BlockKind::Code { code, .. } if code == "attached"));
    assert!(matches!(second.kind, BlockKind::List { ordered: true, .. }));
    assert_eq!(&source[second.range.clone()], ". one\n. two");
}

#[test]
fn asciidoc_delimited_blocks_and_admonitions() {
    let source = "[source,rust]\n----\nfn a() {} // #no\n\n----\n\nWARNING: hot\nvery\n\n[TIP]\n====\ninside\n====\n\n[NOTE]\nshort\n\n____\nquoted\n____\n\n////\n#hidden\n////\n";
    let doc = adoc(source);
    assert_eq!(
        doc.blocks[0].kind,
        BlockKind::Code {
            lang: Some("rust".into()),
            code: "fn a() {} // #no\n".into()
        }
    );
    assert!(source[doc.blocks[0].range.clone()].starts_with("[source,rust]\n----"));
    let callouts: Vec<_> = doc.blocks[1..4]
        .iter()
        .map(|b| match &b.kind {
            BlockKind::Callout { kind, blocks } => (*kind, &source[blocks[0].range.clone()]),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        callouts,
        [
            (Callout::Warning, "hot\nvery"),
            (Callout::Tip, "inside"),
            (Callout::Note, "short")
        ]
    );
    assert!(matches!(doc.blocks[4].kind, BlockKind::Quote(_)));
    assert_eq!(doc.blocks.len(), 5);
    assert!(doc.tags.is_empty());
}

#[test]
fn asciidoc_table() {
    let doc = adoc("|===\n| a | b\n\n| 1\n| *2*\n|===\n");
    assert_eq!(
        kinds(&doc.blocks),
        [&BlockKind::Table {
            header: vec![vec![text("a")], vec![text("b")]],
            rows: vec![vec![vec![text("1")], vec![Inline::Strong(vec![text("2")])]]],
        }]
    );
}

/// Every range must stay inside the source, on character boundaries.
fn check(source: &str) {
    for format in [Format::Markdown, Format::AsciiDoc] {
        let doc = parse(source, format);
        let ranges = (doc.blocks.iter().map(|b| &b.range))
            .chain(doc.links.iter().map(|l| &l.range))
            .chain(doc.tasks.iter().map(|t| &t.range))
            .chain(doc.headings.iter().map(|h| &h.range));
        for range in ranges {
            assert!(
                source.get(range.clone()).is_some(),
                "{format:?} {range:?} {source:?}"
            );
        }
    }
}

#[test]
fn odd_input_never_panics() {
    for source in [
        "",
        "\n\n",
        "\u{feff}# bom [[a]]",
        "```",
        "```mermaid\n",
        "$$\n",
        "---\n",
        "----\n",
        "|===\n",
        "|===\nx\n|===",
        "[[",
        "]]",
        "[[a\nb]]",
        "<<",
        "<<>>",
        "*",
        "**",
        "_ _",
        "`",
        "#",
        "> [!NOTE]",
        "- [ ]",
        "* [x] ",
        "* a\n+\n",
        "* a\n+\n[source]\n",
        "[source,rust]",
        "link:[",
        "xref:",
        "image:x[",
        ":a:",
        "= ",
        "==",
        "a +\r\nb\r\n",
        "é`é*é_é<<é>>[[é]]#é",
        "- [a]: b\n[a]",
        "| a\n|-\n[[x|y]]",
    ] {
        check(source);
    }
    for unit in ["> ", "- ", "* ", "[", "*a ", "**", "_", "====\n", "<<a,"] {
        check(&unit.repeat(2000));
    }
    let nested: String = (4..200).map(|n| "=".repeat(n) + "\n").collect();
    check(&nested);
}

#[test]
fn random_input_never_panics() {
    const PARTS: &[&str] = &[
        "a", " ", "\n", "\n\n", "é", "#", "*", "_", "`", "~", "[", "]", "[[", "]]", "(", ")", "|",
        "-", "=", "+", ".", ":", "!", "<", ">", "\\", "$", "\t", "\r", "- [x] ", "* ", "```",
        "----\n", "====\n", "|===\n", "---\n", "> ", "http://", "xref:", "[^1]", "tags", "| ",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % n
    };
    for _ in 0..4000 {
        let source: String = (0..next(40)).map(|_| PARTS[next(PARTS.len())]).collect();
        check(&source);
    }
}
