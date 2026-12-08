//! Safe, injection-proof DocLang AST → Typst source emitter (A4, Libertinus Serif + clean sans headings).

use crate::formula::convert_latex;
use crate::limits::Limits;
use crate::otsl::{CellKind, TableGrid};
use crate::xml::{Block, DocLangDoc, Inline, inlines_empty, inlines_to_plain};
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

    // Extract first running page header / footer if the document has single-page furniture.
    let _ = writeln!(
        out,
        r##"#set page(
  paper: "a4",
  margin: (top: 22mm, bottom: 22mm, left: 22mm, right: 22mm),
)
#set text(
  font: ("Libertinus Serif", "New Computer Modern"),
  size: 10.5pt,
  fill: rgb("#1c1e21"),
  hyphenate: true,
)
#set par(
  justify: true,
  leading: 0.65em,
  spacing: 0.95em,
)
#show heading: set text(font: ({heading_font}), fill: rgb("#111315"), weight: "bold", hyphenate: false)
#show heading: set par(justify: false)
#show heading: set block(sticky: true)
#show heading.where(level: 1): it => block(above: 1.5em, below: 0.8em, {{
  set text(size: 16.5pt)
  it
  v(-0.35em)
  line(length: 100%, stroke: 0.6pt + rgb("#d0d7de"))
}})
#show heading.where(level: 2): it => block(above: 1.35em, below: 0.55em, text(size: 13pt, it))
#show heading.where(level: 3): it => block(above: 1.15em, below: 0.45em, text(size: 11.2pt, it))
#show heading.where(level: 4): it => block(above: 1.0em, below: 0.4em, text(size: 10.5pt, it))
#show raw.where(block: true): it => block(
  width: 100%,
  fill: rgb("#f6f8fa"),
  stroke: 0.5pt + rgb("#d8dee4"),
  radius: 3pt,
  inset: (x: 10pt, y: 8pt),
  breakable: true,
  text(font: "DejaVu Sans Mono", size: 8.5pt, fill: rgb("#1f2328"), it),
)
#show raw.where(block: false): it => box(
  fill: rgb("#f3f4f6"),
  inset: (x: 3pt, y: 0pt),
  outset: (y: 2pt),
  radius: 2pt,
  text(font: "DejaVu Sans Mono", size: 9pt, it),
)
#show math.equation: set text(font: "New Computer Modern Math")
#let zws = sym.zws
#let textmath(body) = text(font: "Libertinus Serif", style: "normal", body)
#let textrm(body) = text(font: "Libertinus Serif", style: "normal", body)
#let textbf(body) = text(font: "Libertinus Serif", weight: "bold", body)
#let textit(body) = text(font: "Libertinus Serif", style: "italic", body)
#let texttt(body) = text(font: "DejaVu Sans Mono", size: 9pt, body)
#let dl_checkbox(checked) = box(
  baseline: 12%,
  width: 0.85em,
  height: 0.85em,
  stroke: 0.75pt + rgb("#24292f"),
  radius: 1.2pt,
  fill: if checked {{ rgb("#1f6feb") }} else {{ white }},
  align(center + horizon, if checked {{ text(fill: white, size: 0.68em, weight: "bold")[✓] }} else {{ [] }})
)
#let dl_furniture(body) = block(
  above: 0.3em,
  below: 0.7em,
  text(size: 8.5pt, fill: rgb("#57606a"), body),
)
#let dl_footnote(body) = block(
  above: 0.9em,
  below: 0.4em,
  {{
    line(length: 32%, stroke: 0.45pt + rgb("#8c959f"))
    v(0.2em)
    text(size: 8.5pt, fill: rgb("#424a53"), body)
  }}
)
"##
    );

    let mut ctx = EmitCtx {
        out: &mut out,
        assets,
        limits,
        opts,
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

struct EmitCtx<'a> {
    out: &'a mut String,
    assets: &'a BTreeMap<String, Vec<u8>>,
    limits: &'a Limits,
    opts: &'a EmitOptions,
    formula_idx: usize,
    formula_fallbacks: usize,
}

impl EmitCtx<'_> {
    fn emit_block(&mut self, block: &Block, next_is_page_end: bool) {
        match block {
            Block::Heading { level, content } => {
                let lvl = (*level).clamp(1, 6);
                let _ = write!(self.out, "\n#heading(level: {lvl})[");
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
                            let _ = write!(self.out, "*{}* ", escape_typst_content(marker));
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
                        .push_str("  v(0.4em)\n  align(center, text(size: 9.2pt, style: \"italic\", fill: rgb(\"#424a53\"))[");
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
                    .push_str("\n#block(above: 0pt, below: 0.9em, width: 100%, {\n  text(size: 8.5pt, fill: rgb(\"#57606a\"))[");
                self.emit_inlines(content);
                self.out
                    .push_str("]\n  v(-0.35em)\n  line(length: 100%, stroke: 0.4pt + rgb(\"#d8dee4\"))\n})\n");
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
        self.out.push_str("\n#block(above: 0.9em, below: 1.0em, {\n");
        if !inlines_empty(caption) {
            self.out.push_str("  text(size: 9.5pt, weight: \"semibold\", fill: rgb(\"#24292f\"))[");
            self.emit_inlines(caption);
            self.out.push_str("]\n  v(0.4em)\n");
        }
        self.out.push_str("  set text(size: 9.2pt)\n  set par(justify: false, leading: 0.5em)\n");
        let _ = writeln!(
            self.out,
            "  table(\n    columns: {},\n    stroke: 0.5pt + rgb(\"#cbd2d9\"),\n    inset: (x: 6pt, y: 5pt),\n    align: horizon,",
            grid.cols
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

        self.out.push_str("\n#block(above: 0.7em, below: 0.7em, width: 100%, {\n");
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
                    let _ = write!(self.out, "#dl_checkbox({}) ", if *selected { "true" } else { "false" });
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

#[allow(dead_code)]
pub fn plain_summary(doc: &DocLangDoc) -> String {
    let mut out = String::new();
    for b in &doc.blocks {
        match b {
            Block::Heading { content, .. } | Block::Paragraph { content } => {
                out.push_str(&inlines_to_plain(content));
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}
