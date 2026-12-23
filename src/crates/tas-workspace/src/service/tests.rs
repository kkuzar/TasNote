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
    let mut ws = Workspace::open(dir.path()).unwrap();
    let rx = ws.events().unwrap();
    assert!(ws.events().is_none());
    wait(&rx, |e| matches!(e, Event::IndexUpdated { .. }));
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
