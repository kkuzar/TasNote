# TasNote — Product Design Proposal

**"Your second brain, version-controlled like your code, readable by your AI tools."**

TasNote (Tas = stone in Kazakh) is a local-first, cross-platform notebook application for developers that treats documents, diagrams, and tasks as one thing. It natively supports Markdown, AsciiDoc, and Mermaid as first-class citizens — not plugins, not afterthoughts — with a block-based editor, CRDT-powered sync, and a WASM plugin system.

---

## 1. Problem Statement

Developers today use fragmented tools: Obsidian for notes, a separate tool for Mermaid diagrams, Jira/Trello for tasks, and none of them talk to each other. Notably:

- Obsidian lacks quality AsciiDoc and Mermaid support
- Notion is cloud-first and locks data in proprietary storage
- Neither Obsidian nor Notion treats tasks and documents as the same thing
- Neither is designed for AI agent interoperability

TasNote closes these gaps by combining a local-first file philosophy (like Obsidian) with a rich block-based editing experience (like Notion), native support for developer-centric markup formats, and deep AI-agent compatibility through plain-file architecture.

---

## 2. Target Audience

Solo developers and small development teams (2–5 people) who:

- Work primarily on macOS and within the Apple ecosystem
- Write technical documentation, architecture design docs, and project notes
- Want task/project management without the overhead of Jira/Trello
- Value data ownership, local-first storage, and version history
- Use AI coding agents (Cursor, Claude Code) in their workflow

---

## 3. Core Architecture

### 3.1 Rust Core — The Product

All logic, parsing, data model, sync, and plugin hosting lives in Rust. The platform-specific layers (Swift for macOS/iOS, JavaScript for web) are thin rendering shells.

```
┌─────────────────────────────────────────────┐
│              Rust Core                      │
│                                             │
│  ┌──────────┐ ┌──────────┐ ┌────────────┐  │
│  │ Markdown  │ │ AsciiDoc │ │  Mermaid   │  │
│  │ Parser    │ │ Parser   │ │  (storage  │  │
│  │ (comrak)  │ │(asciidork)│ │  only)    │  │
│  └────┬──────┘ └────┬─────┘ └─────┬──────┘  │
│       └──────────────┼────────────┘          │
│              ┌───────▼────────┐              │
│              │ Unified Block  │              │
│              │ Model (Loro)   │              │
│              └───────┬────────┘              │
│       ┌──────────────┼────────────┐          │
│  ┌────▼────┐  ┌──────▼─────┐ ┌───▼──────┐   │
│  │  Task/  │  │  Plugin    │ │  Sync    │   │
│  │  Kanban │  │  Runtime   │ │  Engine  │   │
│  │  Engine │  │ (wasmtime) │ │          │   │
│  └─────────┘  └────────────┘ └──────────┘   │
│                                             │
│  Single API surface: create/edit/query      │
│  blocks, parse/serialize files, sync,       │
│  plugin management                          │
└──────────┬───────────────────┬──────────────┘
           │                   │
     ┌─────▼──────┐     ┌─────▼──────┐
     │  WASM      │     │  FFI       │
     │  (web app) │     │  (UniFFI → │
     │            │     │   Swift)   │
     └─────┬──────┘     └─────┬──────┘
     ┌─────▼──────┐     ┌─────▼──────┐
     │ Thin JS UI │     │ Thin Swift │
     │ (Tiptap/   │     │ UI (SwiftUI│
     │  ProseMirror│    │  +WKWebView│
     │  +React Flow│    │  for editor│
     └────────────┘     └────────────┘
```

### 3.2 Platform Strategy

Two apps provide full platform coverage:

- **macOS + iOS native app** (Swift shell + WKWebView editor + Rust core via UniFFI)
- **Web app** (same Tiptap editor + Rust core compiled to WASM)

The macOS app uses WKWebView for the editor surface (same approach as Notion), giving a native window chrome with a shared web-based editor. This means the editor is built once and shared across all platforms.

### 3.3 Rust ↔ Swift FFI (UniFFI)

Mozilla's UniFFI generates Swift bindings from Rust automatically. The Rust core compiles to a static library; UniFFI generates a Swift package that SwiftUI calls like native Swift functions. Structured data (enums, records, vectors) crosses the FFI boundary cleanly.

**Minimum proof of concept requirements:**

