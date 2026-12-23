//! Read queries.
use crate::store::{Site, candidates, file_id, imports, score, shared_dirs};
use crate::*;
use rusqlite::{OptionalExtension, Params, Row, params};
use std::collections::{BTreeSet, HashMap};

const PREVIEW: usize = 160;
/// The most definitions and usages one query returns.
pub(crate) const DEFINITIONS: i64 = 1000;
const USAGES: i64 = 5000;
/// The most symbols one symbol search sorts.
const CANDIDATES: i64 = 5000;
/// Up to this many files a file search ranks every path.
const RANK_ALL: usize = 20_000;

fn rows<T>(
    i: &Index,
    sql: &str,
    params: impl Params,
    map: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> anyhow::Result<Vec<T>> {
    Ok(i.db
        .prepare_cached(sql)?
        .query_map(params, map)?
        .collect::<Result<_, _>>()?)
}

fn clip(line: &str) -> String {
    line.trim().chars().take(PREVIEW).collect()
}

fn range(r: &Row, at: usize) -> rusqlite::Result<std::ops::Range<usize>> {
    Ok(r.get::<_, i64>(at)? as usize..r.get::<_, i64>(at + 1)? as usize)
}

/// File contents read once per query, for previews.
struct Disk<'a> {
    root: &'a std::path::Path,
    files: HashMap<String, String>,
}

impl<'a> Disk<'a> {
    fn new(i: &'a Index) -> Self {
        Self {
            root: &i.root,
            files: HashMap::new(),
        }
    }

    /// Empty when the file cannot be read any more.
    fn read(&mut self, path: &str) -> &str {
        self.files
            .entry(path.to_owned())
            .or_insert_with(|| std::fs::read_to_string(self.root.join(path)).unwrap_or_default())
    }

    fn line(&mut self, path: &str, line: u32) -> String {
        clip(self.read(path).lines().nth(line as usize).unwrap_or(""))
    }

    /// A location from the columns `path, start, end, line`.
    fn location(&mut self, r: (String, std::ops::Range<usize>, u32), confidence: f32) -> Location {
        let (path, range, line) = r;
        Location {
            preview: self.line(&path, line),
            path,
            range,
            line,
            source: Source::Index,
            confidence,
        }
    }
}

fn place(r: &Row) -> rusqlite::Result<(String, std::ops::Range<usize>, u32)> {
    Ok((r.get(0)?, range(r, 1)?, r.get(3)?))
}

pub(crate) fn files(i: &Index) -> anyhow::Result<Vec<String>> {
    rows(i, "SELECT path FROM files ORDER BY path", [], |r| r.get(0))
}

pub(crate) fn totals(i: &Index) -> anyhow::Result<(usize, usize)> {
    Ok(i.db.query_row("SELECT files, lines FROM totals", [], |r| {
        Ok((r.get::<_, i64>(0)? as usize, r.get::<_, i64>(1)? as usize))
    })?)
}

pub(crate) fn paths_under(i: &Index, path: &str) -> anyhow::Result<Vec<String>> {
    // '0' is the character after '/', so the range is the folder's content, from the path index.
    rows(
        i,
        "SELECT path FROM files WHERE path = ?1 OR (path > ?1 || '/' AND path < ?1 || '0')",
        [path],
        |r| r.get(0),
    )
}

