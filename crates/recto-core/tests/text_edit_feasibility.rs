//! **Edit Mode M0 — `lopdf 0.48` content-stream replacement check:** verifies against pinned `lopdf 0.48` that:
//! 1. Page content streams can be decoded into structured `BT`/`ET` text blocks (`Tf`, `Tm`, `Td`, `Tj`, `TJ`),
//!    including both running headers near top margins and body paragraphs.
//! 2. Replacing both a running header and a body paragraph via `lopdf::rewrite_atomically` produces a valid PDF
//!    where the old text bytes are genuinely absent (never white-box masked) and the new text parses back cleanly,
//!    on plain, RC4-128 (V2), and AES-256 (V5) encrypted PDFs — extracting and editing each encrypted input independently.
//! 3. Replacing a text block on one page that shares its `/Contents` stream object with another page allocates a
//!    new stream for the edited page and leaves the sibling page's shared content stream untouched.

use lopdf::content::{Content, Operation};
use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{
    AppendDestination, Dictionary, Document, EncryptionState, EncryptionVersion, IndexedReader, IndexedReaderOptions, Object, Permissions, RewriteOptions,
    Stream,
};
use recto_testpdf::{Page, TempPdf, pages};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// Decodes a page's content stream into operations and collects `(bt_index, et_index, concatenated_ascii_text)` for every `BT..ET` block.
fn extract_bt_blocks(reader: &IndexedReader, page_index: usize) -> (Vec<Operation>, Vec<(usize, usize, String)>) {
    let map = reader.page_map().expect("page map");
    let page_id = map.get(page_index).expect("page entry").id();
    let Object::Dictionary(page_dict) = reader.resolve_object(page_id).expect("page dict") else {
        panic!("expected page dict");
    };
    let contents_id = page_dict.get(b"Contents").expect("Contents").as_reference().expect("ref");
    let Object::Stream(stream) = reader.resolve_object(contents_id).expect("stream") else {
        panic!("expected content stream");
    };
    let plain = stream.decompressed_content().unwrap_or_else(|_| stream.content.clone());
    let content = Content::decode(&plain).expect("valid PDF content stream");

    let mut blocks = Vec::new();
    let mut in_bt: Option<usize> = None;
    let mut text = String::new();
    for (idx, op) in content.operations.iter().enumerate() {
        match op.operator.as_str() {
            "BT" => {
                in_bt = Some(idx);
                text.clear();
            }
            "ET" => {
                if let Some(start) = in_bt.take() {
                    blocks.push((start, idx, std::mem::take(&mut text)));
                }
            }
            "Tj" if in_bt.is_some() => {
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    text.push_str(&String::from_utf8_lossy(bytes));
                }
            }
            "TJ" if in_bt.is_some() => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    for item in items {
                        if let Object::String(bytes, _) = item {
                            text.push_str(&String::from_utf8_lossy(bytes));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (content.operations, blocks)
}

fn text_block_ops(font: &[u8], size: i64, x: i64, y: i64, text: &str) -> Vec<Operation> {
    vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(font.to_vec()), Object::Integer(size)]),
        Operation::new(
            "Tm",
            vec![
                Object::Integer(1),
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(1),
                Object::Integer(x),
                Object::Integer(y),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal(text)]),
        Operation::new("ET", vec![]),
    ]
}