1. A Rust library crate with `uniffi` and `comrak` dependencies
2. Two exported functions: `parse_markdown(String) → Vec<Block>` and `blocks_to_markdown(Vec<Block>) → String`
3. UniFFI proc macros or UDL file defining the interface
4. `cargo build --release` targeting `aarch64-apple-darwin`
5. `uniffi-bindgen` generating the Swift package and `.a` static library
6. An Xcode SwiftUI project importing the generated Swift package
7. A minimal SwiftUI view: TextEditor for input → calls Rust on change → displays parsed blocks in a List

This proves: Rust compiles for Apple targets, UniFFI generates correct bindings, structured data round-trips across FFI, and SwiftUI can call Rust synchronously without perceptible latency.

The same Rust library compiled with `wasm-pack` and called from a simple HTML page proves the WASM path simultaneously.

### 3.4 Reference: UniFFI

- UniFFI repository: https://github.com/mozilla/uniffi-rs
- `swift-bridge` alternative: https://github.com/nicklockwood/SwiftFormat (alternative to UniFFI for Swift-Rust bridging)

---

## 4. Document Model

### 4.1 Block-Based Architecture

Documents are trees of typed blocks. Each block is an independently addressable, movable, editable unit with its own type, rendering behavior, metadata, and interactions.

```
Loro Document (source of truth)
├── Block: heading      { content: "Architecture", level: 2 }
├── Block: paragraph    { content: "The system uses..." }
├── Block: mermaid      { source: "graph TD; A-->B-->C", theme: "forest" }
├── Block: code         { content: "fn main()...", lang: "rust" }
├── Block: asciidoc     { content: "|===\n| Col1 | Col2..." }
├── Block: task         { status: "in-progress", priority: "high" }
```

### 4.2 Markup-Agnostic Design

A block doesn't know it's "Markdown" or "AsciiDoc" — it has a type, content, and a renderer. Each file has a format (`.md` or `.adoc`), and parsers/serializers are swappable. The Loro CRDT document is the source of truth; files on disk are export/serialization formats.

### 4.3 File Format Conventions

Mermaid blocks are embedded as fenced code blocks in Markdown:

    ```mermaid
    graph TD
        A-->B-->C
    ```

In AsciiDoc, as custom delimited blocks:

    [mermaid]
    ----
    graph TD
        A-->B-->C
    ----

Task metadata uses YAML frontmatter in Markdown, and document attributes in AsciiDoc.

---

## 5. CRDT Sync Engine

### 5.1 Loro — The Chosen CRDT

Loro is a high-performance CRDT library written in Rust with bindings for JavaScript (via WASM) and Swift. It provides:

- Text, Map, List, Tree, MovableList, and Counter data types
- Full version history and time-travel (checkout to any point)
- Undo/redo via UndoManager
- Official ProseMirror/Tiptap binding (`loro-prosemirror`)

The Loro document is the authoritative representation. Edits happen on the Loro document; file serialization is derived.

**References:**

- Loro website: https://loro.dev/
- Loro GitHub: https://github.com/loro-dev/loro
- Loro crate: https://crates.io/crates/loro
- Loro Rust docs: https://docs.rs/loro/
- Loro ProseMirror binding: https://github.com/loro-dev/loro-prosemirror
- Loro text/rich text tutorial: https://loro.dev/docs/tutorial/text

### 5.2 Sync Protocol

The sync flow is transport-agnostic:

1. Edit locally (Loro CRDT operations)
2. Export incremental update (bytes)
3. Send bytes to sync backend (iCloud / S3 / R2 / Google Drive)
4. Other device imports bytes
5. Automatic conflict-free merge

No merge conflicts. No conflict resolution UI. No sync server required.

### 5.3 Sync Backends

Users choose their own backend:

| Backend | Platform | Auth Model | Config Required |
|---------|----------|------------|-----------------|
| iCloud (CloudKit) | Apple only | Zero — already signed in | None |
| Self-hosted relay | All | Bearer token | Deploy backend, paste URL |
| Google Drive | All (OAuth) | OAuth in browser | Sign in with Google |
| S3 / R2 | Native app only | Keys in OS keychain | Bucket + credentials |

**iCloud (CloudKit)** is the default, blessed, zero-config option for Apple users. The user's data lives in their private CloudKit container on their own iCloud quota. TasNote never sees the data. No server infrastructure required.

### 5.4 Self-Hosted Sync Backend

An open-source, single-click-deployable backend (Cloudflare Worker + R2) that acts as a dumb sync relay. Three operations: PUT updates, GET updates, authenticate with a token.

