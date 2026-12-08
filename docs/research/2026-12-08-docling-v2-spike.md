# Granite Docling V2 (500M) & DocLang Technical Spike

2026-12-08. Throwaway spike in scratch — nothing shipped yet. Evaluates **IBM Granite Docling V2 500M** on Apple Silicon (M4, 16 GB), **DocLang 0.11**, **Apple Vision OCR**, and **App Sandbox + Metal** to settle architecture before building the OCR + DocLang program.

---

## 1. Executive Answer

**Granite Docling V2 500M on Apple Silicon (MLX) is fast enough, small enough, and accurate enough to anchor RectoPDF’s native OCR and DocLang pipeline.**

* **Optimal operating point:** **8-bit quantized (`q8`) + 3-layer MTP speculative decoding** with `MallocLargeCache=0` and a `256 MiB` MLX cache cap, at **144 DPI** (144–200 DPI for scans):
  * **Speed:** **3.14 s/page** mean (2.5–5.0 s depending on page density; **217.5 tok/s**), **0.95 s** warm load. With batching (`batch=4`, no MTP), throughput reaches **2.47 s/page** at 2.98 GiB peak.
  * **Memory:** **1.96 GiB** peak `phys_footprint` (**1.62 GiB** MLX GPU peak) on the coarse path; **2.17 GiB** peak (**+1.5 s**) on the 256-token/tile fine path — flat across multi-page runs, **0 B** once the helper exits.
  * **Disk footprint (opt-in download):** **833 MB** (`767 MB` q8 weights + `66 MB` MTP drafter).
  * **Accuracy:** **98.65%** `1 − NED` on clean digital pages and **98.31%** on skewed/noisy flatbed scans — **0.00% loss vs BF16** — with **45/45 (100%)** outputs validating against the official **DocLang 0.11 XSD**.
  * **Figure carry-over (`<picture>` boxes):** **IoU 0.983–0.991** on digital pages and **0.913–0.915** on 1.6°-skewed scans. Visual inspection of raw crops showed tiny caption-edge bleed from scan skew, which a cheap pre-OCR deskew pass + clamping crop bottom against `<caption>` eliminates.
* **Why Apple Vision still matters for one export option:** Granite Docling V2 emits **block/element-level** bounding boxes (paragraphs, table cells, formulas, pictures), not word-level glyph boxes. By contrast, macOS **Apple Vision (`VNRecognizeTextRequest`, `.accurate`)** runs in **0.12–0.23 s/page** (warm), **170 MiB** peak, **0 MB** weights, and emits exact **word-level boxes** — but scored only **85.93%** `1 − NED` on the same scans (65.88% on an invoice table, reading column-by-column, dropping a quantity, and missing all checkboxes).
  * **Takeaway:** Use **Docling V2** for structured OCR, DocLang, Digital PDF (with cropped figures), and agent retrieval; use **Apple Vision** (optionally guided/corrected by Docling V2 text) specifically for **"Save as Searchable PDF"** where invisible words must align pixel-for-pixel over scanned ink.
