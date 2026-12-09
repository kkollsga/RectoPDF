# DocLang Native Rendering & Export to PDF: Design Report

2026-12-08 (design only; nothing built yet). Grounded in the [Granite Docling V2 & DocLang spike](../research/2026-12-08-docling-v2-spike.md) and the `RectoStructure.app` sandboxed helper pattern ([`engineering/sandbox.md`](../engineering/sandbox.md)).

---

## 1. Goal & Scope

Display **DocLang** files (`.dclg` XML and `.dclx` OPC/ZIP archives, DocLang 0.11) natively inside RectoPDF at PDF-grade visual quality alongside PDFs, with **Export / Save As PDF**, full `recto` CLI parity, side-by-side comparison with PDFs, and zero regressions to RectoPDF’s memory, security, or CI budgets.

Out of scope for this track (handled in the follow-on Docling V2 OCR track): running Granite Docling V2 inference, Apple Vision Searchable PDF, and PDF → DocLang conversion.

---

## 2. Core Architectural Decision: Sandboxed Compiler Helper (`RectoDocLang.app`) → Existing PDFium Pipeline

Instead of embedding a layout engine into `recto-render-service` (which would bloat the 0.48 MB render worker by ~30 MB and put Typst’s dependency tree into every workspace build and CI `--quick` run), DocLang rendering mirrors `crates/recto-headings` (`Helpers/RectoStructure.app`):

1. **`crates/recto-doclang/` lives in its own Cargo workspace** (`exclude = ["crates/recto-headings", "crates/recto-doclang"]` in root `Cargo.toml`). Zero Typst or XML/ZIP dependencies enter `RectoPDF`, `recto`, `recto-ffi`, or `recto-render-service`.
2. **Laid out and signed as `Helpers/RectoDocLang.app`** with the exact same walls as `RectoStructure.app`:
   * Single entitlement: `com.apple.security.app-sandbox = true` (no file, no network).
   * `recto_platform::wall::put_up()` (App Sandbox container check + full Mach send-right drop).
   * `RLIMIT_CORE = 0`, `RLIMIT_FSIZE = 0`, `RLIMIT_NPROC = 0`.
   * Input `.dclg` / `.dclx` arrives **only on file descriptor 3** (`spawn_with_document`); the helper never sees a file path.
   * Output vector PDF bytes stream over stdout (bounded by host cap), and the **helper exits immediately (0 B held at rest)**.
3. **Compiled once per file version into `<state_dir>/doclang-cache/<key>.pdf`**, then opened by RectoPDF’s existing `recto-core::inspect` + `RectoRender.app` (PDFium) pipeline.

### What this unlocks automatically (zero duplicate UI or view code)
* **Rule 1 (Memory & speed):** Cold DocLang tab costs **≤ 4 KiB, 0 handles, 0 threads**; warm/hot pages draw at **~2 ms/page** into zero-copy `IOSurface` tiles with 120 fps scroll and dark/warm paper (with exact image boxes for embedded `<picture>` assets).
* **Rule 2 & 4 (Rust decides, CLI first, implemented once):** Zero WebView (avoids 57 MiB / 4-process penalty), zero second AppKit view engine. Every existing command — `text`, `search`, `find`, `contents` (from PDF `/Outlines` built from DocLang `<heading>`s), `render`, `print`, `snapshot`, `ref`/`resolve`, and **side-by-side synced Comparison View** (e.g., original scan on left, DocLang on right) — works through one implementation.
* **Rule 5 (One writer) & Export as PDF:** DocLang tabs are **read-only** (Save, Rotate, and Page Edit disabled). `recto export pdf` and `File > Export as PDF…` write a new vector PDF from the exact same compilation pipeline and never modify the `.dclg`/`.dclx` file.

---

## 3. Parsing, Typesetting & Visual Design (`crates/recto-doclang`)

### 3.1 Input Handling & Hardened Caps (Rule 6 — Untrusted Input)

