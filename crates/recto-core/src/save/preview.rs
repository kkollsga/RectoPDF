//! **Fast non-durable single-page preview writer (`recto-core::save::preview`).**
//!
//! Writes disposable single-page preview PDFs for Edit Mode's `PreviewCache` (cropped/uncropped pages and
//! staged text previews) through the ONE `lopdf` writer (`AppendWriter` / `RewriteChanges`) without durable
//! `fsync` barriers, extended-attribute copies (`carry_origin`), or read-back re-parsing (`check_written`)
//! for small/medium sources, falling back seamlessly to bounded streaming on the already-verified reader
//! when a source or output exceeds the in-memory cap.
//!
//! Safety guarantees preserved identically to [`super::save`]:
//! - Never overwrites an existing file (`create_private_file` uses exclusive `O_EXCL` + mode `0o600` on Unix).
//! - Keeps strict `0o600` permissions throughout writing AND publication on BOTH fast and streaming paths,
//!   even when the source document has permissive permissions such as `0644`.
//! - Never writes protected/encrypted PDFs (refused immediately if `reader.is_encrypted()`).
//! - Verifies the opened file descriptor's [`FileStamp`] once and reuses that verified reader throughout.
//! - Enforces `max_output_bytes` inline (no unbounded `Vec` allocation on oversized streams) and unlinks partial output on error.

use super::*;
use std::io::Write;

/// Maximum source file size eligible for the fast in-memory non-fsync path (2 MiB).
/// Larger sources stream straight to disk with inline byte capping (0 large transient `Vec` allocation).
const FAST_PREVIEW_SOURCE_CAP: u64 = 2 * 1024 * 1024;
/// Maximum in-memory fast-path output budget (4 MiB, freed immediately after writing to the `0o600` file).
const FAST_PREVIEW_MEMORY_CAP: u64 = 4 * 1024 * 1024;

/// Runs the exact `lopdf` preview serialization into [`std::io::sink`] (zero output buffer allocation)
/// to prove the final byte count fits strictly inside `fast_cap` before allocating any `Vec<u8>` (Astra B2).
fn emit_preview_to<W: lopdf::AppendOutput>(
    reader: &IndexedReader,
    plan: &Plan,
    removed: &[usize],
    writer_kind: Writer,
    fast_cap: u64,
    out: W,
) -> Result<u64, SaveError> {
    match writer_kind {
        Writer::Append => {
            let mut app = AppendWriter::new(reader, out).map_err(from_append)?;
            let began = app.position();
            plan.write(
                reader,
                &[],
                &mut AppendSink {
                    writer: &mut app,
                    began,
                    max_bytes: Some(fast_cap),
                },
            )?;
            Ok(app.finish().map_err(from_append)?.new_len)
        }
        Writer::Rewrite => {
            let mut changes = RewriteChanges::new(reader).map_err(from_rewrite)?;
            for index in removed {
                changes.remove_page(*index);
            }
            let cap = plan.append_cap.min(MAX_REWRITE_HELD_BYTES).min(fast_cap);
            plan.write(
                reader,
                &[],
                &mut RewriteSink {
                    changes: &mut changes,
                    held: 0,
                    cap,
                    stream_bytes: 0,
                    output_limit: Some(fast_cap),
                },
            )?;
            let policy = RewritePolicy::new().remove_signatures().remove_usage_rights();
            Ok(changes.write_unverified_to(policy, out).map_err(from_rewrite)?.summary().new_len)
        }
    }
}

