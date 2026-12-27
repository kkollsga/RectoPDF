# Edit Mode & Encrypted Save — Settled Design

Settled with the owner on 2026-12-27 (recorded in [`docs/OWNER-RULES.md`](../OWNER-RULES.md); full exploration in the Astra planning session). Reconciled into [`SPEC.md`](../../SPEC.md) and tracked in [`docs/PLAN.md`](../PLAN.md).

## 1. Settled owner decisions (2026-12-27)

1. **Sidebar is the primary page editor** — full-page reading canvas stays visible; central overview grid is optional later (M5+).
2. **Contents | Pages switch in reading mode** — allows clicking any page in the sidebar (PowerPoint-style) and always copying it (`⌘C`). Entering Edit Mode auto-switches to **Pages** and reveals a hidden sidebar; exiting restores the previous sidebar state.
3. **Three-dot menu (`⋯`) + `⌘E` + Done** — `⋯` enables/disables Edit Mode; **Done** returns to reading mode with all edits and undo history intact (never auto-saves or discards).
4. **Median blank-page size** — independent medians of displayed page widths and heights across surviving edited pages (physical PDF points after `/MediaBox` ∩ `/CropBox`, native + unsaved quarter-turns, and `/UserUnit`). Stored in the journal so replay is deterministic.
5. **Independent Copy Page** — copies the selected edited page(s) (with rotation, highlights, and edits) as an immutable, bounded standalone PDF package usable within or across documents even after the source tab closes. Each pasted/duplicated page gets an **independent logical page-instance identity** so highlights and text edits never alias across copies.
6. **Encrypted Save (implemented now)** — password-protected and permissions-only encrypted PDFs save back encrypted preserving their original encryption parameters through `lopdf`. Requires encrypted `append_atomically` and `rewrite_atomically` in the `lopdf` fork (request filed in `/Volumes/EksternalHome/Koding/Rust/lopdf-lazy-engine/inbox/unread/2026-12-27-from-rectopdf-encrypted-save.md`). Passwords remain in memory for the person's tab only and never reach agents or disk.
7. **Text Mode reflow & overflow** — click a verified paragraph, heading, list item, caption, or header to edit/delete with natural reflow inside its block. Overflow is highlighted and keeps the draft editable while blocking commit until it fits (no silent font shrinking, clipping, or overlapping).
8. **Strict PDF text verification** — enable editing only where exact character-to-content-stream operator mapping is proved; refuse scans, broken fonts, clipping-path text, and ambiguous structures with clear, actionable wording.
9. **Add Text Box in M5** — place text on blank pages and scans using the same Rust text/font engine.
10. **Agent authority** — `Control` can stage undoable page and text edits (`recto page ...`, `recto text-edit ...`); `Full` is required to Save a rewrite or extract files.

## 2. Part A — Sidebar Page Editor

- **Responder & copy semantics:** thumbnail table is a dedicated first responder (tabs and Contents stay non-first-responder). `⌘C` with thumbnail focus copies selected pages in both reading and Edit Mode; `⌘C` over document text/image or text inputs preserves existing copy behavior. Scrolling the document updates the current-page indicator without stealing thumbnail focus or clearing multi-selection.
- **Operations:**
  - Drag-and-drop move (disjoint selection supported atomically; destination `g − count(s ∈ S where s < g)`; no-op move emits no history step or event).
  - Delete (`Delete`/`Backspace`, refuses deleting the last page, selects next surviving page).
  - Insert blank page (median size, generated-page source preserving 8-byte `PageSlot`).
  - Copy / Paste / Duplicate (`⌘D`) with independent page-instance identities and private managed sources (caps: 1 active clipboard package, 32 MiB max package, 256 pages/copy, 64 MiB managed sources per edited document).
  - Drop PDF onto page gap → `page insert`; drop outside page gap → open document.
  - Multi-select (`Shift`/`⌘`), keyboard move up/down, sidebar context menu, comparison view edits focused pane only, dynamic Undo labels.
- **Thumbnails (Rule 1):** virtualized rows inside the ~60% sidebar scroll area; 1 outstanding draw below visible tiles; app-wide **8 MiB** byte-accounted LRU cache (including host surfaces); placeholder paper drawn immediately at exact aspect ratio; zero disk files, zero idle threads/handles, ≤ 4 KiB cold tab budget unchanged.

