//! Schema, scan and per-file update, and the reference resolver.
//!
//! The database is a cache of the folder. Full-text tables are contentless: they hold the inverted
//! index only, and previews are read from disk. References are kept only for names the project defines;
//! the word index finds the files to reparse when such a name appears later.
use crate::{Index, ScanReport};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::{Override, OverrideBuilder};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::UNIX_EPOCH;
use tas_syntax::{FileSymbols, Lang, RefKind, Reference};

/// A NUL byte in this many first bytes marks a binary file.
const SNIFF: u64 = 8 * 1024;
/// A name with more definitions than this is resolved in the same file only.
const MANY: usize = 64;
/// A scan batch also ends at this many bytes of source.
const BATCH_BYTES: u64 = 16 * 1024 * 1024;
const SKIP_DIRS: [&str; 4] = [".git", ".tasnote", "target", "node_modules"];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
  hash BLOB NOT NULL, note INTEGER NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
  name TEXT NOT NULL, lines INTEGER NOT NULL, pending INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS files_name ON files(name);
CREATE INDEX IF NOT EXISTS files_pending ON files(pending) WHERE pending;
CREATE TABLE IF NOT EXISTS totals(files INTEGER NOT NULL, lines INTEGER NOT NULL);
INSERT INTO totals SELECT 0, 0 WHERE NOT EXISTS(SELECT 1 FROM totals);
CREATE TRIGGER IF NOT EXISTS files_added AFTER INSERT ON files
  BEGIN UPDATE totals SET files = files + 1, lines = lines + new.lines; END;
CREATE TRIGGER IF NOT EXISTS files_gone AFTER DELETE ON files
  BEGIN UPDATE totals SET files = files - 1, lines = lines - old.lines; END;
CREATE VIRTUAL TABLE IF NOT EXISTS paths_fts USING fts5(path, content='', contentless_delete=1,
  tokenize='trigram');
CREATE TABLE IF NOT EXISTS headings(file INTEGER, text TEXT, anchor TEXT, start INTEGER, end INTEGER, line INTEGER);
CREATE TABLE IF NOT EXISTS links(src INTEGER, target TEXT, wiki INTEGER, start INTEGER, end INTEGER, line INTEGER);
CREATE TABLE IF NOT EXISTS tags(file INTEGER, tag TEXT);
CREATE TABLE IF NOT EXISTS tasks(file INTEGER, text TEXT, done INTEGER, start INTEGER, end INTEGER, line INTEGER);
CREATE TABLE IF NOT EXISTS symbols(id INTEGER PRIMARY KEY, file INTEGER, name TEXT, qname TEXT, kind TEXT,
  name_start INTEGER, name_end INTEGER, line INTEGER, signature TEXT);
CREATE TABLE IF NOT EXISTS refs(file INTEGER, name TEXT, qual TEXT, start INTEGER, end INTEGER, line INTEGER,
  target_symbol INTEGER, confidence REAL, resolved_by TEXT);
