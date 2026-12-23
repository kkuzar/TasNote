# TasNote on GPUI: the plan

Status: draft, 2026-12-23. Branch `feature/first-gui-attempt`.

This plan changes the UI decision of `TasNote-Product-Design-Proposal.md`. The proposal used a Swift shell with a Tiptap editor in WKWebView. This plan uses **one Rust process that draws with GPUI**. The other decisions of the proposal stay: local files are the source of truth, Markdown and AsciiDoc and Mermaid are first-class, the user brings the sync backend, Loro is the CRDT, plugins run in WASM. `rscode-findings.md` gives the lessons from RSCode that this plan uses.

## 0. Decisions for v0.1.0 (2026-12-23)

These decisions replace the text below where they differ:

- **GPUI source**: `gpui` 0.3.0 and `gpui-component` 1.1.0 from crates.io, not a git pin of gpui-fast. gpui-component gives the code editor (native tree-sitter grammars), tree, tabs and dialogs.
- **Crates**: `tas-doc`, `tas-syntax`, `tas-index`, `tas-sync`, `tas-workspace`, `tas-app`. The UI lives in `tas-app`. **Only `tas-app` depends on GPUI.** Platform code (Keychain, WKWebView for Mermaid) is in `tas-app` too.
- **Markdown parser**: `markdown` (markdown-rs) instead of comrak. It is CommonMark and GFM compliant, and gpui-component uses it, so the app has one parser. markdown-rs 1.0 panics on some rare inputs; `tas-doc` catches the panic and falls back.
- **AsciiDoc parser**: a small line-based parser in `tas-doc` instead of asciidork (asciidork-parser 0.38 panics in many places). No `include::`, conditionals or attribute references in v0.1.0.
- **Sync merge**: v0.1.0 uses newest-wins plus conflict copies. Loro merge for notes comes in v0.2.
- **Distribution**: Developer ID signed and notarized DMG first. The App Store build (sandbox entitlements, `.pkg`, validation) is a second track that does not block the release. See `docs/release.md`.
- **CI**: only the self-hosted runner `studio` on the Mac Studio. No GitHub-hosted runners.

## 1. What we make

TasNote is one app with two modes:

- **Notebook mode** (what Obsidian does): a vault of `.md` and `.adoc` files, wiki links, backlinks, tags, a graph view, daily notes, a live preview, Mermaid diagrams, tasks and a Kanban view.
- **IDE mode** (light code work): open a code folder, edit with syntax highlight, see the outline, find symbols, see a code graph, search the project, see git status. For heavy work, open the file in another IDE with one command.

Requirements:

| # | Requirement | How we meet it |
|---|---|---|
| R1 | Rust, GPUI | GPUI from gpui-fast, pinned by commit. Only the `tas-ui` and `tas-app` crates depend on it. |
| R2 | Opens very fast | Window first, work later. No web view, no JS, no JIT at start-up. Budgets in CI (section 7). |
| R3 | Tree-sitter and syntax highlight | `tas-syntax`: native grammars, highlight queries, incremental parse on a background thread. |
| R4 | Code intelligence | 3 levels: tree-sitter symbols, a code graph index, an optional LSP client (section 5). |
| R5 | GitHub markdown standard | `comrak` with the GFM options. The CommonMark and GFM spec tests run in CI. |
| R6 | AsciiDoc | `asciidork` parser into the same document model. The AsciiDoc TCK runs in CI. |
| R7 | Mermaid | ` ```mermaid ` fences, as GitHub renders them. The SVG comes from mermaid.js in a hidden web view, and GPUI draws it from a cache (section 4.3). |
| R8 | E2EE sync to the user's own storage | `tas-sync` on Apache OpenDAL: S3, R2, Google Drive, WebDAV, local folder. The client encrypts every object (section 6). |
| R9 | Decoupled architecture | UI, text editing, analysis and graph making are separate crates. They talk through typed commands and events (section 3). |
| R10 | Link to other tools | "Open in VS Code / Zed / RSCode / Xcode" through URL schemes and `NSWorkspace`. |
| R11 | Mac App Store when possible | Two build flavors: `store` (sandboxed) and `direct` (notarized). Section 8. |

## 2. The big picture

```mermaid
flowchart TB
    subgraph UI["UI layer: the only code that knows GPUI"]
        APP["tas-app: binary, windows, menus, keymap"]
        UIC["tas-ui: views, theme, widgets"]
        APP --> UIC
    end

    subgraph CORE["Core layer: plain Rust, no GPUI, testable without a window"]
        WS["tas-workspace: vault or project, open files, commands, events"]
        TEXT["tas-text: rope buffer, edits, undo, cursors"]
        SYN["tas-syntax: tree-sitter parse, highlight, folding, outline"]
        DOC["tas-doc: Markdown, AsciiDoc, Mermaid into one document model"]
        IDX["tas-index: links, backlinks, tags, tasks, full-text search"]
        INTEL["tas-intel: symbols, code graph, LSP client"]
        SYNC["tas-sync: E2EE, CRDT, object storage"]
        PLUG["tas-plugin: WASM plugin host"]
    end

    subgraph PLAT["Platform layer: one file per OS"]
        OS["tas-platform: sandbox bookmarks, keychain, open-in-app, file watcher"]
        STORE["tas-storage: SQLite cache, settings"]
    end

    UIC -- "commands" --> WS
    WS -- "events and snapshots" --> UIC
    WS --> TEXT
    WS --> SYN
    WS --> DOC
    WS --> IDX
    WS --> INTEL
    WS --> SYNC
    WS --> PLUG
    SYN --> TEXT
    DOC --> SYN
    IDX --> DOC
    INTEL --> SYN
    SYNC --> STORE
    IDX --> STORE
    WS --> OS
    SYNC --> OS