pub(crate) fn path_candidates(i: &Index, query: &str, cap: usize) -> anyhow::Result<Vec<String>> {
    if totals(i)?.0 <= RANK_ALL {
        return files(i);
    }
    let query = query.trim().to_lowercase();
    let cap = cap as i64;
    let path = |r: &Row| r.get::<_, String>(0);
    if query.is_empty() {
        return rows(
            i,
            "SELECT path FROM files ORDER BY path LIMIT ?",
            [cap],
            path,
        );
    }
    let mut found: BTreeSet<String> = rows(
        i,
        "SELECT path FROM files WHERE name >= ?1 AND name < ?1 || char(1114111)
         ORDER BY name LIMIT ?2",
        params![query, cap],
        path,
    )?
    .into_iter()
    .collect();
    // A trigram index cannot answer shorter queries.
    if query.chars().count() >= 3 {
        found.extend(rows(
            i,
            "SELECT f.path FROM paths_fts JOIN files f ON f.id = paths_fts.rowid
             WHERE paths_fts MATCH ? LIMIT ?",
            params![format!("\"{}\"", query.replace('"', "\"\"")), cap],
            path,
        )?);
    }
    // Letters with gaps (`srma`) need a full pass, only when nothing else matched.
    if found.is_empty() {
        found.extend(rows(
            i,
            "SELECT path FROM files WHERE path LIKE ? ESCAPE '\\' LIMIT ?",
            params![subsequence(&query), cap],
            path,
        )?);
    }
    Ok(found.into_iter().collect())
}

/// A LIKE pattern for the letters of `query` in this order.
fn subsequence(query: &str) -> String {
    query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| match c {
            '%' | '_' | '\\' => vec!['%', '\\', c],
            _ => vec!['%', c],
        })
        .chain(['%'])
        .collect()
}

/// Link target resolution through the path and name indexes: no query loads all paths.
struct Paths<'a>(&'a Index);

fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

/// The path a Markdown link in the note `src` names; `None` for URLs and `sym:` links.
fn joined(src: &str, target: &str) -> Option<String> {
    let target = target.split(['#', '?']).next()?.replace("%20", " ");
    // A `:` before any `/` is a URL scheme.
    if target.is_empty() || target.split('/').next()?.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = match target.starts_with('/') {
        true => Vec::new(),
        false => src.split('/').collect(),
    };
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

impl Paths<'_> {
    fn exact(&self, path: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .0
            .db
            .prepare_cached("SELECT path FROM files WHERE path = ?")?
            .query_row([path], |r| r.get(0))
            .optional()?)
    }

    /// Paths of files with this lower-case name, sorted.
    fn named(&self, name: &str) -> anyhow::Result<Vec<String>> {
        rows(
            self.0,
            "SELECT path FROM files WHERE name = ? ORDER BY path",
            [name],
            |r| r.get(0),
        )
    }

    fn wiki(&self, target: &str) -> anyhow::Result<Option<String>> {
        let target = target.split(['#', '|']).next().unwrap_or("").trim();
        if target.is_empty() {
            return Ok(None);
        }
        let tries = ["", ".md", ".markdown", ".adoc", ".asciidoc"].map(|e| format!("{target}{e}"));
        for t in &tries {
            if let Some(p) = self.exact(t)? {
                return Ok(Some(p));
            }
        }
        for t in &tries {
            let lower = t.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            // Of paths that differ only in case, the last one.
            if let Some(p) = self
                .named(name)?
                .into_iter()
                .rfind(|p| p.to_lowercase() == lower)
            {
                return Ok(Some(p));
            }
        }
        // By name: `note`, or `folder/note` as the end of a path. The name index has the notes
        // whose file name is the stem and a dot.
        let wanted = target.to_lowercase();
        let name = wanted.rsplit('/').next().unwrap_or(&wanted);
        let notes = rows(
            self.0,
            "SELECT path FROM files WHERE note AND name >= ?1 || '.' AND name < ?1 || '/'
             ORDER BY path",
            [name],
            |r| r.get::<_, String>(0),
        )?;
        let mut hits = notes.into_iter().filter(|p| {
            let p = p.to_lowercase();
            let bare = p.rsplit_once('.').map_or(p.as_str(), |(b, _)| b);
            stem(&p) == name && (bare == wanted || bare.ends_with(&format!("/{wanted}")))
        });
        let first = hits.next();
        Ok(first.filter(|_| hits.next().is_none()))
    }

    /// The file a link in the note `src` points to; `None` for URLs, `sym:` links and missing files.
    fn link(&self, src: &str, target: &str, wiki: bool) -> anyhow::Result<Option<String>> {
        if wiki {
            return self.wiki(target);
        }
        match joined(src, target) {
            Some(path) => self.exact(&path),
            None => Ok(None),
        }
    }
}