CREATE TABLE IF NOT EXISTS imports(file INTEGER, name TEXT);
CREATE INDEX IF NOT EXISTS headings_file ON headings(file);
CREATE INDEX IF NOT EXISTS links_src ON links(src);
CREATE INDEX IF NOT EXISTS tags_file ON tags(file);
CREATE INDEX IF NOT EXISTS tasks_file ON tasks(file);
CREATE INDEX IF NOT EXISTS symbols_file ON symbols(file);
CREATE INDEX IF NOT EXISTS symbols_name ON symbols(name);
CREATE INDEX IF NOT EXISTS refs_file ON refs(file);
CREATE INDEX IF NOT EXISTS refs_name ON refs(name);
CREATE INDEX IF NOT EXISTS imports_file ON imports(file);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(path, title, body, content='', contentless_delete=1);
CREATE VIRTUAL TABLE IF NOT EXISTS symbols_fts USING fts5(name, qname, content='', contentless_delete=1);
CREATE VIRTUAL TABLE IF NOT EXISTS words_fts USING fts5(words, content='', contentless_delete=1, detail=none,
  tokenize=\"unicode61 tokenchars '_'\");
";

#[derive(Clone, Copy)]
enum Kind {
    Note(tas_doc::Format),
    Code(Lang),
}

fn kind_of(path: &str) -> Option<Kind> {
    let ext = Path::new(path).extension()?.to_str()?;
    tas_doc::Format::from_extension(ext)
        .map(Kind::Note)
        .or_else(|| Lang::from_extension(ext).map(Kind::Code))
}

/// Languages that can reference each other's symbols.
fn family(path: &str) -> Option<Lang> {
    match kind_of(path)? {
        Kind::Code(Lang::TypeScript | Lang::Tsx) => Some(Lang::JavaScript),
        Kind::Code(lang) => Some(lang),
        Kind::Note(_) => None,
    }
}

/// Bump when SCHEMA changes.
const SCHEMA_VERSION: i64 = 2;

pub(crate) fn open(root: &Path, db_path: &Path) -> anyhow::Result<Index> {
    if let Some(dir) = db_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut db = Connection::open(db_path)?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != 0 && version != SCHEMA_VERSION {
        // The index is a cache: an old layout is rebuilt from the files.
        drop(db);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
        db = Connection::open(db_path)?;
    }
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    db.execute_batch(SCHEMA)?;
    db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(Index {
        root: root.to_path_buf(),
        db,
        options: Default::default(),
    })
}

#[derive(Default)]
struct Batch {
    changed: HashSet<i64>,
    /// Symbol names that disappeared or appeared: their references need a new resolution.
    removed: HashSet<String>,
    added: HashSet<String>,
}

/// The walk of the folder: ignore files, `exclude` patterns, never the build and app folders.
/// `dir` is `root` or a folder inside it.
pub fn walker(root: &Path, dir: &Path, exclude: &[String]) -> ignore::WalkBuilder {
    let mut walk = ignore::WalkBuilder::new(dir);
    walk.hidden(false)
        .require_git(false)
        .overrides(overrides(root, exclude))
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| SKIP_DIRS.contains(&n)))
        });
    walk
}

fn overrides(root: &Path, exclude: &[String]) -> Override {
    let mut builder = OverrideBuilder::new(root);
    for pattern in exclude {
        if let Err(e) = builder.add(&format!("!{pattern}")) {
            eprintln!("tasnote: bad exclude pattern {pattern:?}: {e}");
        }
    }
    builder.build().unwrap_or_else(|_| Override::empty())
}

/// True for a note or a source file of a supported language.
pub fn is_indexable(path: &str) -> bool {
    kind_of(path).is_some()
}

/// The ignore rules for single paths, as the walk applies them: the ignore files of the folder
/// and of all folders above it, `.git/info/exclude` of the root and the global gitignore. Close to the walk: there `.ignore` files go before `.gitignore`
/// files of deeper folders. Keep it for one batch of changes: it caches the ignore files.
pub struct Rules {
    root: PathBuf,
    exclude: Override,
    global: Gitignore,
    ignores: HashMap<PathBuf, Gitignore>,
}

impl Rules {
    pub fn new(root: &Path, exclude: &[String]) -> Self {
        Self {
            root: root.to_path_buf(),
            exclude: overrides(root, exclude),
            global: GitignoreBuilder::new("").build_global().0,
            ignores: HashMap::new(),
        }
    }

    pub fn excluded(&mut self, rel_path: &str, is_dir: bool) -> bool {
        let parts: Vec<&str> = rel_path.split('/').collect();
        let mut path = self.root.clone();
        for (n, part) in parts.iter().enumerate() {
            let is_dir = is_dir || n + 1 < parts.len();
            path.push(part);
            if (is_dir && SKIP_DIRS.contains(part))
                || self.exclude.matched(&path, is_dir).is_ignore()
            {
                return true;
            }
            // The deepest ignore file that says something wins; the global one comes last.
            let mut decided = false;
            for dir in path.ancestors().skip(1) {
                let root = &self.root;
                let rules = self.ignores.entry(dir.to_path_buf()).or_insert_with(|| {
                    let mut builder = GitignoreBuilder::new(dir);
                    if dir == root {
                        builder.add(dir.join(".git/info/exclude"));
                    }
                    builder.add(dir.join(".gitignore"));
                    builder.add(dir.join(".ignore"));
                    builder.build().unwrap_or_else(|_| Gitignore::empty())
                });
                let found = rules.matched(&path, is_dir);
                if found.is_ignore() {
                    return true;
                }
                if found.is_whitelist() {
                    decided = true;
                    break;
                }
            }
            if !decided && self.global.matched(&path, is_dir).is_ignore() {
                return true;
            }
        }
        false
    }
}

