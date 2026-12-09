//! Safe, injection-proof DocLang AST → Typst source emitter (A4, Libertinus Serif + clean sans headings).

use crate::formula::convert_latex;
use crate::limits::Limits;
use crate::otsl::{CellKind, TableGrid};
use crate::xml::{BBox, Block, DocLangDoc, Inline, inlines_empty, inlines_to_plain};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Styling and rendering knobs for DocLang emission.
#[derive(Clone, Debug, Default)]
pub struct EmitOptions {
    /// Disable Typst math rendering for specific formula indices (used on error fallback).
    pub fallback_formulas: BTreeSet<usize>,
    /// Disable ALL Typst math rendering (whole-document safety fallback).
    pub all_formulas_fallback: bool,
    /// Use macOS sans-serif heading font if loaded in `World`.
    pub has_sans_headings: bool,
}

/// Output of Typst markup emission.
#[derive(Clone, Debug)]
pub struct EmittedTypst {
    pub source: String,
    pub formula_count: usize,
    pub formula_fallbacks: usize,
}

/// Emits a self-contained, injection-safe Typst source document from `doc`.
pub fn emit_typst(doc: &DocLangDoc, assets: &BTreeMap<String, Vec<u8>>, limits: &Limits, opts: &EmitOptions) -> EmittedTypst {
    let mut out = String::with_capacity(8192);
    let heading_font = if opts.has_sans_headings {
        "\"Helvetica Neue\", \"Libertinus Serif\""
    } else {
        "\"Libertinus Serif\""
    };

    // Document metadata (for PDF title & clean reader tab display).
    if let Some(title) = &doc.title {
        let _ = writeln!(out, "#set document(title: {})", typst_string(title));
    }

    let heading_levels = resolve_heading_levels(&doc.blocks);
    write_stylesheet(&mut out, heading_font);

    let mut ctx = EmitCtx {
        out: &mut out,
        assets,
        limits,
        opts,
        heading_levels: &heading_levels,
        heading_idx: 0,
        formula_idx: 0,
        formula_fallbacks: 0,
    };

    for (idx, block) in doc.blocks.iter().enumerate() {
        let next_is_page_end = matches!(doc.blocks.get(idx + 1), None | Some(Block::PageBreak));
        ctx.emit_block(block, next_is_page_end);
    }

    let formula_count = ctx.formula_idx;
    let formula_fallbacks = ctx.formula_fallbacks;
    EmittedTypst {
        source: out,
        formula_count,
        formula_fallbacks,
    }
}

