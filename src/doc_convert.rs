use crate::compressor::PerFileStat;
use crate::image_ops;
use crate::pdf_ops::{
    build_pdf_from_images, extract_pdf_pages_text_with_ocr_fallback, save_doc_bytes,
};
use crate::tools::{
    PageOrientation, PdfPaperSize, ScanFilterMode, ToolExecutionResult, ToolId, ToolOptions,
};
use crate::win_native;
use image::{DynamicImage, GrayImage, Rgb, RgbImage};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use xml::reader::{EventReader, XmlEvent};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

// ============================================================================
// Pure-Rust Multi-Page PDF Text & Table Typesetter
// ============================================================================

#[derive(Debug, Clone)]
enum StyledBlock {
    Heading1(String),
    Heading2(String),
    Paragraph(String),
    Bullet(String),
    TableRow(Vec<String>),
    PageBreak,
}

fn pdf_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        let code = ch as u32;
        let clean = match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            '\u{2022}' => '*',
            _ if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) => ch,
            _ => ' ',
        };
        match clean {
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out
}

fn wrap_text_lines(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(12);
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in trimmed.split_whitespace() {
            if current.is_empty() {
                if word.chars().count() > max_chars {
                    let mut buf = String::new();
                    for c in word.chars() {
                        buf.push(c);
                        if buf.chars().count() >= max_chars {
                            lines.push(std::mem::take(&mut buf));
                        }
                    }
                    current = buf;
                } else {
                    current.push_str(word);
                }
            } else if current.chars().count() + 1 + word.chars().count() <= max_chars {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn typeset_blocks_to_pdf(blocks: &[StyledBlock], landscape: bool) -> Result<Vec<u8>, String> {
    let (page_w, page_h) = if landscape {
        (841.89_f32, 595.28_f32)
    } else {
        (595.28_f32, 841.89_f32)
    };
    let margin = 46.0_f32;
    let usable_w = page_w - margin * 2.0;

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_reg_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let font_bold_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });

    let mut page_streams: Vec<String> = Vec::new();
    let mut cur_ops = String::new();
    let mut cur_y = page_h - margin;

    let flush_page = |streams: &mut Vec<String>, ops: &mut String, y: &mut f32| {
        if !ops.is_empty() {
            streams.push(std::mem::take(ops));
        }
        *y = page_h - margin;
    };

    for block in blocks {
        match block {
            StyledBlock::PageBreak => {
                if !cur_ops.is_empty() {
                    flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                }
            }
            StyledBlock::Heading1(t) => {
                let fsize = 18.0_f32;
                let max_ch = (usable_w / (fsize * 0.52)) as usize;
                cur_y -= 8.0;
                for line in wrap_text_lines(t, max_ch) {
                    if cur_y - fsize < margin {
                        flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                    }
                    cur_y -= fsize * 1.32;
                    cur_ops.push_str(&format!(
                        "BT /F2 {:.1} Tf 0.12 0.12 0.16 rg 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                        fsize,
                        margin,
                        cur_y,
                        pdf_escape(&line)
                    ));
                }
                cur_y -= 6.0;
            }
            StyledBlock::Heading2(t) => {
                let fsize = 14.0_f32;
                let max_ch = (usable_w / (fsize * 0.52)) as usize;
                cur_y -= 5.0;
                for line in wrap_text_lines(t, max_ch) {
                    if cur_y - fsize < margin {
                        flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                    }
                    cur_y -= fsize * 1.30;
                    cur_ops.push_str(&format!(
                        "BT /F2 {:.1} Tf 0.02 0.45 0.31 rg 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                        fsize,
                        margin,
                        cur_y,
                        pdf_escape(&line)
                    ));
                }
                cur_y -= 4.0;
            }
            StyledBlock::Paragraph(t) => {
                let fsize = 11.0_f32;
                let max_ch = (usable_w / (fsize * 0.50)) as usize;
                for line in wrap_text_lines(t, max_ch) {
                    if cur_y - fsize * 1.35 < margin {
                        flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                    }
                    cur_y -= fsize * 1.38;
                    if !line.is_empty() {
                        cur_ops.push_str(&format!(
                            "BT /F1 {:.1} Tf 0.18 0.18 0.22 rg 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                            fsize,
                            margin,
                            cur_y,
                            pdf_escape(&line)
                        ));
                    }
                }
                cur_y -= 4.0;
            }
            StyledBlock::Bullet(t) => {
                let fsize = 11.0_f32;
                let indent = 16.0_f32;
                let max_ch = ((usable_w - indent) / (fsize * 0.50)) as usize;
                for (i, line) in wrap_text_lines(t, max_ch).into_iter().enumerate() {
                    if cur_y - fsize * 1.35 < margin {
                        flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                    }
                    cur_y -= fsize * 1.35;
                    if i == 0 {
                        cur_ops.push_str(&format!(
                            "BT /F2 {:.1} Tf 0.02 0.58 0.40 rg 1 0 0 1 {:.2} {:.2} Tm (-) Tj ET\n",
                            fsize,
                            margin + 4.0,
                            cur_y
                        ));
                    }
                    cur_ops.push_str(&format!(
                        "BT /F1 {:.1} Tf 0.18 0.18 0.22 rg 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                        fsize,
                        margin + indent,
                        cur_y,
                        pdf_escape(&line)
                    ));
                }
                cur_y -= 2.0;
            }
            StyledBlock::TableRow(cells) => {
                if cells.is_empty() {
                    continue;
                }
                let row_h = 20.0_f32;
                if cur_y - row_h < margin {
                    flush_page(&mut page_streams, &mut cur_ops, &mut cur_y);
                }
                let cols = cells.len().max(1);
                let col_w = usable_w / cols as f32;
                let max_cell_ch = ((col_w - 8.0) / 5.2).floor().max(4.0) as usize;
                let row_top = cur_y;
                let row_bot = cur_y - row_h;

                for (ci, val) in cells.iter().enumerate() {
                    let cx = margin + ci as f32 * col_w;
                    cur_ops.push_str(&format!(
                        "0.82 0.82 0.86 RG 0.6 w {:.2} {:.2} {:.2} {:.2} re S\n",
                        cx, row_bot, col_w, row_h
                    ));
                    let truncated: String = val.trim().chars().take(max_cell_ch).collect();
                    if !truncated.is_empty() {
                        cur_ops.push_str(&format!(
                            "BT /F1 9.5 Tf 0.16 0.16 0.20 rg 1 0 0 1 {:.2} {:.2} Tm ({}) Tj ET\n",
                            cx + 4.0,
                            row_top - 13.5,
                            pdf_escape(&truncated)
                        ));
                    }
                }
                cur_y = row_bot;
            }
        }
    }

    if !cur_ops.is_empty() || page_streams.is_empty() {
        page_streams.push(cur_ops);
    }

    let res_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_reg_id,
            "F2" => font_bold_id,
        }
    });

    let mut kids: Vec<Object> = Vec::with_capacity(page_streams.len());
    for ops in page_streams {
        let stream_id = doc.add_object(Stream::new(dictionary! {}, ops.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(page_w), Object::Real(page_h)],
            "Resources" => res_id,
            "Contents" => stream_id,
        });
        kids.push(page_id.into());
    }

    let total_p = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => total_p,
        }),
    );
    let cat_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", cat_id);
    doc.compress();
    save_doc_bytes(&mut doc)
}

