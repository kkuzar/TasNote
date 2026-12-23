//! The local side: walking the vault, safe writes, trash and conflict names.
use super::{Entry, Files};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const STATE_PATH: &str = ".tasnote/sync-state.json";

pub(super) struct Local {
    pub(super) size: u64,
    pub(super) mtime_ms: i64,
    pub(super) hash: String,
    pub(super) stamp: Option<Stamp>,
}

/// Inode and change time (seconds, nanoseconds). Tools such as `rsync -a`, `cp -p` and `touch -r`
/// keep size and modification time, but cannot keep these.
pub(super) type Stamp = (u64, i64, i64);

#[cfg(unix)]
fn stamp(meta: &fs::Metadata) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt as _;
    Some((meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// Without a stamp every file is hashed on every run.
#[cfg(not(unix))]
fn stamp(_meta: &fs::Metadata) -> Option<Stamp> {
    None
}

/// Which paths do not sync.
#[derive(Clone)]
pub(super) struct Skip {
    exclude: Gitignore,
}

impl Skip {
    pub(super) fn new(exclude: &[String]) -> Self {
        let mut builder = GitignoreBuilder::new("");
        for pattern in exclude {
            // A pattern that does not parse must not stop the sync of everything else.
            if let Err(e) = builder.add_line(None, pattern) {
                eprintln!("tasnote: bad sync exclude pattern {pattern:?}: {e}");
            }
        }
        Skip {
            exclude: builder.build().unwrap_or_else(|_| Gitignore::empty()),
        }
    }

    /// `path` is relative with `/`. `target` and `node_modules` are skipped as folders only.
    pub(super) fn path(&self, path: &str) -> bool {
        let mut parts = path.split('/').rev();
        let name = parts.next().unwrap_or_default();
        name == ".DS_Store"
            || private(name)
            || parts.any(|p| private(p) || build_dir(p))
            // A matched folder takes what is in it.
            || !path.is_empty()
                && self
                    .exclude
                    .matched_path_or_any_parents(path, false)
                    .is_ignore()
    }
}

fn private(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(".tasnote")
}

fn build_dir(name: &str) -> bool {
    name == "target" || name == "node_modules"
}

/// A relative path that stays inside the vault.
pub(super) fn valid_path(path: &str) -> bool {
    !path.contains('\0') && path.split('/').all(|p| !matches!(p, "" | "." | ".."))
}

/// A device id that is safe in an object key and a file name.
pub(super) fn sanitize(device: &str) -> String {
    let safe: String = device
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_ ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if safe.is_empty() {
        "device".into()
    } else {
        safe
    }
}

pub(super) fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Every syncable file. Any walk error fails the run: an unread folder is not a deleted folder.
pub(super) fn scan(
    root: &Path,
    skip: &Skip,
    base: &Files,
    stats: &BTreeMap<String, Stamp>,
) -> io::Result<BTreeMap<String, Local>> {
    let (filter, base_dir) = (skip.clone(), root.to_path_buf());
    let walk = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .follow_links(false)
        .filter_entry(move |e| {
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            relative(&base_dir, e.path()).is_none_or(|rel| {
                !(filter.path(&rel) || is_dir && build_dir(&e.file_name().to_string_lossy()))
            })
        })
        .build();
    let mut out = BTreeMap::new();
    for entry in walk {
        let entry = entry.map_err(io::Error::other)?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(rel) = relative(root, entry.path()) else {
            continue;
        };
        let meta = entry.metadata().map_err(io::Error::other)?;
        let (size, mtime_ms) = (meta.len(), millis(meta.modified()?));
        let stamp = stamp(&meta);
        let unchanged = base.get(&rel).filter(|b| {
            !b.deleted
                && b.size == size
                && b.mtime_ms == mtime_ms
                && stamp.is_some()
                && stats.get(&rel) == stamp.as_ref()
        });
        let hash = match unchanged {
            Some(b) => b.hash.clone(),
            None => hash_file(entry.path())?,
        };
        out.insert(
            rel,
            Local {
                size,
                mtime_ms,
                hash,
                stamp,
            },
        );
    }
    Ok(out)
}

/// `None` for the root itself and for names that are not UTF-8.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path
        .strip_prefix(root)
        .ok()?
        .iter()
        .map(|c| c.to_str())
        .collect();
    parts.filter(|p| !p.is_empty()).map(|p| p.join("/"))
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// True if `rel` can be replaced or removed: it is still what the scan saw, and no parent is a
/// symlink or a file. Reads the whole file: the last guard against losing an edit.
pub(super) fn untouched(root: &Path, rel: &str, seen: Option<&Local>) -> bool {
    let path = root.join(rel);
    let parents_ok = path
        .ancestors()
        .skip(1)
        .take_while(|p| *p != root)
        .all(|p| fs::symlink_metadata(p).map_or(true, |m| m.is_dir()));
    let file_ok = match (fs::symlink_metadata(&path), seen) {
        // Hash first, then stat again, so that a save during the hashing is seen too.
        (Ok(m), Some(l)) => {
            m.is_file()
                && hash_file(&path).is_ok_and(|h| h == l.hash)
                && fs::symlink_metadata(&path).is_ok_and(|m| {
                    m.len() == l.size
                        && m.modified().is_ok_and(|t| millis(t) == l.mtime_ms)
                        && stamp(&m) == l.stamp
                })
        }
        (Err(e), None) => e.kind() == io::ErrorKind::NotFound,
        _ => false,
    };
    parents_ok && file_ok
}

pub(super) fn temp_path(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join(".tasnote/tmp");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(format!("sync-{}", std::process::id())))
}

pub(super) fn write_atomic(root: &Path, target: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = temp_path(root)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, target)
}