All `.dclg` and `.dclx` files are treated as hostile:
* **Format sniff (in `recto-core`, ≤ 64 bytes, zero new deps):** `%PDF-` → PDF; ZIP magic (`PK\x03\x04`) or `.dclx` → DocLang archive; `<doclang` / `<?xml` (or `.dclg`) → DocLang XML.
* **ZIP/OPC limits (`.dclx`):** symlinks, absolute paths, and `..` segments refused; max 4,096 entries; max 32 MiB per uncompressed entry; max 128 MiB total uncompressed bytes; max 100× inflation ratio (zip-bomb defense). Only `document.xml` (or `.dclg` root part via `_rels/.rels`) and referenced `assets/*` images (PNG/JPEG/WebP/SVG, capped at 16 Mpx each) are read.
* **XML limits (`roxmltree` — forbids DTDs & entity expansion by construction):** max 32 MiB XML; max 128 nesting depth; max 200,000 elements.
* **Zero Typst code injection:** Document text is never interpolated as raw Typst markup. Every text run is escaped (`\`, `#`, `$`, `[`, `]`, `<`, `>`, `@`, `*`, `_`, `` ` ``, `/`) before entering Typst content, and the Typst `World` exposes **only** bundled Apache-2.0 fonts + the in-memory `assets` map from the `.dclx` — no filesystem or network paths exist in `World`.
* **External host limits:** 512 MiB peak `phys_footprint` limit, 30 s compile deadline (scaled by document size, capped at 120 s), 128 MiB max PDF output; killed immediately on overrun or tab close.

### 3.2 DocLang 0.11 Element Mapping & Typography

Rendered via **Typst (`typst` + `typst-pdf`, Apache 2.0)** with **`mitex` (Apache 2.0)** for LaTeX → Typst math conversion:

| DocLang 0.11 Element | Typst Rendering |
|---|---|
| `<heading level="1..6">` | Styled typographic hierarchy + PDF `/Outlines` bookmark entry |
| `<text>` + inline formatting | Clean serif/sans body (10.5 pt, 1.45 leading, hyphenated), `<bold>`, `<italic>`, `<underline>`, `<strikethrough>`, `<superscript>`, `<subscript>`, `<rtl>`, `<handwriting>` (italic calligraphic accent) |
| `<list class="ordered\|unordered">`, `<ldiv>`, `<marker>` | Proper nested bulleted/numbered lists preserving explicit markers |
| `<table>` (OTSL: `ched`, `fcel`, `ecel`, `rhed`, `corn`, `srow`, `lcel`, `ucel`, `xcel`, `nl`) | Parsed into a 2D cell grid resolving horizontal (`lcel`), vertical (`ucel`), and 2D (`xcel`) spans → Typst `#table(...)` with subtle header shading, crisp rules, and repeating headers across page breaks |
| `<formula>` (display & inline) | LaTeX converted via `mitex` → Typst math (New Computer Modern Math). Per-formula cap (16 KiB); malformed LaTeX falls back cleanly to styled monospace/math-italic text so a page never fails to compile |
| `<code>` | Lightly tinted rounded frame with monospace font (`DejaVu Sans Mono` / bundled mono) |
| `<checkbox class="selected\|unselected">` | Crisp vector `☑` / `☐` glyph |
| `<picture>` + `<src>` + `<caption>` | Embeds image from `.dclx` `assets/` centered with italic caption kept together (never split across pages); if standalone `.dclg` has no image bytes, renders a quiet framed placeholder with label + caption |
| `<footnote>` | Rendered cleanly as bottom-of-page footnote or end-of-page note block |
| `<page_header>`, `<page_footer>` (`<layer value="furniture"/>`) | Muted top/bottom running furniture |
| `<page_break/>` | Explicit `#pagebreak(weak: true)` — **preserves 1:1 page cadence with the source PDF** so side-by-side synced Comparison View stays page-aligned |

---

## 4. Session, Cache, Privacy, CLI & UI Touchpoints

Following Rule 7 (minimal shared edits):
* **`recto-core`:** Add `DocumentKind::{Pdf, DocLang}` + cheap header sniffer (`sniff_kind`). Extend `OpenError` wording where needed without altering existing PDF error codes.
* **`recto-session`:**
  * `TabFile` keeps the user’s real `.dclg`/`.dclx` path and `FileStamp` as canonical identity (sidebar name, Open Recent, duplicate-tab detection, file-change detection).
  * `TabRecord` stays within its ≤ 224 B compile-time size guard (a 1-byte `DocumentKind` fits in the existing 2 bytes of padding!).
  * Read-only guard: DocLang tabs disable Save, Save As (PDF edit save), Rotate, and Edit Mode; enable **Export as PDF…**.
* **`recto-control`:**
  * `doclang/` module: sandboxed helper runner (mirroring `structure/`), plus `<state_dir>/doclang-cache/` keyed by `(FileStamp digest, DOCLANG_RULES_TAG)` with size/age eviction and **registered in `recto_core::removal`** (so Remove Hidden Data / privacy sweeps wipe cached PDFs too).
  * File-change reload: when the `.dclg`/`.dclx` `FileStamp` changes on disk, cache entry is invalidated and recompiled cleanly.
* **`recto-agent` & `recto-cli`:**
  * `recto open <file.dclg|file.dclx>` works through the single open path (same executor for CLI and window).
  * `recto export pdf <tab> -o <out.pdf>` (level: `Read`, matching `export svg` / `print --to-pdf`; refuses overwriting existing files or writing through symlinks; quiet-run temp confinement enforced).
  * `recto compare` works seamlessly across PDF + DocLang tabs.
* **`app/` (Swift host):**
  * `app/build.sh` + `app/render-helper.sh`: build, lay out, sign, and `--check` `Helpers/RectoDocLang.app`.
  * `Info.plist`: register `.dclg` and `.dclx` in `CFBundleDocumentTypes` + `UTImportedTypeDeclarations`.
  * `NSOpenPanel`: allow `.pdf`, `.dclg`, `.dclx`.
  * `File > Export as PDF…` menu item driven by Rust’s menu table (`recto-session`).

---

## 5. Delivery Slices (in Order)

| Slice | Compartment / Files | Proof & Exit Criteria |
|---|---|---|
| **D0 — Typst + MiTeX Measurable Prototype** | `crates/recto-doclang/` (standalone workspace) | Compiles our 5 spike DocLang outputs to PDF; measure release binary size, compile time (ms/page), peak `phys_footprint`, and visually inspect rendered pages |
| **D1 — Hardened Parser, OTSL Grid, Formula Bridge & Fuzzers** | `crates/recto-doclang/src/{xml,zip,otsl,formula,typst_emit}.rs` + fuzz targets | Unit tests at limit+1 (zip bomb, deep XML, 2D merged OTSL, malformed LaTeX, Typst injection attempts `#read(...)`), zero `unsafe` |
| **D2 — Sandboxed Helper `RectoDocLang.app`** | `crates/recto-doclang/src/main.rs`, `app/render-helper.sh`, `app/build.sh` | Descriptor-3 input, `wall::put_up()`, `RLIMIT_NPROC=0`, host-side `sandbox_check` + path-read denial proof tests (mirroring `RectoStructure.app`) |
| **D3 — Session, Cache, Removal & `recto` CLI** | `recto-core` (sniff), `recto-session` (1 B kind), `recto-control/src/doclang/`, `recto-agent` (`export pdf`) | Headless tests: `open`, `text`, `search`, `contents`, `compare` (PDF vs `.dclx`), `export pdf`, file-changed recompile, removal sweep, access-level walk |
| **D4 — AppKit Host, QA & Screenshots** | `app/` (`Info.plist`, open panel, `Export as PDF…` menu hook), QA tests | Light, warm, and dark paper screenshots of real DocLang pages in `RectoPDF.app`, `tools/check.sh --full` green, `docs/PLAN.md` updated |

---

## 6. Settled Owner Decisions (2026-12-08)

1. **Default page size & typography for standalone `.dclg`:** **A4**, clean serif body (`Libertinus Serif`) + sans headings (classic publication/PDF look).
2. **Default view for `.dclx` archives containing both `document.xml` and `pages/*.png`:** **Clean Typeset** by default (crisp vector text, math, and tables with cropped figures from `assets/`), with a Facsimile view toggle as optional future work.
