use crate::compressor::PerFileStat;
use crate::tools::{
    PageOrientation, PdfPaperSize, RotationChoice, SplitMode, StampPosition, ToolExecutionResult,
    ToolId, ToolOptions,
};
use crate::win_native;
use image::{
    codecs::jpeg::JpegEncoder, DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder,
    Rgba, RgbaImage,
};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use md5::{Digest, Md5};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const PDF_PAD_32: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01,
    0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53,
    0x69, 0x7A,
];

/// Parse 1-based user page range strings like `"1-3, 5, 8-6"` into 1-based page numbers within `1..=max_page`.
pub fn parse_page_ranges(input: &str, max_page: u32) -> Result<Vec<u32>, String> {
    if max_page == 0 {
        return Err("Dokumen PDF tidak memiliki halaman.".to_string());
    }
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") || trimmed.eq_ignore_ascii_case("semua") {
        return Ok((1..=max_page).collect());
    }

    let mut pages = Vec::new();
    for token in trimmed.split(|c| c == ',' || c == ';') {
        let part = token.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a_str, b_str)) = part.split_once('-') {
            let a: u32 = a_str
                .trim()
                .parse()
                .map_err(|_| format!("Rentang halaman tidak valid: '{part}'"))?;
            let b: u32 = b_str
                .trim()
                .parse()
                .map_err(|_| format!("Rentang halaman tidak valid: '{part}'"))?;
            if a == 0 || b == 0 || a > max_page || b > max_page {
                return Err(format!(
                    "Nomor halaman '{part}' berada di luar jumlah halaman dokumen (1..={max_page})."
                ));
            }
            if a <= b {
                pages.extend(a..=b);
            } else {
                pages.extend((b..=a).rev());
            }
        } else {
            let p: u32 = part
                .parse()
                .map_err(|_| format!("Nomor halaman tidak valid: '{part}'"))?;
            if p == 0 || p > max_page {
                return Err(format!(
                    "Halaman {p} berada di luar jumlah halaman dokumen (1..={max_page})."
                ));
            }
            pages.push(p);
        }
    }

    if pages.is_empty() {
        return Err("Tidak ada nomor halaman yang dipilih.".to_string());
    }
    Ok(pages)
}

/// Parse comma-separated ranges into distinct `(label, Vec<u32>)` groups for Split-by-Range.
fn parse_split_groups(input: &str, max_page: u32) -> Result<Vec<(String, Vec<u32>)>, String> {
    let mut groups = Vec::new();
    for token in input.split(|c| c == ',' || c == ';') {
        let part = token.trim();
        if part.is_empty() {
            continue;
        }
        let pages = parse_page_ranges(part, max_page)?;
        let safe_label = part.replace(' ', "");
        groups.push((safe_label, pages));
    }
    if groups.is_empty() {
        return Err("Masukkan minimal satu rentang halaman (contoh: 1-2, 3-5).".to_string());
    }
    Ok(groups)
}

fn obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(f) => Some(*f),
        _ => None,
    }
}

/// Resolve an inherited dictionary key (such as `MediaBox`, `CropBox`, `Resources`, `Rotate`) up the `/Parent` chain.
fn get_inherited_page_attr(doc: &Document, mut dict_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut visited = HashSet::new();
    while visited.insert(dict_id) {
        let Ok(dict) = doc.get_dictionary(dict_id) else {
            break;
        };
        if let Ok(val) = dict.get(key) {
            return Some(val.clone());
        }
        match dict.get(b"Parent") {
            Ok(Object::Reference(parent_id)) => dict_id = *parent_id,
            _ => break,
        }
    }
    None
}

/// Materialize inherited `Resources`, `MediaBox`, `CropBox`, and `Rotate` directly onto a page dictionary.
fn materialize_page_inheritance(doc: &mut Document, page_id: ObjectId) {
    for key in [
        b"Resources".as_slice(),
        b"MediaBox".as_slice(),
        b"CropBox".as_slice(),
        b"Rotate".as_slice(),
    ] {
        let already_has = doc
            .get_dictionary(page_id)
            .map(|d| d.has(key))
            .unwrap_or(false);
        if !already_has {
            if let Some(inherited) = get_inherited_page_attr(doc, page_id, key) {
                if let Ok(dict) = doc.get_dictionary_mut(page_id) {
                    dict.set(key.to_vec(), inherited);
                }
            }
        }
    }
}

pub fn page_media_box(doc: &Document, page_id: ObjectId) -> [f32; 4] {
    if let Some(obj) = get_inherited_page_attr(doc, page_id, b"CropBox")
        .or_else(|| get_inherited_page_attr(doc, page_id, b"MediaBox"))
    {
        let arr_opt = match obj {
            Object::Array(a) => Some(a),
            Object::Reference(id) => doc.get_object(id).ok().and_then(|o| match o {
                Object::Array(a) => Some(a.clone()),
                _ => None,
            }),
            _ => None,
        };
        if let Some(arr) = arr_opt {
            if arr.len() == 4 {
                if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                    obj_as_f32(&arr[0]),
                    obj_as_f32(&arr[1]),
                    obj_as_f32(&arr[2]),
                    obj_as_f32(&arr[3]),
                ) {
                    return [x0, y0, x1, y1];
                }
            }
        }
    }
    [0.0, 0.0, 595.28, 841.89] // A4 default
}

/// Load a PDF via `lopdf`, or transparently rebuild from native Windows PDF renderer if xref streams/encryption block `lopdf`.
pub fn load_or_rebuild_pdf(bytes: &[u8], password: Option<&str>) -> Result<Document, String> {
    if password.map(|p| p.is_empty()).unwrap_or(true) {
        if let Ok(doc) = Document::load_mem(bytes) {
            if !doc.is_encrypted() && !doc.get_pages().is_empty() {
                return Ok(doc);
            }
        }
    }
    let rendered = win_native::render_pdf_pages(bytes, None, 180.0, password)?;
    let imgs: Vec<DynamicImage> = rendered.into_iter().map(|(_, im)| im).collect();
    build_pdf_from_images(
        &imgs,
        PdfPaperSize::FitImage,
        PageOrientation::Auto,
        0.0,
        88,
    )
}

