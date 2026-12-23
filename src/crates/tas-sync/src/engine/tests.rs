use super::BEFORE_REPLACE;
use crate::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const SECRET: &str = "TOP-SECRET-ferret-4711";

struct Device {
    dir: TempDir,
    vault: Vault,
    name: &'static str,
}

impl Device {
    fn new(bucket: &TempDir, name: &'static str) -> Self {
        Device {
            dir: tempfile::tempdir().unwrap(),
            vault: connect(bucket, "pass").unwrap(),
            name,
        }
    }
    fn options(&self) -> SyncOptions {
        SyncOptions {
            device: self.name.into(),
            exclude: vec!["private".into()],
        }
    }
    fn try_sync(&self) -> Result<SyncReport, SyncError> {
        self.vault.sync(self.dir.path(), &self.options())
    }
    fn sync(&self) -> SyncReport {
        self.try_sync().unwrap()
    }
    fn write(&self, rel: &str, data: impl AsRef<[u8]>) {
        let path = self.dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.dir.path().join(rel)).unwrap()
    }
    fn has(&self, rel: &str) -> bool {
        self.dir.path().join(rel).exists()
    }
}

fn connect(bucket: &TempDir, passphrase: &str) -> Result<Vault, SyncError> {
    let backend = BackendConfig::Fs {
        root: bucket.path().to_str().unwrap().into(),
    };
    Vault::connect(&backend, &Credentials::default(), passphrase)
}

/// Every file in the bucket, by relative path.
fn files(bucket: &TempDir) -> Vec<(String, Vec<u8>)> {
    ignore::WalkBuilder::new(bucket.path())
        .standard_filters(false)
        .build()
        .map(Result::unwrap)
        .filter(|e| e.path().is_file())
        .map(|e| {
            let rel = e.path().strip_prefix(bucket.path()).unwrap();
            (rel.to_str().unwrap().into(), fs::read(e.path()).unwrap())
        })
        .collect()
}

fn objects(bucket: &TempDir) -> usize {
    files(bucket)
        .iter()
        .filter(|(p, _)| p.starts_with("objects/"))
        .count()
}

/// Pseudo-random bytes, so that chunk boundaries are realistic.
fn noise(len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    blake3::Hasher::new().finalize_xof().fill(&mut out);
    out
}

fn pair() -> (TempDir, Device, Device) {
    let bucket = tempfile::tempdir().unwrap();
    let (a, b) = (Device::new(&bucket, "a"), Device::new(&bucket, "b"));
    (bucket, a, b)
}

#[test]
fn create_reconnect_and_wrong_passphrase() {
    let bucket = tempfile::tempdir().unwrap();
    connect(&bucket, "pass").unwrap();
    let keys = fs::read(bucket.path().join("keys.json")).unwrap();
    connect(&bucket, "pass").unwrap();
    assert!(matches!(
        connect(&bucket, "nope"),
        Err(SyncError::WrongPassphrase)
    ));
    assert_eq!(fs::read(bucket.path().join("keys.json")).unwrap(), keys);
}

#[test]
fn upload_download_and_edit_back() {
    let (_bucket, a, b) = pair();
    a.write("notes/a.md", "one");
    a.write("empty", "");
    assert_eq!(a.sync().uploaded, ["empty", "notes/a.md"]);
    assert_eq!(b.sync().downloaded, ["empty", "notes/a.md"]);
    assert_eq!(b.read("notes/a.md"), "one");
    b.write("notes/a.md", "two from b");
    assert_eq!(b.sync().uploaded, ["notes/a.md"]);
    let report = a.sync();
    assert_eq!(report.downloaded, ["notes/a.md"]);
    assert!(report.conflicts.is_empty());
    assert_eq!(a.read("notes/a.md"), "two from b");
}

#[test]
fn delete_goes_to_trash() {
    let (_bucket, a, b) = pair();
    a.write("dir/x.txt", "x");
    a.sync();
    b.sync();
    fs::remove_file(a.dir.path().join("dir/x.txt")).unwrap();
    a.sync();
    assert_eq!(b.sync().deleted_local, ["dir/x.txt"]);
    assert!(!b.has("dir"));
    assert_eq!(b.read(".tasnote/trash/dir/x.txt"), "x");
    assert_eq!(a.sync(), SyncReport::default());
    // The same path can come back.
    b.write("dir/x.txt", "again");
    b.sync();
    a.sync();
    assert_eq!(a.read("dir/x.txt"), "again");
}

#[test]
fn trash_takes_a_folder_that_replaces_a_trashed_file() {
    let (_bucket, a, b) = pair();
    for rel in ["n", "n/x"] {
        a.write(rel, rel);
        a.sync();
        b.sync();
        fs::remove_file(a.dir.path().join(rel)).unwrap();
        a.sync();
        assert_eq!(b.sync().deleted_local, [rel]);
        let _ = fs::remove_dir(a.dir.path().join("n"));
    }
}