/// Streams a single-page preview from the already-verified `reader` into an exclusively created `0o600` file
/// at `out_path`, enforcing `max_output_bytes` inline inside `lopdf` and preserving `0o600` mode on publication.
fn stream_private_preview(
    reader: &IndexedReader,
    plan: &Plan,
    removed: &[usize],
    writer_kind: Writer,
    out_path: &Path,
    max_output_bytes: u64,
) -> Result<(), SaveError> {
    // Exclusive `0o600` creation prevents overwriting any existing file AND makes `lopdf::final_permissions`
    // inherit `0o600` from `out_path` instead of copying permissive modes (e.g. `0644`) from the source PDF.
    let precreated = recto_platform::local::create_private_file(out_path).map_err(|_| SaveError::Failed)?;
    drop(precreated);

    let dest = AppendDestination::OverwriteOther(out_path);
    let copy_failed: std::cell::RefCell<Option<SaveError>> = std::cell::RefCell::new(None);
    let res: Result<(), SaveError> = match writer_kind {
        Writer::Append => {
            let options = AppendOptions::new().max_output_bytes(max_output_bytes);
            lopdf::append_atomically(reader, dest, options, |writer| {
                let began = writer.position();
                match plan.write(
                    reader,
                    &[],
                    &mut AppendSink {
                        writer,
                        began,
                        max_bytes: Some(max_output_bytes),
                    },
                ) {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        *copy_failed.borrow_mut() = Some(error);
                        Err(AppendError::Abandoned)
                    }
                }
            })
            .map(|_| ())
            .map_err(|error| sinks::finish_append_error(error, copy_failed.into_inner()))
        }
        Writer::Rewrite => {
            let policy = RewritePolicy::new().remove_signatures().remove_usage_rights();
            let options = RewriteOptions::new().policy(policy).max_output_bytes(max_output_bytes);
            let cap = plan.append_cap.min(MAX_REWRITE_HELD_BYTES).min(max_output_bytes);
            lopdf::rewrite_atomically(reader, dest, options, |changes| {
                for index in removed {
                    changes.remove_page(*index);
                }
                match plan.write(
                    reader,
                    &[],
                    &mut RewriteSink {
                        changes,
                        held: 0,
                        cap,
                        stream_bytes: 0,
                        output_limit: Some(max_output_bytes),
                    },
                ) {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        *copy_failed.borrow_mut() = Some(error);
                        Err(RewriteError::Io(std::io::Error::other("preview plan stopped")))
                    }
                }
            })
            .map(|_| ())
            .map_err(|error| sinks::finish_rewrite_error(error, copy_failed.into_inner()))
        }
    };
    if let Err(err) = res {
        let _ = std::fs::remove_file(out_path);
        return Err(err);
    }
    Ok(())
}

/// Attempts the fast non-fsync in-memory preview build: first proves the exact serialized length fits inside
/// `fast_cap` via [`std::io::sink`] (0 output buffer bytes allocated; catches non-ASCII name expansion and
/// xref overhead before allocating — Astra B2), then serializes once into an exact-capacity `Vec<u8>`.
/// Returns `Err(SaveError::TooLarge)` without touching `out_path` if exceeded.
fn build_fast_preview_bytes(reader: &IndexedReader, plan: &Plan, removed: &[usize], writer_kind: Writer, fast_cap: u64) -> Result<Vec<u8>, SaveError> {
    let exact_len = emit_preview_to(reader, plan, removed, writer_kind, fast_cap, std::io::sink())?;
    if exact_len > fast_cap {
        return Err(SaveError::TooLarge);
    }
    let capacity = usize::try_from(exact_len).map_err(|_| SaveError::TooLarge)?;
    let mut buf = Vec::with_capacity(capacity);
    let written_len = emit_preview_to(reader, plan, removed, writer_kind, fast_cap, &mut buf)?;
    if written_len > fast_cap || buf.len() as u64 > fast_cap {
        return Err(SaveError::TooLarge);
    }
    Ok(buf)
}

