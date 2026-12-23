use super::*;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn folder(files: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for f in files {
        let path = dir.path().join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x\n").unwrap();
    }
    dir
}

/// Waits for the first event that `want` accepts.
fn wait(rx: &Receiver<Event>, mut want: impl FnMut(&Event) -> bool) -> Event {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let event = rx.recv_timeout(left).expect("event not received");
        if want(&event) {
            return event;
        }
    }
}

/// An open workspace whose first scan is done.
fn opened(dir: &TempDir) -> (Workspace, Receiver<Event>) {
    let ws = Workspace::open(dir.path()).unwrap();
    let rx = ws.events().unwrap();
    assert!(ws.events().is_none());
    // The build reports once more after it is ready.
    wait(&rx, |e| {
        matches!(
            e,
            Event::IndexUpdated {
                progress: false,
                ..
            }
        )
    });
    (ws, rx)
}

#[test]
fn open_creates_the_app_folder_and_keeps_the_device_id() {
    let dir = folder(&[]);
    let (ws, _rx) = opened(&dir);
    for f in ["config.toml", "index.db", "device"] {
        assert!(dir.path().join(DOT).join(f).is_file(), "{f}");
    }
    assert_eq!(ws.config(), Config::default());
    assert_eq!(ws.root(), dir.path().canonicalize().unwrap());
    let device = std::fs::read_to_string(dir.path().join(".tasnote/device")).unwrap();
    assert_eq!(device.len(), 16);
    drop(ws);
    let again = Workspace::open(dir.path()).unwrap();
    assert_eq!(again.inner.device, device);
}

#[test]
fn open_refuses_a_missing_folder_and_a_broken_config() {
    let dir = folder(&[".tasnote/config.toml"]);
    assert!(Workspace::open(&dir.path().join("no")).is_err());
    assert!(Workspace::open(dir.path()).is_err());
}

#[test]
fn mode_detection() {
    let mode = |files: &[&str]| detect_mode(folder(files).path());
    assert_eq!(mode(&["a.md", "b.rs"]), Mode::Notebook);
    for manifest in [
        "Cargo.toml",
        "package.json",
        "go.mod",
        "pyproject.toml",
        "setup.py",
        "Makefile",
        "CMakeLists.txt",
        "App.xcodeproj/project.pbxproj",
    ] {
        assert_eq!(mode(&[manifest]), Mode::Ide, "{manifest}");
    }
    assert_eq!(mode(&[".git/HEAD", "a.rs", "b.py", "r.md"]), Mode::Ide);
    // Code five levels down (src/crates/x/src) still counts against notes near the top.
    let deep = [
        ".git/HEAD",
        "README.md",
        "docs/a.md",
        "docs/b.md",
        "src/crates/x/src/a.rs",
        "src/crates/x/src/b.rs",
        "src/crates/y/src/c.rs",
        "src/crates/y/src/d.rs",
    ];
    assert_eq!(mode(&deep), Mode::Ide);
    assert_eq!(mode(&[".git/HEAD", "a.rs", "b.md", "c.md"]), Mode::Notebook);
}

#[test]
fn tree_order_expansion_and_hidden_entries() {
    let dir = folder(&[
        "b.md",
        "A.md",
        "zoo/in.md",
        "Docs/deep/x.md",
        ".git/HEAD",
        "target/out",
        "node_modules/m",
        ".DS_Store",
    ]);
    let (ws, _rx) = opened(&dir);
    let rows = |open: &[&str]| -> Vec<(String, usize, bool)> {
        let open = open.iter().map(|s| (*s).to_owned()).collect();
        ws.tree(&open)
            .into_iter()
            .map(|e| (e.path, e.depth, e.is_dir))
            .collect()
    };
    let row = |p: &str, depth, is_dir| (p.to_owned(), depth, is_dir);
    assert_eq!(
        rows(&[]),
        [
            row("Docs", 0, true),
            row("zoo", 0, true),
            row("A.md", 0, false),
            row("b.md", 0, false)
        ]
    );
    assert_eq!(
        rows(&["Docs", "Docs/deep"])[..3],
        [
            row("Docs", 0, true),
            row("Docs/deep", 1, true),
            row("Docs/deep/x.md", 2, false)
        ]
    );
}