/// Build a valid multi-page PDF document from a slice of `DynamicImage`s.
pub fn build_pdf_from_images(
    images: &[DynamicImage],
    paper: PdfPaperSize,
    orientation: PageOrientation,
    margin_mm: f32,
    jpeg_quality: u8,
) -> Result<Document, String> {
    if images.is_empty() {
        return Err("Tidak ada gambar untuk dikonversi ke PDF.".to_string());
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids: Vec<Object> = Vec::with_capacity(images.len());
    let margin_pt = (margin_mm.max(0.0)) * (72.0 / 25.4);

    for img in images {
        let (iw, ih) = img.dimensions();
        if iw == 0 || ih == 0 {
            continue;
        }

        // Composite RGBA over white and encode JPEG
        let rgba = img.to_rgba8();
        let mut rgb = Vec::with_capacity((iw * ih * 3) as usize);
        for px in rgba.pixels() {
            let a = px[3] as u16;
            let inv = 255 - a;
            rgb.push(((px[0] as u16 * a + 255 * inv) / 255) as u8);
            rgb.push(((px[1] as u16 * a + 255 * inv) / 255) as u8);
            rgb.push(((px[2] as u16 * a + 255 * inv) / 255) as u8);
        }

        let mut jpg_bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut jpg_bytes, jpeg_quality.clamp(30, 98))
            .write_image(&rgb, iw, ih, ExtendedColorType::Rgb8)
            .map_err(|e| format!("Gagal mengenkode gambar halaman PDF: {e}"))?;

        let (page_w, page_h) = match paper {
            PdfPaperSize::FitImage => {
                // Assume 150 DPI equivalent if very high-res, or 72pt mapping
                let w_pt = (iw as f32 * 72.0 / 144.0).max(72.0);
                let h_pt = (ih as f32 * 72.0 / 144.0).max(72.0);
                (w_pt + margin_pt * 2.0, h_pt + margin_pt * 2.0)
            }
            PdfPaperSize::A4 | PdfPaperSize::Letter => {
                let (base_w, base_h) = match paper {
                    PdfPaperSize::A4 => (595.28_f32, 841.89_f32),
                    PdfPaperSize::Letter => (612.0_f32, 792.0_f32),
                    PdfPaperSize::FitImage => unreachable!(),
                };
                let landscape = match orientation {
                    PageOrientation::Portrait => false,
                    PageOrientation::Landscape => true,
                    PageOrientation::Auto => iw > ih,
                };
                if landscape {
                    (base_h, base_w)
                } else {
                    (base_w, base_h)
                }
            }
        };

        let avail_w = (page_w - margin_pt * 2.0).max(18.0);
        let avail_h = (page_h - margin_pt * 2.0).max(18.0);
        let scale = (avail_w / iw as f32).min(avail_h / ih as f32);
        let draw_w = iw as f32 * scale;
        let draw_h = ih as f32 * scale;
        let draw_x = (page_w - draw_w) * 0.5;
        let draw_y = (page_h - draw_h) * 0.5;

        let img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => iw as i64,
                "Height" => ih as i64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpg_bytes,
        );
        let img_id = doc.add_object(img_stream);

        let content_ops = format!(
            "q {:.3} 0 0 {:.3} {:.3} {:.3} cm /Im0 Do Q\n",
            draw_w, draw_h, draw_x, draw_y
        );
        let content_id = doc.add_object(Stream::new(dictionary! {}, content_ops.into_bytes()));
        let res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => img_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(page_w), Object::Real(page_h)],
            "Resources" => res_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }

    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();
    Ok(doc)
}

pub fn save_doc_bytes(doc: &mut Document) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("Gagal menulis file PDF: {e}"))?;
    Ok(out)
}

/// Rebuild `doc` keeping only the specified 1-based page numbers (in exact requested order, supporting duplicates).
pub fn rebuild_doc_with_pages(mut doc: Document, selected_1based: &[u32]) -> Result<Document, String> {
    let page_map: BTreeMap<u32, ObjectId> = doc.get_pages();
    if page_map.is_empty() {
        return Err("Dokumen PDF tidak memiliki halaman.".to_string());
    }

    for &pid in page_map.values() {
        materialize_page_inheritance(&mut doc, pid);
    }

    let new_pages_id = doc.new_object_id();
    let mut used_once = HashSet::new();
    let mut kids: Vec<Object> = Vec::with_capacity(selected_1based.len());

    for &pnum in selected_1based {
        let &orig_pid = page_map
            .get(&pnum)
            .ok_or_else(|| format!("Halaman {pnum} tidak ditemukan di dalam PDF."))?;

        let target_pid = if used_once.insert(orig_pid) {
            orig_pid
        } else {
            // Clone page dictionary if user requested duplicate page numbers
            let cloned = doc
                .get_dictionary(orig_pid)
                .map_err(|e| format!("Gagal menyalin halaman {pnum}: {e}"))?
                .clone();
            doc.add_object(cloned)
        };

        if let Ok(pdict) = doc.get_dictionary_mut(target_pid) {
            pdict.set("Parent", new_pages_id);
        }
        kids.push(target_pid.into());
    }

    let count = kids.len() as i64;
    doc.objects.insert(
        new_pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );

    if let Ok(Object::Reference(cat_id)) = doc.trailer.get(b"Root").cloned() {
        if let Ok(cat_dict) = doc.get_dictionary_mut(cat_id) {
            cat_dict.set("Pages", new_pages_id);
            cat_dict.remove(b"Outlines");
        }
    } else {
        let cat_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => new_pages_id,
        });
        doc.trailer.set("Root", cat_id);
    }

    doc.delete_zero_length_streams();
    doc.prune_objects();
    doc.renumber_objects();
    doc.compress();
    Ok(doc)
}

/// 1. GABUNGKAN PDF (Merge multiple PDFs into one)
pub fn merge_pdfs(paths: &[PathBuf]) -> Result<ToolExecutionResult, String> {
    if paths.is_empty() {
        return Err("Pilih minimal 1 file PDF untuk digabungkan.".to_string());
    }

    let mut out_doc = Document::with_version("1.5");
    let merged_pages_id = out_doc.new_object_id();
    let mut all_kids: Vec<Object> = Vec::new();
    let mut next_max_id: u32 = 2;
    let mut total_orig: u64 = 0;
    let mut stats = Vec::with_capacity(paths.len());
    let mut total_pages_merged = 0usize;

    for path in paths {
        let bytes = fs::read(path)
            .map_err(|e| format!("Gagal membaca '{}': {e}", path.display()))?;
        let fsize = bytes.len() as u64;
        total_orig += fsize;

        let mut sub = load_or_rebuild_pdf(&bytes, None)?;
        let pages = sub.get_pages();
        for &pid in pages.values() {
            materialize_page_inheritance(&mut sub, pid);
        }

        sub.renumber_objects_with(next_max_id);
        next_max_id = sub.max_id + 2;

        let renumbered_pages = sub.get_pages();
        let page_ids_set: HashSet<ObjectId> = renumbered_pages.values().copied().collect();
        total_pages_merged += renumbered_pages.len();

        let sub_root_id = sub.trailer.get(b"Root").ok().and_then(|o| match o {
            Object::Reference(id) => Some(*id),
            _ => None,
        });

        for (&oid, obj) in &sub.objects {
            if Some(oid) == sub_root_id {
                continue;
            }
            if !page_ids_set.contains(&oid) {
                if let Object::Dictionary(d) = obj {
                    if d.get(b"Type").ok().and_then(|t| t.as_name().ok()) == Some(b"Pages") {
                        continue;
                    }
                }
            }
            out_doc.objects.insert(oid, obj.clone());
        }

        for (_, pid) in renumbered_pages {
            if let Ok(pdict) = out_doc.get_dictionary_mut(pid) {
                pdict.set("Parent", merged_pages_id);
            }
            all_kids.push(pid.into());
        }

        stats.push(PerFileStat {
            file_name: path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.pdf")
                .to_string(),
            original_size: fsize,
            compressed_size: fsize,
        });
    }

    out_doc.max_id = next_max_id + 4;
    out_doc.objects.insert(
        merged_pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => all_kids,
            "Count" => total_pages_merged as i64,
        }),
    );
    let catalog_id = out_doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => merged_pages_id,
    });
    out_doc.trailer.set("Root", catalog_id);
    out_doc.prune_objects();
    out_doc.compress();

    let output_bytes = save_doc_bytes(&mut out_doc)?;
    let out_len = output_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool: ToolId::MergePdf,
        output_bytes,
        suggested_filename: "iLoveLOKAL_Gabungan.pdf".to_string(),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} file PDF ({} halaman) berhasil digabungkan.",
            paths.len(),
            total_pages_merged
        ),
        preview_text: None,
        file_stats: stats,
    })
}