struct Known {
    id: i64,
    size: i64,
    mtime: i64,
    hash: [u8; 32],
}

/// A scan in progress. First every new or changed file is stored (searchable at once), then
/// files that are gone are removed, then references are resolved.
pub struct Scanner {
    walk: ignore::Walk,
    walked: bool,
    /// Files in the index that the walk has not met.
    known: HashMap<String, Known>,
    /// The index was empty: no stored reference can be out of date.
    fresh: bool,
    /// Files the walk has met.
    seen: usize,
    /// Code files whose references are not resolved yet.
    pending: usize,
    pub report: ScanReport,
}

impl Scanner {
    /// Files done so far: a stored file whose references are still open counts as half.
    pub fn done_files(&self) -> usize {
        self.seen.saturating_sub(self.pending.div_ceil(2))
    }
}

pub(crate) fn scanner(i: &Index) -> anyhow::Result<Scanner> {
    let known: HashMap<String, Known> =
        i.db.prepare("SELECT path, id, size, mtime, hash FROM files")?
            .query_map([], |r| {
                let known = Known {
                    id: r.get(1)?,
                    size: r.get(2)?,
                    mtime: r.get(3)?,
                    hash: r.get(4)?,
                };
                Ok((r.get(0)?, known))
            })?
            .collect::<Result<_, _>>()?;
    let pending: i64 =
        i.db.query_row("SELECT COUNT(*) FROM files WHERE pending", [], |r| r.get(0))?;
    Ok(Scanner {
        walk: walker(&i.root, &i.root, &i.options.exclude).build(),
        walked: false,
        fresh: known.is_empty(),
        known,
        seen: 0,
        pending: pending as usize,
        report: ScanReport::default(),
    })
}

/// A file the walk found new or with another size or time.
struct Found {
    path: String,
    size: i64,
    mtime: i64,
    old: Option<[u8; 32]>,
}

pub(crate) fn step(i: &mut Index, s: &mut Scanner) -> anyhow::Result<bool> {
    let batch_files = i.options.batch_files.max(1);
    if !s.walked {
        store_step(i, s, batch_files)?;
    } else if !s.known.is_empty() {
        let tx = i.db.transaction()?;
        let mut batch = Batch::default();
        let gone: Vec<String> = s.known.keys().take(batch_files).cloned().collect();
        for path in gone {
            // Another write since the scan began gave the path a new id: leave it.
            if let Some(known) = s.known.remove(&path)
                && file_id(&tx, &path)? == Some(known.id)
            {
                delete(&tx, &mut batch, known.id)?;
                s.report.removed += 1;
            }
        }
        fix_names(&tx, &batch, &mut Cache::default())?;
        tx.commit()?;
    } else {
        return resolve_step(i, s, batch_files);
    }
    Ok(false)
}

