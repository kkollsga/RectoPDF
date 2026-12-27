//! Seeded hostile-input fuzz smoke tests for `recto-doclang` parsers (Rule 6: parsers get fuzzed).
//!
//! Covers `.dclg` XML parsing (`xml::parse_doclang`), OTSL table grid building (`otsl::build_grid`),
//! `.dclx` ZIP archive unpacking & path normalization (`archive::load_package`, `archive::normalize_archive_path`),
//! LaTeX formula conversion (`formula::convert_latex`), and Typst emission (`emit::emit_typst`).
//! Deterministic xorshift64 PRNG so any failure reproduces identically across machines.

use recto_doclang::archive::{load_package, normalize_archive_path};
use recto_doclang::emit::{EmitOptions, emit_typst};
use recto_doclang::formula::convert_latex;
use recto_doclang::otsl::{CellKind, OtslToken, build_grid};
use recto_doclang::xml::parse_doclang;
use recto_doclang::{Limits, compile_bytes};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound <= 1 { 0 } else { (self.next_u64() as usize) % bound }
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() & 0xff) as u8
    }

    fn mutate(&mut self, buf: &mut Vec<u8>, max_len: usize) {
        let ops = 1 + self.below(4);
        for _ in 0..ops {
            match self.below(6) {
                0 if !buf.is_empty() => {
                    let i = self.below(buf.len());
                    buf[i] ^= 1u8 << (self.below(8) as u8);
                }
                1 if !buf.is_empty() => {
                    let i = self.below(buf.len());
                    buf[i] = self.byte();
                }
                2 if buf.len() < max_len => {
                    let i = self.below(buf.len() + 1);
                    let tokens: &[&[u8]] = &[
                        b"<",
                        b">",
                        b"/>",
                        b"</",
                        b"&",
                        b"<!--",
                        b"<![CDATA[",
                        b"<!DOCTYPE",
                        b"../",
                        b"\\",
                        b"\0",
                        b"#read",
                        b"\\iftypst",
                        b"<lcel/>",
                        b"<ucel/>",
                        b"<xcel/>",
                        b"<nl/>",
                        b"<fcel/>",
                        b"{",
                        b"}",
                        b"$",
                    ];
                    let tok = tokens[self.below(tokens.len())];
                    if buf.len() + tok.len() <= max_len {
                        buf.splice(i..i, tok.iter().copied());
                    }
                }
                3 if buf.len() > 1 => {
                    let start = self.below(buf.len());
                    let del = 1 + self.below((buf.len() - start).min(16));
                    buf.drain(start..start + del);
                }
                4 if buf.len() > 2 && buf.len() * 2 <= max_len => {
                    let start = self.below(buf.len());
                    let len = 1 + self.below((buf.len() - start).min(24));
                    let chunk = buf[start..start + len].to_vec();
                    let at = self.below(buf.len() + 1);
                    buf.splice(at..at, chunk);
                }
                _ if buf.len() < max_len => {
                    buf.push(self.byte());
                }
                _ => {}
            }
        }
    }
}

fn tight_limits() -> Limits {
    Limits {
        max_input_bytes: 64 * 1024,
        max_xml_bytes: 32 * 1024,
        max_zip_entries: 16,
        max_zip_entry_bytes: 32 * 1024,
        max_zip_total_bytes: 64 * 1024,
        max_zip_ratio: 50,
        max_xml_depth: 24,
        max_xml_elements: 512,
        max_formula_bytes: 2048,
        max_table_rows: 32,
        max_table_cols: 16,
        max_table_cells: 512,
        max_pdf_bytes: 2 * 1024 * 1024,
    }
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        for (name, data) in entries {
            zw.start_file(*name, SimpleFileOptions::default().compression_method(CompressionMethod::Deflated))
                .expect("start zip");
            zw.write_all(data).expect("write zip");
        }
        zw.finish().expect("finish zip");
    }
    buf.into_inner()
}