#[test]
fn file_kinds() {
    use tas_doc::Format::{AsciiDoc, Markdown};
    for (path, language, format) in [
        ("a/b.md", "markdown", Some(Markdown)),
        ("B.MARKDOWN", "markdown", Some(Markdown)),
        ("c.adoc", "text", Some(AsciiDoc)),
        ("m.rs", "rust", None),
        ("m.tsx", "tsx", None),
        ("m.h", "c", None),
        ("m.hpp", "cpp", None),
        ("m.yml", "yaml", None),
        ("m.zsh", "bash", None),
        ("m.kt", "kotlin", None),
        ("Cargo.toml", "toml", None),
        ("Makefile", "text", None),
        ("x.bin", "text", None),
    ] {
        let kind = Workspace::file_kind(path);
        assert_eq!(
            (kind.language.as_str(), kind.doc_format),
            (language, format),
            "{path}"
        );
    }
}

#[test]
fn save_read_and_index_update() {
    let dir = folder(&["target.md"]);
    let (ws, rx) = opened(&dir);
    ws.save("note.md", "# Hello\n\nSee [[target]].\n").unwrap();
    assert!(ws.read("note.md").unwrap().contains("[[target]]"));
    // Visible at once: save indexes before it returns.
    assert!(
        ws.backlinks("target.md")
            .iter()
            .any(|l| l.path == "note.md")
    );
    ws.save("lib.rs", "pub fn frobnicate() {}\n").unwrap();
    assert_eq!(ws.find_symbols("frobnicate", 5)[0].location.path, "lib.rs");
    // Own saves are not reported as outside changes; a real outside change is.
    std::fs::write(dir.path().join("other.md"), "new\n").unwrap();
    wait(&rx, |e| {
        assert!(
            !matches!(e, Event::FileChangedOnDisk(p) if p != "other.md"),
            "{e:?}"
        );
        matches!(e, Event::FileChangedOnDisk(_))
    });
}

#[test]
fn save_during_a_scan_does_not_wait_and_is_indexed_after_it() {
    let dir = folder(&[]);
    let (ws, rx) = opened(&dir);
    let shared = Arc::clone(&ws.inner.shared);
    let scanning = lock(&shared.writer);
    ws.save("lib.rs", "pub fn frobnicate() {}\n").unwrap();
    assert!(ws.find_symbols("frobnicate", 5).is_empty());
    drop(scanning);
    wait(&rx, |e| matches!(e, Event::IndexUpdated { .. }));
    assert_eq!(ws.find_symbols("frobnicate", 5).len(), 1);
}

#[test]
fn watcher_follows_outside_changes() {
    let dir = folder(&["sub/a.md"]);
    let (ws, rx) = opened(&dir);
    std::fs::write(dir.path().join("sub/a.md"), "# Changed\n[[b]]\n").unwrap();
    std::fs::write(dir.path().join("b.md"), "b\n").unwrap();
    std::fs::write(dir.path().join("data.json"), "{}\n").unwrap();
    // `data.json` is not indexed: its first outside change must be reported too.
    let mut wanted = HashSet::from(["sub/a.md", "data.json"]);
    let mut updated = false;
    wait(&rx, |e| {
        match e {
            Event::FileChangedOnDisk(p) => {
                wanted.remove(p.as_str());
            }
            Event::IndexUpdated { .. } => updated = true,
            Event::SyncFinished(_) => {}
        }
        wanted.is_empty() && updated
    });
    std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
    wait(
        &rx,
        |e| matches!(e, Event::IndexUpdated { removed, .. } if *removed > 0),
    );
    assert!(!ws.quick_open("", 10).contains(&"sub/a.md".to_owned()));
}

#[test]
fn create_note_and_path_safety() {
    let dir = folder(&[]);
    let (ws, _rx) = opened(&dir);
    assert_eq!(ws.create_note("idea").unwrap(), "idea.md");
    assert_eq!(ws.create_note("a/b/c.adoc").unwrap(), "a/b/c.adoc");
    assert!(ws.abs("a/b/c.adoc").is_file());
    assert_eq!(ws.create_note("v1.2").unwrap(), "v1.2.md");
    assert!(ws.create_note("idea").is_err());
    for bad in ["", "  ", "../out", "/tmp/out", "a/"] {
        assert!(ws.create_note(bad).is_err(), "{bad:?}");
    }
    assert!(ws.read("../x").is_err());
    assert!(ws.save("/etc/x", "").is_err());
}