fn store_step(i: &mut Index, s: &mut Scanner, batch_files: usize) -> anyhow::Result<()> {
    let max = i.options.max_file_bytes;
    let (mut found, mut bytes, mut looked) = (Vec::new(), 0, 0);
    while found.len() < batch_files && bytes < BATCH_BYTES && looked < batch_files * 10 {
        let Some(entry) = s.walk.next() else {
            s.walked = true;
            break;
        };
        // Unreadable entries are left out of the index.
        let Ok(entry) = entry else { continue };
        looked += 1;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(path) = relative(&i.root, entry.path()) else {
            continue;
        };
        if kind_of(&path).is_none() {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() > max {
            continue;
        }
        s.seen += 1;
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i64);
        let old = s.known.get(&path);
        if old.is_some_and(|k| (k.size, k.mtime) == (size, mtime)) {
            s.known.remove(&path);
            s.report.unchanged += 1;
            continue;
        }
        bytes += meta.len();
        found.push(Found {
            old: old.map(|k| k.hash),
            path,
            size,
            mtime,
        });
    }

    let root = &i.root;
    let read = parallel(&found, |f| {
        let content = read_text(&root.join(&f.path))?;
        let hash = blake3::hash(content.as_bytes());
        // `None` inside: the content did not change, so it needs no parse.
        let parsed = (f.old != Some(*hash.as_bytes()))
            .then(|| Prepared::new(&f.path, content))
            .flatten();
        Some(parsed)
    });

    let tx = i.db.transaction()?;
    let mut batch = Batch::default();
    for (f, read) in found.iter().zip(read) {
        // Binary and unreadable files stay in `known`, so their old entry is removed.
        let Some(read) = read else { continue };
        s.known.remove(&f.path);
        match read {
            Some(file) if put(&tx, &mut batch, &f.path, &file, f.size, f.mtime, true)? => {
                s.report.indexed += 1;
                s.pending += usize::from(matches!(file.data, Data::Code { .. }));
            }
            _ => {
                tx.prepare_cached("UPDATE files SET size = ?, mtime = ? WHERE path = ?")?
                    .execute(params![f.size, f.mtime, f.path])?;
                s.report.unchanged += 1;
            }
        }
    }
    if !s.fresh {
        // Unchanged files that use a new name are resolved again at the end.
        for file in fix_names(&tx, &batch, &mut Cache::default())? {
            s.pending += tx
                .prepare_cached("UPDATE files SET pending = 1 WHERE id = ? AND NOT pending")?
                .execute([file])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn resolve_step(i: &mut Index, s: &mut Scanner, batch_files: usize) -> anyhow::Result<bool> {
    let files: Vec<(i64, String)> =
        i.db.prepare_cached("SELECT id, path FROM files WHERE pending LIMIT ?")?
            .query_map([batch_files as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
    if files.is_empty() {
        s.pending = 0;
        return Ok(true);
    }
    let root = &i.root;
    let parsed = parallel(&files, |(id, path)| Parsed::read(root, *id, path));
    let tx = i.db.transaction()?;
    let mut cache = Cache::default();
    for ((id, _), parsed) in files.iter().zip(parsed) {
        clear_refs(&tx, *id)?;
        if let Some(parsed) = parsed {
            insert_refs(&tx, &mut cache, &parsed)?;
        }
        tx.prepare_cached("UPDATE files SET pending = 0 WHERE id = ?")?
            .execute([id])?;
    }
    tx.commit()?;
    s.pending = s.pending.saturating_sub(files.len());
    Ok(false)
}

/// `map` over the items on up to half of the cores (the UI needs the rest), in order.
fn parallel<T: Sync, R: Send>(items: &[T], map: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 6));
    let chunk = items.len().div_ceil(threads).max(1);
    if items.len() <= 8 {
        return items.iter().map(map).collect();
    }
    let map = &map;
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(map).collect::<Vec<R>>()))
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .collect()
    })
}

pub(crate) fn update_file(i: &mut Index, path: &str, content: &str) -> anyhow::Result<bool> {
    if kind_of(path).is_none() {
        return Ok(false);
    }
    let binary = content.contains('\0');
    if content.len() as u64 > i.options.max_file_bytes || binary {
        remove_files(i, &[path.to_owned()])?;
        return Ok(false);
    }
    let Some(file) = Prepared::new(path, content.to_owned()) else {
        return Ok(false);
    };
    let tx = i.db.transaction()?;
    let mut batch = Batch::default();
    // mtime 0: the next scan compares the hash with what is on disk.
    let changed = put(&tx, &mut batch, path, &file, content.len() as i64, 0, false)?;
    let mut cache = Cache::default();
    for id in fix_names(&tx, &batch, &mut cache)? {
        let path: String =
            tx.query_row("SELECT path FROM files WHERE id = ?", [id], |r| r.get(0))?;
        if let Some(parsed) = Parsed::read(&i.root, id, &path) {
            clear_refs(&tx, id)?;
            insert_refs(&tx, &mut cache, &parsed)?;
        }
    }
    if changed && let Data::Code { found, .. } = file.data {
        let id = file_id(&tx, path)?.unwrap_or_default();
        insert_refs(&tx, &mut cache, &Parsed::new(id, path, file.content, found))?;
    }
    tx.commit()?;
    Ok(changed)
}