## 3. Part B — In-Place Text Edit Mode (Natural Reflow)

- **Block detection:** on-demand per active page using sandboxed renderer + `recto-index` + page-local `recto-headings` candidates + geometric grouping for running headers (which `recto-headings` skips), cross-checked against bounded `lopdf` content-stream parsing (`BT`/`ET`, `Tf`, `Tm`, `Td`/`TD`/`T*`, `Tj`/`TJ`, font resources, encodings, CTM).
- **Typing & layout:** pure Rust text buffer, grapheme cursor/selection, line-breaking and shaping (`rustybuzz`/`ttf-parser`/Unicode crates evaluated in M0 prototype); Swift provides `NSTextInputClient` input/IME/accessibility. Reuse embedded PDF font where glyphs exist; embed a licensed bundled fallback subset with widths and `/ToUnicode` for missing glyphs. Never rely on installed system fonts.
- **True PDF modification (Rule 5):** replace original text drawing operators via `lopdf` copy-on-write rewrite (never white-box masking over old text). Prototype against pinned `lopdf` (`e5f4971`: `RewriteChanges::add_object`, `write_object`, `write_stream_from`, `RewriteSink`) before requesting any additional fork APIs.
- **Unified preview & recovery:** render artwork-only page (target block's text operators removed) via sandboxed PDFium + Rust-shaped glyphs/caret during typing; publish revised page on commit so thumbnails, Find, selection, copy, `recto text`, locators, print, and exports agree. Store logical replacements + verified anchors in `PageEdits` and journal (never uncommitted IME composition; exclude edited text from logs/diagnostics).

## 4. CLI-first command surface (Rules 2, 4, 7)

- Existing: `recto edit mode on|off` (`Control`), `recto page insert`, `recto page move|delete|rotate` (extended to disjoint ranges `2,4-6`).
- New page commands: `recto edit tool pages|text` (`Control`), `recto page blank --at N` (`Control`), `recto page duplicate 2-4 --at 5` (`Control`), `recto page copy 2-4` (`Control` → opaque session-scoped token; never touches person's pasteboard), `recto page paste --from TOKEN --at 5` (`Control`), `recto page extract 2-4 --out FILE` (`Full`).
- New text-edit commands: `recto text-edit blocks PAGE` (`ReadOnly`), `recto text-edit preview BLOCK --text ...` (`ReadOnly`), `recto text-edit replace BLOCK --text ... [--chars S-E]` (`Control`), `recto text-edit delete BLOCK` (`Control`).

## 5. Phased milestones

- **M0 — Foundations:** fix no-op `page move` `edits_changed` bug; introduce independent logical page-instance identity for highlights/edits; carve ratchet headroom in `recto-session`/`recto-app`/`recto-ffi`; prepare person-only password threading for Encrypted Save; run Text Mode feasibility prototype on real corpus.
- **Encrypted Save (parallel with M0/M1 once `lopdf` fork lands):** encrypted `append_atomically` & `rewrite_atomically` through `lopdf`, password-authenticated `open_for_save`, round-trip verification (V2/V4/V5, permissions-only, `/EncryptMetadata false`, page import into encrypted target), strict agent isolation.
- **M1 — Page core & CLI:** median blank pages, independent copy/paste, duplicate, disjoint ranges, journaling/recovery & Save round-trips.
- **M2 — Sidebar Page Editor *(first user-facing release)*:** `⋯` toggle, `⌘E`, Done, Pages menu, Contents | Pages switch, virtualized thumbnails, PowerPoint-style copy, paste, drag-and-drop, delete, PDF drop, light/dark screenshots, release memory benchmarks.
- **M3 — Text editing core & CLI:** verified editable blocks, content-stream replacement, reflow & fallback subsetting, CLI, Save & recovery.
- **M4 — In-place Text Editor:** Edit Text tool, caret/IME/selection, overflow UI, undo & live preview, screenshots & latency bench.
- **M5 — Extended editing:** Add Text Box, insert image as page, extract/split PDF, cross-document tab drag, optional grid.