/// Emits the single centralized document-wide Typst stylesheet (page geometry, body/heading/list/code
/// typography, and MiTeX math shims).
fn write_stylesheet(out: &mut String, heading_font: &str) {
    let _ = writeln!(
        out,
        r##"#set page(
  paper: "a4",
  margin: (top: 18mm, bottom: 18mm, left: 18mm, right: 18mm),
)
#set text(
  font: ("Libertinus Serif", "New Computer Modern"),
  size: 11.5pt,
  fill: rgb("#1c1e21"),
  hyphenate: true,
)
#set par(
  justify: true,
  leading: 0.65em,
  spacing: 0.92em,
)
#set list(spacing: 0.55em, body-indent: 0.55em)
#set enum(spacing: 0.55em, body-indent: 0.55em)
#show heading: set text(font: ({heading_font}), fill: rgb("#0d1117"), weight: "bold", hyphenate: false)
#show heading: set par(justify: false, leading: 0.55em)
#show heading: set block(sticky: true)
#show heading.where(level: 1): it => block(
  width: 100%,
  sticky: true,
  above: 16pt,
  below: 12pt,
  {{
    set text(size: 19pt, tracking: -0.015em, fill: rgb("#0d1117"))
    it.body
    v(0.32em)
    line(length: 100%, stroke: 0.75pt + rgb("#d0d7de"))
  }},
)
#show heading.where(level: 2): it => block(
  width: 100%,
  sticky: true,
  above: 15pt,
  below: 9.5pt,
  text(size: 14.5pt, tracking: -0.01em, fill: rgb("#111315"), it.body),
)
#show heading.where(level: 3): it => block(
  width: 100%,
  sticky: true,
  above: 12pt,
  below: 7.5pt,
  text(size: 12.2pt, fill: rgb("#24292f"), it.body),
)
#show heading.where(level: 4): it => block(
  width: 100%,
  sticky: true,
  above: 10pt,
  below: 6pt,
  text(size: 11.5pt, fill: rgb("#24292f"), it.body),
)
#show raw.where(block: true): it => block(
  width: 100%,
  fill: rgb("#f6f8fa"),
  stroke: 0.5pt + rgb("#d8dee4"),
  radius: 4pt,
  inset: (x: 12pt, y: 10pt),
  breakable: true,
  {{
    set par(leading: 0.62em)
    text(font: "DejaVu Sans Mono", size: 9.8pt, fill: rgb("#1f2328"), it)
  }},
)
#show raw.where(block: false): it => box(
  fill: rgb("#f3f4f6"),
  inset: (x: 3.5pt, y: 0pt),
  outset: (y: 2pt),
  radius: 2pt,
  text(font: "DejaVu Sans Mono", size: 9.8pt, it),
)
#show math.equation: set text(font: "New Computer Modern Math")
#let zws = sym.zws
#let textmath(body) = text(font: "Libertinus Serif", style: "normal", body)
#let textrm(body) = text(font: "Libertinus Serif", style: "normal", body)
#let textbf(body) = text(font: "Libertinus Serif", weight: "bold", body)
#let textit(body) = text(font: "Libertinus Serif", style: "italic", body)
#let texttt(body) = text(font: "DejaVu Sans Mono", size: 9.8pt, body)
#let operatorname(body) = math.upright(body)
#let negthinspace = h(-1em / 6)
#let mitexsqrt(..args) = if args.pos().len() >= 2 {{ math.root(args.pos().at(0), args.pos().at(1)) }} else {{ math.sqrt(args.pos().at(0, default: [])) }}
#let mitexdisplay(body) = math.display(body)
#let mitexinline(body) = math.inline(body)
#let boldsymbol(body) = math.bold(body)
#let mathbb(body) = math.bb(body)
#let mathcal(body) = math.cal(body)
#let mathfrak(body) = math.frak(body)
#let pmatrix(..args) = math.mat(delim: "(", ..args)
#let bmatrix(..args) = math.mat(delim: "[", ..args)
#let Bmatrix(..args) = math.mat(delim: "{{", ..args)
#let vmatrix(..args) = math.mat(delim: "|", ..args)
#let Vmatrix(..args) = math.mat(delim: "||", ..args)
#let dl_checkbox(checked) = box(
  baseline: 14%,
  width: 0.9em,
  height: 0.9em,
  stroke: 0.8pt + rgb("#24292f"),
  radius: 1.5pt,
  fill: if checked {{ rgb("#1f6feb") }} else {{ white }},
  align(center + horizon, if checked {{ text(fill: white, size: 0.7em, weight: "bold")[✓] }} else {{ [] }})
)
#let dl_furniture(body) = block(
  above: 0.35em,
  below: 0.7em,
  text(size: 9.2pt, fill: rgb("#57606a"), body),
)
#let dl_footnote(body) = block(
  above: 1.0em,
  below: 0.45em,
  {{
    line(length: 32%, stroke: 0.5pt + rgb("#8c959f"))
    v(0.25em)
    text(size: 9.2pt, fill: rgb("#424a53"), body)
  }}
)
"##
    );
}

struct EmitCtx<'a> {
    out: &'a mut String,
    assets: &'a BTreeMap<String, Vec<u8>>,
    limits: &'a Limits,
    opts: &'a EmitOptions,
    heading_levels: &'a [u8],
    heading_idx: usize,
    formula_idx: usize,
    formula_fallbacks: usize,
}