Cloudflare's "Deploy to Cloudflare" button enables one-click deployment: it clones the repo, auto-provisions Worker + R2 bucket, and sets up CI/CD.

Distribution channels for the sync backend:

- **Cloudflare**: Deploy to Cloudflare button (primary, free tier sufficient)
- **AWS**: Terraform module / CloudFormation template (Lambda + S3)
- **Docker**: Single container for NAS/homelab self-hosting
- **Marketplace**: Cloudflare and/or AWS marketplace listings

**References:**

- Deploy to Cloudflare button: https://developers.cloudflare.com/changelog/post/2025-04-08-deploy-to-cloudflare-button/
- Cloudflare Workers templates: https://github.com/cloudflare/templates
- Cloudflare Workers OAuth provider: https://github.com/cloudflare/workers-oauth-provider
- Cloudflare Workers: https://workers.cloudflare.com/

### 5.5 API Key Storage

API keys (S3/R2 credentials) are stored exclusively on the user's device in the OS keychain (macOS Keychain / iOS Keychain). Keys never transit TasNote's servers. For the web app, OAuth flows (Google Drive, GitHub) are used; S3/R2 is native-app only due to browser CORS and credential storage limitations.

### 5.6 Backend Migration

Migration between sync backends is trivial because the local copy is always the source of truth. "Migration" is: disconnect old backend → connect new backend → new backend syncs local files up. No format conversion, no data transformation.

---

## 6. Editor

### 6.1 Tiptap / ProseMirror

Tiptap is a rich text editor framework built on ProseMirror that provides a clean API, ready-made extensions, and framework bindings. Notion, GitBook, Outline, and many other block-based editors are built on ProseMirror/Tiptap.

The `loro-prosemirror` package provides the bridge: Tiptap/ProseMirror becomes the view layer, Loro is the model. Document state synchronization, cursor awareness, and undo/redo are handled by the binding.

**References:**

- Tiptap: https://tiptap.dev/docs/editor/core-concepts/prosemirror
- Tiptap GitHub: https://github.com/ueberdosis/tiptap
- ProseMirror: https://prosemirror.net/
- Liveblocks editor comparison (2025): https://liveblocks.io/blog/which-rich-text-editor-framework-should-you-choose-in-2025

### 6.2 Custom Tiptap Node Types

| Node Type | Source | Behavior |
|-----------|--------|----------|
| Paragraph, Heading, List, Quote | Tiptap StarterKit | Out of the box |
| Code block + syntax highlighting | Tiptap CodeBlockLowlight | Extension exists |
| Task item | Tiptap TaskList + TaskItem | Extended with status property |
| Mermaid block | Custom | Stores source text, renders SVG via mermaid.js, toggle edit/preview |
| AsciiDoc block | Custom | Stores adoc source, renders HTML via asciidork-wasm, toggle edit/preview |
| Task card block | Custom | Reads frontmatter, renders as card with status badge |
| Kanban view | Custom | Queries all TaskCardBlocks, groups by status, drag-and-drop |

### 6.3 Mermaid Visual Editor

The Mermaid block has three modes:

1. **Source mode** — raw Mermaid text editor (CodeMirror)
2. **Visual mode** — drag-and-drop canvas (React Flow)
3. **Preview mode** — rendered SVG (mermaid.js)

The visual editor uses React Flow for the canvas. A bidirectional serializer converts between React Flow graph state and Mermaid source text. Mermaid theming uses built-in themes (default, dark, forest, neutral, base) stored as block metadata.

**References:**

- React Flow: https://reactflow.dev/
- mermaid-visual-editor (open source, React Flow + Mermaid): https://github.com/saketkattu/mermaid-visual-editor
- Mermalaid (macOS native Mermaid editor): https://github.com/highvoltag3/mermalaid
- oxdraw (Rust CLI + visual Mermaid editor): https://github.com/RohanAdwankar/oxdraw
- Mermaid.js: https://mermaid.js.org/
- Mermaid GitHub: https://github.com/mermaid-js/mermaid
- Mermaid Live Editor: https://mermaid.live/

---

## 7. Markup Parsers

### 7.1 Markdown — comrak

Comrak is a Rust CommonMark + GFM parser. It produces an AST that maps to the unified block model. CommonMark is the de facto standard, adopted by GitHub, GitLab, Reddit, Stack Exchange, and others.

**Specifications:**