/// Writes an ephemeral single-page preview PDF to `out_path` with an explicit in-memory fast-path ceiling.
fn write_ephemeral_preview_with_caps(
    request: &SaveRequest<'_>,
    out_path: &Path,
    max_output_bytes: u64,
    fast_source_cap: u64,
    fast_memory_cap: u64,
) -> Result<(), SaveError> {
    let known = request.stamp.ok_or(SaveError::FileChanged)?;
    let file = recto_platform::document_file::open(request.path).map_err(|_| SaveError::Unreadable)?;
    let opened = recto_platform::open_file_stamp(&file).map_err(|_| SaveError::Unreadable)?;
    if !opened.same_contents(known) || opened.inode != known.inode || opened.device != known.device {
        return Err(SaveError::FileChanged);
    }
    let reader = open_file_for_save_with_password(file, None)?;
    if reader.is_encrypted() {
        return Err(SaveError::Protected { password: false });
    }
    let map = reader.page_map().map_err(|_| SaveError::Damaged)?;
    let real_pages = u32::try_from(map.len()).map_err(|_| SaveError::Damaged)?;
    if real_pages != request.file_pages || request.pages.len() != 1 || !request.added.is_empty() {
        return Err(SaveError::EditsDontMatch { file_pages: real_pages });
    }
    let page = request.pages[0];
    if page.source != 0 || page.page >= real_pages || page.quarter_turns > 3 {
        return Err(SaveError::EditsDontMatch { file_pages: real_pages });
    }
    let removed = removed_pages(real_pages, request.pages);
    let facts = signature_facts(&reader);
    let mut writer_kind = writer_for_request(request);
    if facts.certified || facts.field_locked {
        writer_kind = Writer::Rewrite;
    }
    if writer_kind == Writer::Append && opened.size > max_output_bytes {
        return Err(SaveError::TooLarge);
    }
    let plan = Plan::make(&reader, &map, request, &[], facts, writer_kind, MAX_COPY_WORK)?;
    match writer_kind {
        Writer::Append => reader.check_appendable().map_err(from_append)?,
        Writer::Rewrite => reader.check_rewritable().map_err(from_rewrite)?,
    }

    let fast_cap = max_output_bytes.min(fast_memory_cap);
    // `build_fast_preview_bytes` proves the exact output length via `std::io::sink()` before allocating any `Vec<u8>`,
    // so any eligible source that expands past `fast_cap` during serialization allocates 0 output bytes and falls back to streaming.
    let fast_eligible = opened.size <= fast_source_cap && opened.size <= fast_cap;

    if fast_eligible {
        match build_fast_preview_bytes(&reader, &plan, &removed, writer_kind, fast_cap) {
            Ok(buf) => {
                if buf.len() as u64 > max_output_bytes {
                    return Err(SaveError::TooLarge);
                }
                let mut out_file = recto_platform::local::create_private_file(out_path).map_err(|_| SaveError::Failed)?;
                if out_file.write_all(&buf).is_err() {
                    drop(out_file);
                    let _ = std::fs::remove_file(out_path);
                    return Err(SaveError::Failed);
                }
                return Ok(());
            }
            Err(SaveError::TooLarge) if max_output_bytes > fast_cap => {
                // Fall through cleanly to the bounded streaming path on the already-verified reader!
            }
            Err(err) => return Err(err),
        }
    }

    stream_private_preview(&reader, &plan, &removed, writer_kind, out_path, max_output_bytes)
}