/// Independently decodes `page_index` from `reader`, replaces both the header (`blocks[0]`) and body (`blocks[1]`),
/// and writes a new PDF via `lopdf::rewrite_atomically`.
fn replace_header_and_body(reader: &IndexedReader, page_index: usize, new_header: &str, new_body: &str, out_path: &Path) {
    let (mut ops, blocks) = extract_bt_blocks(reader, page_index);
    assert_eq!(blocks.len(), 2, "both running header and body block found");
    // Splice back-to-front so earlier indices stay valid.
    let (body_start, body_end, _) = blocks[1];
    ops.splice(body_start..=body_end, text_block_ops(b"F1", 12, 72, 680, new_body));
    let (hdr_start, hdr_end, _) = blocks[0];
    ops.splice(hdr_start..=hdr_end, text_block_ops(b"F1", 9, 72, 760, new_header));
    let encoded = Content { operations: ops }.encode().expect("encode content");

    let map = reader.page_map().expect("map");
    let page_id = map.get(page_index).expect("page").id();
    let Object::Dictionary(mut page_dict) = reader.resolve_object(page_id).expect("dict") else {
        panic!("dict");
    };
    lopdf::rewrite_atomically(reader, AppendDestination::NewFile(out_path), RewriteOptions::new(), |changes| {
        let new_stream_id = changes.add_object(Object::Stream(Stream::new(Dictionary::new(), encoded.clone())))?;
        page_dict.set("Contents", Object::Reference(new_stream_id));
        changes.write_object(page_id, Object::Dictionary(page_dict.clone()))?;
        Ok(())
    })
    .expect("rewrite_atomically");
}

/// Builds an encrypted fixture in a temp directory using lopdf's eager writer (never over a user's file).
#[allow(clippy::disallowed_methods)]
fn write_encrypted_fixture(src: &Path, dst: &Path, aes256: bool) {
    let mut doc = Document::load(src).expect("load fixture");
    doc.trailer.set(
        "ID",
        Object::Array(vec![Object::string_literal("0123456789abcdef"), Object::string_literal("fedcba9876543210")]),
    );
    let state = if aes256 {
        let mut filters: BTreeMap<Vec<u8>, Arc<dyn CryptFilter>> = BTreeMap::new();
        filters.insert(b"StdCF".to_vec(), Arc::new(Aes256CryptFilter));
        EncryptionState::try_from(EncryptionVersion::V5 {
            encrypt_metadata: true,
            crypt_filters: filters,
            file_encryption_key: &[0x5A; 32],
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            user_password: "secret",
            owner_password: "owner",
            permissions: Permissions::PRINTABLE | Permissions::COPYABLE,
        })
        .expect("V5 AES-256 state")
    } else {
        EncryptionState::try_from(EncryptionVersion::V2 {
            document: &doc,
            user_password: "secret",
            owner_password: "owner",
            key_length: 128,
            permissions: Permissions::PRINTABLE | Permissions::COPYABLE,
        })
        .expect("V2 RC4-128 state")
    };
    doc.encrypt(&state).expect("encrypt");
    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("save fixture");
    std::fs::write(dst, buf).expect("write fixture");
}

