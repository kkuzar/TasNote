//! The T1 index of docs/plan/code-intelligence-plan.md: one SQLite file (WAL, FTS5) per opened folder.
//!
//! Notes: headings, links, backlinks, tags, tasks. Code: symbols, references resolved by a confidence
//! cascade, a word index. Files are reindexed only when their content hash changes.
//! Bodies are never stored: callers read source from disk by range.
#![forbid(unsafe_code)]

use std::ops::Range;
use std::path::{Path, PathBuf};

/// How an answer was found. The UI shows it as a badge (plan section 2, rule 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Exact definition from tree-sitter.
    Syntax,
    /// Resolved by the index cascade; see `confidence`.
    Index,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// Path relative to the root, with `/`.
    pub path: String,
    pub range: Range<usize>,
    /// 0-based line.
    pub line: u32,
    /// The trimmed source line (or a heading / symbol signature).
    pub preview: String,
    pub source: Source,
    /// 1.0 for exact; lower for name-only matches.
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SymbolHit {
    pub name: String,
    pub qualified_name: String,
    /// `SymbolKind::as_str` of tas-syntax.
    pub kind: String,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskHit {
    pub text: String,
    pub done: bool,
    pub location: Location,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanReport {
    pub indexed: usize,
    pub unchanged: usize,
    pub removed: usize,
}

/// An edge of the graph view: notes link to notes and to symbols (`sym:` links).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: String,
    pub to: String,
}

/// Limits of the code index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexOptions {
    /// Larger files are not parsed or searched.
    pub max_file_bytes: u64,
    /// Gitignore-style patterns, on top of the ignore files of the folder.
    pub exclude: Vec<String>,
    /// Files per write transaction of a scan.
    pub batch_files: usize,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            max_file_bytes: 2 * 1024 * 1024,
            exclude: Vec::new(),
            batch_files: 500,
        }
    }
}

pub struct Index {
    root: PathBuf,
    db: rusqlite::Connection,
    options: IndexOptions,
}

impl Index {
    /// Opens or creates the index database at `db_path` for the folder `root`.
    pub fn open(root: &Path, db_path: &Path) -> anyhow::Result<Self> {
        store::open(root, db_path)
    }

    /// An in-memory index, for tests.
    pub fn in_memory(root: &Path) -> anyhow::Result<Self> {
        store::open(root, Path::new(":memory:"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Walks `root` (respecting .gitignore, skipping `.git`, `.tasnote`, `target`, `node_modules`),
    /// indexes new and changed files, removes deleted ones, then resolves references.
    pub fn scan(&mut self) -> anyhow::Result<ScanReport> {
        let mut scanner = self.scanner()?;
        while !self.step(&mut scanner)? {}
        Ok(scanner.report)
    }

    pub fn set_options(&mut self, options: IndexOptions) {
        self.options = options;
    }

    /// Starts a scan that runs batch by batch with [`Index::step`].
    pub fn scanner(&self) -> anyhow::Result<Scanner> {
        store::scanner(self)
    }

    /// Does one write transaction of the scan; true when the scan is complete. Between steps the
    /// database answers queries with partial results, and other writes are allowed.
    pub fn step(&mut self, scanner: &mut Scanner) -> anyhow::Result<bool> {
        store::step(self, scanner)
    }

    /// Number of indexed files and of their lines.
    pub fn totals(&self) -> anyhow::Result<(usize, usize)> {
        query::totals(self)
    }

    /// Indexed paths equal to `rel_path` or inside the folder `rel_path`.
    pub fn paths_under(&self, rel_path: &str) -> anyhow::Result<Vec<String>> {
        query::paths_under(self, rel_path)
    }

    /// Paths worth ranking for a fuzzy file search: all of them in a small index, else at most
    /// a few `cap` found through the name and trigram indexes.
    pub fn path_candidates(&self, query: &str, cap: usize) -> anyhow::Result<Vec<String>> {
        query::path_candidates(self, query, cap)
    }

    /// Indexes one file (path relative to root) with the given content. Returns false if unchanged.
    pub fn update_file(&mut self, rel_path: &str, content: &str) -> anyhow::Result<bool> {
        store::update_file(self, rel_path, content)
    }

    pub fn remove_file(&mut self, rel_path: &str) -> anyhow::Result<()> {
        store::remove_files(self, &[rel_path.to_owned()])
    }

    /// Removes the files in one transaction. Paths that are not indexed are skipped.
    pub fn remove_files(&mut self, rel_paths: &[String]) -> anyhow::Result<()> {
        store::remove_files(self, rel_paths)
    }

    /// All indexed file paths, sorted.
    pub fn files(&self) -> anyhow::Result<Vec<String>> {
        query::files(self)
    }

    /// Notes that link to `rel_path` (by wiki name, relative path, or file stem).
    pub fn backlinks(&self, rel_path: &str) -> anyhow::Result<Vec<Location>> {
        query::backlinks(self, rel_path)
    }

    /// Resolves a wiki target (`note`, `folder/note`, `note#heading`) to a file path.
    pub fn resolve_wiki(&self, target: &str) -> anyhow::Result<Option<String>> {
        query::resolve_wiki(self, target)
    }

    /// All tags with their use count, most used first.
    pub fn tags(&self) -> anyhow::Result<Vec<(String, usize)>> {
        query::tags(self)
    }

    pub fn tasks(&self, include_done: bool) -> anyhow::Result<Vec<TaskHit>> {
        query::tasks(self, include_done)
    }

    /// Fuzzy symbol search ("go to symbol"): FTS5 prefix match on name and qualified name, best first.
    pub fn find_symbols(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SymbolHit>> {
        query::find_symbols(self, query, limit)
    }

    /// Definitions of `name`, ranked: same file, then imported, then exact name elsewhere.
    pub fn definitions(
        &self,
        name: &str,
        from_path: Option<&str>,
    ) -> anyhow::Result<Vec<SymbolHit>> {
        query::definitions(self, name, from_path)
    }

    /// Usages of `name` ("find usages"): candidate files from the word index, then references in them,
    /// with confidence from the resolver cascade.
    pub fn usages(&self, name: &str) -> anyhow::Result<Vec<Location>> {
        query::usages(self, name)
    }

    /// Full-text search over notes text and code symbols. Returns file locations, best first.
    pub fn search(&self, text: &str, limit: usize) -> anyhow::Result<Vec<Location>> {
        query::search(self, text, limit)
    }

    /// Symbols of one file in source order, for the outline (code) — notes use headings.
    pub fn outline(&self, rel_path: &str) -> anyhow::Result<Vec<SymbolHit>> {
        query::outline(self, rel_path)
    }

    /// Note-to-note and note-to-symbol edges, for the graph view.
    pub fn graph(&self) -> anyhow::Result<Vec<Edge>> {
        query::graph(self)
    }
}

pub use store::{Rules, Scanner, is_indexable, walker};

mod query;
mod store;