/// Writes an ephemeral single-page preview PDF to `out_path` without `fsync`, xattr copying, or read-back verification
/// on small/medium inputs, falling back to bounded streaming with strict `0o600` permissions for larger inputs.
/// Always leaves no partial file behind if writing fails.
pub fn write_ephemeral_preview(request: &SaveRequest<'_>, out_path: &Path, max_output_bytes: u64) -> Result<(), SaveError> {
    write_ephemeral_preview_with_caps(request, out_path, max_output_bytes, FAST_PREVIEW_SOURCE_CAP, FAST_PREVIEW_MEMORY_CAP)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page_box::{PageBoxEdit, inspect_page_box};
    use lopdf::dictionary;

    #[allow(clippy::disallowed_methods)]
    fn make_multi_page_pdf(pages: usize, extra_payload_bytes: usize) -> Vec<u8> {
        let mut doc = lopdf::Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(pages);
        for i in 0..pages {
            let mut content = format!("BT /F1 12 Tf 72 720 Td (Page {}) Tj ET\n", i + 1).into_bytes();
            if i == 0 && extra_payload_bytes > 0 {
                content.extend(std::iter::repeat_n(b' ', extra_payload_bytes));
            }
            let stream_id = doc.add_object(lopdf::Stream::new(lopdf::Dictionary::new(), content));
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            let res_id = doc.add_object(dictionary! {
                "Font" => dictionary! { "F1" => font_id },
            });
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 842.into(), 595.into()],
                "Contents" => stream_id,
                "Resources" => res_id,
            });
            kids.push(lopdf::Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            lopdf::Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => pages as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).expect("save synthetic pdf");
        out
    }

    #[cfg(unix)]
    fn assert_mode_0600(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "preview file {} must be strictly 0600, got {:o}", path.display(), mode);
    }

    /// Failure: ephemeral crop preview corrupts MediaBox/CropBox, fails on multi-page PDFs, leaks partial files
    /// when hitting `max_output_bytes`, exposes permissive source permissions (`0644`), or skips streaming fallback.
    #[test]
    fn ephemeral_preview_matches_box_edit_enforces_caps_streaming_fallback_and_0600_mode() {
        let dir = recto_platform::fresh::FreshDir::new_in(&std::env::temp_dir(), "recto-preview-test-", ".noindex").expect("temp dir");
        for &page_count in &[1usize, 25usize] {
            let src = dir.path().join(format!("src-{page_count}.pdf"));
            std::fs::write(&src, make_multi_page_pdf(page_count, 0)).expect("write src");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            }
            let stamp = recto_platform::file_stamp(&src).expect("stamp");
            let edit = PageBoxEdit::from_points([0.0, 0.0, 595.0, 842.0], None).expect("edit");
            let pages = [PageRef {
                source: 0,
                page: 0,
                quarter_turns: 0,
            }];
            let box_edits = [PageBoxChange { position: 0, edit }];
            let req = SaveRequest {
                path: &src,
                stamp: Some(stamp),
                file_pages: page_count as u32,
                pages: &pages,
                added: &[],
                highlights: &[],
                highlights_gone: &[],
                text_edits: &[],
                box_edits: &box_edits,
            };

            let durable_out = dir.path().join(format!("durable-{page_count}.pdf"));
            let t0 = std::time::Instant::now();
            save(&req, Target::NewFile(&durable_out), None, &mut NoHooks).expect("durable save");
            let durable_us = t0.elapsed().as_micros();

            let fast_out = dir.path().join(format!("fast-{page_count}.pdf"));
            let t1 = std::time::Instant::now();
            write_ephemeral_preview(&req, &fast_out, 32 * 1024 * 1024).expect("ephemeral preview");
            let fast_us = t1.elapsed().as_micros();

            eprintln!("preview bench ({page_count} pages): durable save = {durable_us} µs, ephemeral preview = {fast_us} µs");
            #[cfg(unix)]
            assert_mode_0600(&fast_out);

            let reader = open_for_save(&fast_out).expect("open fast preview");
            let info = inspect_page_box(&reader, 0).expect("inspect fast preview");
            assert_eq!(info.media_box, [0.0, 0.0, 595.0, 842.0]);
            assert_eq!(info.visible_box, [0.0, 0.0, 595.0, 842.0]);

            // Force streaming fallback by setting tiny fast_memory_cap while keeping full max_output_bytes (Astra B2 + B3).
            let stream_out = dir.path().join(format!("stream-{page_count}.pdf"));
            write_ephemeral_preview_with_caps(&req, &stream_out, 32 * 1024 * 1024, 128, 128).expect("streaming fallback");
            #[cfg(unix)]
            assert_mode_0600(&stream_out);
            let s_reader = open_for_save(&stream_out).expect("open streamed preview");
            let s_info = inspect_page_box(&s_reader, 0).expect("inspect streamed preview");
            assert_eq!(s_info.media_box, [0.0, 0.0, 595.0, 842.0]);

            // Tight hard cap must fail with TooLarge and leave no partial file behind (both Append and Rewrite).
            let tiny_out = dir.path().join(format!("tiny-{page_count}.pdf"));
            let err = write_ephemeral_preview(&req, &tiny_out, 64).expect_err("tiny cap must fail");
            assert_eq!(err, SaveError::TooLarge);
            assert!(!tiny_out.exists(), "failed preview must leave no partial file");
        }

        // Reachable oversized original stream on page 0 must bypass Vec fast path and reject cleanly above hard cap (Astra B2).
        let big_src = dir.path().join("big-stream.pdf");
        std::fs::write(&big_src, make_multi_page_pdf(3, 128 * 1024)).expect("write big src");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&big_src, std::fs::Permissions::from_mode(0o644)).expect("chmod 0644");
        }
        let big_stamp = recto_platform::file_stamp(&big_src).expect("stamp");
        let edit = PageBoxEdit::from_points([0.0, 0.0, 595.0, 842.0], None).expect("edit");
        let pages = [PageRef {
            source: 0,
            page: 0,
            quarter_turns: 0,
        }];
        let box_edits = [PageBoxChange { position: 0, edit }];
        let req = SaveRequest {
            path: &big_src,
            stamp: Some(big_stamp),
            file_pages: 3,
            pages: &pages,
            added: &[],
            highlights: &[],
            highlights_gone: &[],
            text_edits: &[],
            box_edits: &box_edits,
        };
        let big_rejected = dir.path().join("big-rejected.pdf");
        let err = write_ephemeral_preview_with_caps(&req, &big_rejected, 32 * 1024, 16 * 1024, 16 * 1024)
            .expect_err("reachable stream above hard output limit must fail");
        assert_eq!(err, SaveError::TooLarge);
        assert!(!big_rejected.exists(), "rejected oversized stream must leave no partial file");

        // Same big stream succeeds via streaming fallback when hard limit permits it and retains strict 0600 permissions.
        let big_ok = dir.path().join("big-ok.pdf");
        write_ephemeral_preview_with_caps(&req, &big_ok, 512 * 1024, 16 * 1024, 16 * 1024).expect("streaming fallback succeeds");
        #[cfg(unix)]
        assert_mode_0600(&big_ok);

        // Astra Round 2 B2: eligible fast-path overflow mid-write (BOTH Append on 1-page and Rewrite on 2-page PDF).
        // `fast_source_cap` and `fast_memory_cap` are BOTH >= `opened.size` so `fast_eligible == true`,
        // yet serialized output exceeds `fast_memory_cap` (via append delta / rewrite serialization):
        // `BoundedVecWriter` must abort immediately at `fast_memory_cap` and seamlessly stream `0600` output!
        for page_count in [1usize, 2usize] {
            let src = dir.path().join(format!("eligible-overflow-{page_count}.pdf"));
            // Hand-build a compact PDF containing a raw unescaped pseudo-random non-ASCII PDF Name key on page 0:
            // `lopdf` escapes each byte >= 0x80 to 3 bytes (`#XX`), so even compressed `Rewrite` expands past `stamp.size`!
            let mut lcg: u32 = 0x1234_5679;
            let raw_name: Vec<u8> = (0..1800)
                .map(|_| {
                    lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    0x80u8 + ((lcg >> 24) as u8 % 126)
                })
                .collect();
            let mut raw = Vec::from(&b"%PDF-1.4\n"[..]);
            let mut offs = vec![0usize];
            offs.push(raw.len());
            raw.extend_from_slice(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
            offs.push(raw.len());
            if page_count == 1 {
                raw.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
            } else {
                raw.extend_from_slice(b"2 0 obj << /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >> endobj\n");
            }
            offs.push(raw.len());
            raw.extend_from_slice(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Contents 4 0 R /");
            raw.extend_from_slice(&raw_name);
            raw.extend_from_slice(b" 1 >> endobj\n");
            offs.push(raw.len());
            raw.extend_from_slice(b"4 0 obj << /Length 2 >> stream\n  \nendstream endobj\n");
            if page_count == 2 {
                offs.push(raw.len());
                raw.extend_from_slice(b"5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] >> endobj\n");
            }
            let xref_off = raw.len();
            raw.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offs.len()).as_bytes());
            for off in &offs[1..] {
                raw.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
            raw.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n", offs.len()).as_bytes());
            std::fs::write(&src, &raw).expect("write overflow fixture");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            }
            let stamp = recto_platform::file_stamp(&src).expect("stamp");
            let req = SaveRequest {
                path: &src,
                stamp: Some(stamp),
                file_pages: page_count as u32,
                pages: &pages,
                added: &[],
                highlights: &[],
                highlights_gone: &[],
                text_edits: &[],
                box_edits: &box_edits,
            };
            // Directly verify `build_fast_preview_bytes` rejects BEFORE allocating any `Vec<u8>` via `std::io::sink()`!
            let reader = open_for_save(&src).expect("open reader");
            let map = reader.page_map().expect("map");
            let removed = removed_pages(page_count as u32, &pages);
            let kind = writer_for_request(&req);
            let plan = Plan::make(&reader, &map, &req, &[], signature_facts(&reader), kind, MAX_COPY_WORK).expect("plan");
            let exact = emit_preview_to(&reader, &plan, &removed, kind, 64 * 1024, std::io::sink()).expect("measure exact");
            let fast_cap = exact.saturating_sub(1).max(stamp.size);
            assert!(
                stamp.size <= fast_cap && fast_cap < exact,
                "fixture must satisfy fast_eligible (`opened.size <= fast_cap < exact`), got size={} cap={} exact={} kind={kind:?}",
                stamp.size,
                fast_cap,
                exact
            );
            let fast_err = build_fast_preview_bytes(&reader, &plan, &removed, kind, fast_cap)
                .expect_err("eligible fast path must reject via sink preflight before allocating Vec");
            assert_eq!(fast_err, SaveError::TooLarge);

            // End-to-end `write_ephemeral_preview_with_caps` with `fast_eligible == true` falls back to streaming cleanly.
            let out = dir.path().join(format!("eligible-overflow-out-{page_count}.pdf"));
            write_ephemeral_preview_with_caps(&req, &out, 64 * 1024, stamp.size + 1024, fast_cap).expect("eligible overflow must fall back to streaming");
            #[cfg(unix)]
            assert_mode_0600(&out);
            let out_reader = open_for_save(&out).expect("open fallback");
            assert_eq!(inspect_page_box(&out_reader, 0).expect("inspect").media_box, [0.0, 0.0, 595.0, 842.0]);
        }
    }
}
