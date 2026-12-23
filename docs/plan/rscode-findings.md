# What we learned from RSCode

RSCode (`/Volumes/MAC_STUDIO_EXTERNAL/Github/rscode`, Apache-2.0, upstream github.com/rokartur/rscode) is VS Code 1.151.0 with the Electron UI replaced by one native Rust process that draws with GPUI. We examined it with three tools:

- **graphify** (`graphify-out/GRAPH_REPORT.md`): 1,765 files, 41,132 nodes, 279 communities. The large communities are GPUI internals, the workbench views, the editor model, tree-sitter with folding, the terminal and the extension host.
- **codegraph** (`.codegraph/`): we followed the syntax path `treesitter/src/tree.rs::TreeSitterTree` → `treesitter/src/tokens.rs` → `app/src/syntax.rs` → `app/src/workbench/editor_view.rs`.
- **semble**: we found the markdown code (`app/src/markdown.rs`, `app/src/workbench/markdown_document.rs`, on `pulldown-cmark`).

This file records the decisions that RSCode makes, and which of them TasNote copies.

## The RSCode structure

```mermaid
flowchart LR
    subgraph app["crate app: the only GPUI user"]
        WB["Workbench: 1 GPUI entity per window"]
        MODELS["Models: TextModel, FileTree, Resolver. Plain data, no GPUI"]
        WB --> MODELS
    end
    subgraph pure["Crates without GPUI, forbid unsafe_code"]
        TS["treesitter: wasm grammars on wasmtime"]
        TM["textmate: Oniguruma grammars"]
        FILES["files: providers, watcher, globs"]
        SEARCH["search: ripgrep process"]
        CONFIG["config: settings, JSONC"]
        STORAGE["storage: SQLite key-value"]
        DIFF["diff"]
    end
    EXT["exthost: Bun process, VS Code extensions"]
    app --> pure
    app --> EXT
    EXT --> FILES
    SEARCH --> FILES
    FILES --> CONFIG
```

## Decisions that we copy

1. **Only the UI crate depends on GPUI.** RSCode states this as an invariant. All other crates are plain data and I/O. Their tests need no window and run in milliseconds. TasNote uses the same rule (see `gpui-editor-plan.md`, "Crate layers").
2. **The GPUI main thread never waits.** Every wait for the disk, a process or the network is on a background thread or in an async task.
3. **Latest version wins in the parser.** `TreeSitterTree::handle_content_change` only queues an edit. `TreeSitterTree::parse` returns `Ok(None)` when a newer version arrives, so a stale parse stops early. A published `ParsedTree` never changes. Queries always read the text of the same version.
4. **Viewport first.** `force_parse_and_tokenize_content` makes a quick guess for the visible lines, and the accurate tokens come later. This keeps the first paint fast.
5. **Performance is a test, not a hope.** `docs/performance.md` has budgets (window with folder 0.66 s, 16 ms per edit at p95 in a 50,000-line file). CI fails on a regression. TasNote has its own budgets from Phase 0.
6. **Per-OS code in one file per OS** (`power.rs` + `power/macos.rs`), with no trait and no `dyn`. Only one OS is built, so a direct call is sufficient.
7. **Retained-mode GPUI (gpui-fast).** A frame redraws only the views that called `cx.notify()`. This lowers idle CPU.

## Decisions that we do not copy

| RSCode | TasNote | Reason |
|---|---|---|
| 1:1 port of VS Code, with the extension host on Bun | No VS Code extension host | The extension host needs JIT and spawns processes. The Mac App Store sandbox blocks this. It also makes start-up slower. |
| Tree-sitter grammars as wasm, on wasmtime (Cranelift JIT) | Grammars compiled to native code and linked statically | No JIT entitlement, no wasm store per parser (1.4 MB each), faster first parse. |
| TextMate grammars (Oniguruma) next to tree-sitter | Tree-sitter only | One highlight engine is less code. |
| Webviews (WKWebView) for markdown preview | Markdown is drawn by GPUI. A hidden web view is used only to make Mermaid SVG | No web view at start-up. |
| `pulldown-cmark` for markdown | `comrak` | comrak passes the CommonMark and GFM spec tests and has GitHub extensions (alerts, footnotes, task lists). |

## Code that we can reuse

The license is Apache-2.0 (RSCode) plus MIT (VS Code). We can copy a module if we keep the NOTICE text. Good candidates, because they have no GPUI dependency:

- `native/crates/treesitter`: tree, versions, token store. We change the grammar loader from wasm to native.
- `native/crates/diff`: line and character diff.
- `native/crates/files/src/glob.rs`, and the watcher setup on `notify`.
- `native/crates/storage`: the SQLite key-value layer.
- Patterns from `app/src/editor/*`: cursors, multicursor, auto-closing, word operations, folding. We read them as a reference. We do not copy them as a block, because they depend on the VS Code `TextModel`.

We do not take `native/vendor/gpui-fast` patches. We pin gpui-fast by commit, as RSCode does, and do not change the framework for a feature.