// ============================================================================
// 6 & 10. PINDAI KE PDF (Scan to PDF) & JPG / GAMBAR KE PDF (Image to PDF)
// ============================================================================

fn apply_document_scan_enhancement(img: DynamicImage, mode: ScanFilterMode) -> DynamicImage {
    match mode {
        ScanFilterMode::CrispBlackWhite => {
            let gray = img.to_luma8();
            let (w, h) = gray.dimensions();
            // Compute global mean brightness and boost paper white cleanly
            let sum: u64 = gray.pixels().map(|p| p[0] as u64).sum();
            let avg = (sum / ((w as u64 * h as u64).max(1))) as i32;
            let thresh = (avg - 14).clamp(115, 195);
            let mut out = GrayImage::new(w, h);
            for (x, y, px) in gray.enumerate_pixels() {
                let v = px[0] as i32;
                let mapped = if v >= thresh + 18 {
                    255u8
                } else if v <= thresh - 32 {
                    18u8
                } else {
                    (((v - (thresh - 32)) * 237) / 50 + 18).clamp(18, 255) as u8
                };
                out.put_pixel(x, y, image::Luma([mapped]));
            }
            DynamicImage::ImageLuma8(out)
        }
        ScanFilterMode::CleanGrayscale => {
            let gray = img.to_luma8();
            let (w, h) = gray.dimensions();
            let mut out = GrayImage::new(w, h);
            for (x, y, px) in gray.enumerate_pixels() {
                let c = ((px[0] as f32 - 128.0) * 1.28 + 136.0).clamp(0.0, 255.0) as u8;
                out.put_pixel(x, y, image::Luma([c]));
            }
            DynamicImage::ImageLuma8(out)
        }
        ScanFilterMode::EnhancedColor => {
            let rgb = img.to_rgb8();
            let (w, h) = rgb.dimensions();
            let mut out = RgbImage::new(w, h);
            for (x, y, px) in rgb.enumerate_pixels() {
                let boost = |v: u8| ((v as f32 - 120.0) * 1.22 + 132.0).clamp(0.0, 255.0) as u8;
                out.put_pixel(x, y, Rgb([boost(px[0]), boost(px[1]), boost(px[2])]));
            }
            DynamicImage::ImageRgb8(out)
        }
    }
}

pub fn images_or_scan_to_pdf(
    paths: &[PathBuf],
    tool: ToolId,
    opts: &ToolOptions,
) -> Result<ToolExecutionResult, String> {
    if paths.is_empty() {
        return Err("Pilih minimal 1 gambar untuk dikonversi ke PDF.".to_string());
    }

    let mut images = Vec::with_capacity(paths.len());
    let mut total_orig = 0u64;
    let mut stats = Vec::with_capacity(paths.len());

    for p in paths {
        let raw = fs::read(p).map_err(|e| format!("Gagal membaca '{}': {e}", p.display()))?;
        let len = raw.len() as u64;
        total_orig += len;
        let decoded = image::load_from_memory(&raw)
            .map_err(|e| format!("Format gambar tidak dikenali ('{}'): {e}", p.display()))?;

        let processed = if tool == ToolId::ScanToPdf {
            apply_document_scan_enhancement(decoded, opts.scan_filter)
        } else {
            decoded
        };
        images.push(processed);

        stats.push(PerFileStat {
            file_name: p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("gambar")
                .to_string(),
            original_size: len,
            compressed_size: len,
        });
    }

    let mut doc = build_pdf_from_images(
        &images,
        opts.paper_size,
        opts.orientation,
        opts.margin_mm,
        opts.jpeg_quality,
    )?;
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;

    let fname = if paths.len() == 1 {
        let stem = paths[0]
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("gambar");
        format!("{stem}.pdf")
    } else if tool == ToolId::ScanToPdf {
        "iLoveLOKAL_Pindaian.pdf".to_string()
    } else {
        "iLoveLOKAL_Gambar_ke_PDF.pdf".to_string()
    };

    Ok(ToolExecutionResult {
        tool,
        output_bytes: out_bytes,
        suggested_filename: fname,
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} gambar berhasil disusun menjadi PDF {} halaman.",
            paths.len(),
            images.len()
        ),
        preview_text: None,
        file_stats: stats,
    })
}