```

## 3. Crate layers and rules

All crates are in one Cargo workspace in `src/` (the folder exists today, empty). `platform/` holds the Xcode project, entitlements and packaging. `example/` holds a sample vault and a sample code project for tests and demos.

```text
src/
  Cargo.toml              workspace
  crates/
    tas-app/              binary: main, windows, menus, keymap
    tas-ui/               GPUI views: editor, preview, tree, graph, kanban
    tas-workspace/        the service layer: commands in, events out
    tas-text/             buffer, edits, undo, selections
    tas-syntax/           tree-sitter, highlight queries, grammars
    tas-doc/              comrak, asciidork, mermaid blocks, frontmatter
    tas-index/            link graph, tags, tasks, search
    tas-intel/            symbols, code graph, LSP client
    tas-sync/             crypto, manifest, CRDT, OpenDAL backends
    tas-plugin/           wasmtime host, plugin API v1
    tas-storage/          SQLite cache, settings files
    tas-platform/         per-OS code
platform/macos/           Xcode wrapper, Info.plist, entitlements
example/                  sample vault, sample code project
```

Rules. CI checks each rule.

1. **Only `tas-ui` and `tas-app` depend on `gpui`.** A `cargo tree` check fails the build when another crate pulls it in.
2. **Dependencies point down.** The graph below is the only allowed shape. No crate depends on a crate above it.
3. **The UI does not change state directly.** The UI sends a `Command` to `tas-workspace`. The workspace changes the model and sends an `Event` with an immutable snapshot (`Arc<...>`). The UI draws snapshots. This makes the core testable without GPUI and lets a CLI or a plugin use the same commands.
4. **The GPUI main thread never waits.** Parse, index, sync, LSP and disk I/O run on background executors.
5. **Core crates use `#![forbid(unsafe_code)]`.** Only `tas-platform` and `tas-ui` may have `unsafe`.
6. **Each crate has one job and one public module.** Internal types stay `pub(crate)`.

```mermaid
flowchart BT
    platform["tas-platform"]
    storage["tas-storage"]
    text["tas-text"]
    syntax["tas-syntax"]
    doc["tas-doc"]
    index["tas-index"]
    intel["tas-intel"]
    sync["tas-sync"]
    plugin["tas-plugin"]
    workspace["tas-workspace"]
    ui["tas-ui (gpui)"]
    app["tas-app (gpui)"]

    syntax --> text
    doc --> syntax
    index --> doc
    index --> storage
    intel --> syntax
    intel --> storage
    sync --> storage
    sync --> platform
    plugin --> workspace
    workspace --> index
    workspace --> intel
    workspace --> sync
    workspace --> platform
    ui --> workspace
    app --> ui
    app --> plugin
```

### The command and event contract

```mermaid
sequenceDiagram
    participant V as tas-ui view
    participant W as tas-workspace
    participant T as tas-text
    participant S as tas-syntax (background)
    participant I as tas-index (background)

    V->>W: Command::Edit { buffer, range, text }
    W->>T: apply edit, new version N
    W-->>V: Event::BufferChanged { snapshot N }
    W->>S: queue edit for version N
    W->>I: file dirty, reindex later
    S-->>W: Highlights { version N, ranges }
    W-->>V: Event::HighlightsChanged { version N }
    Note over S: A newer version stops the parse of N. Latest wins.
    I-->>W: Event::LinksChanged
```