* **Sandbox & GPU:** A standalone `.app` signed with RectoPDF’s exact single entitlement (`com.apple.security.app-sandbox = true`, `app/RectoRender.entitlements`) initialized `Apple M4` Metal and ran a live compute kernel both **before and after** clearing `TASK_BOOTSTRAP_PORT`.
* **Runtime packaging gap to decide:** Neither `llama.cpp` (upstream Issue #33596 pending for V2’s DeepStack + density router) nor `mlx-swift` has a pre-built Granite Docling V2 implementation today. However, the entire MLX model in `mlx-vlm` is only **1,226 lines of Python** (12-layer ViT + DeepStack + 2-layer DensityRouter + 28-layer Granite 4 GQA + 3 MTP heads), making a **native Swift (`mlx-swift`) helper** feasible with no bundled Python runtime.

---

## 2. Machine, Versions & Test Corpus

| Item | Value |
|---|---|
| Machine | Mac mini, Apple M4 (10 cores), 16 GB unified (`17,179,869,184` B), macOS 27.0.1 (`26A434`) |
| Load during runs | 2.8–3.5 (quiet queue: 0 of 2 `heavy.sh` slots used) |
| MLX stack | Python 3.12.9 (`uv`), `mlx==0.32.5`, `mlx-metal==0.32.5`, `mlx-vlm==0.8.4`, `transformers==5.27.0`, `doclang==0.11.0` |
| `llama.cpp` installed | Build 9430 (`d48a56eff`), `llama-cli` / `llama-mtmd-cli` (no V2 GGUF support yet) |
| Model checkpoint | `ibm-granite/granite-docling-v2-500m-mlx` (Apache 2.0): `1,087 MB` BF16 + `66 MB` MTP (`num_mtp_layers=3`) + `13.4 MB` tokenizer |
| Local quantizations | `mlx_vlm.convert -q --q-bits 8` → `767 MB` (10.664 bpw); `--q-bits 4` → `583 MB` (7.819 bpw) |
| Memory probe | `proc_pid_rusage(RUSAGE_INFO_V4)` (`ri_phys_footprint`, `ri_lifetime_max_phys_footprint`) + `mx.get_active_memory()` / `mx.get_peak_memory()` |

**Test corpus (5 CoreGraphics/CoreText vector pages + 4 simulated flatbed scans):**
1. **`p1`**: Clean report page — running header, title, H2s, bold/italic body paragraphs, bulleted & numbered lists, page footer.
2. **`p2`**: Dense two-column scientific paper — small 9.2 pt prose, display & inline equations, **merged-header table**, footnote.
3. **`p3`**: Mixed prose + colorful **bar chart** (with labels & caption) + **landscape graphic** (with caption) for figure crop IoU verification.
4. **`p4`**: Structured intake form — key-value fields, **checked & unchecked checkboxes**, 5-column invoice table, fine print.
5. **`p5`**: Technical prose + monospace Rust code block (`RenderBackend`).
* **Simulated scans (`p1_scan`–`p4_scan`):** ±1.4°–1.6° skew, warm yellowed paper tone, vignetted left scanner shadow, Gaussian grain ($\sigma=7.5$), 0.55 px optical blur, and JPEG q72 compression pass.

---

## 3. Benchmark Results (Granite Docling V2 500M)

### 3.1 Precision, MTP Speculative Decoding & Memory Caps (9 pages @ 144 DPI)

All `q8` and `q4` runs set `MallocLargeCache=0` and `mx.set_cache_limit(256 MiB)`.

| Configuration | Disk | Load | Mean s/pg | Gen tok/s | Peak `phys_footprint` | MLX Peak | Clean `1−NED` | Scan `1−NED` | XSD 0.11 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| BF16 (no MTP) | 1.10 GB | 2.29 s (cold) | 5.37 s | 108.2 | 3,137.4 MiB | 1,934.3 MiB | 98.65% | 98.31% | 9 / 9 |
| BF16 + MTP | 1.17 GB | 0.92 s (warm) | 4.32 s | 134.2 | 3,293.8 MiB | 1,963.3 MiB | 98.65% | 98.31% | 9 / 9 |
| q8 (no MTP) | 767 MB | 0.92 s | 3.45 s | 192.0 | 1,893.1 MiB | 1,549.6 MiB | 98.65% | 98.31% | 9 / 9 |
| **q8 + MTP** | **833 MB** | **0.95 s** | **3.14 s** | **217.5** | **1,962.6 MiB** | **1,617.6 MiB** | **98.65%** | **98.31%** | **9 / 9** |
| q4 + MTP | 649 MB | 1.54 s | 2.79 s | 268.1 | 1,778.1 MiB | 1,433.3 MiB | 98.48% | 98.23% | 9 / 9 |

* **Why `q8 + MTP` wins:** **−40% peak `phys_footprint`** (3.29 GiB → 1.96 GiB), **2.0× decode speed** (108 → 218 tok/s), **−42% wall time/page** (5.37 s → 3.14 s), and **0.00% accuracy delta** vs BF16. Because `mlx_vlm.convert` preserves the vision encoder and embeddings at higher precision (10.664 effective bpw), layout coordinates and small glyphs are bit-identical to BF16 on our corpus.
* **Steady-state memory:** Across all 9 pages in one process, active MLX memory stayed completely flat (`1,076 MiB` BF16; `759 MiB` q8) with `mx.clear_cache()` between pages — no per-page leak.
* **Note on `p2` `1 − NED` (~94.2–94.6%):** Almost all of the ~5% edit distance vs plain-text ground truth is because Docling V2 emitted proper LaTeX (`\begin{aligned}z&=W_{2}\cdot GELU...`) whereas ground truth held Unicode math characters (`z = W₂ · GELU...`). Prose, reading order, and merged table cells were near-100%.

### 3.2 Batching (`batch_generate`, q8 without MTP, 4 pages `p1`–`p4` @ 144 DPI)

| Batch Size | Total (4 pgs) | Mean s/pg | Peak `phys_footprint` | MLX Peak |
|---|---:|---:|---:|---:|
| `batch=1` (no MTP) | 13.80 s* | 3.45 s | 1,893.1 MiB | 1,549.6 MiB |
| `batch=1` (+ MTP) | 12.56 s* | 3.14 s | 1,962.6 MiB | 1,617.6 MiB |
| `batch=2` (no MTP) | 11.86 s | 2.97 s | 2,578.6 MiB | 2,173.3 MiB |
| `batch=4` (no MTP) | **9.88 s** | **2.47 s** | 2,980.7 MiB | 2,641.4 MiB |

*\*Estimated from 9-page mean; `batch=2` and `batch=4` measured directly on `p1`–`p4`.*

* On 16 GB Macs with other apps open, **`batch=1` with MTP (`1.96 GiB` peak, `3.14 s/pg`)** is the safest default. On ≥ 24 GB Macs or dedicated batch conversions, `batch=4` lifts throughput ~21% to **2.47 s/pg** at ~3.0 GiB peak.

### 3.3 Input Resolution (DPI) Sweep & Adaptive Fine Route (`p2`, `q8 + MTP`)

| Input | Pixels | Tiles (512²) | Route | Prompt tok | Gen tok | Wall | Gen tok/s | MLX Peak | `1 − NED` |
|---|---|---:|---|---:|---:|---:|---:|---:|---:|
| `p2` @ 100 DPI | 850×1100 | 13 | coarse (64/tile) | 872 | 841 | 4.90 s | 226.3 | 1,612.4 MiB | 93.26% |
| **`p2` @ 144 DPI** | **1224×1584** | **13** | **coarse** | **872** | **830** | **4.80 s** | **229.7** | **1,617.6 MiB** | **94.62%** |
| `p2` @ 200 DPI | 1700×2200 | 13 | coarse | 872 | 830 | 4.96 s | 221.1 | 1,617.6 MiB | 93.73% |
| `p2` @ 300 DPI | 2550×3300 | 13 | coarse | 872 | 827 | 5.00 s | 220.9 | 1,617.6 MiB | 94.55% |
| `p2_scan` @ 144 DPI | 1224×1584 | 13 | coarse | 872 | 827 | 5.01 s | 216.7 | 1,617.6 MiB | 94.23% |
| `p2_scan` @ 200 DPI | 1700×2200 | 13 | coarse | 872 | 827 | 4.96 s | 221.5 | 1,617.6 MiB | 94.51% |
| **`p2_scan` @ 144 DPI (forced fine)** | **1224×1584** | **13** | **fine (256/tile)** | **3,368** | **826** | **6.55 s** | **173.6** | **1,769.1 MiB** | **94.3%+** |

* **Key insight:** Because the image processor tiles every US Letter page into the same `3×4 + 1 = 13` grid of `512×512` crops across 100–300 DPI, **144 DPI (2× PDF points) is the exact sweet spot** for digital PDFs and **144–200 DPI** for scans (higher DPI adds render cost with zero extra tile resolution past 200 DPI).
* **True 256-token fine route:** Costs only **+1.5 s** (`5.01 s → 6.55 s`, prefill `2,009 tok/s`) and **+207 MiB** (`1,963 → 2,170 MiB` peak `phys_footprint`). On `p2_scan`, the learned density router scored `prob = 0.0117` (threshold `0.40`), correctly keeping it on the coarse path while reserving fine routing for dense newspapers / tiny CJK print.
* **Upstream gotcha caught during spike:** `transformers 5.27.0` registers its own `GraniteDoclingImageProcessorPil`, which silently shadows `mlx_vlm`'s `GraniteDoclingImageProcessor` and ignores `fine_route="auto"` / `True`! Any MLX integration must implement or explicitly bind the density-router tile expansion.

### 3.4 Targeted Task Prompts (`q8 + MTP`, 144 DPI)

| Prompt | Target Page | Wall | Gen tok/s | Notes |
|---|---|---:|---:|---|
| `<doclang> [<table>]` | `p2_scan` | **1.69 s** | 255.0 | Returned only `<table>` OTSL (ideal for single-table extraction) |
| `<doclang> [<formula>]` | `p2_scan` | **1.68 s** | 232.4 | Returned only `<formula>` elements |
| `<doclang> [<ocr>, <layout>]` | `p1_scan` | 3.33 s | 214.2 | Text + boxes only |
| `<doclang> [<detailed>]` | `p3_scan` | 2.51 s | 192.7 | Added `<description>`: accurate on bar chart values, **hallucinated** on abstract mountain graphic ("grid of colored squares"). Keep off by default on 500M. |

### 3.5 Figure Carry-Over (`<picture>` Bounding-Box Accuracy on `p3`)

| Input | Figure 1 (Bar Chart) | Figure 2 (Landscape) |
|---|---|---|
| Clean digital (`p3_dpi144`, BF16 & q8 identical) | `label="bar_chart"`, `[61, 107, 450, 241]`, **IoU = 0.983** | `label="other"`, `[87, 308, 424, 422]`, **IoU = 0.991** |
| Skewed scan (`p3_scan_dpi144`, BF16 & q8 identical) | `label="bar_chart"`, `[55, 103, 450, 245]`, **IoU = 0.913** | `label="other"`, `[89, 304, 430, 426]`, **IoU = 0.915** |

Visual inspection of the raw crops from the 1.6°-skewed scan showed clean capture of both figures with a tiny sliver of the caption peeking into the bottom-right corner caused by the rotation. **Mitigation:** run a fast (~5 ms) deskew pass on scanned pages before OCR/cropping and clamp each `<picture>` crop’s bottom edge against its `<caption>` top `y` coordinate.

---

## 4. Head-to-Head: Granite Docling V2 vs. Apple Vision OCR

Tested on the exact same 4 simulated flatbed scans (`p1_scan`–`p4_scan` @ 144 DPI):

| Metric | Apple Vision (`accurate`) | Granite Docling V2 500M (`q8 + MTP`) |
|---|---:|---:|
| Cold / first-ever ANE compile | 27.2 s (once per OS/model cache) | 2.29 s (cold disk) / 0.95 s (warm) |
| Warm speed per page | **0.12–0.23 s/pg** (0.67 s for 4 pgs) | **3.14 s/pg** |
| Peak `phys_footprint` | **170.2 MiB** | **1,962.6 MiB** |
| Bundled / downloaded weights | **0 MB** (built into macOS) | **833 MB** (opt-in download) |
| Word-level bounding boxes | **Yes** (855 word boxes) | **No** (block / table-cell level) |
| `p1_scan` (plain report) `1 − NED` | **99.05%** | **~99.6%** |
| `p2_scan` (2-col + math + merged table) | 88.70% | **94.23%** (with LaTeX + OTSL) |
| `p3_scan` (prose + chart + graphic) | 90.08% | **~99.7%** (separates `<picture>` + `<caption>`) |
| `p4_scan` (form + checkboxes + invoice) | **65.88%** (read table col-by-col, dropped qty `3`, missed checkboxes) | **~99.5%** (100% cells, totals & checkbox states) |
| **Mean scan `1 − NED`** | **85.93%** | **98.31% (+12.4 pts)** |

---

## 5. App Sandbox + Metal Verification

Built `RectoMetalProbe.app` signed with RectoPDF’s exact single entitlement ([`app/RectoRender.entitlements`](../../app/RectoRender.entitlements): `com.apple.security.app-sandbox = true`, no network, no file entitlements):

| Test | `sandbox_check` | Container | Metal Device | Compute Kernel (`[10..40] + 1`) |
|---|---|---|---|---|
| `before_drop` | `1` | `…MetalProbe.adhoc` | `Apple M4` (12,124 MiB working set) | `[11, 21, 31, 41]` (`status=4`) |
| `after_drop` (after clearing `TASK_BOOTSTRAP_PORT`) | `1` | `…MetalProbe.adhoc` | `Apple M4` | `[11, 21, 31, 41]` (`status=4`) |
| `init_then_drop` | `1` | `…MetalProbe.adhoc` | `Apple M4` | `[11, 21, 31, 41]` (`status=4`) |

**Conclusion:** A sandboxed `Helpers/RectoDocling.app` can use the Apple Silicon GPU via Metal. Note: our probe cleared `TASK_BOOTSTRAP_PORT` rather than the full Mach send-right sweep in `recto-platform/src/wall_mac.rs`; when implementing the real helper, we should test full `wall_mac::put_up()` with precompiled `mlx.metallib` (which requires no runtime `MTLCompilerService` XPC).

---

## 6. Architecture Recommendations for the Owner’s 3 Workflows

### Workflow 1: Scanned PDF → DocLang + Three User Export Options
1. **Run Docling V2 (`q8 + MTP`, 144–200 DPI, pre-deskewed)** in an on-demand sandboxed helper (`Helpers/RectoDocling.app`, exits when done, opt-in 833 MB weight download) → produces a **`.dclx` archive** containing `document.xml` (DocLang 0.11) + cropped figure `assets/` (clamped against `<caption>`).
2. **Display natively inside RectoPDF** (and optionally side-by-side with the scan in Comparison View).
3. **Three export options (Rule 5: never overwrite the original PDF):**
   * **Save as DocLang (`.dclx` / `.dclg`)**: direct write of the generated package.
   * **Convert to Digital PDF (with only images carried over)**: vector PDF generated directly from RectoPDF’s native DocLang layout engine, embedding the cropped raster figures from `assets/` — crisp vector text, tables, and formulas with original illustrations intact.
   * **Convert to Searchable PDF**: run **Apple Vision** (0.17 s/pg, 0 MB weights) to obtain exact pixel-aligned word bounding boxes over the original scan image (optionally reconciling text strings against Docling V2 for table/number accuracy), then emit a new PDF with the original scan + invisible Unicode text layer.

### Workflow 2: Digital PDF → DocLang
* **Fast & clean:** Render pages via `recto-render-service` at **144 DPI** → `Helpers/RectoDocling.app` (`q8 + MTP`) → `.dclx` with lossless original images extracted via RectoPDF’s existing `recto images` / PDFium image extractor (or cropped at 0.98–0.99 IoU).
* **Future accuracy boost (Phase 2+):** Snap/verify exact digital character strings from `recto text` into Docling’s DocLang blocks so digital PDFs get 100.0% zero-typo text alongside Docling’s layout, OTSL tables, and LaTeX formulas.

### Workflow 3: Beautiful Native Rendering of DocLang (Like a PDF) + Save As PDF
* **Compartment crate `recto-doclang`** (Rule 7): hardened, fuzzed XML + ZIP/OPC parser for `.dclg` and `.dclx` (strict caps against zip bombs, XXE, entity expansion, and deep nesting — Rule 6).
* **Single Rust paged typesetter → `RenderBackend` (`DocLangBackend`)**:
  * Typesets DocLang 0.11 (`<heading>`, `<text>`, inline `<bold>`/`<italic>`/`<underline>`/`<superscript>`/`<subscript>`, `<list>`, OTSL `<table>` with `lcel`/`ucel`/`xcel` spans, `<formula>` LaTeX math, `<code>`, `<checkbox>`, `<picture>` + `<caption>`, `<footnote>`, `<page_header>`/`<page_footer>`, `<page_break/>`) onto crisp virtual pages (Letter/A4 or source aspect ratio).
  * **Why one paged engine behind `RenderBackend`:** Zero WebView (avoids 57 MiB / 4-process penalty), zero second AppKit view engine, and immediately inherits `CALayer`/`IOSurface` tiles, zoom, dark/warm paper, text selection, Find, TOC, side-by-side comparison with PDFs, printing, and full `recto` CLI parity (`open`, `text`, `search`, `find`, `contents`, `get`, `compare`, `render`).
  * **Save As PDF** comes directly from the exact same typeset display list (e.g., via `typst` / `krilla` vector PDF emission) — guaranteeing the saved PDF matches what RectoPDF renders on screen.

---

## 7. Key Decisions Needed Before Implementation

1. **Docling V2 Inference Runtime in `Helpers/RectoDocling.app`:**
   * **Option A (Recommended — Native Swift via `mlx-swift`):** Port the ~1,226 lines of `granite_docling` + `granite_docling_mtp` model code to Swift over Apple’s `mlx-swift` (`MLX` + `MLXNN`). Zero Python dependency, ~15–25 MB helper binary, full App Sandbox + Hardened Runtime + Developer ID notarization, ships cleanly inside `RectoPDF.app/Contents/Helpers/`.
   * **Option B (Fastest MVP — Embedded/Managed `uv` + `mlx-vlm` helper):** Faster to get running (days instead of ~1–2 weeks), but harder to sandbox, code-sign, and notarize cleanly for macOS distribution.
2. **DocLang Typesetting Engine (for beautiful rendering + Save As PDF):**
   * **Option A (Recommended — DocLang → Typst AST / `typst` crate in Rust):** Typst is pure Rust, Apache 2.0, already solves **beautiful book-grade typography, hyphenation, multi-span tables, LaTeX-equivalent math equations, footnotes, headers/footers, and direct vector PDF + PNG/SVG rendering** with exact character/glyph positions! A `recto-doclang` → Typst bridge avoids spending months building a custom LaTeX math & OTSL table layout engine from scratch.
   * **Option B (Custom Rust layout via `parley` + `tiny-skia` + `krilla`):** Full control and smaller dependency tree, but requires implementing OTSL table layout, page breaking, and LaTeX math rendering ourselves.
3. **Searchable PDF Engine:**
   * **Recommended:** Replace Tesseract in `SPEC.md` with **Apple Vision (`VNRecognizeTextRequest`)** on macOS for word-level invisible text layers (0 MB weights, 0.17 s/pg, 170 MiB), paired with **Docling V2** for structured OCR / DocLang / Digital PDF.
