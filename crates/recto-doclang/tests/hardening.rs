//! Hardening, limit+1, security, OTSL, math fallback, and PDF outline tests for `recto-doclang`.

use recto_doclang::archive::ArchiveError;
use recto_doclang::otsl::{CellKind, OtslToken, build_grid};
use recto_doclang::xml::XmlError;
use recto_doclang::{CompileError, Limits, compile_bytes};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn make_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        for (name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(*method);
            zw.start_file(*name, opts).expect("start zip entry");
            zw.write_all(data).expect("write zip entry");
        }
        zw.finish().expect("finish zip");
    }
    buf.into_inner()
}

/// Catches zip-bomb archives that inflate past `max_zip_ratio` by testing at the limit+1 with a small cap.
#[test]
fn rejects_zip_bomb_past_ratio_cap() {
    let zeros = vec![b' '; 128 * 1024]; // 128 KiB of spaces deflates to ~200 bytes (> 500x ratio)
    let zip_bytes = make_zip(&[("document.xml", &zeros, CompressionMethod::Deflated)]);
    let limits = Limits {
        max_zip_ratio: 50,
        ..Limits::default()
    };
    let err = compile_bytes(&zip_bytes, &limits).unwrap_err();
    assert_eq!(err, CompileError::Archive(ArchiveError::ZipBomb));
}

/// Catches path traversal (`../`) and absolute paths inside `.dclx` archives.
#[test]
fn rejects_zip_path_traversal_and_absolute_paths() {
    let limits = Limits::default();
    let traversal = make_zip(&[
        ("document.xml", b"<doclang><text>hi</text></doclang>", CompressionMethod::Stored),
        ("../escape.png", b"bad", CompressionMethod::Stored),
    ]);
    assert_eq!(compile_bytes(&traversal, &limits).unwrap_err(), CompileError::Archive(ArchiveError::UnsafePath));

    let absolute = make_zip(&[
        ("document.xml", b"<doclang><text>hi</text></doclang>", CompressionMethod::Stored),
        ("/etc/passwd", b"bad", CompressionMethod::Stored),
    ]);
    assert_eq!(compile_bytes(&absolute, &limits).unwrap_err(), CompileError::Archive(ArchiveError::UnsafePath));
}

/// Catches archives exceeding `max_zip_entries` at limit vs limit+1 with a small cap.
#[test]
fn rejects_zip_entry_count_at_limit_plus_one() {
    let limits = Limits {
        max_zip_entries: 3,
        ..Limits::default()
    };
    let ok_zip = make_zip(&[
        ("document.xml", b"<doclang><text>ok</text></doclang>", CompressionMethod::Stored),
        ("meta1.txt", b"a", CompressionMethod::Stored),
        ("meta2.txt", b"b", CompressionMethod::Stored),
    ]);
    assert!(compile_bytes(&ok_zip, &limits).is_ok());

    let too_many = make_zip(&[
        ("document.xml", b"<doclang><text>ok</text></doclang>", CompressionMethod::Stored),
        ("meta1.txt", b"a", CompressionMethod::Stored),
        ("meta2.txt", b"b", CompressionMethod::Stored),
        ("meta3.txt", b"c", CompressionMethod::Stored),
    ]);
    assert_eq!(
        compile_bytes(&too_many, &limits).unwrap_err(),
        CompileError::Archive(ArchiveError::TooManyEntries)
    );
}