#[cfg(unix)]
#[test]
fn save_keeps_permissions_and_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder(&["run.sh"]);
    let (ws, _rx) = opened(&dir);
    let script = ws.abs("run.sh");
    std::fs::set_permissions(&script, PermissionsExt::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&script, ws.abs("link.sh")).unwrap();
    ws.save("link.sh", "echo\n").unwrap();
    assert!(ws.abs("link.sh").is_symlink());
    assert_eq!(std::fs::read_to_string(&script).unwrap(), "echo\n");
    let mode = std::fs::metadata(&script).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn config_roundtrip() {
    let dir = folder(&[]);
    let (ws, _rx) = opened(&dir);
    let config = Config {
        sync: Some(BackendConfig::S3 {
            bucket: "b".into(),
            region: "r".into(),
            endpoint: String::new(),
            prefix: "vaults/v".into(),
        }),
        sync_interval_minutes: 5,
        external_editor: Some("zed".into()),
        sync_exclude: vec!["*.tmp".into()],
        index: IndexConfig {
            max_file_bytes: 1024,
            exclude: vec!["vendor/".into()],
            ..IndexConfig::default()
        },
    };
    ws.set_config(config.clone()).unwrap();
    assert_eq!(ws.config(), config);
    drop(ws);
    assert_eq!(Workspace::open(dir.path()).unwrap().config(), config);
}

#[test]
fn quick_open_ranking() {
    let files = ["main/other.rs", "src/main.rs", "src/domain.rs", "a.md"];
    let files = || files.map(String::from).to_vec();
    assert_eq!(
        rank(files(), "Main", 10),
        ["src/main.rs", "src/domain.rs", "main/other.rs"]
    );
    assert_eq!(rank(files(), "srma", 1), ["src/main.rs"]);
    assert_eq!(rank(files(), "", 2), ["a.md", "main/other.rs"]);
    assert!(rank(files(), "zzz", 10).is_empty());
}

#[test]
fn quick_open_uses_the_index() {
    let dir = folder(&["notes/plan.md", "other.md"]);
    let (ws, _rx) = opened(&dir);
    assert_eq!(ws.quick_open("plan", 5), ["notes/plan.md"]);
}

fn finished(rx: &Receiver<Event>) -> Result<SyncSummary, String> {
    match wait(rx, |e| matches!(e, Event::SyncFinished(_))) {
        Event::SyncFinished(r) => r,
        _ => unreachable!(),
    }
}

#[test]
fn sync_without_config_fails() {
    let dir = folder(&[]);
    let (ws, rx) = opened(&dir);
    ws.sync_now(Credentials::default(), "p".into());
    assert_eq!(finished(&rx), Err("sync is not configured".to_owned()));
}

#[test]
fn sync_exclude_reaches_the_sync_and_keeps_paths_local() {
    let config = Config {
        sync_exclude: vec!["*.tmp".into(), "private/".into()],
        ..Config::default()
    };
    assert_eq!(
        sync_options("d".into(), &config).exclude,
        config.sync_exclude
    );
    assert!(
        sync_options("d".into(), &Config::default())
            .exclude
            .is_empty()
    );
    // A config file from before the field still loads.
    let old: Config = toml::from_str("sync_interval_minutes = 1").unwrap();
    assert!(old.sync_exclude.is_empty());

    let bucket = tempfile::tempdir().unwrap();
    let config = Config {
        sync: Some(BackendConfig::Fs {
            root: bucket.path().to_str().unwrap().to_owned(),
        }),
        ..config
    };
    let (one, two) = (
        folder(&["note.md", "scratch.tmp", "private/key.md"]),
        folder(&[]),
    );
    let (a, a_rx) = opened(&one);
    a.set_config(config.clone()).unwrap();
    a.sync_now(Credentials::default(), "secret".into());
    assert_eq!(finished(&a_rx).unwrap().uploaded, 1);
    let (b, b_rx) = opened(&two);
    b.set_config(config).unwrap();
    b.sync_now(Credentials::default(), "secret".into());
    assert_eq!(finished(&b_rx).unwrap().downloaded, 1);
    assert!(two.path().join("note.md").exists());
    assert!(!two.path().join("scratch.tmp").exists());
    assert!(!two.path().join("private").exists());
}