struct LinkRow {
    place: (String, std::ops::Range<usize>, u32),
    target: String,
    wiki: bool,
}

/// All links, or those whose target has `naming` (ASCII lower case) in it.
fn links(i: &Index, naming: Option<&str>) -> anyhow::Result<Vec<LinkRow>> {
    rows(
        i,
        "SELECT f.path, l.start, l.end, l.line, l.target, l.wiki FROM links l
         JOIN files f ON f.id = l.src
         WHERE ?1 IS NULL OR instr(replace(lower(l.target), '%20', ' '), ?1) > 0
         ORDER BY f.path, l.start",
        [naming],
        |r| {
            Ok(LinkRow {
                place: place(r)?,
                target: r.get(4)?,
                wiki: r.get(5)?,
            })
        },
    )
}

pub(crate) fn backlinks(i: &Index, path: &str) -> anyhow::Result<Vec<Location>> {
    // A link that points to the file names its stem: only those links are resolved.
    let key = stem(path).to_lowercase();
    let naming = key.is_ascii().then_some(key.as_str());
    let paths = Paths(i);
    let mut disk = Disk::new(i);
    let mut found = Vec::new();
    for l in links(i, naming)? {
        let names = l.target.to_lowercase().replace("%20", " ").contains(&key);
        if names
            && l.place.0 != path
            && paths.link(&l.place.0, &l.target, l.wiki)?.as_deref() == Some(path)
        {
            found.push(disk.location(l.place, 1.0));
        }
    }
    Ok(found)
}

pub(crate) fn resolve_wiki(i: &Index, target: &str) -> anyhow::Result<Option<String>> {
    Paths(i).wiki(target)
}

pub(crate) fn graph(i: &Index) -> anyhow::Result<Vec<Edge>> {
    let paths = Paths(i);
    let mut edges = BTreeSet::new();
    for l in links(i, None)? {
        let from = l.place.0;
        let to = match l.target.starts_with("sym:") {
            true => Some(l.target),
            false => paths.link(&from, &l.target, l.wiki)?,
        };
        if let Some(to) = to.filter(|to| *to != from) {
            edges.insert((from, to));
        }
    }
    Ok(edges
        .into_iter()
        .map(|(from, to)| Edge { from, to })
        .collect())
}

pub(crate) fn tags(i: &Index) -> anyhow::Result<Vec<(String, usize)>> {
    rows(
        i,
        "SELECT tag, COUNT(*) FROM tags GROUP BY tag ORDER BY COUNT(*) DESC, tag",
        [],
        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)),
    )
}

pub(crate) fn tasks(i: &Index, include_done: bool) -> anyhow::Result<Vec<TaskHit>> {
    let found = rows(
        i,
        "SELECT f.path, t.start, t.end, t.line, t.text, t.done FROM tasks t
         JOIN files f ON f.id = t.file WHERE ?1 OR NOT t.done ORDER BY f.path, t.start",
        [include_done],
        |r| Ok((place(r)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?)),
    )?;
    let mut disk = Disk::new(i);
    Ok(found
        .into_iter()
        .map(|(at, text, done)| TaskHit {
            text,
            done,
            location: disk.location(at, 1.0),
        })
        .collect())
}

const SYMBOL: &str = "SELECT s.name, s.qname, s.kind, f.path, s.name_start, s.name_end, s.line, \
     s.signature FROM symbols s JOIN files f ON f.id = s.file";

fn symbol(r: &Row) -> rusqlite::Result<SymbolHit> {
    Ok(SymbolHit {
        name: r.get(0)?,
        qualified_name: r.get(1)?,
        kind: r.get(2)?,
        location: Location {
            path: r.get(3)?,
            range: range(r, 4)?,
            line: r.get(6)?,
            preview: clip(&r.get::<_, String>(7)?),
            source: Source::Syntax,
            confidence: 1.0,
        },
    })
}