/// 2. PISAHKAN PDF (Split PDF into multiple PDFs bundled in a `.zip`, or single PDF if 1 range)
pub fn split_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let base_doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let total_pages = base_doc.get_pages().len() as u32;
    if total_pages == 0 {
        return Err("Dokumen PDF kosong.".to_string());
    }

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dokumen");

    let groups: Vec<(String, Vec<u32>)> = match opts.split_mode {
        SplitMode::AllSinglePages => (1..=total_pages)
            .map(|p| (format!("hal_{p}"), vec![p]))
            .collect(),
        SplitMode::FixedStep => {
            let step = opts.fixed_split_every.max(1);
            let mut g = Vec::new();
            let mut start = 1;
            while start <= total_pages {
                let end = (start + step - 1).min(total_pages);
                let label = if start == end {
                    format!("hal_{start}")
                } else {
                    format!("hal_{start}-{end}")
                };
                g.push((label, (start..=end).collect()));
                start = end + 1;
            }
            g
        }
        SplitMode::ByRanges => parse_split_groups(&opts.page_ranges_input, total_pages)?,
    };

    if groups.len() == 1 {
        let (label, pages) = &groups[0];
        let mut single = rebuild_doc_with_pages(base_doc, pages)?;
        let out_bytes = save_doc_bytes(&mut single)?;
        let out_len = out_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::SplitPdf,
            output_bytes: out_bytes,
            suggested_filename: format!("{stem}_{label}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: format!("Diekstrak {} halaman dari total {} halaman.", pages.len(), total_pages),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    let mut zip_cur = Cursor::new(Vec::new());
    let mut stats = Vec::with_capacity(groups.len());
    {
        let mut zw = ZipWriter::new(&mut zip_cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for (idx, (label, pages)) in groups.iter().enumerate() {
            let mut sub_doc = rebuild_doc_with_pages(base_doc.clone(), pages)?;
            let pdf_buf = save_doc_bytes(&mut sub_doc)?;
            let fname = format!("{stem}_{:02}_{label}.pdf", idx + 1);
            zw.start_file(&fname, zopts)
                .map_err(|e| format!("Gagal membuat entri ZIP: {e}"))?;
            zw.write_all(&pdf_buf)
                .map_err(|e| format!("Gagal menulis PDF ke ZIP: {e}"))?;
            stats.push(PerFileStat {
                file_name: fname,
                original_size: orig_len / (groups.len() as u64).max(1),
                compressed_size: pdf_buf.len() as u64,
            });
        }
        zw.finish()
            .map_err(|e| format!("Gagal menutup arsip ZIP: {e}"))?;
    }

    let out_bytes = zip_cur.into_inner();
    let out_len = out_bytes.len() as u64;
    Ok(ToolExecutionResult {
        tool: ToolId::SplitPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_ dipisah.zip").replace(' ', ""),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "PDF ({} halaman) dipisahkan menjadi {} file PDF di dalam ZIP.",
            total_pages,
            groups.len()
        ),
        preview_text: None,
        file_stats: stats,
    })
}

/// 3 / 4 / 5. HAPUS HALAMAN, EKSTRAK HALAMAN, & ATUR URUTAN PDF
pub fn manipulate_pdf_pages(
    path: &Path,
    tool: ToolId,
    opts: &ToolOptions,
) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let total_pages = doc.get_pages().len() as u32;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("dokumen");

    let target_pages: Vec<u32> = match tool {
        ToolId::RemovePages => {
            let to_remove: HashSet<u32> = parse_page_ranges(&opts.page_ranges_input, total_pages)?
                .into_iter()
                .collect();
            let kept: Vec<u32> = (1..=total_pages)
                .filter(|p| !to_remove.contains(p))
                .collect();
            if kept.is_empty() {
                return Err("Tidak dapat menghapus seluruh halaman PDF (minimal sisakan 1 halaman).".to_string());
            }
            kept
        }
        ToolId::ExtractPages => parse_page_ranges(&opts.page_ranges_input, total_pages)?,
        ToolId::OrganizePdf => {
            if opts.reverse_order {
                (1..=total_pages).rev().collect()
            } else {
                parse_page_ranges(&opts.page_ranges_input, total_pages)?
            }
        }
        _ => unreachable!(),
    };

    let kept_count = target_pages.len();
    let mut new_doc = rebuild_doc_with_pages(doc, &target_pages)?;
    let out_bytes = save_doc_bytes(&mut new_doc)?;
    let out_len = out_bytes.len() as u64;

    let suffix = match tool {
        ToolId::RemovePages => "hapus_hal",
        ToolId::ExtractPages => "ekstrak",
        _ => "diatur",
    };

    Ok(ToolExecutionResult {
        tool,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_{suffix}.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "Menghasilkan dokumen PDF baru berisi {} halaman (dari {} halaman asli).",
            kept_count, total_pages
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

fn pdf_escape_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        let code = ch as u32;
        let safe = if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
            ch
        } else {
            '?'
        };
        match safe {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}

/// Ensure page `/Resources` is an inline or referenced mutable dictionary, and merge standard Helvetica font (`F_ilove`) + optional `ExtGState`/`XObject`.
fn ensure_page_resources_dict(doc: &mut Document, page_id: ObjectId) -> Result<ObjectId, String> {
    materialize_page_inheritance(doc, page_id);
    let existing_res = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|d| d.get(b"Resources").ok().cloned());

    match existing_res {
        Some(Object::Reference(res_id)) => Ok(res_id),
        Some(Object::Dictionary(d)) => {
            let new_id = doc.add_object(d);
            if let Ok(pdict) = doc.get_dictionary_mut(page_id) {
                pdict.set("Resources", new_id);
            }
            Ok(new_id)
        }
        _ => {
            let new_id = doc.add_object(Dictionary::new());
            if let Ok(pdict) = doc.get_dictionary_mut(page_id) {
                pdict.set("Resources", new_id);
            }
            Ok(new_id)
        }
    }
}

fn attach_font_to_resources(doc: &mut Document, res_id: ObjectId, font_key: &str, font_id: ObjectId) {
    let existing_font_entry = doc
        .get_dictionary(res_id)
        .ok()
        .and_then(|d| d.get(b"Font").ok().cloned());

    match existing_font_entry {
        Some(Object::Reference(fid)) => {
            if let Ok(fdict) = doc.get_dictionary_mut(fid) {
                fdict.set(font_key, font_id);
            }
        }
        Some(Object::Dictionary(mut fdict)) => {
            fdict.set(font_key, font_id);
            if let Ok(rdict) = doc.get_dictionary_mut(res_id) {
                rdict.set("Font", fdict);
            }
        }
        _ => {
            let mut fdict = Dictionary::new();
            fdict.set(font_key, font_id);
            if let Ok(rdict) = doc.get_dictionary_mut(res_id) {
                rdict.set("Font", fdict);
            }
        }
    }
}

fn attach_subresource(
    doc: &mut Document,
    res_id: ObjectId,
    category: &[u8],
    item_key: &str,
    item_id: ObjectId,
) {
    let existing = doc
        .get_dictionary(res_id)
        .ok()
        .and_then(|d| d.get(category).ok().cloned());

    match existing {
        Some(Object::Reference(sub_id)) => {
            if let Ok(sdict) = doc.get_dictionary_mut(sub_id) {
                sdict.set(item_key, item_id);
            }
        }
        Some(Object::Dictionary(mut sdict)) => {
            sdict.set(item_key, item_id);
            if let Ok(rdict) = doc.get_dictionary_mut(res_id) {
                rdict.set(category.to_vec(), sdict);
            }
        }
        _ => {
            let mut sdict = Dictionary::new();
            sdict.set(item_key, item_id);
            if let Ok(rdict) = doc.get_dictionary_mut(res_id) {
                rdict.set(category.to_vec(), sdict);
            }
        }
    }
}

/// Append an overlay graphics stream safely (`q` before existing contents, `Q` + overlay after).
fn append_overlay_stream_to_page(doc: &mut Document, page_id: ObjectId, overlay_ops: Vec<u8>) {
    let q_open_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
    let mut close_and_draw = b"\nQ\n".to_vec();
    close_and_draw.extend_from_slice(&overlay_ops);
    let overlay_id = doc.add_object(Stream::new(dictionary! {}, close_and_draw));

    let prev_contents = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|d| d.get(b"Contents").ok().cloned());

    let new_contents: Vec<Object> = match prev_contents {
        Some(Object::Array(mut arr)) => {
            let mut v = Vec::with_capacity(arr.len() + 2);
            v.push(q_open_id.into());
            v.append(&mut arr);
            v.push(overlay_id.into());
            v
        }
        Some(other) => vec![q_open_id.into(), other, overlay_id.into()],
        None => vec![overlay_id.into()],
    };

    if let Ok(pdict) = doc.get_dictionary_mut(page_id) {
        pdict.set("Contents", new_contents);
    }
}