/// Failure caught (Edit Mode M0): `lopdf 0.48` cannot decode and genuinely replace both running header
/// and body text operators across plain, V2 RC4-128, and V5 AES-256 encrypted PDFs without masking.
#[test]
fn lopdf_replaces_header_and_body_text_operators_in_plain_rc4_and_aes256_pdfs() {
    let stream = concat!(
        "BT /F1 9 Tf 1 0 0 1 72 760 Tm (Running Header 2026) Tj ET\n",
        "BT /F1 12 Tf 1 0 0 1 72 680 Tm [(Original ) -20 (paragraph text.)] TJ ET\n",
    );
    let plain_pdf = TempPdf::new("text_feasibility_plain.pdf", &pages(&[Page::new(stream)]));

    // 1. Plain PDF round-trip: replace both header and body independently.
    let reader = recto_core::save::open_for_save(&plain_pdf.0).expect("open plain");
    let out_plain = plain_pdf.0.with_file_name("out_plain.pdf");
    replace_header_and_body(&reader, 0, "Updated Header 2027", "Reflowed replacement line.", &out_plain);

    let verify = recto_core::save::open_for_save(&out_plain).expect("reopen plain");
    let (_, after_blocks) = extract_bt_blocks(&verify, 0);
    assert_eq!(after_blocks[0].2, "Updated Header 2027");
    assert_eq!(after_blocks[1].2, "Reflowed replacement line.");
    let raw_bytes = std::fs::read(&out_plain).expect("read plain out");
    assert!(!raw_bytes.windows(b"Original".len()).any(|w| w == b"Original"), "old body text removed");
    assert!(!raw_bytes.windows(b"2026".len()).any(|w| w == b"2026"), "old header text removed");

    // 2. Both V2 (RC4-128) and V5 (AES-256) encrypted PDFs: decode encrypted stream directly and rewrite.
    for (label, aes256) in [("v2_rc4", false), ("v5_aes256", true)] {
        let enc_in = plain_pdf.0.with_file_name(format!("in_{label}.pdf"));
        let enc_out = plain_pdf.0.with_file_name(format!("out_{label}.pdf"));
        write_encrypted_fixture(&plain_pdf.0, &enc_in, aes256);

        let enc_reader = IndexedReader::open_with_options(
            lopdf::FileSource::open(&enc_in).expect("open"),
            IndexedReaderOptions {
                password: Some(b"secret".to_vec()),
                ..IndexedReaderOptions::default()
            },
        )
        .expect("open encrypted");
        assert!(enc_reader.is_encrypted(), "{label} input encrypted");
        let new_hdr = format!("Encrypted Header {label}");
        let new_body = format!("Encrypted Body {label}");
        replace_header_and_body(&enc_reader, 0, &new_hdr, &new_body, &enc_out);

        let verify_enc = IndexedReader::open_with_options(
            lopdf::FileSource::open(&enc_out).expect("open"),
            IndexedReaderOptions {
                password: Some(b"secret".to_vec()),
                ..IndexedReaderOptions::default()
            },
        )
        .expect("reopen encrypted");
        assert!(verify_enc.is_encrypted(), "{label} output stays encrypted");
        let (_, enc_after) = extract_bt_blocks(&verify_enc, 0);
        assert_eq!(enc_after[0].2, new_hdr);
        assert_eq!(enc_after[1].2, new_body);
        let enc_bytes = std::fs::read(&enc_out).expect("read enc out");
        assert!(
            !enc_bytes.windows(new_body.len()).any(|w| w == new_body.as_bytes()),
            "{label}: replaced text stream must be encrypted on disk"
        );
    }
}

/// Failure caught (Edit Mode M0): replacing text on a page whose `/Contents` stream is shared with another
/// page mutates the shared stream in place and corrupts the sibling page.
#[test]
#[allow(clippy::disallowed_methods)] // Builds a two-page fixture with an intentionally shared /Contents object in a temp dir.
fn replacing_shared_content_stream_leaves_sibling_page_untouched() {
    let stream = concat!(
        "BT /F1 9 Tf 1 0 0 1 72 760 Tm (Shared Header) Tj ET\n",
        "BT /F1 12 Tf 1 0 0 1 72 680 Tm (Shared Body) Tj ET\n",
    );
    let base = TempPdf::new("shared_base.pdf", &pages(&[Page::new(stream), Page::new(stream)]));
    let mut doc = Document::load(&base.0).expect("load");
    let page_ids: Vec<_> = doc.page_iter().collect();
    let shared_contents = doc.get_dictionary(page_ids[0]).unwrap().get(b"Contents").unwrap().clone();
    doc.get_dictionary_mut(page_ids[1]).unwrap().set("Contents", shared_contents);
    let shared_in = base.0.with_file_name("shared_in.pdf");
    let mut buf = Vec::new();
    doc.save_to(&mut buf).expect("save shared");
    std::fs::write(&shared_in, buf).expect("write shared");

    let reader = recto_core::save::open_for_save(&shared_in).expect("open shared");
    let shared_out = base.0.with_file_name("shared_out.pdf");
    replace_header_and_body(&reader, 0, "Page 0 Header", "Page 0 Edited Body", &shared_out);

    let verify = recto_core::save::open_for_save(&shared_out).expect("reopen shared");
    let (_, p0) = extract_bt_blocks(&verify, 0);
    let (_, p1) = extract_bt_blocks(&verify, 1);
    assert_eq!((p0[0].2.as_str(), p0[1].2.as_str()), ("Page 0 Header", "Page 0 Edited Body"));
    assert_eq!(
        (p1[0].2.as_str(), p1[1].2.as_str()),
        ("Shared Header", "Shared Body"),
        "sibling page sharing /Contents must remain untouched"
    );
}