#[test]
fn edit_wins_over_delete() {
    let (_bucket, a, b) = pair();
    a.write("x", "1");
    a.sync();
    b.sync();
    fs::remove_file(a.dir.path().join("x")).unwrap();
    a.sync();
    b.write("x", "edited");
    assert_eq!(b.sync().uploaded, ["x"]);
    assert_eq!(a.sync().downloaded, ["x"]);
    assert_eq!(a.read("x"), "edited");
}

#[test]
fn concurrent_edits_make_a_conflict_copy() {
    let (_bucket, a, b) = pair();
    a.write("n.md", "base");
    a.sync();
    b.sync();
    a.write("n.md", "from a");
    b.write("n.md", "from b!");
    a.sync();
    let report = b.sync();
    assert_eq!(report.conflicts, ["n (conflict a).md"]);
    assert_eq!(b.read("n.md"), "from b!");
    assert_eq!(b.read("n (conflict a).md"), "from a");
    a.sync();
    assert_eq!(a.read("n.md"), "from b!");
    assert_eq!(a.read("n (conflict a).md"), "from a");
    assert_eq!(a.sync(), SyncReport::default());
    assert_eq!(b.sync(), SyncReport::default());
}

/// Both devices sync before either sees the other manifest: no content may be lost.
#[test]
fn racing_syncs_keep_both_versions() {
    let (bucket, a, b) = pair();
    a.write("n", "base");
    a.sync();
    b.sync();
    a.write("n", "from a");
    a.sync();
    let manifest = bucket.path().join("manifest/a.bin");
    let hidden = fs::read(&manifest).unwrap();
    fs::remove_file(&manifest).unwrap();
    b.write("n", "from b!");
    b.sync();
    fs::write(&manifest, hidden).unwrap();
    for device in [&a, &b, &a, &b] {
        device.sync();
    }
    assert_eq!(a.read("n"), b.read("n"));
    let mut contents = vec![a.read("n")];
    for entry in fs::read_dir(a.dir.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.to_str().unwrap().contains("conflict") {
            contents.push(fs::read_to_string(path).unwrap());
        }
    }
    contents.sort();
    assert_eq!(contents, ["from a", "from b!"]);
}

#[test]
fn unchanged_sync_uploads_nothing() {
    let (bucket, a, b) = pair();
    a.write("a", "1");
    a.sync();
    b.sync();
    a.sync();
    let before = files(&bucket);
    assert_eq!(a.sync(), SyncReport::default());
    assert_eq!(b.sync(), SyncReport::default());
    let mut after = files(&bucket);
    let mut before = before;
    before.sort();
    after.sort();
    assert!(before == after, "the bucket changed");
}

#[test]
fn excluded_and_private_paths_stay_local() {
    let (_bucket, a, b) = pair();
    for rel in [
        ".git/config",
        "target/out",
        "x/node_modules/m.js",
        "private/key",
    ] {
        a.write(rel, "no");
    }
    a.write("src/target", "a file with that name syncs");
    assert_eq!(a.sync().uploaded, ["src/target"]);
    assert_eq!(b.sync().downloaded, ["src/target"]);
}

#[test]
fn bucket_has_no_plaintext() {
    let (bucket, a, _b) = pair();
    a.write(&format!("{SECRET}-name.md"), format!("body {SECRET}"));
    a.sync();
    let plain_hash = blake3::hash(format!("body {SECRET}").as_bytes()).to_hex();
    for (path, data) in files(&bucket) {
        assert!(!path.contains(SECRET) && !path.contains(plain_hash.as_str()));
        assert!(!data.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    }
}

#[test]
fn tampered_data_is_corrupt() {
    for folder in ["objects/", "manifest/"] {
        let (bucket, a, b) = pair();
        a.write("a", "content");
        a.sync();
        let (path, mut data) = files(&bucket)
            .into_iter()
            .find(|(p, _)| p.starts_with(folder))
            .unwrap();
        *data.last_mut().unwrap() ^= 1;
        fs::write(bucket.path().join(path), data).unwrap();
        assert!(matches!(b.try_sync(), Err(SyncError::Corrupt(_))));
        assert!(!b.has("a"));
    }
}

#[test]
fn small_edit_in_a_large_file_uploads_few_chunks() {
    let (bucket, a, b) = pair();
    let mut data = noise(2 << 20);
    a.write("big.bin", &data);
    a.sync();
    let first = objects(&bucket);
    assert!(first >= 8, "{first} chunks");
    data[1 << 20] ^= 1;
    a.write("big.bin", &data);
    a.sync();
    let added = objects(&bucket) - first;
    assert!((1..=3).contains(&added), "{added} new chunks");
    b.sync();
    assert!(fs::read(b.dir.path().join("big.bin")).unwrap() == data);
}

/// Writes `data` of the same length and restores the modification time, like `cp -p`.
fn save_keeping_mtime(path: &Path, data: &str) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), data.len() as u64);
    fs::write(path, data).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
}

