# TasNote

TasNote is a local-first notebook and a light code editor for developers, written in Rust and drawn with GPUI.

- **Notebook mode**: Markdown (GitHub Flavored Markdown) and AsciiDoc notes, wiki links, backlinks, tags, tasks, Mermaid diagrams, a live preview.
- **IDE mode**: open a code folder, edit with tree-sitter highlight, see the outline, go to symbol, find usages, search, and open the file in VS Code, Zed or Xcode.
- **Your own sync**: end-to-end encrypted sync to your own S3 or Cloudflare R2 bucket, or to a folder. The bucket holds only ciphertext.

Status: v0.1.0, macOS 13 or later, Apple silicon.

## Build and run

```bash
cd src
cargo run -p tas-app --release -- /path/to/folder
```

Package a signed DMG: see [docs/release.md](docs/release.md).

## Code map

| Crate | Job |
|---|---|
| `tas-doc` | Markdown and AsciiDoc into one block tree, with links, tags, tasks |
| `tas-syntax` | Tree-sitter symbols and references |
| `tas-index` | SQLite index: backlinks, symbols, usages, search |
| `tas-sync` | End-to-end encrypted sync over OpenDAL |
| `tas-workspace` | The service layer between the UI and the core |
| `tas-app` | The GPUI app; the only crate that depends on GPUI |

## Plans

- [TasNote on GPUI: the plan](docs/plan/gpui-editor-plan.md)
- [JetBrains-level code intelligence](docs/plan/code-intelligence-plan.md)
- [What we learned from RSCode](docs/plan/rscode-findings.md)
- [Product design proposal](TasNote-Product-Design-Proposal.md)
- [Release process](docs/release.md)
