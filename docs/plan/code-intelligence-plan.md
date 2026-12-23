# JetBrains-level code intelligence in TasNote

Status: draft, 2026-12-23. This file goes one level under `gpui-editor-plan.md`, section 5. It replaces the short "3 levels" text there with a full design.

Method: the "kuzar method". 4 Haiku agents researched the web, and 2 Sonnet agents read local code: RSCode, and the internals of `codegraph` and `semble`. Each claim below comes from their reports. Section 10 lists the claims that nobody has verified.

## 1. What "JetBrains-level" means

JetBrains IDEs feel smart because of 6 properties. We measure TasNote against them.

| # | Property | How IntelliJ does it |
|---|---|---|
| P1 | A precise model of each file | PSI: a per-language lexer and parser. PSI is the API over the AST. |
| P2 | A persistent, incremental project index | Stub trees hold only the declarations. Stub indexes and `FileBasedIndex` sit on top. "Dumb mode" turns off features that need the index while the index is built. |
| P3 | Correct cross-file resolution | `PsiReference.resolve()`, with `CachedValuesManager` and modification trackers as cache keys. |
| P4 | Inspections and quick-fixes everywhere | `LocalInspectionTool` visitors run while you type. Quick-fixes are `ModCommand`s: pure edits that can show a preview. |
| P5 | Safe refactorings | Rename finds candidate files with the word index, then asks each reference to change. Conflict checks run before the edit. |
| P6 | Never blocks the UI | Background indexing. Cached and cancellable reads. |

The hard truth: JetBrains has had up to 20 years per language and many engineers for each. A full type engine for TypeScript or Python is years of work. **TasNote does not write type engines.** It builds a platform that combines engines that already exist, and adds the language-independent parts (P2, P4, P5, P6) itself, at JetBrains quality.

## 2. The design in one picture

```mermaid
flowchart TB
    subgraph UI["tas-ui (GPUI)"]
        ED["Editor: completion, hover, inlay hints, diagnostics"]
        NAV["Navigation: go to, find usages, call and type hierarchy, graph view"]
        REF["Refactor dialog with preview"]
    end

    subgraph INTEL["tas-intel: the intelligence fabric, no GPUI"]
        BROKER["Feature broker: debounce, cancel, version check, merge, rank"]
        INSP["Inspection engine: query rules and engine diagnostics"]
        EDIT["Edit commands: pure WorkspaceEdit with preview"]
    end

    subgraph PROVIDERS["Providers behind one trait"]
        T0["T0 Syntax: tree-sitter, in-process"]
        T1["T1 TasNote index: symbols, refs, word index, semantic search"]
        T2["T2 Precise engines: rust-analyzer, ty, tsgo, clangd, gopls"]
        T3["T3 SCIP import: precise refs from CI, offline"]
        T4["T4 AI, optional: ranking, inline completion"]
    end

    ED --> BROKER
    NAV --> BROKER
    REF --> EDIT
    BROKER --> T0
    BROKER --> T1
    BROKER --> T2
    BROKER --> T3
    BROKER --> T4
    INSP --> T0
    INSP --> T2
    EDIT --> T1
    EDIT --> T2
```

Rules:

1. **Every answer has a source badge** (`syntax`, `index`, `engine`, `scip`, `ai`) and a confidence. The UI shows the badge, so the user knows how precise the answer is.
2. **Rank: engine > SCIP > index > syntax > AI.** When a precise answer arrives, it replaces the approximate one in place.
3. **A feature always has an answer from T0 or T1.** T2 makes it better. This is the TasNote form of "dumb mode": the features stay on and become precise when they can, instead of turning off.
4. **Providers are plain Rust behind one `Provider` trait with typed results** (`lsp-types` structs). We do not pass JSON values through the system as RSCode does. RSCode does that only to keep VS Code's protocol 1:1.

## 3. The tiers

### T0 Syntax: tree-sitter, in-process, always on

- Native grammars, linked statically. No wasm, no JIT (see `gpui-editor-plan.md`, section 8).
- Queries per language: `highlights.scm`, `locals.scm`, `tags.scm`, `folds.scm`, `indents.scm`, `outline.scm`.
- Gives: highlight, folding, outline, brackets, indent, selection by syntax node, local "go to definition" from `locals.scm` (correct within one file), and word-based completion.
- Copy from RSCode: edits only queue, the latest version wins, viewport first (`treesitter/src/tree.rs::TreeSitterTree`). Document symbols from an `outline.scm` query (`app/src/syntax/outline.rs::document_symbols`).
- Limit: syntax only. No types, no cross-file scopes.

### T1 The TasNote index: our version of PSI stubs

This is the part that gives JetBrains feel for every language, even without an engine. It is an in-process Rust version of what `codegraph` and `semble` do for us today, without their Node and Python hops.