/// 21. PUTAR PDF (Rotate PDF pages)
pub fn rotate_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let pages = doc.get_pages();
    let total = pages.len() as u32;

    let delta: i64 = match opts.rotation {
        RotationChoice::Cw90 => 90,
        RotationChoice::Cw180 => 180,
        RotationChoice::Ccw90 => 270,
        _ => 90,
    };

    let targets: HashSet<u32> = parse_page_ranges(&opts.page_ranges_input, total)
        .unwrap_or_else(|_| (1..=total).collect())
        .into_iter()
        .collect();

    for (pnum, pid) in pages {
        if !targets.contains(&pnum) {
            continue;
        }
        materialize_page_inheritance(&mut doc, pid);
        let current = doc
            .get_dictionary(pid)
            .ok()
            .and_then(|d| d.get(b"Rotate").ok())
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let next = (current + delta).rem_euclid(360);
        if let Ok(pdict) = doc.get_dictionary_mut(pid) {
            pdict.set("Rotate", next);
        }
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::RotatePdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_diputar.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!("Memutar {} halaman sebesar {}°.", targets.len(), delta),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 22. TAMBAHKAN NOMOR HALAMAN PDF
pub fn add_page_numbers_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let pages = doc.get_pages();
    let total = pages.len() as u32;

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    for (idx, (_, pid)) in pages.iter().enumerate() {
        let [x0, y0, x1, y1] = page_media_box(&doc, *pid);
        let pw = (x1 - x0).abs();
        let ph = (y1 - y0).abs();

        let num = opts.start_number + idx as u32;
        let label = if opts.page_number_format_full {
            format!("Halaman {} dari {}", num, total + opts.start_number - 1)
        } else {
            format!("{num}")
        };
        let approx_text_w = label.len() as f32 * 5.2;

        let (tx, ty) = match opts.stamp_position {
            StampPosition::BottomCenter => (x0 + (pw - approx_text_w) * 0.5, y0 + 22.0),
            StampPosition::BottomRight => (x0 + pw - approx_text_w - 28.0, y0 + 22.0),
            StampPosition::BottomLeft => (x0 + 28.0, y0 + 22.0),
            StampPosition::TopCenter => (x0 + (pw - approx_text_w) * 0.5, y0 + ph - 28.0),
            StampPosition::TopRight => (x0 + pw - approx_text_w - 28.0, y0 + ph - 28.0),
            StampPosition::Center => (x0 + (pw - approx_text_w) * 0.5, y0 + ph * 0.5),
        };

        let res_id = ensure_page_resources_dict(&mut doc, *pid)?;
        attach_font_to_resources(&mut doc, res_id, "F_ilove_pn", font_id);

        let escaped = pdf_escape_literal(&label);
        let ops = format!(
            "q 0.22 0.22 0.26 rg BT /F_ilove_pn 10.5 Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET Q\n",
            tx, ty, escaped
        );
        append_overlay_stream_to_page(&mut doc, *pid, ops.into_bytes());
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::PageNumbersPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_bernomor.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!("Nomor halaman berhasil ditambahkan pada {} halaman.", total),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 23. TAMBAHKAN TANDA AIR (WATERMARK) PDF
pub fn add_watermark_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let text = opts.watermark_text.trim();
    if text.is_empty() {
        return Err("Masukkan teks tanda air (watermark) terlebih dahulu.".to_string());
    }

    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let pages = doc.get_pages();
    let total = pages.len();

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let alpha = (opts.watermark_opacity_pct.clamp(8, 100) as f32) / 100.0;
    let gs_id = doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => Object::Real(alpha),
        "CA" => Object::Real(alpha),
    });

    let fsize = opts.watermark_font_size.clamp(14.0, 120.0);
    let escaped = pdf_escape_literal(text);
    let approx_half_w = (text.chars().count() as f32 * fsize * 0.54) * 0.5;

    for (_, pid) in pages {
        let [x0, y0, x1, y1] = page_media_box(&doc, pid);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;

        let res_id = ensure_page_resources_dict(&mut doc, pid)?;
        attach_font_to_resources(&mut doc, res_id, "F_ilove_wm", font_id);
        attach_subresource(&mut doc, res_id, b"ExtGState", "GS_ilove_wm", gs_id);

        let ops = if opts.watermark_diagonal {
            // 45-degree rotation centered on page
            let c = 0.707_106_77_f32;
            let tx = cx - approx_half_w * c;
            let ty = cy - approx_half_w * c;
            format!(
                "q /GS_ilove_wm gs 0.45 0.45 0.48 rg BT /F_ilove_wm {:.1} Tf {:.4} {:.4} -{:.4} {:.4} {:.2} {:.2} Tm ({}) Tj ET Q\n",
                fsize, c, c, c, c, tx, ty, escaped
            )
        } else {
            let tx = cx - approx_half_w;
            let ty = cy - fsize * 0.35;
            format!(
                "q /GS_ilove_wm gs 0.45 0.45 0.48 rg BT /F_ilove_wm {:.1} Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET Q\n",
                fsize, tx, ty, escaped
            )
        };

        append_overlay_stream_to_page(&mut doc, pid, ops.into_bytes());
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::WatermarkPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_watermark.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!("Tanda air '{}' diterapkan ke {} halaman.", text, total),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 24. POTONG PDF (Crop margins in mm)
pub fn crop_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let pages = doc.get_pages();

    let pt_per_mm = 72.0 / 25.4;
    let top_pt = opts.crop_top_mm.max(0.0) * pt_per_mm;
    let bot_pt = opts.crop_bottom_mm.max(0.0) * pt_per_mm;
    let left_pt = opts.crop_left_mm.max(0.0) * pt_per_mm;
    let right_pt = opts.crop_right_mm.max(0.0) * pt_per_mm;

    for (_, pid) in &pages {
        materialize_page_inheritance(&mut doc, *pid);
        let [x0, y0, x1, y1] = page_media_box(&doc, *pid);
        let nx0 = (x0 + left_pt).min(x1 - 36.0);
        let ny0 = (y0 + bot_pt).min(y1 - 36.0);
        let nx1 = (x1 - right_pt).max(nx0 + 36.0);
        let ny1 = (y1 - top_pt).max(ny0 + 36.0);
        let new_box = vec![
            Object::Real(nx0),
            Object::Real(ny0),
            Object::Real(nx1),
            Object::Real(ny1),
        ];
        if let Ok(pdict) = doc.get_dictionary_mut(*pid) {
            pdict.set("CropBox", new_box.clone());
            pdict.set("MediaBox", new_box);
        }
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::CropPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_dipotong.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!("Margin halaman berhasil dipangkas pada {} halaman.", pages.len()),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 8. PERBAIKI PDF (Repair broken xref/streams/orphans)
pub fn repair_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;

    let mut doc = match Document::load_mem(&orig_bytes) {
        Ok(mut d) => {
            // Fix mismatched stream Length fields and prune dangling/zero-length objects
            for obj in d.objects.values_mut() {
                if let Object::Stream(ref mut s) = obj {
                    s.dict.set("Length", s.content.len() as i64);
                }
            }
            d.delete_zero_length_streams();
            d.prune_objects();
            d.renumber_objects();
            d.compress();
            d
        }
        Err(_) => load_or_rebuild_pdf(&orig_bytes, None)?,
    };

    let page_count = doc.get_pages().len();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::RepairPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_diperbaiki.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "Struktur objek, panjang stream, dan tabel xref dipulihkan ({} halaman).",
            page_count
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 19. PDF KE PDF/A (ISO 19005-1 PDF/A-1b archival metadata & structure cleanup)
pub fn convert_pdf_to_pdfa(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    doc.version = "1.4".to_string();

    let xmp_packet = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:pdf="http://ns.adobe.com/pdf/1.3/">
   <pdfaid:part>1</pdfaid:part>
   <pdfaid:conformance>B</pdfaid:conformance>
   <pdf:Producer>iLoveLOKAL Offline PDF/A Engine</pdf:Producer>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    let meta_stream = Stream::new(
        dictionary! {
            "Type" => "Metadata",
            "Subtype" => "XML",
        },
        xmp_packet.as_bytes().to_vec(),
    )
    .with_compression(false);
    let meta_id = doc.add_object(meta_stream);

    if let Ok(Object::Reference(cat_id)) = doc.trailer.get(b"Root").cloned() {
        if let Ok(cat) = doc.get_dictionary_mut(cat_id) {
            cat.set("Metadata", meta_id);
        }
    }

    let file_hash = Md5::digest(&orig_bytes).to_vec();
    doc.trailer.set(
        "ID",
        vec![
            Object::String(file_hash.clone(), StringFormat::Hexadecimal),
            Object::String(file_hash, StringFormat::Hexadecimal),
        ],
    );

    doc.prune_objects();
    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToPdfA,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_PDFA.pdf"),
        suggested_filter_name: "Dokumen PDF/A",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "Dokumen dikonversi dengan paket metadata arsip ISO 19005-1 (PDF/A-1b).".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// Pure-Rust ISO 32000-1 Standard 128-bit RC4 PDF Encryption & Decryption
// ============================================================================

fn rc4_apply(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s = [0u8; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: usize = 0;
    for i in 0..256 {
        j = (j + s[i] as usize + key[i % key.len()] as usize) & 0xFF;
        s.swap(i, j);
    }
    let mut i: usize = 0;
    j = 0;
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        i = (i + 1) & 0xFF;
        j = (j + s[i] as usize) & 0xFF;
        s.swap(i, j);
        let k = s[(s[i] as usize + s[j] as usize) & 0xFF];
        out.push(b ^ k);
    }
    out
}

fn pad_pdf_password(pw: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    let bytes = pw.as_bytes();
    let n = bytes.len().min(32);
    out[..n].copy_from_slice(&bytes[..n]);
    if n < 32 {
        out[n..32].copy_from_slice(&PDF_PAD_32[..(32 - n)]);
    }
    out
}

fn compute_owner_value_r3(user_pw: &str, owner_pw: &str) -> [u8; 32] {
    let effective_owner = if owner_pw.is_empty() { user_pw } else { owner_pw };
    let padded_owner = pad_pdf_password(effective_owner);
    let mut digest = Md5::digest(padded_owner);
    for _ in 0..50 {
        digest = Md5::digest(digest);
    }
    let key = &digest[..16];
    let mut acc = pad_pdf_password(user_pw).to_vec();
    for round in 0..20u8 {
        let xor_key: Vec<u8> = key.iter().map(|b| b ^ round).collect();
        acc = rc4_apply(&xor_key, &acc);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&acc[..32]);
    out
}

fn compute_file_encryption_key_r3(
    user_pw: &str,
    owner_o: &[u8],
    permissions_p: i32,
    file_id: &[u8],
    key_len_bytes: usize,
) -> Vec<u8> {
    let padded_user = pad_pdf_password(user_pw);
    let mut md5 = Md5::new();
    md5.update(padded_user);
    md5.update(owner_o);
    md5.update(permissions_p.to_le_bytes());
    md5.update(file_id);
    let mut digest = md5.finalize();
    for _ in 0..50 {
        digest = Md5::digest(&digest[..key_len_bytes]);
    }
    digest[..key_len_bytes].to_vec()
}

fn compute_user_value_r3(enc_key: &[u8], file_id: &[u8]) -> [u8; 32] {
    let mut md5 = Md5::new();
    md5.update(PDF_PAD_32);
    md5.update(file_id);
    let hash = md5.finalize();
    let mut acc = hash.to_vec();
    for round in 0..20u8 {
        let xor_key: Vec<u8> = enc_key.iter().map(|b| b ^ round).collect();
        acc = rc4_apply(&xor_key, &acc);
    }
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&acc[..16]);
    out[16..].copy_from_slice(&PDF_PAD_32[..16]);
    out
}

fn object_rc4_key(file_key: &[u8], id: ObjectId) -> Vec<u8> {
    let mut md5 = Md5::new();
    md5.update(file_key);
    let num_le = id.0.to_le_bytes();
    let gen_le = id.1.to_le_bytes();
    md5.update(&num_le[..3]);
    md5.update(&gen_le[..2]);
    let digest = md5.finalize();
    let out_len = (file_key.len() + 5).min(16);
    digest[..out_len].to_vec()
}

fn transform_pdf_object_rc4(obj: &mut Object, obj_key: &[u8]) {
    match obj {
        Object::String(ref mut bytes, _) => {
            *bytes = rc4_apply(obj_key, bytes);
        }
        Object::Array(ref mut arr) => {
            for item in arr {
                transform_pdf_object_rc4(item, obj_key);
            }
        }
        Object::Dictionary(ref mut dict) => {
            for (_, val) in dict.iter_mut() {
                transform_pdf_object_rc4(val, obj_key);
            }
        }
        Object::Stream(ref mut stream) => {
            for (_, val) in stream.dict.iter_mut() {
                transform_pdf_object_rc4(val, obj_key);
            }
            stream.content = rc4_apply(obj_key, &stream.content);
            stream.dict.set("Length", stream.content.len() as i64);
        }
        _ => {}
    }
}

/// 26. PROTEKSI PDF (Encrypt PDF with Standard 128-bit RC4 password)
pub fn protect_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let user_pw = opts.password.trim();
    if user_pw.is_empty() {
        return Err("Masukkan kata sandi (password) untuk mengunci PDF.".to_string());
    }
    let owner_pw = if opts.owner_password.trim().is_empty() {
        user_pw
    } else {
        opts.owner_password.trim()
    };

    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    doc.version = "1.5".to_string();
    doc.compress();
    doc.renumber_objects();

    let file_id = Md5::digest(&orig_bytes).to_vec();
    let permissions_p: i32 = -4; // Full print/copy once opened with password
    let o_val = compute_owner_value_r3(user_pw, owner_pw);
    let file_key = compute_file_encryption_key_r3(user_pw, &o_val, permissions_p, &file_id, 16);
    let u_val = compute_user_value_r3(&file_key, &file_id);

    let all_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    for oid in all_ids {
        let okey = object_rc4_key(&file_key, oid);
        if let Some(obj) = doc.objects.get_mut(&oid) {
            transform_pdf_object_rc4(obj, &okey);
        }
    }

    let encrypt_id = doc.add_object(dictionary! {
        "Filter" => "Standard",
        "V" => 2,
        "R" => 3,
        "Length" => 128,
        "P" => permissions_p as i64,
        "O" => Object::String(o_val.to_vec(), StringFormat::Hexadecimal),
        "U" => Object::String(u_val.to_vec(), StringFormat::Hexadecimal),
    });

    doc.trailer.set("Encrypt", encrypt_id);
    doc.trailer.set(
        "ID",
        vec![
            Object::String(file_id.clone(), StringFormat::Hexadecimal),
            Object::String(file_id, StringFormat::Hexadecimal),
        ],
    );

    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::ProtectPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_terkunci.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "PDF berhasil dienkripsi dengan proteksi kata sandi standar 128-bit.".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// Try lossless pure-Rust RC4-40/RC4-128 decryption on `lopdf::Document` first.
fn try_decrypt_rc4_doc(bytes: &[u8], password: &str) -> Option<Document> {
    let mut doc = Document::load_mem(bytes).ok()?;
    let enc_id = match doc.trailer.get(b"Encrypt").ok()? {
        Object::Reference(id) => Some(*id),
        _ => None,
    };
    let enc_dict = match doc.trailer.get(b"Encrypt").ok()? {
        Object::Reference(id) => doc.get_dictionary(*id).ok()?.clone(),
        Object::Dictionary(d) => d.clone(),
        _ => return None,
    };

    let v = enc_dict.get(b"V").ok()?.as_i64().ok()?;
    let r = enc_dict.get(b"R").ok()?.as_i64().ok()?;
    if !matches!((v, r), (1, 2) | (2, 3)) {
        return None;
    }
    let key_bits = enc_dict
        .get(b"Length")
        .ok()
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(if v == 1 { 40 } else { 128 });
    let key_len = (key_bits as usize) / 8;
    let p_val = enc_dict.get(b"P").ok()?.as_i64().ok()? as i32;
    let o_bytes = enc_dict.get(b"O").ok()?.as_str().ok()?.to_vec();
    let u_bytes = enc_dict.get(b"U").ok()?.as_str().ok()?.to_vec();

    let id_arr = doc.trailer.get(b"ID").ok()?.as_array().ok()?;
    let file_id = id_arr.first()?.as_str().ok()?.to_vec();

    let file_key = if r == 3 {
        let candidate = compute_file_encryption_key_r3(password, &o_bytes, p_val, &file_id, key_len);
        let check_u = compute_user_value_r3(&candidate, &file_id);
        if u_bytes.len() < 16 || check_u[..16] != u_bytes[..16] {
            return None;
        }
        candidate
    } else {
        // R == 2 (40-bit)
        let padded = pad_pdf_password(password);
        let mut md5 = Md5::new();
        md5.update(padded);
        md5.update(&o_bytes);
        md5.update(p_val.to_le_bytes());
        md5.update(&file_id);
        let digest = md5.finalize();
        let candidate = digest[..5].to_vec();
        let check_u = rc4_apply(&candidate, &PDF_PAD_32);
        if check_u != u_bytes {
            return None;
        }
        candidate
    };

    let all_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    for oid in all_ids {
        if Some(oid) == enc_id {
            continue;
        }
        let okey = object_rc4_key(&file_key, oid);
        if let Some(obj) = doc.objects.get_mut(&oid) {
            transform_pdf_object_rc4(obj, &okey);
        }
    }

    doc.trailer.remove(b"Encrypt");
    if let Some(eid) = enc_id {
        doc.objects.remove(&eid);
    }
    Some(doc)
}

/// 25. BUKA PDF TERKUNCI (Unlock password-protected PDF — lossless RC4-40/128 + native WinRT AES-256 fallback)
pub fn unlock_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pw = opts.password.trim();

    let mut unlocked_doc = if let Some(doc) = try_decrypt_rc4_doc(&orig_bytes, pw) {
        doc
    } else {
        load_or_rebuild_pdf(&orig_bytes, Some(pw))?
    };

    unlocked_doc.prune_objects();
    unlocked_doc.compress();
    let out_bytes = save_doc_bytes(&mut unlocked_doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::UnlockPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_terbuka.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "Proteksi kata sandi PDF berhasil dihapus.".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// Rasterize freehand signature strokes (`[0.0..=1.0, 0.0..=1.0]` normalized coords) into a crisp RGBA bitmap.
fn rasterize_signature_strokes(strokes: &[Vec<[f32; 2]>]) -> Option<RgbaImage> {
    let has_points = strokes.iter().any(|s| s.len() >= 2);
    if !has_points {
        return None;
    }

    let w = 480u32;
    let h = 180u32;
    let mut img = RgbaImage::new(w, h);
    let ink = [16u8, 38u8, 124u8]; // Classic fountain-pen navy blue ink

    for stroke in strokes {
        for pair in stroke.windows(2) {
            let x0 = pair[0][0].clamp(0.0, 1.0) * (w as f32 - 16.0) + 8.0;
            let y0 = pair[0][1].clamp(0.0, 1.0) * (h as f32 - 16.0) + 8.0;
            let x1 = pair[1][0].clamp(0.0, 1.0) * (w as f32 - 16.0) + 8.0;
            let y1 = pair[1][1].clamp(0.0, 1.0) * (h as f32 - 16.0) + 8.0;

            let dist = ((x1 - x0).hypot(y1 - y0)).ceil() as i32;
            let steps = dist.max(1) * 2;
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let cx = x0 + (x1 - x0) * t;
                let cy = y0 + (y1 - y0) * t;
                let r = 2.4_f32;
                let min_x = ((cx - r - 1.0).floor() as i32).max(0) as u32;
                let max_x = ((cx + r + 1.0).ceil() as i32).min(w as i32 - 1) as u32;
                let min_y = ((cy - r - 1.0).floor() as i32).max(0) as u32;
                let max_y = ((cy + r + 1.0).ceil() as i32).min(h as i32 - 1) as u32;

                for py in min_y..=max_y {
                    for px in min_x..=max_x {
                        let d = ((px as f32 + 0.5) - cx).hypot((py as f32 + 0.5) - cy);
                        let cov = (r + 0.6 - d).clamp(0.0, 1.0);
                        if cov > 0.01 {
                            let new_a = (cov * 255.0).round() as u8;
                            let cur = img.get_pixel(px, py);
                            if new_a > cur[3] {
                                img.put_pixel(px, py, Rgba([ink[0], ink[1], ink[2], new_a]));
                            }
                        }
                    }
                }
            }
        }
    }

    Some(img)
}

/// 27. TANDA TANGANI PDF (Sign PDF using drawn signature canvas OR uploaded PNG image + signer name)
pub fn sign_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let sig_rgba: RgbaImage = if let Some(ref img_path) = opts.signature_image_path {
        image::open(img_path)
            .map_err(|e| format!("Gagal membaca gambar tanda tangan: {e}"))?
            .to_rgba8()
    } else if let Some(drawn) = rasterize_signature_strokes(&opts.signature_strokes) {
        drawn
    } else {
        return Err(
            "Gambar tanda tangan pada kotak kanvas di sidebar atau pilih file PNG tanda tangan."
                .to_string(),
        );
    };

    let (sw, sh) = sig_rgba.dimensions();
    let mut rgb_raw = Vec::with_capacity((sw * sh * 3) as usize);
    let mut alpha_raw = Vec::with_capacity((sw * sh) as usize);
    for px in sig_rgba.pixels() {
        rgb_raw.push(px[0]);
        rgb_raw.push(px[1]);
        rgb_raw.push(px[2]);
        alpha_raw.push(px[3]);
    }

    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let mut doc = load_or_rebuild_pdf(&orig_bytes, None)?;
    let pages = doc.get_pages();
    let total = pages.len() as u32;

    let target_pages: HashSet<u32> = if opts.page_ranges_input.trim().is_empty() {
        HashSet::from([total]) // Default to last page for signatures if empty
    } else {
        parse_page_ranges(&opts.page_ranges_input, total)?.into_iter().collect()
    };

    let mut smask_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => sw as i64,
            "Height" => sh as i64,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        alpha_raw,
    );
    let _ = smask_stream.compress();
    let smask_id = doc.add_object(smask_stream);

    let mut sig_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => sw as i64,
            "Height" => sh as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "SMask" => smask_id,
        },
        rgb_raw,
    );
    let _ = sig_stream.compress();
    let sig_id = doc.add_object(sig_stream);

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let scale_ratio = (opts.signature_scale_pct.clamp(10.0, 60.0)) / 100.0;

    for (pnum, pid) in pages {
        if !target_pages.contains(&pnum) {
            continue;
        }
        let [x0, y0, x1, y1] = page_media_box(&doc, pid);
        let pw = (x1 - x0).abs();
        let ph = (y1 - y0).abs();

        let draw_w = pw * scale_ratio;
        let draw_h = draw_w * (sh as f32 / sw.max(1) as f32);
        let pad = 36.0;

        let (dx, dy) = match opts.stamp_position {
            StampPosition::BottomRight => (x0 + pw - draw_w - pad, y0 + pad + 12.0),
            StampPosition::BottomLeft => (x0 + pad, y0 + pad + 12.0),
            StampPosition::BottomCenter => (x0 + (pw - draw_w) * 0.5, y0 + pad + 12.0),
            StampPosition::TopRight => (x0 + pw - draw_w - pad, y0 + ph - draw_h - pad),
            StampPosition::TopCenter => (x0 + (pw - draw_w) * 0.5, y0 + ph - draw_h - pad),
            StampPosition::Center => (x0 + (pw - draw_w) * 0.5, y0 + (ph - draw_h) * 0.5),
        };

        let res_id = ensure_page_resources_dict(&mut doc, pid)?;
        attach_subresource(&mut doc, res_id, b"XObject", "Im_ilove_sig", sig_id);
        attach_font_to_resources(&mut doc, res_id, "F_ilove_sig", font_id);

        let mut ops = format!(
            "q {:.2} 0 0 {:.2} {:.2} {:.2} cm /Im_ilove_sig Do Q\n",
            draw_w, draw_h, dx, dy
        );

        let signer = opts.signature_signer_name.trim();
        if !signer.is_empty() {
            let esc = pdf_escape_literal(signer);
            ops.push_str(&format!(
                "q 0.15 0.15 0.20 rg BT /F_ilove_sig 9.5 Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET Q\n",
                dx,
                (dy - 11.0).max(y0 + 8.0),
                esc
            ));
        }

        append_overlay_stream_to_page(&mut doc, pid, ops.into_bytes());
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::SignPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_ditandatangani.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "Tanda tangan berhasil dibubuhkan pada {} halaman.",
            target_pages.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// 28. SAMARKAN PDF / FORENSIC REDACTION (Destroys underlying text by rasterizing & burning black redaction box)
pub fn redact_pdf(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let rendered = win_native::render_pdf_pages(&orig_bytes, None, 180.0, None)?;
    let total = rendered.len() as u32;

    let targets: HashSet<u32> = parse_page_ranges(&opts.page_ranges_input, total)
        .unwrap_or_else(|_| (1..=total).collect())
        .into_iter()
        .collect();

    let rx_pct = (opts.redact_x_pct.clamp(0.0, 98.0)) / 100.0;
    let ry_pct = (opts.redact_y_pct.clamp(0.0, 98.0)) / 100.0;
    let rw_pct = (opts.redact_w_pct.clamp(2.0, 100.0)) / 100.0;
    let rh_pct = (opts.redact_h_pct.clamp(2.0, 100.0)) / 100.0;

    let mut out_imgs = Vec::with_capacity(rendered.len());
    for (idx0, img) in rendered {
        let pnum = idx0 + 1;
        if targets.contains(&pnum) {
            let mut rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let x0 = ((w as f32 * rx_pct) as u32).min(w.saturating_sub(1));
            let y0 = ((h as f32 * ry_pct) as u32).min(h.saturating_sub(1));
            let x1 = ((w as f32 * (rx_pct + rw_pct)) as u32).min(w);
            let y1 = ((h as f32 * (ry_pct + rh_pct)) as u32).min(h);
            for py in y0..y1 {
                for px in x0..x1 {
                    rgba.put_pixel(px, py, Rgba([0, 0, 0, 255]));
                }
            }
            out_imgs.push(DynamicImage::ImageRgba8(rgba));
        } else {
            out_imgs.push(img);
        }
    }

    let mut doc = build_pdf_from_images(
        &out_imgs,
        PdfPaperSize::FitImage,
        PageOrientation::Auto,
        0.0,
        88,
    )?;
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::RedactPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_disamarkan.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "Area rahasia pada {} halaman telah disamarkan & dimusnahkan permanen.",
            targets.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

/// Extract plain text per page from a PDF (`lopdf::extract_text` + offline OCR fallback if scanned/empty).
pub fn extract_pdf_pages_text_with_ocr_fallback(
    pdf_bytes: &[u8],
    force_ocr: bool,
) -> Result<Vec<String>, String> {
    if !force_ocr {
        if let Ok(doc) = Document::load_mem(pdf_bytes) {
            if !doc.is_encrypted() {
                let page_nums: Vec<u32> = doc.get_pages().keys().copied().collect();
                if !page_nums.is_empty() {
                    let mut pages_text = Vec::with_capacity(page_nums.len());
                    let mut non_empty_chars = 0usize;
                    for p in &page_nums {
                        let t = doc.extract_text(&[*p]).unwrap_or_default();
                        non_empty_chars += t.trim().len();
                        pages_text.push(t);
                    }
                    if non_empty_chars >= 12 {
                        return Ok(pages_text);
                    }
                }
            }
        }
    }

    // Scanned PDF or force_ocr: render at 180 DPI and run offline Windows OCR
    let rendered = win_native::render_pdf_pages(pdf_bytes, None, 180.0, None)?;
    let mut out = Vec::with_capacity(rendered.len());
    for (_, img) in &rendered {
        let text = win_native::ocr_image_offline(img).unwrap_or_default();
        out.push(text);
    }
    Ok(out)
}

/// 29. BANDINGKAN PDF (Compare 2 PDF documents — generates visual diff images + text comparison report in `.zip`)
pub fn compare_two_pdfs(paths: &[PathBuf]) -> Result<ToolExecutionResult, String> {
    if paths.len() < 2 {
        return Err("Pilih minimal 2 file PDF untuk dibandingkan.".to_string());
    }
    let bytes_a = fs::read(&paths[0]).map_err(|e| format!("Gagal membaca PDF pertama: {e}"))?;
    let bytes_b = fs::read(&paths[1]).map_err(|e| format!("Gagal membaca PDF kedua: {e}"))?;
    let total_orig = (bytes_a.len() + bytes_b.len()) as u64;

    let name_a = paths[0]
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("A.pdf");
    let name_b = paths[1]
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("B.pdf");

    let text_a = extract_pdf_pages_text_with_ocr_fallback(&bytes_a, false).unwrap_or_default();
    let text_b = extract_pdf_pages_text_with_ocr_fallback(&bytes_b, false).unwrap_or_default();
    let imgs_a = win_native::render_pdf_pages(&bytes_a, None, 120.0, None).unwrap_or_default();
    let imgs_b = win_native::render_pdf_pages(&bytes_b, None, 120.0, None).unwrap_or_default();

    let max_pages = text_a.len().max(text_b.len()).max(imgs_a.len()).max(imgs_b.len());
    let mut report_md = format!(
        "# Laporan Perbandingan PDF — iLoveLOKAL\n\n- **Dokumen A**: `{}` ({} halaman)\n- **Dokumen B**: `{}` ({} halaman)\n\n---\n\n",
        name_a,
        imgs_a.len().max(text_a.len()),
        name_b,
        imgs_b.len().max(text_b.len())
    );

    let mut changed_pages = 0usize;
    let mut zip_cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut zip_cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for p in 0..max_pages {
            let ta = text_a.get(p).map(|s| s.trim()).unwrap_or("");
            let tb = text_b.get(p).map(|s| s.trim()).unwrap_or("");
            let text_same = ta == tb;

            let mut diff_pixels = 0u64;
            if let (Some((_, ia)), Some((_, ib))) = (imgs_a.get(p), imgs_b.get(p)) {
                let ra = ia.to_rgba8();
                let rb = ib.to_rgba8();
                let w = ra.width().min(rb.width());
                let h = ra.height().min(rb.height());
                let mut diff_img = ra.clone();

                for y in 0..h {
                    for x in 0..w {
                        let pa = ra.get_pixel(x, y);
                        let pb = rb.get_pixel(x, y);
                        let delta = (pa[0] as i32 - pb[0] as i32).abs()
                            + (pa[1] as i32 - pb[1] as i32).abs()
                            + (pa[2] as i32 - pb[2] as i32).abs();
                        if delta > 45 {
                            diff_pixels += 1;
                            diff_img.put_pixel(x, y, Rgba([229, 50, 45, 255]));
                        }
                    }
                }

                if diff_pixels > 0 {
                    let mut png_buf = Vec::new();
                    let _ = DynamicImage::ImageRgba8(diff_img)
                        .write_to(&mut Cursor::new(&mut png_buf), image::ImageFormat::Png);
                    let _ = zw.start_file(format!("Diff_Visual_Halaman_{:02}.png", p + 1), zopts);
                    let _ = zw.write_all(&png_buf);
                }
            }

            if !text_same || diff_pixels > 25 {
                changed_pages += 1;
                report_md.push_str(&format!(
                    "## Halaman {} — TERDAPAT PERBEDAAN ({} piksel berubah)\n",
                    p + 1,
                    diff_pixels
                ));
                if !text_same {
                    let lines_a: HashSet<&str> = ta.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                    let lines_b: HashSet<&str> = tb.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                    for rem in lines_a.difference(&lines_b).take(12) {
                        report_md.push_str(&format!("- **[-] Dihapus di B**: {}\n", rem));
                    }
                    for add in lines_b.difference(&lines_a).take(12) {
                        report_md.push_str(&format!("- **[+] Baru di B**: {}\n", add));
                    }
                }
                report_md.push('\n');
            } else {
                report_md.push_str(&format!("## Halaman {} — Identik\n\n", p + 1));
            }
        }

        zw.start_file("Laporan_Perbandingan.md", zopts)
            .map_err(|e| format!("Gagal menulis laporan ke ZIP: {e}"))?;
        zw.write_all(report_md.as_bytes())
            .map_err(|e| format!("Gagal menyimpan laporan: {e}"))?;
        zw.finish()
            .map_err(|e| format!("Gagal menutup ZIP perbandingan: {e}"))?;
    }

    let out_bytes = zip_cur.into_inner();
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool: ToolId::ComparePdf,
        output_bytes: out_bytes,
        suggested_filename: "iLoveLOKAL_Perbandingan_PDF.zip".to_string(),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!(
            "Ditemukan perbedaan pada {} dari {} halaman.",
            changed_pages, max_pages
        ),
        preview_text: Some(report_md),
        file_stats: Vec::new(),
    })
}