- CommonMark spec (v0.31.2, 2024-01-28): https://spec.commonmark.org/
- CommonMark spec repository + conformance tests: https://github.com/commonmark/commonmark-spec
- RFC 7764 — Guidance on Markdown: https://datatracker.ietf.org/doc/rfc7764/
- GitHub Flavored Markdown spec: https://github.github.com/gfm/

**Conformance:** The CommonMark spec contains 500+ embedded examples serving as conformance tests. Tests can be extracted as JSON and run against any Markdown program. TasNote will run these in CI.

**Parser:** comrak — https://github.com/kivikakk/comrak

### 7.2 AsciiDoc — asciidork

AsciiDoc is being standardized under the Eclipse Foundation. The specification describes syntax, grammar, Abstract Semantic Graph (ASG), and APIs. A Technology Compatibility Kit (TCK) verifies parser conformance. Until the spec is ratified, AsciiDoc is defined by the Asciidoctor implementation.

**Specifications:**

- AsciiDoc Language project at Eclipse: https://projects.eclipse.org/proposals/asciidoc-language
- AsciiDoc Language spec + TCK repository: https://gitlab.eclipse.org/eclipse/asciidoc-lang/asciidoc-lang
- AsciiDoc TCK: https://gitlab.eclipse.org/eclipse/asciidoc-lang/asciidoc-tck
- AsciiDoc Working Group: https://asciidoc-wg.eclipse.org/
- Asciidoctor documentation (current language reference): https://docs.asciidoctor.org/asciidoc/latest/
- AsciiDoc official website: https://asciidoc.org/
- AsciiDoc on Wikipedia: https://en.wikipedia.org/wiki/AsciiDoc

**Rust parsers (evaluated):**

| Parser | Status | Notes |
|--------|--------|-------|
| asciidork | Most complete, compiles to WASM | Recommended for TasNote |
| asciidocr | Parses most common features, JSON AST output | Alternative |
| asciidoc-parser | Infancy (July 2025), not ready | Watch |

- asciidork: https://github.com/jaredh159/asciidork
- asciidocr: https://github.com/delfanbaum/asciidocr / https://lib.rs/crates/asciidocr
- asciidoc-parser: https://github.com/scouten/asciidoc-parser

### 7.3 Mermaid — No Formal Spec

Mermaid has no RFC, no ISO standard, no formal grammar, no external TCK. The mermaid.js JavaScript library IS the specification. Each diagram type has syntax documented on the Mermaid website, but there is no formal grammar document.

**Consequence for TasNote:** Mermaid source text is stored as an opaque string in the Rust core. Rendering is delegated to mermaid.js on the frontend. TasNote does not parse Mermaid in Rust.

**References:**

- Mermaid syntax reference: https://mermaid.js.org/intro/syntax-reference.html
- Mermaid diagram examples: https://mermaid.js.org/syntax/examples.html
- mermaid-ast (TypeScript, vendors JISON parsers, round-trip tests): https://jsr.io/@emily/mermaid-ast
- mermaid-check (Go parser/validator, 21+ diagram types, test fixtures): https://pkg.go.dev/github.com/tetrafolium/mermaid-check

### 7.4 Conformance Testing Summary

| Format | Test Suite | Status | TasNote CI |
|--------|-----------|--------|------------|
| Markdown | CommonMark spec (500+ tests) | Mature | ✅ Run in CI |
| AsciiDoc | Eclipse TCK (v0.1.0) | Early but real | ✅ Run in CI |
| Mermaid | None (mermaid.js internal tests only) | No external suite | Build own fixtures |

---

## 8. Task / Kanban System

### 8.1 Tasks as Documents

A "ticket" is a Markdown or AsciiDoc document with structured frontmatter/attributes. No separate database, no separate system.

**Markdown example:**

```yaml
---
type: task
status: in-progress
priority: high
tags: [backend, api]
assignee: me
due: 2026-05-01
---

# Implement sync protocol

Design the CRDT sync endpoint...

## Acceptance criteria
- [ ] PUT endpoint accepts binary updates
- [ ] GET returns updates since version vector
```

**AsciiDoc example:**

```asciidoc
= Implement sync protocol
:type: task
:status: in-progress
:priority: high
:assignee: me

Design the CRDT sync endpoint...
```

### 8.2 Kanban Board as a View