// ============================================================================
// 11. WORD (.docx) KE PDF — Pure-Rust OpenXML Parser
// ============================================================================

fn parse_docx_blocks(bytes: &[u8]) -> Result<Vec<StyledBlock>, String> {
    let mut arch = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("File .docx tidak valid (bukan arsip OpenXML): {e}"))?;
    let mut xml_str = String::new();
    arch.by_name("word/document.xml")
        .map_err(|_| "Struktur word/document.xml tidak ditemukan di dalam file .docx.".to_string())?
        .read_to_string(&mut xml_str)
        .map_err(|e| format!("Gagal membaca word/document.xml: {e}"))?;

    let parser = EventReader::from_str(&xml_str);
    let mut blocks = Vec::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut in_tr = false;
    let mut in_tc = false;
    let mut is_list = false;
    let mut p_style = String::new();
    let mut cur_p = String::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();

    for ev in parser {
        let Ok(ev) = ev else { break };
        match ev {
            XmlEvent::StartElement {
                name, attributes, ..
            } => match name.local_name.as_str() {
                "tr" => {
                    in_tr = true;
                    cur_row.clear();
                }
                "tc" if in_tr => {
                    in_tc = true;
                    cur_cell.clear();
                }
                "p" => {
                    in_p = true;
                    is_list = false;
                    p_style.clear();
                    cur_p.clear();
                }
                "numPr" if in_p => {
                    is_list = true;
                }
                "pStyle" if in_p => {
                    for attr in attributes {
                        if attr.name.local_name == "val" {
                            p_style = attr.value.to_ascii_lowercase();
                        }
                    }
                }
                "t" => {
                    in_t = true;
                }
                "tab" => {
                    if in_tc {
                        cur_cell.push_str("  ");
                    } else if in_p {
                        cur_p.push_str("    ");
                    }
                }
                "br" => {
                    for attr in attributes {
                        if attr.name.local_name == "type" && attr.value == "page" {
                            blocks.push(StyledBlock::PageBreak);
                        }
                    }
                    if in_p {
                        cur_p.push('\n');
                    }
                }
                _ => {}
            },
            XmlEvent::Characters(s) if in_t => {
                if in_tc {
                    cur_cell.push_str(&s);
                } else if in_p {
                    cur_p.push_str(&s);
                }
            }
            XmlEvent::EndElement { name } => match name.local_name.as_str() {
                "t" => in_t = false,
                "p" => {
                    in_p = false;
                    if in_tc {
                        if !cur_cell.ends_with(' ') && !cur_cell.is_empty() {
                            cur_cell.push(' ');
                        }
                    } else {
                        let txt = cur_p.trim().to_string();
                        if txt.is_empty() {
                            blocks.push(StyledBlock::Paragraph(String::new()));
                        } else if p_style.contains("heading1") || p_style.contains("title") {
                            blocks.push(StyledBlock::Heading1(txt));
                        } else if p_style.contains("heading") || p_style.contains("subtitle") {
                            blocks.push(StyledBlock::Heading2(txt));
                        } else if is_list {
                            blocks.push(StyledBlock::Bullet(txt));
                        } else {
                            blocks.push(StyledBlock::Paragraph(txt));
                        }
                    }
                }
                "tc" if in_tr => {
                    in_tc = false;
                    cur_row.push(cur_cell.trim().to_string());
                }
                "tr" => {
                    in_tr = false;
                    if !cur_row.is_empty() {
                        blocks.push(StyledBlock::TableRow(cur_row.clone()));
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    Ok(blocks)
}

pub fn word_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca dokumen Word: {e}"))?;
    let orig_len = raw.len() as u64;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let blocks = if ext == "docx" {
        parse_docx_blocks(&raw)?
    } else {
        // Plain/RTF fallback text extraction
        let text = String::from_utf8_lossy(&raw);
        text.lines()
            .map(|l| StyledBlock::Paragraph(l.to_string()))
            .collect()
    };

    let out_bytes = typeset_blocks_to_pdf(&blocks, false)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::WordToPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "Dokumen Word berhasil dikonversi menjadi PDF secara offline.".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 12. POWERPOINT (.pptx) KE PDF — Pure-Rust Slide Parser
// ============================================================================

pub fn pptx_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file PowerPoint: {e}"))?;
    let orig_len = raw.len() as u64;
    let mut arch = ZipArchive::new(Cursor::new(&raw))
        .map_err(|e| format!("File .pptx tidak valid: {e}"))?;

    let mut slide_names: Vec<(u32, String)> = (0..arch.len())
        .filter_map(|i| arch.by_index(i).ok().map(|f| f.name().to_string()))
        .filter_map(|name| {
            let rest = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
            let num: u32 = rest.parse().ok()?;
            Some((num, name))
        })
        .collect();
    slide_names.sort_by_key(|(n, _)| *n);

    if slide_names.is_empty() {
        return Err("Tidak ditemukan slide di dalam file .pptx.".to_string());
    }

    let mut blocks = Vec::new();
    for (idx, (snum, sname)) in slide_names.iter().enumerate() {
        if idx > 0 {
            blocks.push(StyledBlock::PageBreak);
        }
        let mut xml_str = String::new();
        if let Ok(mut f) = arch.by_name(sname) {
            let _ = f.read_to_string(&mut xml_str);
        }

        let parser = EventReader::from_str(&xml_str);
        let mut in_t = false;
        let mut cur_p = String::new();
        let mut first_heading_done = false;
        blocks.push(StyledBlock::Heading2(format!("Slide {}", snum)));

        for ev in parser {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement { name, .. } if name.local_name == "p" => {
                    cur_p.clear();
                }
                XmlEvent::StartElement { name, .. } if name.local_name == "t" => {
                    in_t = true;
                }
                XmlEvent::Characters(s) if in_t => {
                    cur_p.push_str(&s);
                }
                XmlEvent::EndElement { name } if name.local_name == "t" => {
                    in_t = false;
                }
                XmlEvent::EndElement { name } if name.local_name == "p" => {
                    let t = cur_p.trim().to_string();
                    if !t.is_empty() {
                        if !first_heading_done {
                            blocks.push(StyledBlock::Heading1(t));
                            first_heading_done = true;
                        } else {
                            blocks.push(StyledBlock::Bullet(t));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let out_bytes = typeset_blocks_to_pdf(&blocks, true)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("presentasi");

    Ok(ToolExecutionResult {
        tool: ToolId::PptxToPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} slide PowerPoint berhasil dikonversi ke PDF lanskap.",
            slide_names.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 13. EXCEL (.xlsx & .csv) KE PDF — Pure-Rust Spreadsheet Parser
// ============================================================================

fn parse_csv_rows(content: &str) -> Vec<Vec<String>> {
    let delim = if content.lines().next().map(|l| l.matches(';').count() > l.matches(',').count()).unwrap_or(false) {
        ';'
    } else {
        ','
    };

    let mut rows = Vec::new();
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cells = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        for ch in line.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch == delim && !in_quotes {
                cells.push(std::mem::take(&mut cur));
            } else {
                cur.push(ch);
            }
        }
        cells.push(cur);
        rows.push(cells);
    }
    rows
}

fn parse_xlsx_blocks(bytes: &[u8]) -> Result<Vec<StyledBlock>, String> {
    let mut arch = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("File .xlsx tidak valid: {e}"))?;

    // 1. Load sharedStrings.xml if present
    let mut shared_strings = Vec::new();
    if let Ok(mut ss_file) = arch.by_name("xl/sharedStrings.xml") {
        let mut ss_xml = String::new();
        let _ = ss_file.read_to_string(&mut ss_xml);
        let mut in_si = false;
        let mut in_t = false;
        let mut cur = String::new();
        for ev in EventReader::from_str(&ss_xml) {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement { name, .. } if name.local_name == "si" => {
                    in_si = true;
                    cur.clear();
                }
                XmlEvent::StartElement { name, .. } if in_si && name.local_name == "t" => {
                    in_t = true;
                }
                XmlEvent::Characters(s) if in_t => cur.push_str(&s),
                XmlEvent::EndElement { name } if name.local_name == "t" => in_t = false,
                XmlEvent::EndElement { name } if name.local_name == "si" => {
                    in_si = false;
                    shared_strings.push(cur.clone());
                }
                _ => {}
            }
        }
    }

    // 2. Find worksheet files
    let mut sheet_names: Vec<String> = (0..arch.len())
        .filter_map(|i| arch.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
        .collect();
    sheet_names.sort();

    let mut blocks = Vec::new();
    for (sidx, sname) in sheet_names.iter().enumerate() {
        if sidx > 0 {
            blocks.push(StyledBlock::PageBreak);
        }
        blocks.push(StyledBlock::Heading2(format!("Lembar Kerja {}", sidx + 1)));

        let mut sxml = String::new();
        if let Ok(mut f) = arch.by_name(sname) {
            let _ = f.read_to_string(&mut sxml);
        }

        let mut cur_row: Vec<String> = Vec::new();
        let mut cell_type = String::new();
        let mut in_v = false;
        let mut in_t = false;
        let mut val_buf = String::new();

        for ev in EventReader::from_str(&sxml) {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement { name, .. } if name.local_name == "row" => {
                    cur_row.clear();
                }
                XmlEvent::StartElement {
                    name, attributes, ..
                } if name.local_name == "c" => {
                    cell_type.clear();
                    val_buf.clear();
                    for a in attributes {
                        if a.name.local_name == "t" {
                            cell_type = a.value;
                        }
                    }
                }
                XmlEvent::StartElement { name, .. } if name.local_name == "v" => in_v = true,
                XmlEvent::StartElement { name, .. } if name.local_name == "t" => in_t = true,
                XmlEvent::Characters(s) if in_v || in_t => val_buf.push_str(&s),
                XmlEvent::EndElement { name } if name.local_name == "v" => in_v = false,
                XmlEvent::EndElement { name } if name.local_name == "t" => in_t = false,
                XmlEvent::EndElement { name } if name.local_name == "c" => {
                    let resolved = if cell_type == "s" {
                        val_buf
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared_strings.get(idx).cloned())
                            .unwrap_or_default()
                    } else {
                        val_buf.trim().to_string()
                    };
                    cur_row.push(resolved);
                }
                XmlEvent::EndElement { name } if name.local_name == "row" => {
                    if cur_row.iter().any(|c| !c.is_empty()) {
                        blocks.push(StyledBlock::TableRow(cur_row.clone()));
                    }
                }
                _ => {}
            }
        }
    }

    Ok(blocks)
}

pub fn excel_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file spreadsheet: {e}"))?;
    let orig_len = raw.len() as u64;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let blocks = if ext == "xlsx" {
        parse_xlsx_blocks(&raw)?
    } else {
        let text = String::from_utf8_lossy(&raw);
        parse_csv_rows(&text)
            .into_iter()
            .map(StyledBlock::TableRow)
            .collect()
    };

    let out_bytes = typeset_blocks_to_pdf(&blocks, true)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("tabel");

    Ok(ToolExecutionResult {
        tool: ToolId::ExcelToPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "Tabel spreadsheet berhasil dikonversi ke PDF.".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 14. HTML / MARKDOWN / TXT KE PDF
// ============================================================================

fn strip_html_to_blocks(html: &str) -> Vec<StyledBlock> {
    let mut blocks = Vec::new();
    let mut in_tag = false;
    let mut in_skip = false;
    let mut tag_buf = String::new();
    let mut text_buf = String::new();
    let mut current_kind = 0u8; // 0=p, 1=h1, 2=h2, 3=li

    let flush = |blocks: &mut Vec<StyledBlock>, buf: &mut String, kind: &mut u8| {
        let decoded = buf
            .replace("&nbsp;", " ")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'");
        let clean = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
        if !clean.is_empty() {
            match *kind {
                1 => blocks.push(StyledBlock::Heading1(clean)),
                2 => blocks.push(StyledBlock::Heading2(clean)),
                3 => blocks.push(StyledBlock::Bullet(clean)),
                _ => blocks.push(StyledBlock::Paragraph(clean)),
            }
        }
        buf.clear();
        *kind = 0;
    };

    for ch in html.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let t = tag_buf
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            match t.as_str() {
                "script" | "style" | "head" => in_skip = true,
                "/script" | "/style" | "/head" => in_skip = false,
                "h1" | "title" => {
                    flush(&mut blocks, &mut text_buf, &mut current_kind);
                    current_kind = 1;
                }
                "h2" | "h3" | "h4" => {
                    flush(&mut blocks, &mut text_buf, &mut current_kind);
                    current_kind = 2;
                }
                "li" => {
                    flush(&mut blocks, &mut text_buf, &mut current_kind);
                    current_kind = 3;
                }
                "p" | "/p" | "div" | "/div" | "/h1" | "/h2" | "/h3" | "/li" | "br" | "br/"
                | "tr" | "/tr" => {
                    flush(&mut blocks, &mut text_buf, &mut current_kind);
                }
                "td" | "th" => text_buf.push_str("  |  "),
                _ => {}
            }
        } else if in_tag {
            tag_buf.push(ch);
        } else if !in_skip {
            text_buf.push(ch);
        }
    }
    flush(&mut blocks, &mut text_buf, &mut current_kind);
    blocks
}

fn parse_markdown_to_blocks(md: &str) -> Vec<StyledBlock> {
    let mut blocks = Vec::new();
    for line in md.lines() {
        let trimmed = line.trim();
        if let Some(h1) = trimmed.strip_prefix("# ") {
            blocks.push(StyledBlock::Heading1(h1.to_string()));
        } else if let Some(h2) = trimmed
            .strip_prefix("## ")
            .or_else(|| trimmed.strip_prefix("### "))
        {
            blocks.push(StyledBlock::Heading2(h2.to_string()));
        } else if let Some(li) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            blocks.push(StyledBlock::Bullet(li.to_string()));
        } else if trimmed.starts_with('|') && trimmed.ends_with('|') {
            if !trimmed.contains("---") {
                let cells: Vec<String> = trimmed
                    .trim_matches('|')
                    .split('|')
                    .map(|c| c.trim().to_string())
                    .collect();
                blocks.push(StyledBlock::TableRow(cells));
            }
        } else {
            blocks.push(StyledBlock::Paragraph(trimmed.to_string()));
        }
    }
    blocks
}

pub fn html_or_text_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file: {e}"))?;
    let orig_len = raw.len() as u64;
    let text = String::from_utf8_lossy(&raw);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let blocks = if matches!(ext.as_str(), "html" | "htm") {
        strip_html_to_blocks(&text)
    } else {
        parse_markdown_to_blocks(&text)
    };

    let out_bytes = typeset_blocks_to_pdf(&blocks, false)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::HtmlToPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: "Dokumen HTML/Markdown/Teks berhasil dikonversi ke PDF A4.".to_string(),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 15. PDF KE JPG / PNG / WebP
// ============================================================================

pub fn pdf_to_images(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let dpi = (opts.render_dpi.clamp(72, 300)) as f32;
    let rendered = win_native::render_pdf_pages(&orig_bytes, None, dpi, None)?;
    let ext = opts.image_format.ext();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("halaman");

    if rendered.len() == 1 {
        let (_, ref img) = rendered[0];
        let encoded = image_ops::encode_dynamic_image_to_format(img, opts.image_format, opts.jpeg_quality)?;
        let out_len = encoded.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PdfToJpg,
            output_bytes: encoded,
            suggested_filename: format!("{stem}_hal_1.{ext}"),
            suggested_filter_name: "Gambar",
            suggested_extension: ext.to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: format!("1 halaman PDF dirender ke {} ({} DPI).", opts.image_format.label(), opts.render_dpi),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    let mut zip_cur = Cursor::new(Vec::new());
    let mut stats = Vec::with_capacity(rendered.len());
    {
        let mut zw = ZipWriter::new(&mut zip_cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for (idx0, img) in &rendered {
            let encoded =
                image_ops::encode_dynamic_image_to_format(img, opts.image_format, opts.jpeg_quality)?;
            let fname = format!("{stem}_hal_{:03}.{ext}", idx0 + 1);
            zw.start_file(&fname, zopts)
                .map_err(|e| format!("Gagal menulis gambar ke ZIP: {e}"))?;
            zw.write_all(&encoded)
                .map_err(|e| format!("Gagal menyimpan data gambar: {e}"))?;
            stats.push(PerFileStat {
                file_name: fname,
                original_size: orig_len / (rendered.len() as u64).max(1),
                compressed_size: encoded.len() as u64,
            });
        }
        zw.finish()
            .map_err(|e| format!("Gagal menutup arsip ZIP: {e}"))?;
    }

    let out_bytes = zip_cur.into_inner();
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToJpg,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_{ext}.zip"),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} halaman PDF berhasil dirender menjadi {} ({} DPI).",
            rendered.len(),
            opts.image_format.label(),
            opts.render_dpi
        ),
        preview_text: None,
        file_stats: stats,
    })
}

// ============================================================================
// 9. OCR PDF (Searchable invisible text layer + extracted text preview)
// ============================================================================

pub fn ocr_pdf_offline(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let rendered = win_native::render_pdf_pages(&orig_bytes, None, 180.0, None)?;

    let imgs: Vec<DynamicImage> = rendered.iter().map(|(_, im)| im.clone()).collect();
    let mut doc = build_pdf_from_images(
        &imgs,
        PdfPaperSize::FitImage,
        PageOrientation::Auto,
        0.0,
        86,
    )?;

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });

    let page_map = doc.get_pages();
    let page_ids: Vec<ObjectId> = page_map.values().copied().collect();
    let mut full_ocr_report = String::new();

    for (i, (_, img)) in rendered.iter().enumerate() {
        let ocr_txt = win_native::ocr_image_offline(img).unwrap_or_default();
        if !ocr_txt.trim().is_empty() {
            full_ocr_report.push_str(&format!("--- Halaman {} ---\n{}\n\n", i + 1, ocr_txt.trim()));
        }

        if let Some(&pid) = page_ids.get(i) {
            // Attach font & add invisible searchable text stream (3 Tr = invisible PDF text rendering mode!)
            if let Ok(Object::Reference(res_id)) = doc
                .get_dictionary(pid)
                .and_then(|d| d.get(b"Resources").cloned())
            {
                if let Ok(rdict) = doc.get_dictionary_mut(res_id) {
                    rdict.set("Font", dictionary! { "F_ocr" => font_id });
                }
            }

            let mut ops = String::from("q BT 3 Tr /F_ocr 10 Tf 1 0 0 1 24 760 Tm 12 TL\n");
            for line in ocr_txt.lines().take(65) {
                if !line.trim().is_empty() {
                    ops.push_str(&format!("({}) '\n", pdf_escape(line)));
                }
            }
            ops.push_str("ET Q\n");

            let ocr_stream_id = doc.add_object(Stream::new(dictionary! {}, ops.into_bytes()));
            if let Ok(pdict) = doc.get_dictionary_mut(pid) {
                if let Ok(prev) = pdict.get(b"Contents").cloned() {
                    pdict.set("Contents", vec![prev, ocr_stream_id.into()]);
                }
            }
        }
    }

    doc.compress();
    let out_bytes = save_doc_bytes(&mut doc)?;
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::OcrPdf,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_OCR_Searchable.pdf"),
        suggested_filter_name: "Dokumen PDF",
        suggested_extension: "pdf".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "OCR offline selesai pada {} halaman (lapisan teks searchable disisipkan).",
            rendered.len()
        ),
        preview_text: if full_ocr_report.is_empty() {
            None
        } else {
            Some(full_ocr_report)
        },
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 16. PDF KE WORD (.docx OpenXML Generator)
// ============================================================================

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c == '\t' || c == '\n' || c == '\r' || (c as u32 >= 0x20) => out.push(c),
            _ => {}
        }
    }
    out
}