/// Catches XML DTD / billion-laughs entity expansion attacks.
#[test]
fn rejects_xml_dtd_and_billion_laughs() {
    let dtd = br#"<?xml version="1.0"?>
<!DOCTYPE lolz [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;">]>
<doclang><text>&lol2;</text></doclang>"#;
    let err = compile_bytes(dtd, &Limits::default()).unwrap_err();
    assert_eq!(err, CompileError::Xml(XmlError::Malformed));
}

/// Catches deeply nested XML stacks at limit+1 with a small depth cap.
#[test]
fn rejects_xml_nesting_past_limit_plus_one() {
    let limits = Limits {
        max_xml_depth: 6,
        ..Limits::default()
    };
    let mut deep = String::from("<doclang>");
    for _ in 0..8 {
        deep.push_str("<group>");
    }
    deep.push_str("<text>x</text>");
    for _ in 0..8 {
        deep.push_str("</group>");
    }
    deep.push_str("</doclang>");
    assert_eq!(compile_bytes(deep.as_bytes(), &limits).unwrap_err(), CompileError::Xml(XmlError::TooDeep));
}

/// Catches element-flood XML documents at limit+1 with a small cap.
#[test]
fn rejects_xml_element_count_past_limit_plus_one() {
    let limits = Limits {
        max_xml_elements: 6,
        ..Limits::default()
    };
    let mut xml = String::from("<doclang>");
    for i in 0..10 {
        xml.push_str(&format!("<text>p{i}</text>"));
    }
    xml.push_str("</doclang>");
    let err = compile_bytes(xml.as_bytes(), &limits).unwrap_err();
    assert!(matches!(err, CompileError::Xml(XmlError::TooManyElements | XmlError::Malformed)));
}

/// Catches Typst code injection via untrusted document text, headings, tables, or LaTeX formulas.
#[test]
fn prevents_typst_code_injection_in_text_and_formulas() {
    let hostile = br##"<doclang version="0.11">
      <heading level="1">#read("/etc/passwd") #import "@preview/evil:0.1.0": *</heading>
      <text>#eval("1+1") #panic("boom") #sys.version [unclosed $a+b$ `raw`</text>
      <formula>\includegraphics{/etc/passwd} #read("/etc/passwd")</formula>
      <table><ched/>#panic("cell")<nl/><fcel/>#image("/etc/hosts")<nl/></table>
    </doclang>"##;
    let res = compile_bytes(hostile, &Limits::default()).expect("hostile markup must safely escape, not execute or fail");
    assert!(res.pdf.starts_with(b"%PDF-"));
    assert!(res.pages >= 1);
    assert_eq!(res.formula_fallbacks, 1, "formula with #image/#read must be rejected to safe fallback");
}

/// Catches malformed LaTeX equations crashing or blanking the document instead of falling back cleanly.
#[test]
fn malformed_latex_formula_falls_back_without_failing_document() {
    let xml = br"<doclang>
      <heading level='1'>Math Fallback Test</heading>
      <formula>\begin{unknown_env}{{{ \undefinedcmd \frac{1}</formula>
      <text>Prose after broken equation stays intact.</text>
    </doclang>";
    let res = compile_bytes(xml, &Limits::default()).expect("broken LaTeX must fall back cleanly");
    assert!(res.pdf.starts_with(b"%PDF-"));
    assert_eq!(res.formula_count, 1);
    assert_eq!(res.formula_fallbacks, 1);
}

/// Verifies OTSL 2D merged cells (`lcel`, `ucel`, `xcel`), orphan merges, and repeating header rows.
#[test]
fn otsl_2d_merged_cells_colspan_and_rowspan_compile_cleanly() {
    let tokens = vec![
        OtslToken::Cell {
            kind: CellKind::CornerHeader,
            content: vec![],
        },
        OtslToken::Cell {
            kind: CellKind::ColumnHeader,
            content: vec![],
        },
        OtslToken::MergeLeft,
        OtslToken::NewLine,
        OtslToken::Cell {
            kind: CellKind::RowHeader,
            content: vec![],
        },
        OtslToken::Cell {
            kind: CellKind::Filled,
            content: vec![],
        },
        OtslToken::MergeLeft,
        OtslToken::NewLine,
        OtslToken::MergeUp,
        OtslToken::MergeUp,
        OtslToken::MergeBoth,
        OtslToken::NewLine,
    ];
    let grid = build_grid(&tokens, &Limits::default());
    assert_eq!(grid.rows, 3);
    assert_eq!(grid.cols, 3);
    assert_eq!(grid.header_rows, 1);
    // Corner header (0,0) 1x1; col header (0,1) 1x2; row header (1,0) 2x1; body (1,1) 2x2.
    assert_eq!(grid.cells.len(), 4);
    assert_eq!((grid.cells[1].colspan, grid.cells[1].rowspan), (2, 1));
    assert_eq!((grid.cells[2].colspan, grid.cells[2].rowspan), (1, 2));
    assert_eq!((grid.cells[3].colspan, grid.cells[3].rowspan), (2, 2));

    let xml = br"<doclang><table>
      <corn/>Metric<ched/>Apple M4<lcel/><nl/>
      <rhed/>Latency<fcel/>3.1s<lcel/><nl/>
      <ucel/><ucel/><xcel/><nl/>
    </table></doclang>";
    let res = compile_bytes(xml, &Limits::default()).expect("2D OTSL table must compile");
    assert!(res.pdf.starts_with(b"%PDF-"));
}

/// Verifies headings emit PDF `/Outlines` so RectoPDF's sidebar TOC and `recto contents` work natively.
#[test]
fn pdf_contains_outline_bookmarks_for_headings() {
    let xml = br#"<doclang version="0.11">
      <heading level="1">Chapter One</heading>
      <text>Opening paragraph.</text>
      <heading level="2">Section Alpha</heading>
      <text>Details.</text>
    </doclang>"#;
    let res = compile_bytes(xml, &Limits::default()).expect("compile headings");
    assert!(res.pdf.starts_with(b"%PDF-"));
    let has_outlines = res.pdf.windows(b"/Outlines".len()).any(|w| w == b"/Outlines");
    assert!(has_outlines, "compiled PDF must carry /Outlines bookmarks for navigation");
}

/// Verifies `.dclx` archives missing `document.xml` are cleanly refused.
#[test]
fn dclx_missing_document_xml_is_refused() {
    let bad = make_zip(&[("assets/empty.png", b"notxml", CompressionMethod::Stored)]);
    assert_eq!(
        compile_bytes(&bad, &Limits::default()).unwrap_err(),
        CompileError::Archive(ArchiveError::MissingDocumentXml)
    );
}

/// Deterministic seeded mutation smoke-fuzz over untrusted `.dclg` XML, OTSL tables, LaTeX formulas,
/// and `.dclx` ZIP archives (Rule 6: untrusted input never panics).
#[test]
fn fuzz_untrusted_doclang_bytes_never_panics() {
    let seeds: Vec<Vec<u8>> = vec![
        b"<doclang><heading level=\"1\">H</heading><text>Hello</text></doclang>".to_vec(),
        b"<doclang><table><ched/>A<lcel/><nl/><fcel/>1<xcel/><nl/></table></doclang>".to_vec(),
        b"<doclang><formula>\\frac{1}{2} + \\text{x} \\tag{1}</formula></doclang>".to_vec(),
        make_zip(&[
            (
                "document.xml",
                b"<doclang><picture><src uri=\"assets/a.png\"/></picture></doclang>",
                CompressionMethod::Deflated,
            ),
            ("assets/a.png", b"\x89PNG\r\n\x1a\n", CompressionMethod::Stored),
        ]),
    ];
    let limits = Limits {
        max_input_bytes: 64 * 1024,
        max_xml_bytes: 32 * 1024,
        max_xml_depth: 32,
        max_xml_elements: 1000,
        max_table_rows: 32,
        max_table_cols: 16,
        max_table_cells: 256,
        ..Limits::default()
    };
    let mut state: u64 = 0xD0C1_A460_0000_0011;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..400 {
        let mut data = seeds[(next() as usize) % seeds.len()].clone();
        let ops = 1 + (next() as usize) % 6;
        for _ in 0..ops {
            let kind = (next() as usize) % 4;
            if kind == 0 && !data.is_empty() {
                let idx = (next() as usize) % data.len();
                data[idx] ^= (next() as u8) | 1;
            } else if kind == 1 && data.len() > 2 {
                let at = (next() as usize) % data.len();
                let len = 1 + (next() as usize) % (data.len() - at).min(16);
                data.drain(at..at + len);
            } else if kind == 2 && data.len() < 4096 {
                let at = (next() as usize) % (data.len() + 1);
                let token: &[u8] = match (next() as usize) % 6 {
                    0 => b"<lcel/><ucel/><xcel/><nl/>",
                    1 => b"<!DOCTYPE x [<!ENTITY a \"x\">]>",
                    2 => b"#eval(\"1\") #read(\"/etc/passwd\")",
                    3 => b"\\begin{aligned}a & b\\end{aligned}",
                    4 => b"../escape.png",
                    _ => b"\x00\xff<doclang>",
                };
                data.splice(at..at, token.iter().copied());
            } else if !data.is_empty() {
                let cut = (next() as usize) % data.len();
                data.truncate(cut);
            }
        }
        // Only check parse + archive + OTSL + emit on every round, and full Typst compile on 1-in-8 rounds to stay fast.
        if let Ok(unpacked) = recto_doclang::archive::load_package(&data, &limits)
            && let Ok(doc) = recto_doclang::xml::parse_doclang(&unpacked.xml, &limits)
        {
            let _ = recto_doclang::emit::emit_typst(&doc, &unpacked.assets, &limits, &recto_doclang::emit::EmitOptions::default());
        }
        if round % 8 == 0 {
            let _ = compile_bytes(&data, &limits);
        }
    }
}

/// Regression (review Blocker #1): `\iftypst` breakout, `$` code-block breakout, and code-mode `#text(...)`
/// calls inside `<formula>` must never execute Typst code; all degrade safely to literal fallback.
#[test]
fn rejects_iftypst_dollar_and_code_mode_injection_in_formulas() {
    let limits = Limits::default();
    let payloads = [
        r"\iftypst $); #panic() ; align(center, $ \fi",
        r"\iftypst #text(panic()) \fi",
        r"\iftypst #_x \fi",
        r#"\iftypst # eval("1") \fi"#,
        r"\text{ok} \iftypst $ \fi",
    ];
    for raw in payloads {
        let converted = recto_doclang::formula::convert_latex(raw, &limits);
        assert!(
            converted.typst_math.is_none(),
            "hostile formula must fall back, not emit Typst math: {raw} -> {:?}",
            converted.typst_math
        );
        let xml = format!("<doclang><formula>{raw}</formula></doclang>");
        let res = compile_bytes(xml.as_bytes(), &limits).expect("hostile formula degrades to literal PDF");
        assert!(res.pdf.starts_with(b"%PDF-"));
        assert_eq!(res.formula_fallbacks, 1);
    }
}

/// Regression (review Blocker #2): deeply nested `<otsl>` tags must hit `MaxDepthExceeded` instead of
/// overflowing the stack, and bare `\includegraphics` / `\label` must not panic `mitex`.
#[test]
fn rejects_nested_otsl_depth_and_handles_mitex_panic_inputs() {
    let limits = Limits {
        max_xml_depth: 8,
        ..Limits::default()
    };
    let mut xml = String::from("<doclang><table>");
    for _ in 0..20 {
        xml.push_str("<otsl>");
    }
    xml.push_str("<fcel/>x<nl/>");
    for _ in 0..20 {
        xml.push_str("</otsl>");
    }
    xml.push_str("</table></doclang>");
    assert_eq!(compile_bytes(xml.as_bytes(), &limits).unwrap_err(), CompileError::Xml(XmlError::TooDeep));

    // Malformed LaTeX inputs known to panic inside `mitex::convert_math`.
    for bad_tex in [r"\includegraphics", r"\label", r"\frac"] {
        let doc = format!("<doclang><formula>{bad_tex}</formula></doclang>");
        let res = compile_bytes(doc.as_bytes(), &Limits::default()).expect("must not panic");
        assert!(res.pdf.starts_with(b"%PDF-"));
    }
}

/// Regression (review Minor #11): symlink entries in `.dclx` ZIP archives are refused.
#[test]
fn rejects_symlink_entries_in_dclx_zip() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        w.add_symlink("assets/link.png", "/etc/passwd", SimpleFileOptions::default()).unwrap();
        let doc_opts = SimpleFileOptions::default();
        w.start_file("document.xml", doc_opts).unwrap();
        w.write_all(b"<doclang><text>hi</text></doclang>").unwrap();
        w.finish().unwrap();
    }
    assert_eq!(
        compile_bytes(&buf.into_inner(), &Limits::default()).unwrap_err(),
        CompileError::Archive(ArchiveError::SymlinkEntry)
    );
}
