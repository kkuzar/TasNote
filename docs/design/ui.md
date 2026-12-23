# TasNote UI/UX

The source of truth is the design canvas: https://claude.ai/artifact/MQo3Z1DMdYrGVqQydRgi7x
(artboards 1–8). This file copies its terms and rules for use in code. If they differ, the canvas wins.

## Look: "Stone"

| Token | Value | Use |
|---|---|---|
| `ground` | `#161718` | Page background |
| `chrome` | `#121314` | Title strip, Status bar |
| `drawer` | `#131415` | Shelf, Details |
| `raised` | `#1B1C1E` | Command bar, Peek, Prompt strip |
| `line` | `#25272A` | borders |
| `selected` | `#24262A` | selected row, active segment |
| `text` | `#E7E4DD` | main text |
| `muted` | `#A29E95` | secondary text |
| `faint` | `#85817A` | line numbers, hints (≥ 4.5:1 on ground) |
| `accent` | `#E2A84B` | caret, focus, Link chip, hits, unsaved dot |
| `hit` | `#4A3A1C` on `#F3D9A6` | find hits, byte selection |
| `ok` / `error` | `#8FC08A` / `#E89A8E` | Sync/Index dots, errors |

Syntax: keyword `#CDA2D9`, function `#8EC1E8`, type `#E8C27A`, string `#9CCB91`, comment `#8A867E` italic.
Fonts: Inter (UI 12–13 px), JetBrains Mono (Page 13 px / 22 px line). A light theme uses the same roles.

Sizes: Title strip 40 px, Status bar 28 px, Shelf 264 px, Details 288–300 px, Seek bar 14 px (74 px with byte scale in big files), Command bar 680 px wide, 72 px from top.

## Terms

| # | Term | What it is | Do not say |
|---|---|---|---|
| 1 | Window | One app window. It shows one Space. | — |
| 2 | Title strip | Top bar: Space chip, Path, Stack counter, drawer toggles. | toolbar, header |
| 29 | Space chip | Name and kind of what is open: Folder, Vault or File. | workspace, project |
| 3 | Path | Folders and name of the current document. Click a part to open the Shelf there. | breadcrumb bar |
| 4 | Stack | The open documents, newest first. Counter “3 / 7”. ⌘E lists them, ⌃Tab cycles. | tabs |
| 38 | Start page | The Page when the Stack is empty: Open File, Open Folder, New Vault, Recent. | welcome tab |
| 6 | Page | The one text area of the current document. | editor pane, sheet |
| 7 | Gutter | Line numbers (or byte offsets), Edit marks, Git marks, fold marks. | ruler |
| 8 | Seek bar | Right edge. Position by bytes, works before lines are counted. Hit and edit marks. | scrollbar, minimap |
| 11 | Mode chip | Text, Bytes or Live. | view mode |
| 31 | Lock chip | Only when you cannot type: Read-only, Locked (changed on disk), Opened read-only. | — |
| 32 | Encoding chip | “UTF-8 · LF”; “Mixed” in amber; click to reopen or convert. | — |
| 35 | Edit marks | Marks for edits not saved yet. | dirty marks |
| 36 | Git marks | Marks for lines that differ from the last commit. | diff marks |
| 40 | Undo history | The ⌘Z steps. A Replace all is one step. | — |
| 14 | Command bar | ⌘K. One input for files, symbols, text, lines, offsets, tags, commands. | command palette |
| 27 | Jump prefixes | none = files, `@` symbol, `/` text, `:` line, `0x` offset, `#` tag, `>` command. | — |
| 15 | Find strip | ⌘F, top of the Page. Current document only. Regex, case, Replace all with a count first. | find widget |
| 9 | Peek | Block under a line: one definition or ≤ 10 usages + “Show all in References”. One at a time. | popup |
| 5 | Shelf | Left drawer, hidden by default, ⌘1. | sidebar, explorer |
| 25 | Shelf views | Files, Search, Git. In a Vault: Files, Search, Tags. | activity bar |
| 13 | Details | Right drawer, ⌘2. About the caret. | margin, inspector panel |
| 26 | Details views | Outline, References, Backlinks, Inspector, Info. | — |
| 24 | Streaming state | A big file whose lines are still counted: “~” line numbers. | — |
| 30 | Long-line state | A line over 10,000 characters: wrap forced, colours off, rest folds into “+ 2.4 MB”. | — |
| 16 | Byte view | The Page in Bytes: Offset, Hex, Text. Typing overwrites; size stays. | hex editor |
| 17 | Inspector | Details view decoding the bytes at the caret. LE/BE switch. | data inspector |
| 34 | Task meter | One progress-and-cancel pattern in the Status bar: save, line count, search, replace all, indexing. | progress popup |
| 18 | Live view | Notes render in place; the block with the caret shows Markdown. | preview |
| 19 | Link chip | A rendered [[link]]. Click opens; a missing note is created. | wikilink |
| 20 | Backlinks | Details view: notes that link here, and unlinked mentions. | — |
| 28 | Graph | The note graph as a Stack entry in the Page. Filtered, capped. | graph view |
| 21 | Sync state | Off, Up to date, Syncing n, Offline, Locked, Error, n conflicts. | sync icon |
| 37 | Conflict copy | A note named “· conflict”. Keep mine, Keep theirs, Compare. | duplicate |
| 22 | Settings window | ⌘, . Vault › Sync: provider (S3, R2, Folder), keys, passphrase, Test connection. | preferences sheet |
| 10 | Status bar | Bottom line. Left: Mode chip and position. Right: tasks, sync, index. | ledger, footer |
| 12 | Index state | Building n%, Ready, Stale, Paused, Error, Off. While building, results say “partial”. | — |
| 23 | Notice | One-line message at the left of the Status bar. Informs, never asks. | toast |
| 39 | Notice log | Click the Notice: earlier messages. | notifications |
| 33 | Prompt strip | Top of the Page. One choice, 1–3 buttons: binary file, changed on disk, no disk space. | dialog, banner |