pub fn pdf_to_word_docx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pages_text = extract_pdf_pages_text_with_ocr_fallback(&orig_bytes, false)?;

    let mut body_xml = String::new();
    for (idx, page_txt) in pages_text.iter().enumerate() {
        if idx > 0 {
            body_xml.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#);
        }
        for line in page_txt.lines() {
            let clean = line.trim_end();
            body_xml.push_str(&format!(
                r#"<w:p><w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
                xml_escape(clean)
            ));
        }
    }

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body_xml}
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for (name, content) in [
            ("[Content_Types].xml", content_types),
            ("_rels/.rels", root_rels),
            ("word/document.xml", document_xml.as_str()),
        ] {
            zw.start_file(name, zopts)
                .map_err(|e| format!("Gagal membuat paket DOCX: {e}"))?;
            zw.write_all(content.as_bytes())
                .map_err(|e| format!("Gagal menulis XML DOCX: {e}"))?;
        }
        zw.finish()
            .map_err(|e| format!("Gagal menutup paket DOCX: {e}"))?;
    }

    let out_bytes = cur.into_inner();
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToWord,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.docx"),
        suggested_filter_name: "Dokumen Word (*.docx)",
        suggested_extension: "docx".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "Teks dari {} halaman PDF berhasil diekspor ke dokumen Word (.docx).",
            pages_text.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 17. PDF KE POWERPOINT (.pptx OpenXML Presentation Generator)
