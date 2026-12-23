//! Schema, scan and per-file update, and the reference resolver.
//!
//! The database is a cache of the folder. Full-text tables are contentless: they hold the inverted
//! index only, and previews are read from disk. References are kept only for names the project defines;
//! the word index finds the files to reparse when such a name appears later.
use crate::{Index, ScanReport};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::UNIX_EPOCH;
use tas_syntax::{Lang, RefKind, Reference};

const MAX_FILE: u64 = 2 * 1024 * 1024;
const SKIP_DIRS: [&str; 4] = [".git", ".tasnote", "target", "node_modules"];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
  hash BLOB NOT NULL, note INTEGER NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL);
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
const SCHEMA_VERSION: i64 = 1;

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
    })
}

/// References of one parsed code file, waiting until all symbols of the batch are stored.
struct Parsed {
    file: i64,
    path: String,
    source: String,
    refs: Vec<Reference>,
}

#[derive(Default)]
struct Batch {
    parsed: Vec<Parsed>,
    changed: HashSet<i64>,
    /// Symbol names that disappeared or appeared: their references need a new resolution.
    removed: HashSet<String>,
    added: HashSet<String>,
}

pub(crate) fn scan(i: &mut Index) -> anyhow::Result<ScanReport> {
    let tx = i.db.transaction()?;
    let mut known: HashMap<String, (i64, i64, i64)> = tx
        .prepare("SELECT path, id, size, mtime FROM files")?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?
        .collect::<Result<_, _>>()?;
    let mut report = ScanReport::default();
    let mut batch = Batch::default();
    let walk = ignore::WalkBuilder::new(&i.root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| SKIP_DIRS.contains(&n)))
        })
        .build();
    // Unreadable entries are left out of the index.
    for entry in walk.filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(path) = relative(&i.root, entry.path()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if kind_of(&path).is_none() || meta.len() > MAX_FILE {
            continue;
        }
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i64);
        if known
            .get(&path)
            .is_some_and(|&(_, s, m)| (s, m) == (size, mtime))
        {
            known.remove(&path);
            report.unchanged += 1;
            continue;
        }
        let Some(content) = read_text(entry.path()) else {
            continue;
        };
        known.remove(&path);
        if put(&tx, &mut batch, &path, content, size, mtime)? {
            report.indexed += 1;
        } else {
            report.unchanged += 1;
        }
    }
    for &(id, ..) in known.values() {
        delete(&tx, &mut batch, id)?;
        report.removed += 1;
    }
    resolve(&tx, &i.root, batch)?;
    tx.commit()?;
    Ok(report)
}

pub(crate) fn update_file(i: &mut Index, path: &str, content: &str) -> anyhow::Result<bool> {
    if kind_of(path).is_none() {
        return Ok(false);
    }
    if content.len() as u64 > MAX_FILE || content.contains('\0') {
        remove_file(i, path)?;
        return Ok(false);
    }
    let tx = i.db.transaction()?;
    let mut batch = Batch::default();
    // mtime 0: the next scan compares the hash with what is on disk.
    let changed = put(
        &tx,
        &mut batch,
        path,
        content.to_owned(),
        content.len() as i64,
        0,
    )?;
    resolve(&tx, &i.root, batch)?;
    tx.commit()?;
    Ok(changed)
}

pub(crate) fn remove_file(i: &mut Index, path: &str) -> anyhow::Result<()> {
    let tx = i.db.transaction()?;
    let mut batch = Batch::default();
    if let Some(id) = file_id(&tx, path)? {
        delete(&tx, &mut batch, id)?;
    }
    resolve(&tx, &i.root, batch)?;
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
    String::from_utf8(std::fs::read(path).ok()?)
        .ok()
        .filter(|s| !s.contains('\0'))
}