#[test]
fn sync_uploads_and_a_second_device_downloads() {
    let bucket = tempfile::tempdir().unwrap();
    let config = Config {
        sync: Some(BackendConfig::Fs {
            root: bucket.path().to_str().unwrap().to_owned(),
        }),
        ..Config::default()
    };
    let (one, two) = (folder(&["note.md"]), folder(&[]));
    let (a, a_rx) = opened(&one);
    a.set_config(config.clone()).unwrap();
    a.sync_now(Credentials::default(), "secret".into());
    assert!(finished(&a_rx).unwrap().uploaded > 0);

    let (b, b_rx) = opened(&two);
    b.set_config(config).unwrap();
    b.sync_now(Credentials::default(), "secret".into());
    assert!(finished(&b_rx).unwrap().downloaded > 0);
    assert_eq!(b.read("note.md").unwrap(), "x\n");
    assert!(b.quick_open("note", 5).contains(&"note.md".to_owned()));
    b.sync_now(Credentials::default(), "wrong".into());
    assert!(finished(&b_rx).is_err());
}

#[test]
fn external_commands() {
    let abs = Path::new("/w/my notes/a#1.rs");
    let cmd = |editor| external_command(editor, abs, 4).unwrap();
    let enc = "/w/my%20notes/a%231.rs";
    assert_eq!(
        cmd(Some("code")),
        ("open", vec![format!("vscode://file{enc}:5")])
    );
    assert_eq!(
        cmd(Some("zed")),
        ("open", vec![format!("zed://file{enc}:5")])
    );
    assert_eq!(
        cmd(Some("xcode")),
        (
            "xed",
            ["--line", "5", "/w/my notes/a#1.rs"]
                .map(String::from)
                .to_vec()
        )
    );
    assert_eq!(
        cmd(Some("idea://open?file={path}&line={line}")),
        ("open", vec![format!("idea://open?file={enc}&line=5")])
    );
    assert_eq!(
        cmd(None),
        (
            "open",
            vec!["-t".to_owned(), "/w/my notes/a#1.rs".to_owned()]
        )
    );
    for bad in [
        "vim",
        "-a {path}",
        "file://{path}",
        "/bin/{path}",
        "x://no-path",
    ] {
        assert!(external_command(Some(bad), abs, 0).is_err(), "{bad}");
    }
}