## 4. Documents: Markdown, AsciiDoc, Mermaid

### 4.1 One document model

`tas-doc` parses both formats into one block tree. The UI draws the block tree. It does not know the source format.

```mermaid
flowchart LR
    MD[".md file"] -->|comrak, GFM options| AST1["comrak AST"]
    AD[".adoc file"] -->|asciidork| AST2["asciidork AST"]
    AST1 --> MODEL["tas-doc Block tree: heading, paragraph, list, task, table, code, mermaid, callout, math, embed, link"]
    AST2 --> MODEL
    MODEL --> PREVIEW["tas-ui preview, drawn by GPUI"]
    MODEL --> IDX["tas-index: links, tags, tasks"]
    MODEL --> OUTLINE["outline and folding"]
    CODE["code blocks"] -->|tas-syntax| PREVIEW
    MER["mermaid blocks"] -->|SVG cache| PREVIEW
```

Every block keeps its byte range in the source. With this, a click in the preview moves the cursor to the source, and the live preview can show the source of the block under the cursor only.

### 4.2 GitHub markdown

We follow the GitHub Flavored Markdown spec (github.github.com/gfm) and what github.com renders:

- comrak options: `table`, `tasklist`, `strikethrough`, `autolink`, `footnotes`, `tagfilter`, `alerts` (`> [!NOTE]`), `front_matter_delimiter = "---"`, heading ids as GitHub makes them.
- Mermaid in ` ```mermaid ` fences. Math in `$...$` and ` ```math `, as GitHub does.
- Obsidian extras are an opt-in setting, not the default: `[[wiki links]]`, `![[embeds]]`, `#tags`. A vault that turns them off stays 100% GitHub-compatible.
- CI runs the CommonMark spec tests and the GFM spec tests through `tas-doc`. A failed spec example fails the build.

### 4.3 Mermaid

No full Mermaid renderer exists in Rust. mermaid.js is the specification. The plan:

1. `tas-doc` stores the Mermaid source as an opaque string, with its hash.
2. A `MermaidRenderer` service in `tas-platform` owns one hidden web view (WKWebView on macOS), made lazily on the first diagram. Never at start-up.
3. It renders with `htmlLabels: false`, so the SVG has no `foreignObject`. GPUI draws SVG with `resvg`, and `resvg` cannot draw `foreignObject`.
4. The SVG goes to a disk cache keyed by `hash(source + theme + mermaid version)`. On the next open, the diagram comes from the cache, with no web view.
5. A syntax error shows the source with the error line. The editor does not stop.

Later (Phase 6): a visual editor for flowcharts that writes Mermaid source back.

### 4.4 AsciiDoc

`asciidork` gives the AST. We map sections, blocks, admonitions, tables, includes (inside the vault only) and `[mermaid]` blocks to the same block tree. Attributes (`:status: done`) are the AsciiDoc form of frontmatter, so tasks work in both formats.

## 5. Code intelligence

Three levels. Each level works without the next one. The full design, with the JetBrains comparison, is in `code-intelligence-plan.md`.

```mermaid
flowchart TB
    L1["Level 1: tree-sitter, always on, offline. Highlight, folding, outline, brackets, indent, local go-to-definition from tags queries"]
    L2["Level 2: code graph, background index in SQLite. Symbols, references, call edges, file imports, project search, graph view"]
    L3["Level 3: LSP client, optional. Completion, hover, diagnostics, rename. Bundled servers in the store build, any server in the direct build"]
    L1 --> L2 --> L3
    L2 --> GV["Graph view: shared with the notebook link graph"]
```

- **Level 1** uses the tree-sitter `highlights.scm`, `locals.scm`, `tags.scm` and `folds.scm` queries of each grammar. We ship a fixed set of grammars first: Rust, TypeScript, JavaScript, Python, Go, Swift, C, C++, JSON, TOML, YAML, Markdown, Bash.
- **Level 2** is the TasNote version of what codegraph and graphify do for us today: a SQLite graph of symbols and edges, built from the tags queries, updated per file on save. The graph view of IDE mode and the backlink graph of notebook mode use the same graph widget and the same `tas-index` graph API.
- **Level 3** speaks LSP over stdio. In the `store` build only language servers inside the app bundle can run. In the `direct` build the user can set any server path.
- **Search** uses the `ignore` and `grep` crates (the ripgrep libraries) in-process, so no process spawn is necessary.
- **Git** uses `gix` (gitoxide) for status, diff and blame. Read-only in v1.
- **Open in another IDE**: a command sends the file and the line to VS Code, Zed, RSCode, Xcode or JetBrains, through their URL scheme (`vscode://file/...:line`, `zed://file/...`) or `NSWorkspace.open`. These work inside the sandbox.