// ============================================================================

pub fn pdf_to_pptx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let rendered = win_native::render_pdf_pages(&orig_bytes, None, 150.0, None)?;
    if rendered.is_empty() {
        return Err("Dokumen PDF kosong.".to_string());
    }

    let slide_cx = 9_144_000_i64; // 10 inches in EMUs
    let slide_cy = 5_143_500_i64; // 5.625 inches (16:9) in EMUs

    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        let mut ct_overrides = String::from(
            r#"<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>"#,
        );

        let mut pres_rels = String::from(
            r#"<Relationship Id="rIdMaster1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>"#,
        );
        let mut sld_id_lst = String::new();

        for (i, (_, img)) in rendered.iter().enumerate() {
            let snum = i + 1;
            let mut png_bytes = Vec::new();
            img.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
                .map_err(|e| format!("Gagal mengenkode gambar slide {snum}: {e}"))?;

            zw.start_file(format!("ppt/media/slide{snum}.png"), zopts)
                .map_err(|e| e.to_string())?;
            zw.write_all(&png_bytes).map_err(|e| e.to_string())?;

            // Fit page aspect ratio centered on 16:9 slide
            let (iw, ih) = (img.width().max(1) as f64, img.height().max(1) as f64);
            let scale = (slide_cx as f64 / iw).min(slide_cy as f64 / ih);
            let pic_cx = (iw * scale).round() as i64;
            let pic_cy = (ih * scale).round() as i64;
            let pic_x = (slide_cx - pic_cx) / 2;
            let pic_y = (slide_cy - pic_cy) / 2;

            let slide_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
      <p:pic>
        <p:nvPicPr><p:cNvPr id="2" name="Page {snum}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>
        <p:blipFill><a:blip r:embed="rIdImg1"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>
        <p:spPr><a:xfrm><a:off x="{pic_x}" y="{pic_y}"/><a:ext cx="{pic_cx}" cy="{pic_cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr>
      </p:pic>
    </p:spTree>
  </p:cSld>
</p:sld>"#
            );
            zw.start_file(format!("ppt/slides/slide{snum}.xml"), zopts)
                .map_err(|e| e.to_string())?;
            zw.write_all(slide_xml.as_bytes())
                .map_err(|e| e.to_string())?;

            let slide_rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdLayout1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/slide{snum}.png"/>