impl EmitCtx<'_> {
    fn emit_block(&mut self, block: &Block, next_is_page_end: bool) {
        match block {
            Block::Heading { level, content, .. } => {
                let resolved = self.heading_levels.get(self.heading_idx).copied().unwrap_or_else(|| (*level).clamp(1, 6));
                self.heading_idx += 1;
                let _ = write!(self.out, "\n#heading(level: {resolved})[");
                self.emit_inlines(content);
                self.out.push_str("]\n");
            }
            Block::Paragraph { content } => {
                self.out.push('\n');
                self.emit_inlines(content);
                self.out.push('\n');
            }
            Block::List { ordered, items } => {
                self.out.push('\n');
                let fn_name = if *ordered { "enum" } else { "list" };
                let _ = writeln!(self.out, "#{fn_name}(");
                for item in items {
                    self.out.push_str("  [");
                    if let Some(marker) = &item.marker {
                        // Only show non-standard markers when unordered, or let Typst number cleanly.
                        let is_trivial_bullet = matches!(marker.as_str(), "•" | "-" | "*" | "·" | "▪" | "◦");
                        if !*ordered && !is_trivial_bullet {
                            let _ = write!(self.out, "#strong[{}] ", escape_typst_content(marker));
                        }
                    }
                    self.emit_inlines(&item.content);
                    for nested in &item.nested {
                        self.emit_block(nested, false);
                    }
                    self.out.push_str("],\n");
                }
                self.out.push_str(")\n");
            }
            Block::Table { caption, grid } => {
                self.emit_table(caption, grid);
            }
            Block::Formula { latex, caption } => {
                self.emit_display_formula(latex, caption);
            }
            Block::Code { language, text, caption } => {
                self.out.push_str("\n#block(breakable: true, {\n");
                let lang = language
                    .as_deref()
                    .filter(|s| *s != "undefined" && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#')))
                    .unwrap_or("");
                let _ = writeln!(
                    self.out,
                    "  raw({}, block: true, lang: {})",
                    typst_string(text.trim_matches('\n')),
                    if lang.is_empty() { "none".to_owned() } else { typst_string(lang) }
                );
                if !inlines_empty(caption) {
                    self.out
                        .push_str("  v(0.35em)\n  align(center, text(size: 9pt, style: \"italic\", fill: rgb(\"#424a53\"))[");
                    self.emit_inlines(caption);
                    self.out.push_str("])\n");
                }
                self.out.push_str("})\n");
            }
            Block::Picture {
                label, src, caption, tabular, ..
            } => {
                self.out.push_str("\n#block(breakable: false, above: 1.0em, below: 1.0em, width: 100%, {\n");
                let has_asset = src.as_deref().is_some_and(|p| self.assets.contains_key(p));
                if let (true, Some(asset_path)) = (has_asset, src.as_deref()) {
                    let _ = writeln!(
                        self.out,
                        "  align(center, image({}, fit: \"contain\", width: auto, height: auto))",
                        typst_string(asset_path)
                    );
                } else if let Some(grid) = tabular {
                    self.out.push_str("})\n");
                    self.emit_table(caption, grid);
                    return;
                } else {
                    let kind = label
                        .as_deref()
                        .filter(|l| *l != "undefined" && *l != "other")
                        .unwrap_or("figure")
                        .replace('_', " ");
                    let _ = writeln!(
                        self.out,
                        "  align(center, rect(width: 85%, inset: 14pt, radius: 4pt, fill: rgb(\"#f6f8fa\"), stroke: (paint: rgb(\"#cbd2d9\"), thickness: 0.75pt, dash: \"dashed\"), text(size: 9pt, fill: rgb(\"#57606a\"))[[Embedded {}: not included in standalone .dclg]]))",
                        escape_typst_content(&kind)
                    );
                }
                if !inlines_empty(caption) {
                    self.out
                        .push_str("  v(0.45em)\n  align(center, text(size: 10pt, style: \"italic\", fill: rgb(\"#424a53\"))[");
                    self.emit_inlines(caption);
                    self.out.push_str("])\n");
                }
                self.out.push_str("})\n");
            }
            Block::Footnote { content } => {
                self.out.push_str("\n#dl_footnote[");
                self.emit_inlines(content);
                self.out.push_str("]\n");
            }
            Block::PageHeader { content } => {
                self.out
                    .push_str("\n#block(above: 0pt, below: 1.2em, width: 100%, {\n  text(size: 9pt, fill: rgb(\"#57606a\"))[");
                self.emit_inlines(content);
                self.out
                    .push_str("]\n  v(0.2em)\n  line(length: 100%, stroke: 0.45pt + rgb(\"#d8dee4\"))\n})\n");
            }
            Block::PageFooter { content } => {
                if next_is_page_end {
                    self.out.push_str("\n#v(1fr)");
                }
                self.out.push_str("\n#align(center, dl_furniture[");
                self.emit_inlines(content);
                self.out.push_str("])\n");
            }
            Block::PageBreak => {
                self.out.push_str("\n#pagebreak(weak: true)\n");
            }
        }
    }

    fn emit_table(&mut self, caption: &[Inline], grid: &TableGrid) {
        if grid.cols == 0 || grid.rows == 0 {
            return;
        }
        self.out.push_str("\n#block(width: 100%, above: 0.9em, below: 1.1em, {\n");
        if !inlines_empty(caption) {
            self.out.push_str("  text(size: 10.2pt, weight: \"semibold\", fill: rgb(\"#24292f\"))[");
            self.emit_inlines(caption);
            self.out.push_str("]\n  v(0.45em)\n");
        }
        let cols_spec = table_columns_spec(grid);
        self.out.push_str("  set text(size: 10pt)\n  set par(justify: false, leading: 0.55em)\n");
        let _ = writeln!(
            self.out,
            "  table(\n    columns: {cols_spec},\n    stroke: 0.5pt + rgb(\"#cbd2d9\"),\n    inset: (x: 8pt, y: 6pt),\n    align: horizon,",
        );

        let emit_cell = |this: &mut Self, cell: &crate::otsl::GridCell, indent: &str| {
            let mut attrs = Vec::new();
            if cell.colspan > 1 {
                attrs.push(format!("colspan: {}", cell.colspan));
            }
            if cell.rowspan > 1 {
                attrs.push(format!("rowspan: {}", cell.rowspan));
            }
            if cell.kind.is_header() {
                attrs.push("fill: rgb(\"#f0f3f6\")".to_owned());
                if cell.kind == CellKind::ColumnHeader || cell.kind == CellKind::CornerHeader {
                    attrs.push("align: center + horizon".to_owned());
                }
            }
            let _ = write!(this.out, "{indent}table.cell({})[", attrs.join(", "));
            if cell.kind.is_header() {
                this.out.push_str("#strong[");
                this.emit_inlines(&cell.content);
                this.out.push(']');
            } else {
                this.emit_inlines(&cell.content);
            }
            this.out.push_str("],\n");
        };

        if grid.header_rows > 0 {
            self.out.push_str("    table.header(\n");
            for cell in grid.cells.iter().filter(|c| c.row < grid.header_rows) {
                emit_cell(self, cell, "      ");
            }
            self.out.push_str("    ),\n");
            for cell in grid.cells.iter().filter(|c| c.row >= grid.header_rows) {
                emit_cell(self, cell, "    ");
            }
        } else {
            for cell in &grid.cells {
                emit_cell(self, cell, "    ");
            }
        }

        self.out.push_str("  )\n})\n");
    }

    fn emit_display_formula(&mut self, latex: &str, caption: &[Inline]) {
        let idx = self.formula_idx;
        self.formula_idx += 1;
        let use_fallback = self.opts.all_formulas_fallback || self.opts.fallback_formulas.contains(&idx);
        let conv = if use_fallback { None } else { Some(convert_latex(latex, self.limits)) };

        self.out.push_str("\n#block(above: 0.9em, below: 0.9em, width: 100%, {\n");
        if let Some(c) = conv
            && let Some(math_body) = c.typst_math
        {
            if let Some(tag) = c.tag {
                let _ = writeln!(
                    self.out,
                    "  grid(columns: (1fr, auto), align: (center + horizon, right + horizon), [$ {math_body} $], [({})])",
                    escape_typst_content(&tag)
                );
            } else {
                let _ = writeln!(self.out, "  align(center, $ {math_body} $)");
            }
        } else {
            self.formula_fallbacks += 1;
            let _ = writeln!(
                self.out,
                "  align(center, block(fill: rgb(\"#f8f9fa\"), inset: (x: 10pt, y: 6pt), radius: 3pt, text(font: \"Libertinus Serif\", style: \"italic\", size: 10.5pt)[{}]))",
                escape_typst_content(latex.trim())
            );
        }
        if !inlines_empty(caption) {
            self.out
                .push_str("  v(0.3em)\n  align(center, text(size: 9pt, style: \"italic\", fill: rgb(\"#424a53\"))[");
            self.emit_inlines(caption);
            self.out.push_str("])\n");
        }
        self.out.push_str("})\n");
    }

    fn emit_inlines(&mut self, inlines: &[Inline]) {
        for item in inlines {
            match item {
                Inline::Text(t) => self.out.push_str(&escape_typst_content(t)),
                Inline::Bold(v) => {
                    self.out.push_str("#strong[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Italic(v) => {
                    self.out.push_str("#emph[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Underline(v) => {
                    self.out.push_str("#underline[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Strikethrough(v) => {
                    self.out.push_str("#strike[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Superscript(v) => {
                    self.out.push_str("#super[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Subscript(v) => {
                    self.out.push_str("#sub[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Handwriting(v) => {
                    self.out.push_str("#text(style: \"italic\", fill: rgb(\"#2d3748\"))[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Rtl(v) => {
                    self.out.push_str("#text(dir: rtl)[");
                    self.emit_inlines(v);
                    self.out.push(']');
                }
                Inline::Code(s) => {
                    let _ = write!(self.out, "#raw({})", typst_string(s));
                }
                Inline::Formula(latex) => {
                    let idx = self.formula_idx;
                    self.formula_idx += 1;
                    let use_fallback = self.opts.all_formulas_fallback || self.opts.fallback_formulas.contains(&idx);
                    if !use_fallback {
                        let conv = convert_latex(latex, self.limits);
                        if let Some(math_body) = conv.typst_math {
                            let _ = write!(self.out, "${math_body}$");
                            continue;
                        }
                    }
                    self.formula_fallbacks += 1;
                    let _ = write!(self.out, "#emph[{}]", escape_typst_content(latex.trim()));
                }
                Inline::Checkbox { selected } => {
                    let _ = write!(self.out, "#dl_checkbox({})#h(0.35em)", if *selected { "true" } else { "false" });
                }
                Inline::LineBreak => self.out.push_str("\\\n"),
            }
        }
    }
}

/// Escapes every Typst markup metacharacter so untrusted document text can never become Typst code.
pub fn escape_typst_content(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '#' | '$' | '[' | ']' | '<' | '>' | '@' | '*' | '_' | '`' | '/' | '~' | '=' | '-' | '+' => {
                out.push('\\');
                out.push(ch);
            }
            // Strip ASCII control chars other than tab/newline.
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Encodes a Rust string as a safe Typst string literal `"..."`.
pub fn typst_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Resolves visual heading levels (`1..=6`) for every `Block::Heading` in `blocks`.
///
/// First normalizes levels so a document whose smallest explicit level is `> 1` (common in OCR
/// output that emits `level="2"` for every title) starts at `1`. When `<location>` bounding boxes
/// are present, refines flat or mis-tagged headings using estimated single-line visual height so
/// major titles become H1 and visibly smaller section headings nest under them as H2.
pub fn resolve_heading_levels(blocks: &[Block]) -> Vec<u8> {
    struct HeadingMeta {
        xml_level: u8,
        page: usize,
        line_h: Option<f32>,
    }

    let mut metas = Vec::new();
    let mut page = 0usize;
    for block in blocks {
        match block {
            Block::PageBreak => page += 1,
            Block::Heading { level, content, bbox } => {
                let chars = inlines_to_plain(content).trim().chars().count();
                let line_h = bbox.and_then(|b| estimate_heading_line_height(b, chars));
                metas.push(HeadingMeta {
                    xml_level: (*level).clamp(1, 6),
                    page,
                    line_h,
                });
            }
            _ => {}
        }
    }
    if metas.is_empty() {
        return Vec::new();
    }

    let min_xml = metas.iter().map(|m| m.xml_level).min().unwrap_or(1);
    let doc_max_h = metas.iter().filter_map(|m| m.line_h).fold(0.0f32, f32::max);
    if doc_max_h <= 0.0 {
        return metas.iter().map(|m| (m.xml_level - min_xml + 1).clamp(1, 6)).collect();
    }

    let mut page_max_h = vec![0.0f32; page + 1];
    for m in &metas {
        if let Some(lh) = m.line_h {
            page_max_h[m.page] = page_max_h[m.page].max(lh);
        }
    }

    metas
        .iter()
        .map(|m| {
            let mut lvl = (m.xml_level - min_xml + 1).clamp(1, 6);
            if let Some(lh) = m.line_h {
                let pmax = page_max_h[m.page];
                if lvl == 1 && ((pmax > 0.0 && lh < pmax * 0.78) || lh < doc_max_h * 0.55) {
                    lvl = 2;
                } else if lvl > 1 && lh >= doc_max_h * 0.80 && lh >= pmax * 0.95 {
                    lvl = 1;
                }
            }
            lvl
        })
        .collect()
}

fn estimate_heading_line_height(bbox: BBox, char_count: usize) -> Option<f32> {
    let w = bbox.x1.saturating_sub(bbox.x0);
    let h = bbox.y1.saturating_sub(bbox.y0);
    if w == 0 || h == 0 {
        return None;
    }
    let chars = char_count.max(1) as f32;
    let est_lines = (0.5 * chars * (h as f32) / (w as f32)).sqrt().round().clamp(1.0, 6.0);
    Some((h as f32) / est_lines)
}

/// Computes Typst `table(columns: ...)` track sizing from cell content lengths so tables span the
/// full content width cleanly without cramping short code/numeric columns.
fn table_columns_spec(grid: &TableGrid) -> String {
    if grid.cols <= 1 {
        return "(1fr,)".to_owned();
    }
    let mut col_chars = vec![0usize; grid.cols];
    for cell in &grid.cells {
        if cell.colspan == 1 && cell.col < grid.cols {
            let len = inlines_to_plain(&cell.content).trim().chars().count();
            col_chars[cell.col] = col_chars[cell.col].max(len);
        }
    }
    let has_wide = col_chars.iter().any(|&c| c > 12);
    if !has_wide {
        if grid.cols <= 6 {
            let tracks = vec!["1fr"; grid.cols].join(", ");
            return format!("({tracks})");
        }
        return grid.cols.to_string();
    }
    let tracks: Vec<String> = col_chars
        .iter()
        .map(|&c| {
            if c <= 12 {
                "auto".to_owned()
            } else {
                let weight = (c.min(60) / 10).max(1);
                format!("{weight}fr")
            }
        })
        .collect();
    format!("({})", tracks.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::parse_doclang;

    /// Catches Docling-style flat/shifted heading levels (`level="2"` titles + `level="2"` tiny
    /// subheadings + `level="3"` large page titles) failing to resolve to a clean H1/H2 hierarchy.
    #[test]
    fn resolves_heading_levels_from_location_bboxes() {
        let xml = r#"<doclang version="0.11">
          <heading level="2"><location value="38"/><location value="40"/><location value="457"/><location value="64"/>1. Main Memo Title</heading>
          <heading level="3"><location value="41"/><location value="142"/><location value="237"/><location value="157"/>1.1 Subheading</heading>
          <page_break/>
          <heading level="2"><location value="109"/><location value="34"/><location value="415"/><location value="50"/>Adaptive Vision Token Routing</heading>
          <heading level="2"><location value="43"/><location value="145"/><location value="92"/><location value="151"/>1. Introduction</heading>
          <page_break/>
          <heading level="3"><location value="37"/><location value="31"/><location value="387"/><location value="52"/>3. Visual Elements</heading>
          <page_break/>
          <heading level="2"><location value="52"/><location value="30"/><location value="401"/><location value="48"/>DOCUMENT INTAKE FORM</heading>
          <heading level="2"><location value="48"/><location value="141"/><location value="206"/><location value="151"/>Itemized Allocation</heading>
        </doclang>"#;
        let doc = parse_doclang(xml, &Limits::default()).expect("parse");
        let levels = resolve_heading_levels(&doc.blocks);
        assert_eq!(levels, vec![1, 2, 1, 2, 1, 1, 2]);
    }

    /// Catches hand-authored DocLang without `<location>` losing its explicit hierarchy or failing
    /// to normalize documents whose top heading starts at `level="2"`.
    #[test]
    fn preserves_explicit_levels_without_locations_and_handles_degenerate_bboxes() {
        let explicit = r#"<doclang><heading level="1">Top</heading><heading level="2">Mid</heading><heading level="3">Leaf</heading></doclang>"#;
        let doc1 = parse_doclang(explicit, &Limits::default()).expect("parse");
        assert_eq!(resolve_heading_levels(&doc1.blocks), vec![1, 2, 3]);

        let shifted = r#"<doclang><heading level="2">Top</heading><heading level="3">Sub</heading></doclang>"#;
        let doc2 = parse_doclang(shifted, &Limits::default()).expect("parse");
        assert_eq!(resolve_heading_levels(&doc2.blocks), vec![1, 2]);

        // Inverted / zero-area bbox must never panic.
        assert_eq!(
            estimate_heading_line_height(
                BBox {
                    x0: 100,
                    y0: 50,
                    x1: 50,
                    y1: 50
                },
                20
            ),
            None
        );
        // Wrapped 2-line heading (80 chars in 380x40) yields ~20 line height instead of 40.
        let lh = estimate_heading_line_height(
            BBox {
                x0: 40,
                y0: 30,
                x1: 420,
                y1: 70,
            },
            80,
        )
        .expect("line_h");
        assert!((lh - 20.0).abs() < 0.1, "expected ~20.0, got {lh}");
    }

    /// Catches narrow tables collapsing to a postage stamp or short numeric columns getting cramped.
    #[test]
    fn sizes_table_columns_proportionally_for_full_width() {
        let compact = r#"<doclang><table>
          <ched/>Mode<ched/>Weights<ched/>Peak RAM<ched/>Score<nl/>
          <fcel/>BF16<fcel/>1.09 GB<fcel/>1.85 GB<fcel/>94.0%<nl/>
        </table></doclang>"#;
        let doc_compact = parse_doclang(compact, &Limits::default()).expect("parse");
        let emitted_compact = emit_typst(&doc_compact, &BTreeMap::new(), &Limits::default(), &EmitOptions::default());
        assert!(emitted_compact.source.contains("columns: (1fr, 1fr, 1fr, 1fr),"));

        let mixed = r#"<doclang><table>
          <ched/>Code<ched/>Description<ched/>Qty<nl/>
          <fcel/>HW-01<fcel/>Mac mini Apple M4 (16 GB Unified Memory)<fcel/>2<nl/>
        </table></doclang>"#;
        let doc_mixed = parse_doclang(mixed, &Limits::default()).expect("parse");
        let emitted_mixed = emit_typst(&doc_mixed, &BTreeMap::new(), &Limits::default(), &EmitOptions::default());
        assert!(emitted_mixed.source.contains("columns: (auto, 4fr, auto),"));
    }

    /// Catches Typst H1 show-rule changes accidentally dropping PDF `/Outlines` bookmarks.
    #[test]
    fn compiled_pdf_retains_pdf_outlines_for_resolved_headings() {
        let xml = r#"<doclang version="0.11">
          <heading level="2"><location value="38"/><location value="40"/><location value="457"/><location value="64"/>Chapter One</heading>
          <text>Body prose.</text>
          <heading level="2"><location value="43"/><location value="145"/><location value="150"/><location value="152"/>Section Detail</heading>
        </doclang>"#;
        let res = crate::compile_bytes(xml.as_bytes(), &Limits::default()).expect("compile");
        assert!(res.pdf.windows(b"/Outlines".len()).any(|w| w == b"/Outlines"), "PDF must include /Outlines");
        assert!(
            res.pdf.windows(b"Chapter One".len()).any(|w| w == b"Chapter One")
                || res
                    .pdf
                    .windows(b"C\x00h\x00a\x00p\x00t\x00e\x00r".len())
                    .any(|w| w == b"C\x00h\x00a\x00p\x00t\x00e\x00r"),
            "PDF outline must contain H1 heading text"
        );
    }

    /// Catches `<code class="inline">` inside a `<list>` item being lifted out into a nested block code card.
    #[test]
    fn keeps_inline_code_inside_list_items_inline() {
        let xml = r#"<doclang><list><ldiv/>Run <code class="inline">recto open</code> now.</list></doclang>"#;
        let doc = parse_doclang(xml, &Limits::default()).expect("parse");
        let emitted = emit_typst(&doc, &BTreeMap::new(), &Limits::default(), &EmitOptions::default());
        assert!(emitted.source.contains(r#"#raw("recto open")"#), "expected inline #raw: {}", emitted.source);
        assert!(
            !emitted.source.contains(r#"raw("recto open", block: true"#),
            "inline code in list must not emit a block code card: {}",
            emitted.source
        );
    }

    /// Catches common LaTeX operator macros (`\operatorname{...}`, `\dots`, `\!`, `\,`) triggering
    /// whole-document formula fallback instead of rendering native Typst math.
    #[test]
    fn compiles_operatorname_and_standard_latex_math_without_fallback() {
        let xml = r#"<doclang>
          <text>Levels <formula>l_i \in \{1, \dots, 6\}</formula> and height <formula>\hat{h}_i</formula>.</text>
          <formula><![CDATA[\begin{aligned}L_i &= \operatorname{clamp}\!\left(\operatorname{round}\!\left(\sqrt{\frac{0.5 \, n_i \, (y_1 - y_0)}{x_1 - x_0}}\right),\, 1,\, 6\right) \\ \hat{h}_i &= \frac{y_1 - y_0}{L_i}\end{aligned}\tag{1}]]></formula>
          <formula><![CDATA[\text{Score} = 1 - \frac{\sum_{m=1}^{M} \operatorname{EditDist}(R_m, H_m)}{\sum_{m=1}^{M} |R_m|}\tag{2}]]></formula>
        </doclang>"#;
        let doc = parse_doclang(xml, &Limits::default()).expect("parse");
        let emitted = emit_typst(&doc, &BTreeMap::new(), &Limits::default(), &EmitOptions::default());
        let res = crate::compile_bytes(xml.as_bytes(), &Limits::default()).expect("compile");
        assert_eq!(res.formula_fallbacks, 0, "expected zero formula fallbacks; emitted:\n{}", emitted.source);
    }
}