pub(crate) fn remove_files(i: &mut Index, paths: &[String]) -> anyhow::Result<()> {
    let tx = i.db.transaction()?;
    let mut batch = Batch::default();
    for path in paths {
        if let Some(id) = file_id(&tx, path)? {
            delete(&tx, &mut batch, id)?;
        }
    }
    fix_names(&tx, &batch, &mut Cache::default())?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn file_id(db: &Connection, path: &str) -> rusqlite::Result<Option<i64>> {
    db.query_row("SELECT id FROM files WHERE path = ?", [path], |r| r.get(0))
        .optional()
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let parts: Option<Vec<_>> = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect();
    Some(parts?.join("/"))
}

/// The content of a text file; `None` for unreadable or binary files.
fn read_text(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    (&mut file).take(SNIFF).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    file.read_to_end(&mut bytes).ok()?;
    String::from_utf8(bytes).ok().filter(|s| !s.contains('\0'))
}

/// A parsed file, ready to store. Parsing needs no database, so a scan does it in parallel.
struct Prepared {
    content: String,
    hash: [u8; 32],
    data: Data,
}

enum Data {
    Note(tas_doc::Document),
    Code { found: FileSymbols, words: String },
}

impl Prepared {
    fn new(path: &str, content: String) -> Option<Self> {
        let data = match kind_of(path)? {
            Kind::Note(format) => Data::Note(tas_doc::parse(&content, format)),
            Kind::Code(lang) => Data::Code {
                found: tas_syntax::extract(lang, &content),
                words: tas_syntax::words(&content).join(" "),
            },
        };
        Some(Self {
            hash: *blake3::hash(content.as_bytes()).as_bytes(),
            content,
            data,
        })
    }
}

/// Stores one file unless its hash is unchanged. `pending`: its references come later.
fn put(
    db: &Connection,
    batch: &mut Batch,
    path: &str,
    new: &Prepared,
    size: i64,
    mtime: i64,
    pending: bool,
) -> anyhow::Result<bool> {
    let old: Option<(i64, [u8; 32])> = db
        .prepare_cached("SELECT id, hash FROM files WHERE path = ?")?
        .query_row([path], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((id, old_hash)) = old {
        if old_hash == new.hash {
            db.execute(
                "UPDATE files SET size = ?, mtime = ? WHERE id = ?",
                params![size, mtime, id],
            )?;
            return Ok(false);
        }
        delete(db, batch, id)?;
    }
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    db.prepare_cached(
        "INSERT INTO files(path, hash, note, size, mtime, name, lines, pending)
         VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![
        path,
        new.hash,
        matches!(new.data, Data::Note(_)),
        size,
        mtime,
        name,
        new.content.lines().count() as i64,
        pending && matches!(new.data, Data::Code { .. })
    ])?;
    let file = db.last_insert_rowid();
    db.prepare_cached("INSERT INTO paths_fts(rowid, path) VALUES(?, ?)")?
        .execute(params![file, path])?;
    batch.changed.insert(file);
    match &new.data {
        Data::Note(doc) => put_note(db, file, path, &new.content, doc)?,
        Data::Code { found, words } => put_code(db, batch, file, found, words)?,
    }
    Ok(true)
}

fn put_note(
    db: &Connection,
    file: i64,
    path: &str,
    content: &str,
    doc: &tas_doc::Document,
) -> anyhow::Result<()> {
    let newlines: Vec<usize> = content.match_indices('\n').map(|(i, _)| i).collect();
    let line = |at: usize| newlines.partition_point(|&n| n < at) as i64;
    for h in &doc.headings {
        db.prepare_cached("INSERT INTO headings VALUES(?, ?, ?, ?, ?, ?)")?
            .execute(params![
                file,
                h.text,
                h.anchor,
                h.range.start as i64,
                h.range.end as i64,
                line(h.range.start)
            ])?;
    }
    for l in &doc.links {
        db.prepare_cached("INSERT INTO links VALUES(?, ?, ?, ?, ?, ?)")?
            .execute(params![
                file,
                l.target,
                l.wiki,
                l.range.start as i64,
                l.range.end as i64,
                line(l.range.start)
            ])?;
    }
    for tag in &doc.tags {
        db.prepare_cached("INSERT INTO tags VALUES(?, ?)")?
            .execute(params![file, tag])?;
    }
    for t in &doc.tasks {
        db.prepare_cached("INSERT INTO tasks VALUES(?, ?, ?, ?, ?, ?)")?
            .execute(params![
                file,
                t.text,
                t.done,
                t.range.start as i64,
                t.range.end as i64,
                line(t.range.start)
            ])?;
    }
    let title = doc.headings.first().map_or("", |h| h.text.as_str());
    db.prepare_cached("INSERT INTO notes_fts(rowid, path, title, body) VALUES(?, ?, ?, ?)")?
        .execute(params![file, path, title, content])?;
    Ok(())
}

fn put_code(
    db: &Connection,
    batch: &mut Batch,
    file: i64,
    found: &FileSymbols,
    words: &str,
) -> anyhow::Result<()> {
    for s in &found.symbols {
        db.prepare_cached(
            "INSERT INTO symbols(file, name, qname, kind, name_start, name_end, line, signature)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![
            file,
            s.name,
            s.qualified_name,
            s.kind.as_str(),
            s.name_range.start as i64,
            s.name_range.end as i64,
            s.line,
            s.signature
        ])?;
        db.prepare_cached("INSERT INTO symbols_fts(rowid, name, qname) VALUES(?, ?, ?)")?
            .execute(params![db.last_insert_rowid(), s.name, s.qualified_name])?;
        batch.added.insert(s.name.clone());
    }
    db.prepare_cached("INSERT INTO words_fts(rowid, words) VALUES(?, ?)")?
        .execute(params![file, words])?;
    Ok(())
}

fn delete(db: &Connection, batch: &mut Batch, file: i64) -> anyhow::Result<()> {
    let symbols: Vec<(i64, String)> = db
        .prepare_cached("SELECT id, name FROM symbols WHERE file = ?")?
        .query_map([file], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, name) in symbols {
        db.prepare_cached("DELETE FROM symbols_fts WHERE rowid = ?")?
            .execute([id])?;
        batch.removed.insert(name);
    }
    for sql in [
        "DELETE FROM notes_fts WHERE rowid = ?",
        "DELETE FROM paths_fts WHERE rowid = ?",
        "DELETE FROM words_fts WHERE rowid = ?",
        "DELETE FROM headings WHERE file = ?",
        "DELETE FROM links WHERE src = ?",
        "DELETE FROM tags WHERE file = ?",
        "DELETE FROM tasks WHERE file = ?",
        "DELETE FROM symbols WHERE file = ?",
        "DELETE FROM refs WHERE file = ?",
        "DELETE FROM imports WHERE file = ?",
        "DELETE FROM files WHERE id = ?",
    ] {
        db.prepare_cached(sql)?.execute([file])?;
    }
    Ok(())
}

/// A symbol that a name can mean.
pub(crate) struct Candidate {
    pub id: i64,
    pub file: i64,
    pub path: String,
    pub qname: String,
}

/// The file that uses a name.
pub(crate) struct Site<'a> {
    pub file: i64,
    pub path: &'a str,
    pub imports: &'a HashSet<String>,
}