</Relationships>"#
            );
            zw.start_file(format!("ppt/slides/_rels/slide{snum}.xml.rels"), zopts)
                .map_err(|e| e.to_string())?;
            zw.write_all(slide_rels.as_bytes())
                .map_err(|e| e.to_string())?;

            ct_overrides.push_str(&format!(
                r#"<Override PartName="/ppt/slides/slide{snum}.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#
            ));
            pres_rels.push_str(&format!(
                r#"<Relationship Id="rIdSld{snum}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{snum}.xml"/>"#
            ));
            sld_id_lst.push_str(&format!(
                r#"<p:sldId id="{}" r:id="rIdSld{snum}"/>"#,
                255 + snum
            ));
        }

        let content_types = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  {ct_overrides}
</Types>"#
        );

        let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;

        let pres_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rIdMaster1"/></p:sldMasterIdLst>
  <p:sldIdLst>{sld_id_lst}</p:sldIdLst>
  <p:sldSz cx="{slide_cx}" cy="{slide_cy}"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>"#
        );

        let pres_rels_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{pres_rels}</Relationships>"#
        );

        let master_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr></p:spTree></p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
  <p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rIdLayout1"/></p:sldLayoutIdLst>
</p:sldMaster>"#;

        let master_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdLayout1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>"#;

        let layout_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank">
  <p:cSld name="Blank"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr></p:spTree></p:cSld>
