---
tags: [intro, tasnote]
---
# Welcome to TasNote

TasNote is a **notebook** and a *light IDE* in one app. This vault shows the main features.
Open [[Projects]] or today's note [[Daily/2026-12-23|daily note]]. A missing note like [[Ideas]] is created when you click it.

> [!NOTE]
> Notes are plain Markdown files. TasNote never locks them in.

> [!WARNING]
> Sync encrypts everything before upload. Do not lose the passphrase.

## Tasks

- [x] Install TasNote
- [ ] Read the [[Guide]] in AsciiDoc
- [ ] Try **Go to Symbol** (⌘T) on `Calculator` #tasnote

## A diagram

```mermaid
flowchart LR
    A[Write a note] --> B{Has code?}
    B -- yes --> C[Link a symbol]
    B -- no --> D[Add tags]
    C --> E[Find usages]
    D --> E
```

## Code and symbols

The calculator lives in [the Rust crate](code/rust/src/lib.rs). Jump to
[Calculator::add](sym:code/rust/src/lib.rs::Calculator::add) or open [stats](code/python/stats.py).

```rust
let mut calc = Calculator::new();
calc.add(2.0);
```

| Feature | Notebook | IDE |
|---------|----------|-----|
| Wiki links | yes | — |
| Outline | headings | symbols |

Inline math: $e^{i\pi} + 1 = 0$ and ~~old text~~.

---

![logo](assets/logo.svg)
