# `recto-doclang`

Standalone workspace (excluded from the root workspace, alongside `crates/recto-headings`) that compiles untrusted DocLang documents (`.dclg` XML and `.dclx` ZIP/OPC packages) into publication-grade vector PDFs with selectable text, OTSL 2D tables, LaTeX math, embedded figures, and PDF `/Outlines` bookmarks.

## Isolation & Security

- **`#![forbid(unsafe_code)]`** across the entire crate.
- Runs exclusively inside the sandboxed helper bundle `Contents/Helpers/RectoDocLang.app` (`app/RectoDocLang.entitlements`, `com.apple.security.app-sandbox = true` only, zero network/file entitlements).
- The host (`recto-render-service::doclang`) passes the source document on descriptor 3, verifies `pid_sandboxed(pid) == 1` and `pid_may_read(pid, path) == denied` before sending the compile job, watches `phys_footprint` against a 512 MiB hard ceiling and 60 s deadline, and reaps the helper immediately after the compiled PDF streams back (0 B and 0 threads at rest).
- Hardened against zip bombs, symlinks, path traversal, XML DTD/billion-laughs, unbounded nesting/elements, Typst code injection (`#` escaping + strict math allowlist), and malformed LaTeX (automatic literal fallback).

## Modules

- `limits.rs` — All untrusted-input caps (`128 MiB` input/output, `32 MiB` XML, `4096` ZIP entries, `100x` inflation ratio, `128` XML depth, `200,000` elements, `16 KiB` formula, table bounds).
- `archive.rs` — Hardened `.dclg` / `.dclx` unpacker (`zip` deflate only).
- `xml.rs` — Hardened `roxmltree` DocLang 0.11 AST parser (`allow_dtd: false`).
- `otsl.rs` — OTSL 2D table grid resolver (`ched`, `rhed`, `corn`, `srow`, `fcel`, `ecel`, `lcel`, `ucel`, `xcel`, `nl`, repeating header rows).
- `formula.rs` — LaTeX → Typst math conversion via `mitex` with strict `#` allowlist and `\tag{N}` extraction.
- `emit.rs` — A4 publication typography (`Libertinus Serif` body, `Helvetica Neue` headings, PDF `/Outlines`, vector checkboxes, shaded code/tables, aligned math).
- `world.rs` — Zero-filesystem in-memory `typst::World` (`typst-assets` fonts + optional read-only macOS `HelveticaNeue.ttc` + in-memory `.dclx` assets).
- `compile.rs` — Pipeline orchestration with automatic formula fallback retry.
- `main.rs` — Walled descriptor-3 helper protocol (`hello` → `compile` → `ready` + raw PDF bytes).

## Host Integration

- `recto-core::doclang` — Pure sniffing (`looks_like_doclang_head`, `has_doclang_extension`) and versioned `FileStamp` cache key (`DOCLANG_RULES_TAG`).
- `recto-render-service::doclang` — Walled helper runner and bounded cache (`doclang.noindex`, `0700`, excluded from Time Machine, 256 MiB / 256 files LRU).
- `recto-agent::commands::doclang` — `recto export pdf` command (`Access::Full`, never overwrites existing files); also invoked by the macOS window's `File > Save As…` on DocLang tabs.