</p:sldLayout>"#;

        let layout_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdMaster1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>"#;

        for (fname, content) in [
            ("[Content_Types].xml", content_types.as_str()),
            ("_rels/.rels", root_rels),
            ("ppt/presentation.xml", pres_xml.as_str()),
            ("ppt/_rels/presentation.xml.rels", pres_rels_xml.as_str()),
            ("ppt/slideMasters/slideMaster1.xml", master_xml),
            ("ppt/slideMasters/_rels/slideMaster1.xml.rels", master_rels),
            ("ppt/slideLayouts/slideLayout1.xml", layout_xml),
            ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", layout_rels),
        ] {
            zw.start_file(fname, zopts).map_err(|e| e.to_string())?;
            zw.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        }

        zw.finish().map_err(|e| e.to_string())?;
    }

    let out_bytes = cur.into_inner();
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("presentasi");

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToPptx,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.pptx"),
        suggested_filter_name: "Presentasi PowerPoint (*.pptx)",
        suggested_extension: "pptx".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} halaman PDF berhasil dikonversi ke slide PowerPoint (.pptx).",
            rendered.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 18. PDF KE EXCEL (.xlsx OpenXML Workbook Generator)
// ============================================================================

fn excel_col_letter(mut col_idx: usize) -> String {
    let mut name = Vec::new();
    loop {
        name.push((b'A' + (col_idx % 26) as u8) as char);
        if col_idx < 26 {
            break;
        }
        col_idx = col_idx / 26 - 1;
    }
    name.into_iter().rev().collect()
}