The Kanban board is a query across all documents with `type: task` frontmatter, grouped by `status`. The Rust core maintains a `TaskIndex` that scans documents and supports filtering, grouping, and status updates. Drag-and-drop between columns updates the `status` field in the document's frontmatter.

Tasks sync via the same Loro/iCloud path as all other documents. AI agents can create and modify tasks as plain text files.

---

## 9. Plugin System

### 9.1 WASM Plugins

Plugins are WASM modules loaded by the Rust core via `wasmtime` (or `wasmer`). They run in a sandbox with no filesystem, network, or system access unless explicitly granted through host function imports.

Benefits: language-agnostic (Rust, Go, TypeScript, C — anything targeting WASM), sandboxed by default, cross-platform (same `.wasm` runs everywhere), consistent with TasNote's WASM toolchain.

### 9.2 Host API (Versioned, Explicitly Unstable)

A small initial contract (~10-15 host functions), explicitly versioned with a simple integer (`api_version: 1`). Breaking changes bump the version. Plugins declare their target version; the runtime refuses mismatched plugins.

Host functions cover:

- Document access: get, update, query by frontmatter
- UI registration: custom block types, commands, panels
- Plugin-local storage: key-value store

### 9.3 Plugin Manifest

```toml
name = "daily-notes"
version = "0.1.0"
api_version = 1
description = "Auto-creates dated journal entries"
author = "community-member"
```

### 9.4 Example Plugins

- Advanced Mermaid editing features
- Daily notes / journal automation
- Pomodoro timer tied to task status
- Export to Hugo / Astro / Jekyll
- AI integration (Claude API for document generation)
- Custom Kanban views (swimlanes, WIP limits)
- Additional markup format support

---

## 10. macOS App Store & Sandbox

### 10.1 Sandbox Constraints

App Sandbox is mandatory for Mac App Store distribution. Key implications:

- **File access**: User must explicitly grant folder access via NSOpenPanel; security-scoped bookmarks remember permission across launches
- **CloudKit**: Fully sandbox-compatible (Apple's own framework)
- **Network**: Allowed with entitlement (needed for S3/R2/OAuth)
- **Keychain**: Can read/write own keychain items (sufficient for credential storage)
- **No SSH**: Cannot access `~/.ssh`; git over SSH not possible in sandbox

### 10.2 Distribution Strategy

Offer both channels:

| Channel | Sandbox | Payments | Updates | Use Case |
|---------|---------|----------|---------|----------|
| App Store | Yes | Apple handles | Automatic | Default for most users |
| Direct download (notarized) | No | Paddle/Gumroad | Sparkle | Power users wanting full filesystem access |

---

## 11. Business Model

### 11.1 Pricing

- **macOS + iOS app**: $15–20 one-time purchase via App Store (universal purchase)
- **Web app**: Free, fully functional, local browser storage (OPFS), OAuth-based sync only (Google Drive, GitHub)
- **Sync**: Free — user provides their own backend (iCloud is zero-config; self-hosted relay is one-click deploy)

### 11.2 Future Revenue Option

Optional managed sync service ($2/month) for users who don't want to self-host. Built on the same open-source backend, deployed on TasNote's Cloudflare account. Only build when demand is validated.

### 11.3 Infrastructure Costs at Launch

Effectively zero:

- Cloudflare Pages (web app hosting): free
- Cloudflare Workers (license validation API): free tier
- No sync infrastructure (user-provided)
- No user accounts for the basic product

### 11.4 Differentiation

TasNote is NOT "Notion + Obsidian + Jira." The position is:

**"The developer's local-first notebook that treats docs, diagrams, and tasks as one thing."**

- A design doc IS your task board IS your architecture diagram, all in one Markdown file, in a git repo or iCloud
- AI agents can read, edit, and create TasNote documents like code — no API integration needed
- Your keys never leave your device; your data never touches our servers
- CommonMark conformant, AsciiDoc TCK certified, Mermaid first-class

---

## 12. Cloud Platform

### 12.1 Cloudflare (Primary)

| Service | Use Case | Cost |
|---------|----------|------|
| Pages | Web app hosting | Free |
| Workers | License validation API, sync relay | Free tier |
| R2 | Storage for managed sync (if offered) | No egress fees |
| Access / Zero Trust | Auth (if needed) | Free tier for small scale |
| D1 | Lightweight database (if needed) | Free tier |

### 12.2 Cloudflare Auth

Cloudflare Access supports SSO with identity providers, email-based one-time PINs, and policy-based access control. The Workers OAuth Provider library handles OAuth 2.1 with PKCE. Both are available if/when user accounts become necessary.

**References:**

- Cloudflare Workers Auth: https://developers.cloudflare.com/agents/model-context-protocol/authorization/
- Workers OAuth provider library: https://github.com/cloudflare/workers-oauth-provider
- Cloudflare R2: https://developers.cloudflare.com/r2/

---

## 13. Reference Projects

| Project | Relevance | URL |
|---------|-----------|-----|
| Zed editor | Rust-first editor, CRDT collaboration | https://zed.dev/ |
| Lapce | Rust-first editor, WASM plugin system | https://lapce.dev/ |
| AppFlowy | Open-source Notion alternative, Rust core | https://appflowy.io/ |
| Obsidian | Local-first vault philosophy, plugin ecosystem | https://obsidian.md/ |
| Automerge | Alternative Rust CRDT with ProseMirror binding | https://automerge.org/ |

---

## 14. CRDT Libraries Evaluated

| Library | Language | Maturity | Notes |
|---------|----------|----------|-------|
| **Loro** (chosen) | Rust (+ JS/WASM, Swift) | Active development, growing adoption | Best fit: Rust-native, has ProseMirror binding |
| Automerge 2.0 | Rust (+ JS/WASM, Swift, Python, C) | Production-ready | Mature alternative, heavier |
| Yjs | JavaScript | Battle-tested, huge ecosystem | JS-native, not ideal for Rust core |

**References:**

- Loro: https://loro.dev/ / https://github.com/loro-dev/loro
- Automerge: https://automerge.org/ / https://automerge.github.io/
- Yjs: https://github.com/yjs/yjs
- CRDT implementations list: https://crdt.tech/implementations
- CRDT Wikipedia: https://en.wikipedia.org/wiki/Conflict-free_replicated_data_type
- Best CRDT libraries comparison (2025): https://velt.dev/blog/best-crdt-libraries-real-time-data-sync

---

## 15. Build Order (MVP)

| Phase | Duration | Deliverable |
|-------|----------|-------------|
| 1. Rust FFI + SwiftUI proof of concept | 1 week | Rust parses Markdown, SwiftUI displays blocks; same Rust via WASM in browser |
| 2. Markdown editor with Tiptap + Loro | 2–3 weeks | Basic editing, saving to `.md` files, Loro integration |
| 3. Mermaid blocks | 1 week | Custom Tiptap node, live preview, edit/preview toggle |
| 4. Task frontmatter + Kanban view | 2–3 weeks | Task indexing, board view, drag-and-drop status changes |
| 5. AsciiDoc blocks via asciidork | 2–3 weeks | Custom node, WASM rendering, `.adoc` file support |
| 6. iCloud sync (CloudKit) | 2 weeks | CloudKit integration in Swift layer |
| 7. Plugin runtime (WASM) | 2–3 weeks | wasmtime integration, host API, manifest loading |
| 8. Mermaid visual editor | 2–3 weeks | React Flow integration, bidirectional serializer (flowcharts first) |

**Total estimated MVP: ~4 months solo**

---

## 16. Appendix: Key Rust Crates

| Crate | Purpose |
|-------|---------|
| `loro` | CRDT document model and sync |
| `comrak` | CommonMark / GFM Markdown parser |
| `asciidork-parser` | AsciiDoc parser (track Eclipse spec) |
| `uniffi` | Rust ↔ Swift FFI binding generation |
| `wasm-pack` / `wasm-bindgen` | Rust → WASM compilation |
| `wasmtime` | WASM plugin runtime |
| `reqwest` | HTTP client for sync (native) |
| `serde` / `serde_json` / `serde_yaml` | Serialization (frontmatter, config) |

---

## 17. Appendix: Conformance Test Suites

| Suite | Repository | Format |
|-------|-----------|--------|
| CommonMark spec tests | https://github.com/commonmark/commonmark-spec | JSON (input/output pairs) |
| GFM spec tests | https://github.github.com/gfm/ | Same format as CommonMark |
| AsciiDoc TCK | https://gitlab.eclipse.org/eclipse/asciidoc-lang/asciidoc-tck | Eclipse TCK format |
| ECMAScript test262 (for reference) | https://github.com/tc39/test262 | JS test harness |

---

*Document generated from a product design consultation. All architectural decisions are recommendations subject to prototyping validation, beginning with the Rust FFI + SwiftUI proof of concept described in Section 3.3.*