```mermaid
flowchart LR
    W["File watcher, 300 ms debounce"] --> PRE["Size and mtime check"]
    PRE --> HASH["Content hash. Skip when same"]
    HASH --> PARSE["tree-sitter parse, background pool"]
    PARSE --> STUB["Stub: declarations only. name, qualified name, kind, range, signature, doc"]
    PARSE --> REFS["Refs by name: calls, imports, type uses"]
    PARSE --> WORDS["Word index: identifier to files"]
    PARSE --> CHUNK["AST chunks, about 750 chars"]
    STUB --> DB[("SQLite WAL: symbols, edges, files, FTS5")]
    REFS --> RES["Resolver cascade: import map, qualified name, receiver type hint, exact name"]
    RES --> DB
    WORDS --> DB
    CHUNK --> EMB["Static embeddings, model2vec, about 16 MB model"]
    EMB --> VEC[("Vector file, brute-force cosine")]
```

What we learned from the local tools (measured on RSCode, 1,105 `.rs` files, 24 MB):

- `codegraph` v1.6.7 uses tree-sitter (a native Rust kernel for 20 languages) and SQLite with FTS5. It has 41,744 nodes and 217,161 edges. Resolution is a cascade with a confidence on each edge: exact name 87k, instance method 34.8k, qualified name 23.6k, import 21.4k. It does no type inference. The database is **263 MB, about 10 times the source**. The largest table is the 294k unresolved refs.
- `semble` v0.9.2 uses a static-embedding model (`minishlab/blink-code-16M-int8`, 16 MB, 256 dimensions) plus a learned sparse index, mixed with reciprocal-rank fusion and code-aware boosts. 60,083 chunks take 193 MB. A query takes a few milliseconds after start-up.

TasNote decisions for T1:

1. **Store metadata, never bodies.** Read source from disk by line range at query time (as codegraph does).
2. **Drop external and std refs at extraction time.** This keeps the database far below codegraph's 10×. Budget: **under 2× the source size**.
3. **Resolver cascade with `confidence` and `resolved_by` on each edge.** Keep a small table of unresolved names for the project's own symbols only, so an edge comes back when its target appears.
4. **A word index (identifier → files)**, as IntelliJ has. Find Usages and Rename use it to find candidate files fast. Then T2 or the resolver checks each candidate.
5. **Semantic search** with a static-embedding model in Rust (the `model2vec-rs` crate, not verified yet), brute-force cosine, RRF fusion with a symbol-name search. No ANN index is necessary up to about 100k chunks.
6. **The graph view of IDE mode and the backlink graph of notebook mode read the same graph API.** A note that links to a symbol is an edge in the same graph (section 6).

### T2 Precise engines: existing language engines

We do not write these. We combine them.

| Language | Engine | How it runs | Store build |
|---|---|---|---|
| Rust | rust-analyzer | **In-process** through the `ra_ap_*` library crates (`ra_ap_ide`). Or a bundled helper process. | Yes. Build scripts and proc-macros run user code, so they are off. |
| Python | ty (Astral, Rust) | Bundled helper (LSP over stdio) | Yes |
| TypeScript, JavaScript | tsgo (typescript-go, native binary) | Bundled helper | Yes, if the size is acceptable |
| C, C++ | clangd | Bundled helper, reads `compile_commands.json` | Yes |
| Go | gopls | Bundled helper | Partly: it needs the Go toolchain for modules |
| Swift | sourcekit-lsp | User's Xcode toolchain | Direct build only |
| Markdown, AsciiDoc | `tas-doc` | In-process | Yes |
| Any other | User-configured LSP | Any path | Direct build only |

- **In-process first, when the engine is a Rust library.** No process spawn, no sandbox question, shared memory. rust-analyzer's own design is the model here: a VFS that owns all I/O, one tree per file, salsa queries with early cutoff, an `AnalysisHost` that takes changes and gives immutable `Analysis` snapshots, and cancellation through a revision bump.
- **A bundled helper otherwise.** In the store build every helper is inside the app bundle and is signed with only `com.apple.security.app-sandbox` and `com.apple.security.inherit`. App Review guideline 2.5.2 forbids downloading code that changes features. So the store build ships a fixed set of engines, and the direct build can download more.
- **One LSP client in `tas-intel`**, typed with `lsp-types`. It supports LSP 3.17 (call and type hierarchy, inlay hints, semantic tokens full and delta, pull diagnostics, rename with prepare, code action resolve, workspace symbols) and the 3.18 `inlineCompletion` request.

### T3 SCIP import: precise references with no running engine