fn split_line_into_columns(line: &str) -> Vec<String> {
    if line.contains('\t') {
        return line.split('\t').map(|s| s.trim().to_string()).collect();
    }
    if line.matches('|').count() >= 2 {
        return line
            .trim_matches('|')
            .split('|')
            .map(|s| s.trim().to_string())
            .collect();
    }
    // Split on 2+ consecutive spaces (standard PDF column extraction gap)
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut space_run = 0usize;
    for ch in line.chars() {
        if ch == ' ' {
            space_run += 1;
        } else {
            if space_run >= 2 && !cur.is_empty() {
                cols.push(std::mem::take(&mut cur));
            } else if space_run == 1 && !cur.is_empty() {
                cur.push(' ');
            }
            space_run = 0;
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        cols.push(cur);
    }
    cols
}

pub fn pdf_to_excel_xlsx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pages_text = extract_pdf_pages_text_with_ocr_fallback(&orig_bytes, false)?;

    let mut rows_xml = String::new();
    let mut row_num = 1usize;

    for (pidx, ptxt) in pages_text.iter().enumerate() {
        if pages_text.len() > 1 {
            rows_xml.push_str(&format!(
                r#"<row r="{row_num}"><c r="A{row_num}" t="inlineStr"><is><t>--- Halaman {} ---</t></is></c></row>"#,
                pidx + 1
            ));
            row_num += 1;
        }
        for line in ptxt.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cols = split_line_into_columns(trimmed);
            rows_xml.push_str(&format!(r#"<row r="{row_num}">"#));
            for (ci, val) in cols.iter().enumerate() {
                let col_ref = format!("{}{}", excel_col_letter(ci), row_num);
                if let Ok(num) = val.replace(',', "").parse::<f64>() {
                    if val.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == ',')
                        && !val.is_empty()
                    {
                        rows_xml.push_str(&format!(r#"<c r="{col_ref}"><v>{num}</v></c>"#));
                        continue;
                    }
                }
                rows_xml.push_str(&format!(
                    r#"<c r="{col_ref}" t="inlineStr"><is><t>{}</t></is></c>"#,
                    xml_escape(val)
                ));
            }
            rows_xml.push_str("</row>");
            row_num += 1;
        }
    }

    let sheet_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>{rows_xml}</sheetData>
</worksheet>"#
    );

    let workbook_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Hasil Ekstraksi PDF" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;

    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;

    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for (fname, content) in [
            ("[Content_Types].xml", content_types),
            ("_rels/.rels", root_rels),
            ("xl/workbook.xml", workbook_xml),
            ("xl/_rels/workbook.xml.rels", wb_rels),
            ("xl/worksheets/sheet1.xml", sheet_xml.as_str()),
        ] {
            zw.start_file(fname, zopts).map_err(|e| e.to_string())?;
            zw.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
    }

    let out_bytes = cur.into_inner();
    let out_len = out_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("data");

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToExcel,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.xlsx"),
        suggested_filter_name: "Spreadsheet Excel (*.xlsx)",
        suggested_extension: "xlsx".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} baris data berhasil diekspor ke buku kerja Excel (.xlsx).",
            row_num.saturating_sub(1)
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 20. PDF KE MARKDOWN + RINGKASAN EKSTRAKTIF LOKAL (100% Offline Summary)
// ============================================================================

fn generate_local_extractive_summary(full_text: &str, max_sentences: usize) -> Vec<String> {
    let stopwords: HashSet<&str> = [
        "yang", "dan", "di", "ke", "dari", "ini", "itu", "dengan", "untuk", "pada", "adalah",
        "sebagai", "dalam", "atau", "juga", "tidak", "akan", "oleh", "the", "and", "of", "to",
        "in", "is", "for", "that", "with", "on", "as", "are", "this", "by", "be",
    ]
    .into_iter()
    .collect();

    let mut freq: HashMap<String, usize> = HashMap::new();
    for word in full_text
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_lowercase())
        .filter(|w| w.len() >= 4 && !stopwords.contains(w.as_str()))
    {
        *freq.entry(word).or_insert(0) += 1;
    }

    let sentences: Vec<(usize, String)> = full_text
        .split(|c| c == '.' || c == '!' || c == '?' || c == '\n')
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| s.len() >= 35 && s.split_whitespace().count() >= 6)
        .enumerate()
        .collect();

    let mut scored: Vec<(usize, usize, String)> = sentences
        .into_iter()
        .map(|(idx, sent)| {
            let words: Vec<String> = sent
                .split(|c: char| !c.is_alphanumeric())
                .map(|w| w.to_lowercase())
                .filter(|w| w.len() >= 4)
                .collect();
            let score: usize = words
                .iter()
                .map(|w| *freq.get(w).unwrap_or(&0))
                .sum::<usize>()
                / (words.len().max(1));
            (idx, score, sent)
        })
        .collect();

    scored.sort_by(|a, b| b.1.cmp(&a.1));
    let mut top: Vec<(usize, String)> = scored
        .into_iter()
        .take(max_sentences)
        .map(|(idx, _, s)| (idx, s))
        .collect();
    top.sort_by_key(|(idx, _)| *idx);
    top.into_iter().map(|(_, s)| s).collect()
}

pub fn pdf_to_markdown(path: &Path, opts: &ToolOptions) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pages = extract_pdf_pages_text_with_ocr_fallback(&orig_bytes, false)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    let combined = pages.join("\n\n");
    let word_count = combined.split_whitespace().count();
    let read_mins = (word_count / 200).max(1);

    let mut md = format!("# {}\n\n", stem);
    if opts.include_summary_in_md {
        md.push_str(&format!(
            "> **Statistik Dokumen (iLoveLOKAL Offline Intelligence)**: {} halaman • {} kata • Estimasi baca ~{} menit\n\n",
            pages.len(),
            word_count,
            read_mins
        ));
        let key_points = generate_local_extractive_summary(&combined, 5);
        if !key_points.is_empty() {
            md.push_str("## Ringkasan Poin Utama\n\n");
            for pt in key_points {
                md.push_str(&format!("- {}.\n", pt));
            }
            md.push_str("\n---\n\n");
        }
    }

    for (i, ptxt) in pages.iter().enumerate() {
        md.push_str(&format!("## Halaman {}\n\n{}\n\n", i + 1, ptxt.trim()));
    }

    let out_bytes = md.clone().into_bytes();
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToMarkdown,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.md"),
        suggested_filter_name: "Dokumen Markdown (*.md)",
        suggested_extension: "md".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} halaman PDF ({} kata) diekstrak ke format Markdown.",
            pages.len(),
            word_count
        ),
        preview_text: Some(md),
        file_stats: Vec::new(),
    })
}