pub(crate) fn candidates(
    db: &Connection,
    name: &str,
    from: Option<&str>,
) -> rusqlite::Result<Vec<Candidate>> {
    db.prepare_cached(
        "SELECT s.id, s.file, f.path, s.qname FROM symbols s JOIN files f ON f.id = s.file
         WHERE s.name = ?1 ORDER BY f.path IS ?2 DESC, f.path, s.name_start LIMIT ?3",
    )?
    .query_map(params![name, from, crate::query::DEFINITIONS], candidate)?
    .collect()
}

fn candidate(r: &rusqlite::Row) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        id: r.get(0)?,
        file: r.get(1)?,
        path: r.get(2)?,
        qname: r.get(3)?,
    })
}

pub(crate) fn imports(db: &Connection, file: i64) -> rusqlite::Result<HashSet<String>> {
    db.prepare_cached("SELECT name FROM imports WHERE file = ?")?
        .query_map([file], |r| r.get(0))?
        .collect()
}

/// The name another file imports `path` by.
fn module_of(path: &str) -> &str {
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    match stem {
        "mod" | "lib" | "main" | "index" | "__init__" => parts.next().unwrap_or(stem),
        _ => stem,
    }
}

/// Confidence and rule of the resolver cascade for one candidate. `unique`: it is the only one.
pub(crate) fn score(
    c: &Candidate,
    site: Option<&Site>,
    qual: Option<&str>,
    unique: bool,
) -> (f32, &'static str) {
    if let Some(site) = site {
        if c.file == site.file {
            return (1.0, "same-file");
        }
        let owner = c.qname.rsplit("::").nth(1);
        let module = module_of(&c.path);
        if qual.is_some_and(|q| owner == Some(q) || module == q) {
            return (0.9, "qualified");
        }
        if site.imports.contains(module) || owner.is_some_and(|o| site.imports.contains(o)) {
            return (0.9, "import");
        }
    }
    if unique {
        (0.8, "name")
    } else {
        (0.5, "ambiguous")
    }
}