/// `a` and `b` hold `x` = "base", and both have recorded its stamp.
fn synced_pair() -> (TempDir, Device, Device) {
    let (bucket, a, b) = pair();
    a.write("x", "base");
    a.sync();
    b.sync();
    b.sync();
    (bucket, a, b)
}

#[test]
fn save_during_a_download_is_kept() {
    let (_bucket, a, b) = synced_pair();
    a.write("x", "from a");
    a.sync();
    BEFORE_REPLACE.set(Some(|path| fs::write(path, "saved meanwhile").unwrap()));
    assert_eq!(b.sync(), SyncReport::default());
    assert_eq!(b.read("x"), "saved meanwhile");
    assert_eq!(
        fs::read_dir(b.dir.path().join(".tasnote/tmp"))
            .unwrap()
            .count(),
        0
    );
    let report = b.sync();
    assert_eq!(report.conflicts, ["x (conflict a)"]);
    assert_eq!(b.read("x"), "saved meanwhile");
    assert_eq!(b.read("x (conflict a)"), "from a");
}

#[test]
fn file_created_during_a_download_is_kept() {
    let (_bucket, a, b) = pair();
    a.write("x", "from a");
    a.sync();
    BEFORE_REPLACE.set(Some(|path| fs::write(path, "new here").unwrap()));
    assert_eq!(b.sync(), SyncReport::default());
    assert_eq!(b.read("x"), "new here");
}

#[test]
fn edit_that_keeps_size_and_mtime_is_uploaded() {
    let (_bucket, a, b) = synced_pair();
    save_keeping_mtime(&b.dir.path().join("x"), "edit");
    assert_eq!(b.sync().uploaded, ["x"]);
    assert_eq!(a.sync().downloaded, ["x"]);
    assert_eq!(a.read("x"), "edit");
}

#[test]
fn edit_that_keeps_size_and_mtime_is_not_overwritten() {
    for remote in [Some("from a"), None] {
        let (_bucket, a, b) = synced_pair();
        match remote {
            Some(data) => a.write("x", data),
            None => fs::remove_file(a.dir.path().join("x")).unwrap(),
        }
        a.sync();
        save_keeping_mtime(&b.dir.path().join("x"), "edit");
        let report = b.sync();
        assert_eq!(b.read("x"), "edit");
        assert!(report.deleted_local.is_empty() && report.downloaded.is_empty());
        assert_eq!(report.conflicts.len(), usize::from(remote.is_some()));
    }
}

#[test]
fn state_without_stamps_is_hashed_again() {
    let (_bucket, _a, b) = synced_pair();
    let path = b.dir.path().join(".tasnote/sync-state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(state.as_object_mut().unwrap().remove("stats").is_some());
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    save_keeping_mtime(&b.dir.path().join("x"), "edit");
    assert_eq!(b.sync().uploaded, ["x"]);
}

#[test]
fn missing_root_is_an_error() {
    let (_bucket, a, _b) = pair();
    let gone = a.dir.path().join("gone");
    assert!(matches!(
        a.vault.sync(&gone, &a.options()),
        Err(SyncError::Io(_))
    ));
}

/// Needs a real bucket: `cargo test -p tas-sync -- --ignored`.
#[test]
#[ignore = "needs TASNOTE_S3_* and network"]
fn s3_round_trip() {
    let var = |name: &str| std::env::var(format!("TASNOTE_S3_{name}")).unwrap_or_default();
    let backend = BackendConfig::S3 {
        bucket: var("BUCKET"),
        region: var("REGION"),
        endpoint: var("ENDPOINT"),
        prefix: format!("test/{}", std::process::id()),
    };
    let credentials = Credentials {
        access_key_id: var("ACCESS"),
        secret_access_key: var("SECRET"),
    };
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::write(a.path().join("a.md"), "s3").unwrap();
    for (dir, device) in [(&a, "a"), (&b, "b")] {
        let vault = Vault::connect(&backend, &credentials, "pass").unwrap();
        let options = SyncOptions {
            device: device.into(),
            exclude: Vec::new(),
        };
        vault.sync(dir.path(), &options).unwrap();
    }
    assert_eq!(fs::read_to_string(b.path().join("a.md")).unwrap(), "s3");
}