/// Moves a file to `.tasnote/trash/`, without replacing an older one, and drops empty folders.
pub(super) fn trash(root: &Path, rel: &str) -> io::Result<()> {
    let base = root.join(".tasnote/trash");
    let mut target = base.join(rel);
    let mut n = 0;
    while fs::symlink_metadata(&target).is_ok() {
        n += 1;
        target = base.join(format!("{rel}.{n}"));
    }
    if let Some(parent) = target.parent()
        && fs::create_dir_all(parent).is_err()
    {
        // An older trashed file has the name of a folder of `rel`: keep this one flat.
        target = base.join(format!(
            "{}.{}",
            rel.replace('/', "%"),
            millis(SystemTime::now())
        ));
    }
    let source = root.join(rel);
    fs::rename(&source, target)?;
    for dir in source.ancestors().skip(1).take_while(|p| *p != root) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
    Ok(())
}

/// The path of the conflict copy of `rel`, and whether it already holds the content of `theirs`.
pub(super) fn conflict_path(
    root: &Path,
    rel: &str,
    theirs: &Entry,
    taken: impl Fn(&str) -> bool,
) -> io::Result<(String, bool)> {
    let (dir, name) = rel.split_at(rel.rfind('/').map_or(0, |i| i + 1));
    let dot = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    let (stem, ext) = name.split_at(dot);
    let device = sanitize(&theirs.device);
    let mut n = 1;
    loop {
        let number = if n == 1 {
            String::new()
        } else {
            format!(" {n}")
        };
        let copy = format!("{dir}{stem} (conflict {device}{number}){ext}");
        let path = root.join(&copy);
        if fs::symlink_metadata(&path).is_ok() {
            if path.is_file() && hash_file(&path)? == theirs.hash {
                return Ok((copy, true));
            }
        } else if !taken(&copy) {
            return Ok((copy, false));
        }
        n += 1;
    }
}

#[cfg(test)]
mod skip_tests {
    use super::Skip;

    #[test]
    fn exclude_patterns_are_globs() {
        let skip = Skip::new(&["*.tmp".into(), "drafts/".into(), "a/b".into()]);
        for path in ["x.tmp", "deep/x.tmp", "drafts/n.md", "a/b", "a/b/c.md"] {
            assert!(skip.path(path), "{path}");
        }
        for path in ["x.tmpl", "drafts", "z/a/b", "a/bc.md", "note.md"] {
            assert!(!skip.path(path), "{path}");
        }
        assert!(!Skip::new(&[]).path("note.md"));
    }
}