## Rules

Principles: one Page; nothing waits for the file; ask in the Page (Prompt strip, no dialogs or toasts); every long task can stop (Task meter, Esc); say what is true (“~”, “partial”, confidence).

| Speed target | Value |
|---|---|
| First paint after Open, any file (100 GB too) | ≤ 50 ms |
| Key press to pixels | ≤ 8 ms |
| Scrolling, Seek bar drag | 120 fps |
| Command bar files / @ symbols | ≤ 30 ms / ≤ 50 ms |
| Find strip first hit, then streaming | ≤ 100 ms, ≥ 1 GB/s |
| Memory for a 100 GB file | ≤ 200 MB + edits |
| Cold start to Start page | ≤ 300 ms |

| When | Then |
|---|---|
| File over 64 MB | Streaming state |
| File over 8 MB | Big-file Page (tas-buffer); colours only near the visible lines; Outline “visible region” |
| Line over 10,000 characters | Long-line state |
| NUL in first 8 KB | Prompt strip: Open in Bytes / Open as Text |
| Changed on disk | Lock chip Locked; Prompt strip: Reload / Keep mine / Save As |
| Saving over 1 GB | Free-space check, new file then swap, Task meter, typing paused |
| Replace all over 10,000 hits | Count first, Task meter, one undo step |
| Folder over 100,000 files | Lazy Files view, no expand all, ignore rules |
| Index not ready | Results labelled “partial” |

Keys: ⌘K Command bar · ⌘1/⌘2 Shelf/Details · ⌘E Stack list, ⌃Tab next · ⌘F / ⌥⌘F Find (+Replace) · F12 / ⌥F12 / ⇧F12 definition / Peek / usages · ⇧⌘B Bytes · ⇧⌘L Live · ⌘, Settings · Esc closes Peek, Find strip, Command bar and stops the Task meter's task.