- SCIP is a Protobuf index format. Indexers exist for TypeScript, Python, Java and Kotlin, C and C++ (scip-clang), and Rust (`rust-analyzer scip`). The Rust `scip` crate reads it.
- Use: a team runs the indexer in CI and stores `index.scip` in the repo or in the vault's object storage. TasNote imports it into the T1 database, keyed by the SCIP symbol string. Find Usages is then precise across modules, even on a laptop where no engine runs.
- We do not use stack-graphs (GitHub archived it on 2025-09-09) or Glean and Kythe (they need server infrastructure).

### T4 AI, optional and off by default

- Ranking of completion items, and inline completion (LSP 3.18 `inlineCompletion`).
- Local: a small bundled model, like JetBrains' local full-line completion (about 100M parameters, not verified). Or a user-configured endpoint (Ollama or an OpenAI-compatible server), as Zed does.
- AI never replaces T0 to T3 results. It only ranks them or adds suggestions with the `ai` badge.

## 4. The feature broker

The broker is the TasNote form of IntelliJ's "smart" layer, with the controller pattern that RSCode uses.

```mermaid
sequenceDiagram
    participant UI as tas-ui
    participant B as Broker (tas-intel)
    participant T1 as T1 index
    participant T2 as T2 engine
    UI->>B: request GoToDefinition { file, pos, version 12 }
    B->>B: cancel older request of this feature
    par fast path
        B->>T1: resolve name at pos
        T1-->>B: 2 candidates, confidence 0.6, badge index
    and precise path
        B->>T2: textDocument/definition
    end
    B-->>UI: show candidates now (under 20 ms)
    T2-->>B: 1 location, badge engine
    B->>B: version still 12? yes
    B-->>UI: replace with the precise answer
    Note over B: A new edit makes version 13. Late answers for 12 are moved through the edits or dropped.
```

Patterns to copy from RSCode (pure Rust, no GPUI):

- `language_feature_debounce.rs::FeatureDebounce<MIN, MAX>`: an adaptive debounce from the average of the last 6 answer times per key (semantic tokens 300–2000 ms, viewport 100–500 ms, inlay hints 25–625 ms).
- One `Option<Task>` per feature. Drop the task to cancel it. Apply a result only after a version check.
- `semantic_tokens/model_tokens.rs`: sparse tokens that are moved through the edits made while the request ran.
- Caches keyed by (file, version, providers): outline LRU 15, inlay hints 50. A shared task, so that the outline view, sticky scroll and "go to symbol" share one request.
- Native baselines that need no engine: word-based completion, snippets, indent folding, brackets, a marker service with decorations that follow edits.

## 5. Inspections, quick-fixes, refactorings

These are the parts where JetBrains is far ahead of LSP-only editors. TasNote builds them once, for all languages.

```mermaid
flowchart LR
    subgraph SRC["Problem sources"]
        Q["Query rules: tree-sitter queries plus a small Rust check, per language"]
        D["Engine diagnostics: LSP pull diagnostics"]
        X["Cross-file rules from T1: unused public symbol, dead link, doc out of date"]
    end
    SRC --> P["Problem: range, severity, message, fixes"]
    P --> F["Fix = EditCommand: a pure function that returns a WorkspaceEdit"]
    F --> PV["Preview: diff in the UI"]
    PV --> AP["Apply as one undo step, across files"]
```

- **Inspections** run in the background per file while you type (as `LocalInspectionTool` does) and per project for cross-file rules (as `globalInspection` does). Rules are data: a tree-sitter query plus an optional Rust predicate. Users can turn each rule on or off and set its severity in the settings file.
- **Fixes are `EditCommand`s**: pure functions from a snapshot to a `WorkspaceEdit`. This is IntelliJ's `ModCommand` idea. Every fix can show a preview. The same command is an intention (Alt+Enter) when no problem exists.
- **Refactorings**:
  - Rename: T2 `prepareRename` and `rename` when an engine exists. Otherwise: candidate files from the word index, resolve each reference with T1, show every change with its confidence, and let the user remove the low-confidence ones in the preview.
  - Extract variable, extract function, inline, change signature, move: from the engine's code actions first. Later, TasNote's own tree-sitter versions for languages that have no engine.
  - Conflict checks before the edit: a name clash in scope (from `locals.scm` and T1), and files that are read-only or outside the vault.

## 6. What JetBrains cannot do: notes and code in one graph

TasNote is a notebook and an IDE. This is the feature that makes our code intelligence different, not only a copy.

```mermaid
flowchart LR
    NOTE["design.md"] -- "[[sym:tas_sync::encrypt]]" --> SYM["fn encrypt"]
    SYM -- "called by" --> CALLER["fn upload"]
    ADR["adr-007.adoc"] -- "mentions" --> SYM
    SYM -. "backlinks panel in IDE mode" .-> NOTE
    SYM -. "changed after the note" .-> STALE["Inspection: doc may be out of date"]
```