/// FTS5 query: every word of `text` as a quoted prefix.
fn prefixes(text: &str) -> String {
    text.split_whitespace()
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn find_symbols(i: &Index, query: &str, limit: usize) -> anyhow::Result<Vec<SymbolHit>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    // At most CANDIDATES prefix matches are sorted (a one-letter prefix matches most symbols),
    // and the exact name always.
    let matches = "(s.id IN (SELECT rowid FROM symbols_fts WHERE symbols_fts MATCH ?1 LIMIT ?4)
         OR s.name = ?5)";
    let fts = prefixes(query);
    let mut found = rows(
        i,
        &format!(
            "{SYMBOL} WHERE {matches} ORDER BY CASE
               WHEN lower(s.name) = lower(?2) THEN 0
               WHEN instr(lower(s.name), lower(?2)) = 1 THEN 1 ELSE 2 END,
             length(s.name), s.name, f.path LIMIT ?3"
        ),
        params![fts, query, limit as i64, CANDIDATES, query],
        symbol,
    )?;
    // Subsequence fallback: `opidx` finds `open_index`. It reads every symbol: in a large
    // index only when nothing else matched, never for one letter, and it sorts at most
    // CANDIDATES rows.
    let fallback = found.is_empty() || totals(i)?.0 <= RANK_ALL;
    if found.len() < limit && fallback && query.chars().count() >= 2 {
        let pattern = subsequence(query);
        found.extend(rows(
            i,
            &format!(
                "SELECT * FROM ({SYMBOL} WHERE s.name LIKE ?2 ESCAPE '\\' AND NOT {matches}
                 LIMIT ?4) ORDER BY length(name), name, path LIMIT ?3"
            ),
            params![
                fts,
                pattern,
                (limit - found.len()) as i64,
                CANDIDATES,
                query
            ],
            symbol,
        )?);
    }
    Ok(found)
}

pub(crate) fn definitions(
    i: &Index,
    name: &str,
    from: Option<&str>,
) -> anyhow::Result<Vec<SymbolHit>> {
    let all = candidates(&i.db, name, from)?;
    let file = match from {
        Some(path) => file_id(&i.db, path)?,
        None => None,
    };
    let imported = match file {
        Some(file) => imports(&i.db, file)?,
        None => Default::default(),
    };
    let site = file.zip(from).map(|(file, path)| Site {
        file,
        path,
        imports: &imported,
    });
    let confidence: HashMap<(&str, &str), f32> = all
        .iter()
        .map(|c| {
            let (score, _) = score(c, site.as_ref(), None, all.len() == 1);
            ((c.path.as_str(), c.qname.as_str()), score)
        })
        .collect();
    let mut found = rows(
        i,
        &format!(
            "{SYMBOL} WHERE s.name = ?1 ORDER BY f.path IS ?2 DESC, f.path, s.name_start LIMIT ?3"
        ),
        params![name, from, DEFINITIONS],
        symbol,
    )?;
    for hit in &mut found {
        let key = (hit.location.path.as_str(), hit.qualified_name.as_str());
        hit.location.confidence = confidence.get(&key).copied().unwrap_or(0.5);
        if from != Some(hit.location.path.as_str()) {
            hit.location.source = Source::Index;
        }
    }
    let near = |h: &SymbolHit| from.map_or(0, |f| shared_dirs(&h.location.path, f));
    found.sort_by(|a, b| {
        (b.location.confidence.total_cmp(&a.location.confidence)).then(near(b).cmp(&near(a)))
    });
    Ok(found)
}

