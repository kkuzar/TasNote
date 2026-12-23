# Changelog

## 0.1.0 (2026-12-23)

The first version: a local-first notebook and a light code editor for macOS 13 or later on Apple silicon.

### Notebook mode
- Markdown with GitHub Flavored Markdown: tables, task lists, strikethrough, autolinks, footnotes, math, frontmatter, and GitHub alerts (`> [!NOTE]`).
- AsciiDoc: sections, lists, checklists, source blocks, tables, admonitions, header attributes, `xref:` links.
- Wiki links (`[[note]]`, `[[note|alias]]`, `[[note#heading]]`) and symbol links (`[[sym:path::name]]`). Click a missing note to create it.
- Backlinks, tags and tasks panels. Outline of headings.
- Live preview drawn by GPUI. Mermaid diagrams render with mermaid 11.17.2 in a hidden web view, made only on the first diagram, with an SVG cache.

### IDE mode
- Tree-sitter editor with highlight for 18 languages.
- Symbols and references for Rust, Python, JavaScript, TypeScript, TSX, Go and C.
- Command palette: quick open, go to symbol, find usages, go to definition, full-text search. Each result shows its source (`syntax` or `index`) and a confidence.
- Open the file at the cursor line in VS Code, Zed or Xcode.

### Sync
- End-to-end encrypted sync to S3, Cloudflare R2 or a folder. The bucket holds only ciphertext: XChaCha20-Poly1305 objects, an Argon2id-wrapped vault key, content-defined chunks.
- Credentials and the passphrase are kept in the macOS Keychain.
- When two devices change a file, both versions are kept. A deleted file goes to `.tasnote/trash/`.

### Safety
- Quit, close and open folder ask before unsaved edits are lost.
- A save over a file that changed on disk asks first.

### Known limits
- Notes merge by conflict copies, not by CRDT (planned for 0.2).
- Code intelligence is name-based (tier T1); no type inference and no language servers yet.
- Code blocks in the preview have no syntax highlight.
- A quit from the Dock or at logout does not ask about unsaved edits.
- No `include::`, conditionals or attribute references in AsciiDoc.