- A note can link to a symbol: `[[sym:path::name]]`. The link survives a rename, because Rename updates the notes too, with a preview.
- In IDE mode, a symbol shows its backlinks: the notes, ADRs and tasks that mention it.
- A cross-file inspection reports a note whose linked symbol changed after the note's last edit.
- Semantic search covers notes and code in one query.

## 7. Performance budgets

| Metric | Target |
|---|---|
| T0 answers (outline, local definition, folding) | under 5 ms |
| T1 answers (go to symbol, word index, fuzzy definition) | under 20 ms |
| Completion list visible | under 50 ms, from T0 and T1, before T2 |
| First full index of RSCode-sized project (1,100 files) | under 10 s, background, UI usable from the first frame |
| Incremental reindex after a save | under 50 ms for one file |
| T1 database size | under 2× the source size |
| Memory for T1 with a 1,100-file project | under 150 MiB |

CI runs these on `example/` and on a pinned copy of a large open-source project.

## 8. Crates

```mermaid
flowchart BT
    syntax["tas-syntax: tree-sitter, queries"]
    index["tas-index: notes graph"]
    cidx["tas-intel-index: T1 stubs, refs, word index, embeddings"]
    lsp["tas-intel-lsp: typed LSP client, helper processes"]
    ra["tas-intel-ra: rust-analyzer in-process, feature rust"]
    scip["tas-intel-scip: SCIP import"]
    broker["tas-intel: broker, inspections, edit commands"]
    ws["tas-workspace"]
    cidx --> syntax
    lsp --> syntax
    ra --> syntax
    scip --> cidx
    broker --> cidx
    broker --> lsp
    broker --> ra
    broker --> scip
    broker --> index
    ws --> broker
```

- Each provider crate is optional behind a Cargo feature. The store build turns off the user-configured LSP path.
- `tas-intel-ra` is the largest dependency (rust-analyzer compiles slowly). It is a separate crate, so a change to it does not rebuild the rest.
- We start without salsa. T1 uses per-file content hashes and revisions as cache keys. We add salsa (pinned, because it is experimental) only when derived queries depend on each other across files.

## 9. Roadmap

This fits into Phase 4 ("IDE mode") of `gpui-editor-plan.md`, and moves part of it earlier.

```mermaid
gantt
    title Code intelligence roadmap
    dateFormat YYYY-MM-DD
    axisFormat %b
    section T0 Syntax
    Queries, outline, local definition, folding     :c0, 2027-02-01, 14d
    section T1 Index
    Stubs, refs, resolver cascade, SQLite FTS5       :c1, after c0, 21d
    Word index, find usages, go to symbol            :c2, after c1, 10d
    Semantic search with static embeddings           :c3, after c2, 10d
    section Broker
    Provider trait, debounce, cancel, rank, badges   :c4, after c0, 14d
    section T2 Engines
    LSP client, ty and tsgo helpers                  :c5, after c4, 21d
    rust-analyzer in-process                         :c6, after c5, 21d
    App Store helper signing test                    :c7, after c5, 5d
    section Edits
    Inspections, EditCommand, preview                :c8, after c2, 21d
    Rename everywhere, notes included                :c9, after c8, 14d
    section Later
    SCIP import                                      :c10, after c9, 10d
    AI ranking and inline completion                 :c11, after c10, 14d
```

First proof (2 weeks after T0): open RSCode in TasNote, run "go to symbol" and "find usages" on `TreeSitterTree` from T1 only, and compare the results and the time with `codegraph explore` on the same project.

## 10. Not verified yet

| Claim | Why it matters | How we check |
|---|---|---|
| `com.apple.security.allow-jit` is allowed in a Mac App Store app | We avoid JIT anyway. It only matters for wasm plugins. | Ask App Review, or keep Pulley (interpreter). |
| A bundled LSP helper with `inherit` passes App Review | All of T2 in the store build depends on it | Phase 0 test: sign a helper and submit a TestFlight build for macOS. |
| `ra_ap_ide` works as a stable in-process library | The in-process Rust path | Spike: open RSCode with `ra_ap_ide` and measure memory and time. |
| `model2vec-rs` gives the same vectors as the Python model2vec | Semantic search in Rust | Compare vectors on 100 chunks. |
| tsgo is stable and of acceptable size to bundle | TypeScript in the store build | Measure the binary size, run its test suite. |
| The license of IntelliJ Community (now "JetBrains Open-Source Build Terms" v1.3, from June 2026) | We take no code from it. Only ideas. | Read the full terms before any reuse. |
| JetBrains local full-line model size (about 100M parameters) | Only a reference point for T4 | Not needed for the plan. |