/// Stores one file unless its hash is unchanged.
fn put(
    db: &Connection,
    batch: &mut Batch,
    path: &str,
    content: String,
    size: i64,
    mtime: i64,
) -> anyhow::Result<bool> {
    let Some(kind) = kind_of(path) else {
        return Ok(false);
    };
    let hash = blake3::hash(content.as_bytes());
    let old: Option<(i64, [u8; 32])> = db
        .query_row("SELECT id, hash FROM files WHERE path = ?", [path], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((id, old_hash)) = old {
        if old_hash == *hash.as_bytes() {
            db.execute(
                "UPDATE files SET size = ?, mtime = ? WHERE id = ?",
                params![size, mtime, id],
            )?;
            return Ok(false);
        }
        delete(db, batch, id)?;
    }
    db.prepare_cached("INSERT INTO files(path, hash, note, size, mtime) VALUES(?, ?, ?, ?, ?)")?
        .execute(params![
            path,
            hash.as_bytes(),
            matches!(kind, Kind::Note(_)),
            size,
            mtime
        ])?;
    let file = db.last_insert_rowid();
    batch.changed.insert(file);
    match kind {
        Kind::Note(format) => put_note(db, file, path, &content, format)?,
        Kind::Code(lang) => put_code(db, batch, file, path, content, lang)?,
    }
    Ok(true)
}

fn put_note(
    db: &Connection,
    file: i64,
    path: &str,
    content: &str,
    format: tas_doc::Format,
) -> anyhow::Result<()> {
    let doc = tas_doc::parse(content, format);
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
    path: &str,
    source: String,
    lang: Lang,
) -> anyhow::Result<()> {
    let found = tas_syntax::extract(lang, &source);
    let mut definitions = HashSet::new();
    for s in found.symbols {
        definitions.insert(s.name_range.start);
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
        batch.added.insert(s.name);
    }
    db.prepare_cached("INSERT INTO words_fts(rowid, words) VALUES(?, ?)")?
        .execute(params![file, tas_syntax::words(&source).join(" ")])?;
    let mut refs = found.references;
    refs.retain(|r| !definitions.contains(&r.name_range.start));
    batch.parsed.push(Parsed {
        file,
        path: path.to_owned(),
        source,
        refs,
    });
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

pub(crate) fn candidates(db: &Connection, name: &str) -> rusqlite::Result<Vec<Candidate>> {
    db.prepare_cached(
        "SELECT s.id, s.file, f.path, s.qname FROM symbols s JOIN files f ON f.id = s.file
         WHERE s.name = ? ORDER BY f.path, s.name_start",
    )?
    .query_map([name], |r| {
        Ok(Candidate {
            id: r.get(0)?,
            file: r.get(1)?,
            path: r.get(2)?,
            qname: r.get(3)?,
        })
    })?
    .collect()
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

#[derive(Default)]
struct Cache(HashMap<String, Rc<Vec<Candidate>>>);

impl Cache {
    fn get(&mut self, db: &Connection, name: &str) -> rusqlite::Result<Rc<Vec<Candidate>>> {
        if let Some(found) = self.0.get(name) {
            return Ok(found.clone());
        }
        let found = Rc::new(candidates(db, name)?);
        self.0.insert(name.to_owned(), found.clone());
        Ok(found)
    }
}

fn resolve(db: &Connection, root: &Path, mut batch: Batch) -> anyhow::Result<()> {
    let mut cache = Cache::default();

    // A name that is new to the project: unchanged files may use it, and their references were dropped.
    let mut reparse = HashSet::new();
    let files: i64 = db.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
    let unchanged = files as usize > batch.changed.len();
    for name in batch.added.difference(&batch.removed).filter(|_| unchanged) {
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
    for file in reparse {
        let path: String =
            db.query_row("SELECT path FROM files WHERE id = ?", [file], |r| r.get(0))?;
        let (Some(Kind::Code(lang)), Some(source)) = (kind_of(&path), read_text(&root.join(&path)))
        else {
            continue;
        };
        db.execute("DELETE FROM refs WHERE file = ?", [file])?;
        db.execute("DELETE FROM imports WHERE file = ?", [file])?;
        let found = tas_syntax::extract(lang, &source);
        let definitions: HashSet<usize> =
            found.symbols.iter().map(|s| s.name_range.start).collect();
        let mut refs = found.references;
        refs.retain(|r| !definitions.contains(&r.name_range.start));
        batch.changed.insert(file);
        batch.parsed.push(Parsed {
            file,
            path,
            source,
            refs,
        });
    }

    // Stored references of unchanged files whose target set changed.
    for name in batch.added.union(&batch.removed) {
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
            match pick(&cache.get(db, name)?, &site, qual.as_deref()) {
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

    for p in &batch.parsed {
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
            let Some((target, confidence, by)) = pick(&cache.get(db, &r.name)?, &site, qual) else {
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
    }
    Ok(())
}