## 6. Sync: end-to-end encrypted, the user's own storage

### 6.1 Backends

`tas-sync` uses Apache OpenDAL. One `Operator` trait covers S3, Cloudflare R2, Google Cloud Storage, Google Drive, OneDrive, Dropbox, WebDAV, iCloud Drive (as a local folder) and a local folder for tests. A backend is a config entry. Its secrets go to the OS keychain, never to a file.

### 6.2 What is in the bucket

The bucket holds only ciphertext. The server cannot read file names, sizes of single files or content.

```text
<bucket>/<prefix>/
  keys.json                vault key, wrapped by the Argon2id passphrase key
  manifest/<device>.bin    encrypted map of path to file entry (chunks, size, mtime, Lamport version, tombstone)
  objects/<keyed-hash>     encrypted FastCDC chunks, content-addressed
```

- **Keys**: a random 256-bit vault key. A passphrase makes a key with Argon2id. That key wraps the vault key. The app keeps the passphrase in the keychain, so a device asks for it one time.
- **Encryption**: XChaCha20-Poly1305 for each object, random nonce, the object path as associated data.
- **Names**: the plaintext path is inside the encrypted manifest. The object name is a keyed hash of the content.
- **Chunks**: content-defined chunking (FastCDC), so a small edit in a large file uploads one chunk.

### 6.3 How a change moves

```mermaid
sequenceDiagram
    participant FS as Vault on disk
    participant SY as tas-sync
    participant KC as Keychain
    participant OB as Object storage (S3, R2, Drive)
    participant D2 as Other device

    FS->>SY: file watcher: notes/a.md changed
    SY->>SY: Markdown: Loro update. Other file: FastCDC chunks
    SY->>KC: get vault key
    SY->>SY: encrypt each chunk and the manifest entry
    SY->>OB: PUT objects (skip hashes that exist)
    SY->>OB: PUT manifest/deviceA/seq
    D2->>OB: LIST manifest since last seq
    D2->>OB: GET new objects
    D2->>D2: decrypt, merge Loro updates, write files
    Note over D2: Notes merge with no conflict. Other files keep both copies on a conflict.
```

- Notes (`.md`, `.adoc`) merge with Loro, so two devices that edit the same note get one merged result.
- Other files (images, PDFs, code) use last-writer-wins with a conflict copy (`a (conflict deviceB).png`).
- Code projects opened in IDE mode do not sync by default. Git is their sync. A user can include a folder.

## 7. Fast start-up

```mermaid
sequenceDiagram
    participant M as main
    participant G as GPUI window
    participant C as SQLite cache
    participant B as Background tasks

    M->>G: open window with the last layout (target under 150 ms)
    M->>C: read the last open file and the index snapshot
    C-->>G: draw file tree and the active file, plain text
    G->>B: parse the active file only (viewport first)
    B-->>G: highlights for the visible lines
    G->>B: start file watcher, then index changed files only
    B->>B: grammars load on first use, sync starts after 2 s idle
```

Rules:

- No web view, no JS engine, no wasm compile and no network before the first frame.
- Grammars are static and loaded on first use per language.
- The index is a SQLite cache. A start reads it, then indexes only the files whose mtime or hash changed.
- Large files: the rope buffer and viewport-first highlight. A file over a size limit opens without syntax.

Budgets (Phase 0 sets the real numbers on this Mac Studio; CI fails on a regression of more than the margin):

| Metric | Target |
|---|---|
| Cold start to first frame, empty window | under 150 ms |
| Start with a 5,000-note vault to "ready" | under 600 ms |
| Open a 50,000-line file to highlighted viewport | under 100 ms |
| Typing latency in that file, p95 | under 8 ms |
| Idle CPU | under 0.2% of a core |
| Memory with a 5,000-note vault open | under 200 MiB |

## 8. Apple App Store

The App Store needs the App Sandbox. What that means for each feature:

| Feature | Store build | Direct build |
|---|---|---|
| Open a vault or a project | `NSOpenPanel`, then a security-scoped bookmark | Any path |
| Tree-sitter | Native static grammars, no JIT | Same |
| WASM plugins | wasmtime with the Pulley interpreter (no JIT) | Cranelift JIT |
| Mermaid | WKWebView (allowed) | Same |
| Sync | Network client entitlement, keys in the keychain | Same |
| LSP | Only servers inside the bundle | Any server |
| Git over SSH, terminal | Not available | Available |
| Open in another IDE | URL schemes and `NSWorkspace` | Same |

Steps:

1. Phase 0 makes an empty GPUI window, signs it with the sandbox entitlements and runs App Store validation (`xcrun altool --validate-app` or Transporter). This proves early that GPUI on Metal passes review.
2. A Cargo feature `store` turns off the features that the sandbox blocks. The UI hides them. It does not show an error.
3. `platform/macos/` has a thin Xcode project that embeds the Rust binary, so the Xcode archive and upload flow works.
4. iOS and iPadOS are later work. GPUI has no official iOS support today. The core crates do not depend on GPUI, so an iOS shell can reuse them.

## 9. Roadmap

```mermaid
gantt
    title TasNote GPUI roadmap
    dateFormat YYYY-MM-DD
    axisFormat %b
    section Phase 0 Spike
    Workspace, empty GPUI window, CI rules     :p0a, 2027-01-04, 7d
    App Store validation of an empty window    :p0b, after p0a, 5d
    Start-up and typing budgets in CI          :p0c, after p0a, 5d
    section Phase 1 Editor
    tas-text rope, edits, undo, cursors        :p1a, after p0b, 14d
    tas-syntax native grammars, highlight      :p1b, after p0b, 14d
    Editor view, tabs, file tree               :p1c, after p1a, 14d
    section Phase 2 Notebook
    tas-doc comrak GFM, spec tests             :p2a, after p1c, 10d
    Live preview drawn by GPUI                 :p2b, after p2a, 14d
    Mermaid SVG renderer and cache             :p2c, after p2a, 7d
    Links, backlinks, tags, graph view         :p2d, after p2b, 14d
    section Phase 3 AsciiDoc and tasks
    asciidork into the block tree, TCK         :p3a, after p2d, 14d
    Tasks and Kanban view                      :p3b, after p2d, 14d
    section Phase 4 IDE mode
    Outline, symbols, code graph index         :p4a, after p3a, 14d
    Search, gix status, open in other IDE      :p4b, after p3a, 10d
    LSP client                                 :p4c, after p4a, 14d
    section Phase 5 Sync
    Crypto, manifest, OpenDAL S3 and R2        :p5a, after p4b, 21d
    Loro merge for notes, Google Drive         :p5b, after p5a, 14d
    section Phase 6 Polish
    WASM plugins, Mermaid visual editor        :p6a, after p5b, 21d
    App Store submission                       :p6b, after p5b, 10d
```

Each phase ends with a demo on `example/` and green CI. Phase 0 is the first commit of code on this branch.

### Phase 0 tasks, in order

1. Make the Cargo workspace in `src/` with `tas-app`, `tas-ui`, `tas-workspace` and empty core crates.
2. Pin gpui-fast by commit (as RSCode does). Evaluate `gpui-component` (Longbridge, Apache-2.0) for the input, list, tree and dock widgets, so that we do not write them again.
3. Add the CI checks: GPUI only in the two UI crates, the dependency direction, `forbid(unsafe_code)`, `cargo clippy -D warnings`, `cargo test`.
4. Open a window that shows a file tree of `example/` and one file as plain text.
5. Measure cold start and record the budgets.
6. Sign with the sandbox entitlements and validate for the App Store.

## 10. Risks

| Risk | Effect | What we do |
|---|---|---|
| GPUI has no stable API and few docs | Breaks on update | Pin by commit. Update on purpose, one time per phase. Keep GPUI code in 2 crates. |
| GPUI fails App Store review | No store build | Phase 0 tests this first. The direct build is the fallback. |
| Mermaid needs JS | Slow first diagram | Lazy web view, SVG disk cache, `htmlLabels: false`. |
| asciidork is not complete | Some AsciiDoc renders wrong | Run the TCK, report gaps upstream, show source for unknown blocks. |
| E2EE bugs lose data | Very high | Local files stay the source of truth. Sync never deletes a local file without a copy in the trash. Property tests and a fake backend in CI. |
| Scope is large for a small team | Late | Each phase ships something usable. Notebook mode first, IDE mode second. |