pub(crate) fn usages(i: &Index, name: &str) -> anyhow::Result<Vec<Location>> {
    let refs = rows(
        i,
        "SELECT f.path, r.start, r.end, r.line, r.confidence FROM refs r
         JOIN files f ON f.id = r.file WHERE r.name = ? ORDER BY r.confidence DESC, f.path, r.start
         LIMIT ?",
        params![name, USAGES],
        |r| Ok((place(r)?, r.get::<_, f32>(4)?)),
    )?;
    let mut disk = Disk::new(i);
    let mut found: Vec<Location> = refs
        .into_iter()
        .map(|(at, confidence)| disk.location(at, confidence))
        .collect();
    // Note links of the form `sym:path::name`.
    found.extend(
        links(i, Some("sym:"))?
            .into_iter()
            .filter(|l| {
                l.target
                    .strip_prefix("sym:")
                    .is_some_and(|t| t.rsplit("::").next() == Some(name))
            })
            .map(|l| disk.location(l.place, 1.0)),
    );
    Ok(found)
}

pub(crate) fn search(i: &Index, text: &str, limit: usize) -> anyhow::Result<Vec<Location>> {
    let fts = prefixes(text);
    if fts.is_empty() {
        return Ok(Vec::new());
    }
    let notes: Vec<String> = rows(
        i,
        "SELECT f.path FROM notes_fts JOIN files f ON f.id = notes_fts.rowid
         WHERE notes_fts MATCH ? ORDER BY bm25(notes_fts, 4.0, 8.0, 1.0), f.path LIMIT ?",
        params![fts, limit as i64],
        |r| r.get(0),
    )?;
    let terms: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let mut disk = Disk::new(i);
    let mut found: Vec<Location> = notes
        .into_iter()
        .map(|path| {
            // The first line with a search term; the top of the file when only the path matched.
            let mut offset = 0;
            let mut hit = (0..0, 0, String::new());
            for (n, line) in disk.read(&path).split_inclusive('\n').enumerate() {
                let lower = line.to_lowercase();
                if terms.iter().any(|t| lower.contains(t.as_str())) {
                    let end = offset + line.trim_end().len();
                    hit = (offset..end, n as u32, clip(line));
                    break;
                }
                offset += line.len();
            }
            Location {
                path,
                range: hit.0,
                line: hit.1,
                preview: hit.2,
                source: Source::Index,
                confidence: 1.0,
            }
        })
        .collect();
    let symbols = rows(
        i,
        &format!(
            "{SYMBOL} JOIN symbols_fts ON symbols_fts.rowid = s.id WHERE symbols_fts MATCH ?
             ORDER BY bm25(symbols_fts), length(s.name), f.path LIMIT ?"
        ),
        params![fts, limit as i64],
        symbol,
    )?;
    // A symbol with exactly this name goes before the notes.
    let (exact, others): (Vec<_>, Vec<_>) = symbols
        .into_iter()
        .partition(|s| s.name.eq_ignore_ascii_case(text.trim()));
    found.splice(0..0, exact.into_iter().map(|s| s.location));
    found.extend(others.into_iter().map(|s| s.location));
    found.truncate(limit);
    Ok(found)
}

pub(crate) fn outline(i: &Index, path: &str) -> anyhow::Result<Vec<SymbolHit>> {
    let mut found = rows(
        i,
        &format!("{SYMBOL} WHERE f.path = ? ORDER BY s.name_start"),
        [path],
        symbol,
    )?;
    found.extend(rows(
        i,
        "SELECT h.text, h.anchor, h.start, h.end, h.line FROM headings h
         JOIN files f ON f.id = h.file WHERE f.path = ? ORDER BY h.start",
        [path],
        |r| {
            let text: String = r.get(0)?;
            Ok(SymbolHit {
                qualified_name: format!("{path}#{}", r.get::<_, String>(1)?),
                kind: "heading".into(),
                location: Location {
                    path: path.to_owned(),
                    range: range(r, 2)?,
                    line: r.get(4)?,
                    preview: clip(&text),
                    source: Source::Syntax,
                    confidence: 1.0,
                },
                name: text,
            })
        },
    )?);
    Ok(found)
}