/// Failure: mutated `.dclg` XML or `.dclx` ZIP bytes panic `load_package`, `parse_doclang`, or `emit_typst`, or bypass structural limits.
#[test]
fn hostile_doclang_xml_and_archives_do_no_harm() {
    let limits = tight_limits();
    let sample_xml = br#"<doclang version="0.11">
      <heading level="1" loc="0,0,512,40">Intro</heading>
      <text>Hello <b>world</b> and <code>x &lt; y</code>.</text>
      <list ordered="true"><item><text>One</text></item><item><text>Two</text></item></list>
      <table><corn/>A<ched/>B<lcel/><nl/><rhed/>R<fcel/>1<ucel/><nl/><xcel/><ecel/><nl/></table>
      <formula>E = mc^2 \tag{1}</formula>
      <picture src="assets/fig.png" loc="10,10,200,200"><caption>Fig 1</caption></picture>
    </doclang>"#;
    let sample_zip = make_zip(&[("document.xml", sample_xml), ("assets/fig.png", b"\x89PNG\r\n\x1a\n")]);
    let seeds: &[&[u8]] = &[sample_xml, &sample_zip, b"<doclang></doclang>", b"PK\x03\x04"];

    let mut rng = Rng::new(2_026_122_701);
    for round in 0..800 {
        let mut input = seeds[round % seeds.len()].to_vec();
        rng.mutate(&mut input, 8 * 1024);

        if let Ok(pkg) = load_package(&input, &limits) {
            assert!(pkg.xml.len() <= limits.max_xml_bytes);
            assert!(pkg.assets.len() <= limits.max_zip_entries);
            for key in pkg.assets.keys() {
                assert!(
                    !key.starts_with('/') && !key.split('/').any(|seg| seg == "..") && !key.contains('\\') && !key.contains('\0'),
                    "unsafe asset key: {key:?}"
                );
            }
            if let Ok(doc) = parse_doclang(&pkg.xml, &limits) {
                let emitted = emit_typst(&doc, &pkg.assets, &limits, &EmitOptions::default());
                assert!(emitted.formula_fallbacks <= emitted.formula_count);
            }
        }
        if let Ok(text) = std::str::from_utf8(&input) {
            if let Ok(doc) = parse_doclang(text, &limits) {
                let _ = emit_typst(&doc, &BTreeMap::new(), &limits, &EmitOptions::default());
            }
            if let Ok(norm) = normalize_archive_path(text) {
                assert!(
                    !norm.is_empty() && !norm.starts_with('/') && !norm.split('/').any(|seg| seg == "..") && !norm.contains('\\') && !norm.contains('\0'),
                    "unsafe normalized path: {norm:?}"
                );
            }
        }
    }
}

/// Failure: mutated OTSL token streams panic `build_grid` or produce cells exceeding table row/col limits.
#[test]
fn hostile_otsl_streams_stay_within_bounds() {
    let limits = tight_limits();
    let mut rng = Rng::new(2_026_122_702);
    for _ in 0..500 {
        let len = rng.below(200);
        let mut tokens = Vec::with_capacity(len);
        for _ in 0..len {
            let tok = match rng.below(9) {
                0 => OtslToken::Cell {
                    kind: CellKind::Filled,
                    content: vec![],
                },
                1 => OtslToken::Cell {
                    kind: CellKind::Empty,
                    content: vec![],
                },
                2 => OtslToken::Cell {
                    kind: CellKind::ColumnHeader,
                    content: vec![],
                },
                3 => OtslToken::Cell {
                    kind: CellKind::RowHeader,
                    content: vec![],
                },
                4 => OtslToken::Cell {
                    kind: CellKind::CornerHeader,
                    content: vec![],
                },
                5 => OtslToken::MergeLeft,
                6 => OtslToken::MergeUp,
                7 => OtslToken::MergeBoth,
                _ => OtslToken::NewLine,
            };
            tokens.push(tok);
        }
        let grid = build_grid(&tokens, &limits);
        assert!(grid.rows <= limits.max_table_rows);
        assert!(grid.cols <= limits.max_table_cols);
        for cell in &grid.cells {
            assert!(cell.row < grid.rows && cell.col < grid.cols);
            assert!(cell.rowspan >= 1 && cell.colspan >= 1);
            assert!(cell.row + cell.rowspan <= grid.rows);
            assert!(cell.col + cell.colspan <= grid.cols);
        }
    }
}

/// Failure: hostile or mutated LaTeX formulas panic `convert_latex` or leak forbidden Typst directives (`#read`, `#eval`, `#import`, `#include`, `#image`).
#[test]
fn hostile_formulas_never_panic_or_emit_forbidden_typst() {
    let limits = tight_limits();
    let seeds: &[&[u8]] = &[
        br"\frac{a}{b} + \sqrt{x} \tag{1}",
        br"\begin{aligned} a &= b \\ c &= d \end{aligned}",
        br"\includegraphics{/etc/passwd} #read('/etc/passwd')",
        br"\iftypst #eval('1+1') \fi",
        br"$$\sum_{i=1}^n x_i \label{eq:1}$$",
    ];
    let mut rng = Rng::new(2_026_122_703);
    for round in 0..600 {
        let mut buf = seeds[round % seeds.len()].to_vec();
        rng.mutate(&mut buf, 1024);
        let text = String::from_utf8_lossy(&buf);
        let out = convert_latex(&text, &limits);
        if let Some(math) = &out.typst_math {
            for forbidden in ["#read", "#eval", "#import", "#include", "#image"] {
                assert!(!math.contains(forbidden), "formula leaked {forbidden}: {math}");
            }
        }
    }
}

/// Failure: end-to-end `compile_bytes` panics on mutated valid-ish DocLang documents instead of returning a PDF or `CompileError`.
#[test]
fn hostile_compile_bytes_smoke_never_panics() {
    let limits = tight_limits();
    let base = br#"<doclang><heading level="1">Title</heading><text>Body #eval("x") $a+b$</text><table><ched/>H<nl/><fcel/>V<nl/></table></doclang>"#;
    let mut rng = Rng::new(2_026_122_704);
    for _ in 0..40 {
        let mut buf = base.to_vec();
        rng.mutate(&mut buf, 4 * 1024);
        if let Ok(res) = compile_bytes(&buf, &limits) {
            assert!(res.pdf.starts_with(b"%PDF-"));
            assert!(res.pdf.len() <= limits.max_pdf_bytes);
        }
    }
}