#[test]
fn lazy_listing_of_a_folder_honors_ignore_files_not_excludes() {
    let dir = folder(&[
        "b.md",
        "A.md",
        "sub/keep.rs",
        "sub/drop.log",
        "sub/local.tmp",
        "sub/deep/x.rs",
        "build/out.rs",
        "hidden_by_ignore/y.md",
        "vendor/v.rs",
        ".github/ci.yml",
        ".git/HEAD",
        "target/out",
    ]);
    std::fs::write(dir.path().join(".gitignore"), "build/\n*.log\n").unwrap();
    std::fs::write(dir.path().join(".ignore"), "hidden_by_ignore/\n").unwrap();
    std::fs::write(dir.path().join("sub/.gitignore"), "*.tmp\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".tasnote")).unwrap();
    std::fs::write(
        dir.path().join(".tasnote/config.toml"),
        "[index]\nexclude = [\"vendor/\"]\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("empty")).unwrap();
    let (ws, _rx) = opened(&dir);
    let names = |d: &str| -> Vec<(String, bool, bool)> {
        ws.list_dir(d)
            .unwrap()
            .into_iter()
            .map(|e| (e.path, e.is_dir, e.has_children))
            .collect()
    };
    let row = |p: &str, d, c| (p.to_owned(), d, c);
    assert_eq!(
        names(""),
        [
            row(".github", true, true),
            row("empty", true, false),
            row("sub", true, true),
            // Left out of the index only.
            row("vendor", true, true),
            row(".gitignore", false, false),
            row(".ignore", false, false),
            row("A.md", false, false),
            row("b.md", false, false),
        ]
    );
    assert_eq!(
        names("sub"),
        [
            row("sub/deep", true, true),
            row("sub/.gitignore", false, false),
            row("sub/keep.rs", false, false),
        ]
    );
    assert!(ws.list_dir("..").is_err());
    assert!(ws.list_dir("A.md").is_err());
    // The index leaves out the same files.
    assert!(ws.quick_open("out", 10).is_empty());
    assert!(ws.quick_open("v.rs", 10).is_empty());

    // Outside changes to ignored files are not indexed either.
    std::fs::write(dir.path().join("sub/new.tmp.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.path().join("vendor/w.rs"), "fn vendored() {}\n").unwrap();
    std::fs::write(dir.path().join("sub/later.rs"), "fn later() {}\n").unwrap();
    until(|| !ws.find_symbols("later", 5).is_empty() && !ws.index_state().is_partial());
    assert!(ws.find_symbols("vendored", 5).is_empty());
}

fn until(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn paused(dir: &TempDir) -> Workspace {
    let inner = service::Service::open_paused(dir.path(), true).unwrap();
    Workspace { inner }
}

#[test]
fn index_states_pause_resume_and_partial() {
    let dir = folder(&["a.rs", "b.md"]);
    let ws = paused(&dir);
    assert_eq!(ws.index_state(), IndexState::Paused);
    assert!(ws.index_state().is_partial());
    assert!(ws.quick_open("", 10).is_empty());

    // Holding the writer keeps the resumed build at its first batch.
    let writing = lock(&ws.inner.shared.writer);
    ws.resume_indexing();
    assert!(matches!(ws.index_state(), IndexState::Building { .. }));
    assert!(ws.index_state().is_partial());
    drop(writing);

    until(|| !ws.index_state().is_partial());
    assert_eq!(ws.index_state(), IndexState::Ready { files: 2, lines: 2 });
}

#[test]
fn cancel_stops_the_build_and_reindex_starts_it_again() {
    let dir = folder(&["a.rs"]);
    let ws = paused(&dir);
    ws.cancel_indexing();
    assert_eq!(ws.index_state(), IndexState::Off);
    ws.resume_indexing();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ws.index_state(), IndexState::Off);
    assert!(ws.quick_open("", 10).is_empty());
    ws.reindex();
    until(|| !ws.index_state().is_partial());
    assert_eq!(ws.quick_open("", 10), ["a.rs"]);
}

#[test]
fn disabled_index_and_changed_limits() {
    let dir = folder(&["a.rs"]);
    std::fs::write(dir.path().join("big.rs"), "fn big() {}\n".repeat(100)).unwrap();
    std::fs::write(dir.path().join("bin.rs"), "fn bin() {}\0").unwrap();
    let (ws, rx) = opened(&dir);
    assert_eq!(ws.quick_open("", 10), ["a.rs", "big.rs"]);
    let mut config = ws.config();
    config.index.max_file_bytes = 100;
    ws.set_config(config.clone()).unwrap();
    until(|| !ws.index_state().is_partial());
    assert_eq!(ws.quick_open("", 10), ["a.rs"]);
    // Still in the tree.
    let listed: Vec<String> = ws
        .list_dir("")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(listed, ["a.rs", "big.rs", "bin.rs"]);

    config.index.enabled = false;
    ws.set_config(config).unwrap();
    assert_eq!(ws.index_state(), IndexState::Off);
    ws.save("c.rs", "fn c() {}\n").unwrap();
    assert!(ws.find_symbols("c", 5).is_empty());
    drop(rx);
}

#[test]
fn watcher_updates_one_file_from_stale_to_ready() {
    let dir = folder(&["a.rs", "other.rs"]);
    let (ws, rx) = opened(&dir);
    std::fs::write(dir.path().join("a.rs"), "fn renamed() {}\nfn two() {}\n").unwrap();
    // Seen by the watcher and not yet indexed.
    until(|| matches!(ws.index_state(), IndexState::Stale { pending: 1.. }));
    let event = wait(&rx, |e| matches!(e, Event::IndexUpdated { .. }));
    assert!(
        matches!(
            event,
            Event::IndexUpdated {
                indexed: 1,
                removed: 0,
                progress: false,
                ..
            }
        ),
        "{event:?}"
    );
    until(|| ws.index_state() == IndexState::Ready { files: 2, lines: 3 });
    assert_eq!(ws.find_symbols("renamed", 5).len(), 1);
}

#[test]
fn a_vault_lists_ignored_files_and_hides_only_the_hidden_set() {
    let dir = folder(&[
        "note.md",
        "build/out.md",
        "skip/s.md",
        ".DS_Store",
        ".obsidian/app.json",
    ]);
    std::fs::write(dir.path().join(".gitignore"), "build/\n").unwrap();
    std::fs::create_dir_all(dir.path().join(".tasnote")).unwrap();
    std::fs::write(
        dir.path().join(".tasnote/config.toml"),
        "[index]\nexclude = [\"skip/\"]\n",
    )
    .unwrap();
    let (ws, _rx) = opened(&dir);
    assert_eq!(ws.mode(), Mode::Notebook);
    let names: Vec<String> = ws
        .list_dir("")
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(
        names,
        [".obsidian", "build", "skip", ".gitignore", "note.md"]
    );
    // The index still leaves them out.
    assert_eq!(ws.quick_open("", 10), ["note.md"]);
}

#[test]
fn the_workspace_is_shared_without_a_lock() {
    fn shareable<T: Send + Sync>() {}
    shareable::<Workspace>();
}

#[test]
fn save_during_a_query_does_not_wait_and_is_indexed_after_it() {
    let dir = folder(&[]);
    let (ws, rx) = opened(&dir);
    let querying = lock(&ws.inner.shared.index);
    ws.save("lib.rs", "pub fn frobnicate() {}\n").unwrap();
    assert_eq!(ws.read("lib.rs").unwrap(), "pub fn frobnicate() {}\n");
    drop(querying);
    wait(&rx, |e| matches!(e, Event::IndexUpdated { .. }));
    assert_eq!(ws.find_symbols("frobnicate", 5).len(), 1);
}

#[test]
fn removing_a_large_folder_removes_it_in_batches() {
    let files: Vec<String> = (0..REMOVE_COUNT).map(|n| format!("big/f{n}.md")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    let dir = folder(&files);
    let (ws, rx) = opened(&dir);
    assert_eq!(
        ws.index_state(),
        IndexState::Ready {
            files: REMOVE_COUNT,
            lines: REMOVE_COUNT
        }
    );
    std::fs::remove_dir_all(dir.path().join("big")).unwrap();
    let (mut removed, mut reported) = (0, 0);
    wait(&rx, |e| {
        match e {
            Event::IndexUpdated {
                removed: n, tree, ..
            } => {
                assert!(*tree);
                removed += n;
            }
            Event::FileChangedOnDisk(_) => reported += 1,
            Event::SyncFinished(_) => {}
        }
        removed >= REMOVE_COUNT
    });
    assert_eq!(reported, REMOVE_COUNT);
    assert_eq!(ws.index_state(), IndexState::Ready { files: 0, lines: 0 });
}

/// More than two batches of `watch::REMOVE_BATCH`.
const REMOVE_COUNT: usize = 1200;

#[test]
fn files_outside_the_index_are_reported_without_being_read() {
    let dir = folder(&["a.md"]);
    std::fs::create_dir_all(dir.path().join(".tasnote")).unwrap();
    std::fs::write(
        dir.path().join(".tasnote/config.toml"),
        "[index]\nexclude = [\"vendor/\"]\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("vendor")).unwrap();
    let (ws, rx) = opened(&dir);
    std::fs::write(dir.path().join("data.json"), "{}\n").unwrap();
    std::fs::write(dir.path().join("vendor/v.md"), "v\n").unwrap();
    std::fs::write(dir.path().join("b.md"), "b\n").unwrap();
    let mut wanted = HashSet::from(["data.json", "vendor/v.md", "b.md"]);
    let mut tree = false;
    wait(&rx, |e| {
        match e {
            Event::FileChangedOnDisk(p) => {
                wanted.remove(p.as_str());
            }
            Event::IndexUpdated { tree: t, .. } => tree |= t,
            Event::SyncFinished(_) => {}
        }
        wanted.is_empty() && tree
    });
    let seen = lock(&ws.inner.shared.seen);
    assert!(seen.contains_key("b.md"));
    assert!(!seen.contains_key("data.json"));
    assert!(!seen.contains_key("vendor/v.md"));
}

#[test]
fn only_new_or_gone_paths_mark_the_tree_out_of_date() {
    let dir = folder(&["a.md"]);
    let (ws, rx) = opened(&dir);
    ws.save("a.md", "# saved\n").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(dir.path().join("b.md"), "b\n").unwrap();
    wait(&rx, |e| {
        assert!(
            !matches!(e, Event::IndexUpdated { tree: true, .. }),
            "{e:?}"
        );
        matches!(e, Event::FileChangedOnDisk(p) if p == "b.md")
    });
    wait(&rx, |e| matches!(e, Event::IndexUpdated { tree: true, .. }));
}

#[test]
fn lost_events_during_a_build_rescan_once_after_it() {
    let dir = folder(&["a.rs"]);
    let ws = paused(&dir);
    let shared = Arc::clone(&ws.inner.shared);
    let (run, waiting) = shared.control.run();
    assert!(!waiting);
    indexing::rescan(&shared);
    indexing::rescan(&shared);
    // The build goes on; one rescan waits for it.
    assert_eq!(shared.control.run(), (run, true));
    ws.resume_indexing();
    until(|| shared.control.run() == (run + 1, false) && !ws.index_state().is_partial());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(shared.control.run(), (run + 1, false));
    assert_eq!(ws.quick_open("", 10), ["a.rs"]);
    // Off stays off.
    ws.cancel_indexing();
    let (run, _) = shared.control.run();
    indexing::rescan(&shared);
    assert_eq!(shared.control.run(), (run, false));
    assert_eq!(ws.index_state(), IndexState::Off);
}

#[test]
fn a_crashed_build_ends_in_an_error() {
    let dir = folder(&["a.rs"]);
    let ws = paused(&dir);
    let shared = Arc::clone(&ws.inner.shared);
    let (run, _) = shared.control.run();
    indexing::guarded(&shared, run, || panic!("a bug in the build"));
    assert_eq!(
        ws.index_state(),
        IndexState::Error("index build crashed".into())
    );
    ws.reindex();
    until(|| !ws.index_state().is_partial());
    assert_eq!(ws.quick_open("", 10), ["a.rs"]);
}

/// `cargo test --release -p tas-workspace -- --ignored --nocapture scale`
#[test]
#[ignore = "writes 200k files"]
fn scale() {
    const DIRS: usize = 200;
    const PER_DIR: usize = 1000;
    let dir = tempfile::tempdir().unwrap();
    for d in 0..DIRS {
        let folder = dir.path().join(format!("pkg{d:03}"));
        std::fs::create_dir(&folder).unwrap();
        for f in 0..PER_DIR {
            let next = (f + 1) % PER_DIR;
            let mut code = format!("use crate::item_{d}_{next}_0;\n\n");
            for n in 0..6 {
                code.push_str(&format!(
                    "pub fn item_{d}_{f}_{n}(x: u32) -> u32 {{\n    let y = item_{d}_{next}_{n}(x);\n    y + {n}\n}}\n\n"
                ));
            }
            std::fs::write(folder.join(format!("file_{d}_{f}.rs")), code).unwrap();
        }
    }
    println!("generated {} files", DIRS * PER_DIR);

    let start = Instant::now();
    let ws = Workspace::open(dir.path()).unwrap();
    println!("open: {:?}", start.elapsed());
    let listing = Instant::now();
    assert_eq!(ws.list_dir("").unwrap().len(), DIRS);
    let listing = listing.elapsed();
    println!("first root listing: {listing:?}");
    let one = Instant::now();
    assert_eq!(ws.list_dir("pkg000").unwrap().len(), PER_DIR);
    println!("listing of {PER_DIR} files: {:?}", one.elapsed());

    let mut slowest = Duration::ZERO;
    let mut shown = Instant::now();
    loop {
        let query = Instant::now();
        ws.find_symbols("item_0_0_0", 10);
        slowest = slowest.max(query.elapsed());
        match ws.index_state() {
            IndexState::Ready { files, lines } => {
                let took = start.elapsed();
                println!(
                    "ready: {files} files, {lines} lines in {took:?} = {:.0} files/s",
                    files as f64 / took.as_secs_f64()
                );
                assert_eq!(files, DIRS * PER_DIR);
                break;
            }
            IndexState::Error(e) => panic!("{e}"),
            state if shown.elapsed() > Duration::from_secs(15) => {
                println!("{:?}: {state:?}", start.elapsed());
                shown = Instant::now();
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("slowest symbol query during the build: {slowest:?}");
    for query in ["file_123_456", "456.rs", "fi", "f12345r", "zzzzqqq"] {
        let t = Instant::now();
        let found = ws.quick_open(query, 50);
        println!("quick_open {query:?}: {} in {:?}", found.len(), t.elapsed());
    }
    let db = std::fs::metadata(dir.path().join(".tasnote/index.db")).unwrap();
    println!("index.db: {} MB", db.len() / 1_000_000);

    drop(ws);
    let reopen = Instant::now();
    let ws = Workspace::open(dir.path()).unwrap();
    until_long(|| !ws.index_state().is_partial());
    println!("rescan without changes: {:?}", reopen.elapsed());
    assert!(listing < Duration::from_millis(50), "{listing:?}");
}

fn until_long(mut done: impl FnMut() -> bool) {
    while !done() {
        std::thread::sleep(Duration::from_millis(20));
    }
}