/// Number of leading directories two paths share.
pub(crate) fn shared_dirs(a: &str, b: &str) -> usize {
    let dirs = |p: &str| p.rsplit_once('/').map_or("", |(d, _)| d).to_owned();
    dirs(a)
        .split('/')
        .zip(dirs(b).split('/'))
        .take_while(|(x, y)| x == y && !x.is_empty())
        .count()
}

/// The best target of a reference, or `None` when the project does not define the name.
fn pick(all: &[Candidate], site: &Site, qual: Option<&str>) -> Option<(i64, f32, &'static str)> {
    let lang = family(site.path);
    let same: Vec<&Candidate> = all.iter().filter(|c| family(&c.path) == lang).collect();
    let mut best: Option<(i64, f32, &'static str, usize)> = None;
    for c in &same {
        let (confidence, by) = score(c, Some(site), qual, same.len() == 1);
        let near = shared_dirs(&c.path, site.path);
        if best.is_none_or(|b| (confidence, near) > (b.1, b.3)) {
            best = Some((c.id, confidence, by, near));
        }
    }
    best.map(|(id, confidence, by, _)| (id, confidence, by))
}

/// The identifier before `::` or `.` in front of a name.
fn qualifier(source: &str, name_start: usize) -> Option<&str> {
    let before = source.get(..name_start)?;
    let before = before
        .strip_suffix("::")
        .or_else(|| before.strip_suffix('.'))?;
    let start = before
        .trim_end_matches(|c: char| c == '_' || c.is_alphanumeric())
        .len();
    Some(&before[start..]).filter(|q| !q.is_empty())
}

/// The definitions of a name for the resolver: at most `MANY` + 1 of them, so that a name
/// with thousands of definitions does not cost thousands of rows at each use.
#[derive(Default)]
struct Cache(HashMap<String, Rc<Vec<Candidate>>>);

impl Cache {
    fn get(&mut self, db: &Connection, name: &str) -> rusqlite::Result<Rc<Vec<Candidate>>> {
        if let Some(found) = self.0.get(name) {
            return Ok(found.clone());
        }
        let mut found: Vec<Candidate> = db
            .prepare_cached(
                "SELECT s.id, s.file, f.path, s.qname FROM symbols s JOIN files f ON f.id = s.file
                 WHERE s.name = ? LIMIT ?",
            )?
            .query_map(params![name, MANY as i64 + 1], candidate)?
            .collect::<Result<_, _>>()?;
        found.sort_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        let found = Rc::new(found);
        self.0.insert(name.to_owned(), found.clone());
        Ok(found)
    }

    /// The target for a use of `name` at `site`.
    fn pick(
        &mut self,
        db: &Connection,
        name: &str,
        site: &Site,
        qual: Option<&str>,
    ) -> rusqlite::Result<Option<(i64, f32, &'static str)>> {
        let all = self.get(db, name)?;
        if all.len() > MANY {
            let local = db
                .prepare_cached("SELECT id FROM symbols WHERE file = ? AND name = ? LIMIT 1")?
                .query_row(params![site.file, name], |r| r.get(0))
                .optional()?;
            if let Some(id) = local {
                return Ok(Some((id, 1.0, "same-file")));
            }
        }
        Ok(pick(&all, site, qual))
    }
}

/// References of one code file.
struct Parsed {
    file: i64,
    path: String,
    source: String,
    refs: Vec<Reference>,
}

impl Parsed {
    fn new(file: i64, path: &str, source: String, found: FileSymbols) -> Self {
        let definitions: HashSet<usize> =
            found.symbols.iter().map(|s| s.name_range.start).collect();
        let mut refs = found.references;
        refs.retain(|r| !definitions.contains(&r.name_range.start));
        Self {
            file,
            path: path.to_owned(),
            source,
            refs,
        }
    }

    fn read(root: &Path, file: i64, path: &str) -> Option<Self> {
        let Kind::Code(lang) = kind_of(path)? else {
            return None;
        };
        let source = read_text(&root.join(path))?;
        let found = tas_syntax::extract(lang, &source);
        Some(Self::new(file, path, source, found))
    }
}

fn clear_refs(db: &Connection, file: i64) -> rusqlite::Result<()> {
    db.prepare_cached("DELETE FROM refs WHERE file = ?")?
        .execute([file])?;
    db.prepare_cached("DELETE FROM imports WHERE file = ?")?
        .execute([file])?;
    Ok(())
}

/// After files changed: updates the stored references to the changed names, and returns the
/// unchanged files that must be parsed again because a name is new to the project.
fn fix_names(db: &Connection, batch: &Batch, cache: &mut Cache) -> anyhow::Result<HashSet<i64>> {
    let mut reparse = HashSet::new();
    // A name that is new to the project: unchanged files may use it, and their references were dropped.
    for name in batch.added.difference(&batch.removed) {
        if cache
            .get(db, name)?
            .iter()
            .any(|c| !batch.changed.contains(&c.file))
        {
            continue;
        }
        let users: Vec<i64> = db
            .prepare_cached("SELECT rowid FROM words_fts WHERE words_fts MATCH ?")?
            .query_map([format!("\"{}\"", name.replace('"', "\"\""))], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        reparse.extend(users.into_iter().filter(|f| !batch.changed.contains(f)));
    }

    // Stored references of unchanged files whose target set changed.
    for name in batch.added.union(&batch.removed) {
        // A very common name stays ambiguous, whatever this change does.
        if cache.get(db, name)?.len() > MANY {
            continue;
        }
        let rows: Vec<(i64, i64, String, Option<String>)> = db
            .prepare_cached(
                "SELECT r.rowid, r.file, f.path, r.qual FROM refs r JOIN files f ON f.id = r.file
                 WHERE r.name = ?",
            )?
            .query_map([name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        for (row, file, path, qual) in rows {
            let imports = imports(db, file)?;
            let site = Site {
                file,
                path: &path,
                imports: &imports,
            };
            match cache.pick(db, name, &site, qual.as_deref())? {
                Some((target, confidence, by)) => db
                    .prepare_cached(
                        "UPDATE refs SET target_symbol = ?, confidence = ?, resolved_by = ?
                         WHERE rowid = ?",
                    )?
                    .execute(params![target, confidence, by, row])?,
                None => db
                    .prepare_cached("DELETE FROM refs WHERE rowid = ?")?
                    .execute([row])?,
            };
        }
    }
    Ok(reparse)
}

fn insert_refs(db: &Connection, cache: &mut Cache, p: &Parsed) -> anyhow::Result<()> {
    let mut imports = HashSet::new();
    for r in p.refs.iter().filter(|r| r.kind == RefKind::Import) {
        imports.insert(r.name.clone());
        imports.extend(qualifier(&p.source, r.name_range.start).map(str::to_owned));
    }
    for name in &imports {
        db.prepare_cached("INSERT INTO imports VALUES(?, ?)")?
            .execute(params![p.file, name])?;
    }
    let site = Site {
        file: p.file,
        path: &p.path,
        imports: &imports,
    };
    for r in &p.refs {
        let qual = qualifier(&p.source, r.name_range.start);
        let Some((target, confidence, by)) = cache.pick(db, &r.name, &site, qual)? else {
            continue;
        };
        db.prepare_cached("INSERT INTO refs VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)")?
            .execute(params![
                p.file,
                r.name,
                qual,
                r.name_range.start as i64,
                r.name_range.end as i64,
                r.line,
                target,
                confidence,
                by
            ])?;
    }
    Ok(())
}
