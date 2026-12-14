use crate::compressor::{compress_files_parallel, PerFileStat};
use crate::doc_convert;
use crate::pdf_ops;
use crate::tools::{
    CropAspectPreset, ImageOutputFormat, PhotoFilterPreset, ResizeMode, RotationChoice,
    StampPosition, ToolExecutionResult, ToolId, ToolOptions,
};
use crate::win_native;
use image::{
    codecs::{
        ico::{IcoEncoder, IcoFrame},
        jpeg::JpegEncoder,
    },
    imageops::FilterType,
    DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder, ImageFormat, Rgba, RgbaImage,
};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

pub fn encode_dynamic_image_to_format(
    img: &DynamicImage,
    fmt: ImageOutputFormat,
    quality: u8,
) -> Result<Vec<u8>, String> {
    let q = quality.clamp(20, 100);
    match fmt {
        ImageOutputFormat::Jpg => {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut rgb = Vec::with_capacity((w * h * 3) as usize);
            for px in rgba.pixels() {
                let a = px[3] as u16;
                let inv = 255 - a;
                rgb.push(((px[0] as u16 * a + 255 * inv) / 255) as u8);
                rgb.push(((px[1] as u16 * a + 255 * inv) / 255) as u8);
                rgb.push(((px[2] as u16 * a + 255 * inv) / 255) as u8);
            }
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, q)
                .write_image(&rgb, w, h, ExtendedColorType::Rgb8)
                .map_err(|e| format!("Gagal mengenkode JPG: {e}"))?;
            Ok(out)
        }
        ImageOutputFormat::Png => {
            let mut out = Vec::new();
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                .map_err(|e| format!("Gagal mengenkode PNG: {e}"))?;
            Ok(out)
        }
        ImageOutputFormat::Webp => match webp::Encoder::from_image(img) {
            Ok(enc) => Ok(enc.encode(q as f32).to_vec()),
            Err(_) => {
                let rgba = img.to_rgba8();
                Ok(
                    webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height())
                        .encode(q as f32)
                        .to_vec(),
                )
            }
        },
        ImageOutputFormat::Bmp => {
            let mut out = Vec::new();
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Bmp)
                .map_err(|e| format!("Gagal mengenkode BMP: {e}"))?;
            Ok(out)
        }
        ImageOutputFormat::Ico => {
            let rgba = img.to_rgba8();
            let sizes: [u32; 5] = [16, 32, 48, 64, 256];
            let mut bufs = Vec::with_capacity(sizes.len());
            for &sz in &sizes {
                bufs.push((
                    sz,
                    image::imageops::resize(&rgba, sz, sz, FilterType::Lanczos3),
                ));
            }
            let mut frames = Vec::with_capacity(bufs.len());
            for (sz, b) in &bufs {
                let frame = IcoFrame::as_png(b.as_raw(), *sz, *sz, ExtendedColorType::Rgba8)
                    .map_err(|e| format!("Gagal menyiapkan frame ICO: {e}"))?;
                frames.push(frame);
            }
            let mut out = Vec::new();
            IcoEncoder::new(&mut out)
                .encode_images(&frames)
                .map_err(|e| format!("Gagal mengenkode ICO: {e}"))?;
            Ok(out)
        }
    }
}

fn format_from_path_ext(path: &Path) -> ImageOutputFormat {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => ImageOutputFormat::Png,
        "webp" => ImageOutputFormat::Webp,
        "bmp" => ImageOutputFormat::Bmp,
        _ => ImageOutputFormat::Jpg,
    }
}

/// Compact 5x7 ASCII bitmap font for zero-dependency image watermark rendering.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        ':' => [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '@' | '©' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110],
        _ => [0b00000; 7],
    }
}

fn stamp_text_watermark_on_rgba(
    rgba: &mut RgbaImage,
    text: &str,
    pos: StampPosition,
    opacity_pct: u8,
) {
    let clean: String = text.trim().chars().take(48).collect();
    if clean.is_empty() {
        return;
    }
    let (iw, ih) = rgba.dimensions();
    if iw < 32 || ih < 32 {
        return;
    }

    let scale = ((iw.min(ih) / 140).max(2)).min(10);
    let char_adv = 6 * scale;
    let text_w = (clean.chars().count() as u32 * char_adv).saturating_sub(scale);
    let text_h = 7 * scale;
    let pad = (16 * scale / 3).max(8);

    let (start_x, start_y) = match pos {
        StampPosition::BottomCenter => (iw.saturating_sub(text_w) / 2, ih.saturating_sub(text_h + pad)),
        StampPosition::BottomRight => (iw.saturating_sub(text_w + pad), ih.saturating_sub(text_h + pad)),
        StampPosition::BottomLeft => (pad, ih.saturating_sub(text_h + pad)),
        StampPosition::TopCenter => (iw.saturating_sub(text_w) / 2, pad),
        StampPosition::TopRight => (iw.saturating_sub(text_w + pad), pad),
        StampPosition::Center => (iw.saturating_sub(text_w) / 2, ih.saturating_sub(text_h) / 2),
    };

    let alpha = (opacity_pct.clamp(10, 100) as f32) / 100.0;

    // Subtle dark translucent pill behind text for high readability on both light & dark photos
    let bg_a = alpha * 0.45;
    let box_x0 = start_x.saturating_sub(scale * 2);
    let box_y0 = start_y.saturating_sub(scale * 2);
    let box_x1 = (start_x + text_w + scale * 2).min(iw);
    let box_y1 = (start_y + text_h + scale * 2).min(ih);

    for py in box_y0..box_y1 {
        for px in box_x0..box_x1 {
            let dst = rgba.get_pixel_mut(px, py);
            dst[0] = ((dst[0] as f32 * (1.0 - bg_a)) + 15.0 * bg_a) as u8;
            dst[1] = ((dst[1] as f32 * (1.0 - bg_a)) + 15.0 * bg_a) as u8;
            dst[2] = ((dst[2] as f32 * (1.0 - bg_a)) + 18.0 * bg_a) as u8;
        }
    }

    for (ci, ch) in clean.chars().enumerate() {
        let bitmap = glyph_5x7(ch);
        let gx0 = start_x + (ci as u32) * char_adv;
        for (row_idx, &bits) in bitmap.iter().enumerate() {
            for col_idx in 0..5u32 {
                if (bits & (1 << (4 - col_idx))) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let px = gx0 + col_idx * scale + dx;
                            let py = start_y + (row_idx as u32) * scale + dy;
                            if px < iw && py < ih {
                                let dst = rgba.get_pixel_mut(px, py);
                                dst[0] = ((dst[0] as f32 * (1.0 - alpha)) + 255.0 * alpha) as u8;
                                dst[1] = ((dst[1] as f32 * (1.0 - alpha)) + 255.0 * alpha) as u8;
                                dst[2] = ((dst[2] as f32 * (1.0 - alpha)) + 255.0 * alpha) as u8;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn apply_photo_filter(img: DynamicImage, filter: PhotoFilterPreset) -> DynamicImage {
    match filter {
        PhotoFilterPreset::None => img,
        PhotoFilterPreset::Grayscale => DynamicImage::ImageLuma8(img.to_luma8()),
        PhotoFilterPreset::Sepia => {
            let mut rgba = img.to_rgba8();
            for px in rgba.pixels_mut() {
                let r = px[0] as f32;
                let g = px[1] as f32;
                let b = px[2] as f32;
                let nr = (0.393 * r + 0.769 * g + 0.189 * b).min(255.0) as u8;
                let ng = (0.349 * r + 0.686 * g + 0.168 * b).min(255.0) as u8;
                let nb = (0.272 * r + 0.534 * g + 0.131 * b).min(255.0) as u8;
                *px = Rgba([nr, ng, nb, px[3]]);
            }
            DynamicImage::ImageRgba8(rgba)
        }
        PhotoFilterPreset::Sharpen => img.unsharpen(2.2, 2),
        PhotoFilterPreset::Brighten => img.brighten(28),
        PhotoFilterPreset::HighContrast => img.adjust_contrast(28.0),
        PhotoFilterPreset::Blur => img.blur(2.2),
        PhotoFilterPreset::Invert => {
            let mut copy = img;
            copy.invert();
            copy
        }
    }
}

fn transform_single_image(
    path: &Path,
    tool: ToolId,
    opts: &ToolOptions,
) -> Result<(String, u64, Vec<u8>, String), String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca '{}': {e}", path.display()))?;
    let orig_len = raw.len() as u64;
    let img = image::load_from_memory(&raw)
        .map_err(|e| format!("Gagal membuka gambar '{}': {e}", path.display()))?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("gambar");

    let (processed, target_fmt, suffix) = match tool {
        ToolId::ResizeImage => {
            let (w, h) = img.dimensions();
            let out = match opts.resize_mode {
                ResizeMode::ByPercentage => {
                    let pct = opts.resize_percent.clamp(5, 400);
                    let nw = ((w as u64 * pct as u64) / 100).max(1) as u32;
                    let nh = ((h as u64 * pct as u64) / 100).max(1) as u32;
                    img.resize_exact(nw, nh, FilterType::Lanczos3)
                }
                ResizeMode::ByMaxPixels => img.resize(
                    opts.resize_width.max(16),
                    opts.resize_height.max(16),
                    FilterType::Lanczos3,
                ),
                ResizeMode::ByExactPixels => img.resize_exact(
                    opts.resize_width.max(16),
                    opts.resize_height.max(16),
                    FilterType::Lanczos3,
                ),
            };
            (out, format_from_path_ext(path), "_resize")
        }
        ToolId::CropImage => {
            let (w, h) = img.dimensions();
            let (cx, cy, cw, ch) = match opts.crop_preset {
                CropAspectPreset::CustomMarginsPct => {
                    let l = ((w as f32) * (opts.crop_left_mm.clamp(0.0, 45.0) / 100.0)) as u32;
                    let r = ((w as f32) * (opts.crop_right_mm.clamp(0.0, 45.0) / 100.0)) as u32;
                    let t = ((h as f32) * (opts.crop_top_mm.clamp(0.0, 45.0) / 100.0)) as u32;
                    let b = ((h as f32) * (opts.crop_bottom_mm.clamp(0.0, 45.0) / 100.0)) as u32;
                    let nw = w.saturating_sub(l + r).max(8);
                    let nh = h.saturating_sub(t + b).max(8);
                    (l.min(w - nw), t.min(h - nh), nw, nh)
                }
                preset => {
                    let ratio = match preset {
                        CropAspectPreset::Square1x1 => 1.0,
                        CropAspectPreset::Wide16x9 => 16.0 / 9.0,
                        CropAspectPreset::Standard4x3 => 4.0 / 3.0,
                        CropAspectPreset::Photo3x2 => 3.0 / 2.0,
                        CropAspectPreset::Story9x16 => 9.0 / 16.0,
                        CropAspectPreset::CustomMarginsPct => 1.0,
                    };
                    let cur_ratio = w as f32 / h.max(1) as f32;
                    let (cw, ch) = if cur_ratio > ratio {
                        (((h as f32 * ratio).round() as u32).min(w).max(8), h)
                    } else {
                        (w, ((w as f32 / ratio).round() as u32).min(h).max(8))
                    };
                    ((w - cw) / 2, (h - ch) / 2, cw, ch)
                }
            };
            (
                img.crop_imm(cx, cy, cw, ch),
                format_from_path_ext(path),
                "_potong",
            )
        }
        ToolId::ConvertImage => (img, opts.image_format, ""),
        ToolId::RotateFlipImage => {
            let out = match opts.rotation {
                RotationChoice::Cw90 => img.rotate90(),
                RotationChoice::Cw180 => img.rotate180(),
                RotationChoice::Ccw90 => img.rotate270(),
                RotationChoice::FlipHorizontal => img.fliph(),
                RotationChoice::FlipVertical => img.flipv(),
            };
            (out, format_from_path_ext(path), "_putar")
        }
        ToolId::WatermarkFilterImage => {
            let filtered = apply_photo_filter(img, opts.photo_filter);
            let mut rgba = filtered.to_rgba8();
            if !opts.watermark_text.trim().is_empty() {
                stamp_text_watermark_on_rgba(
                    &mut rgba,
                    &opts.watermark_text,
                    opts.stamp_position,
                    opts.watermark_opacity_pct,
                );
            }
            (
                DynamicImage::ImageRgba8(rgba),
                format_from_path_ext(path),
                "_edit",
            )
        }
        _ => unreachable!(),
    };

    let ext = target_fmt.ext().to_string();
    let encoded = encode_dynamic_image_to_format(&processed, target_fmt, opts.jpeg_quality)?;
    let out_name = format!("{stem}{suffix}.{ext}");
    Ok((out_name, orig_len, encoded, ext))
}

pub fn run_batch_image_tool(
    paths: &[PathBuf],
    tool: ToolId,
    opts: &ToolOptions,
) -> Result<ToolExecutionResult, String> {
    if paths.is_empty() {
        return Err("Pilih minimal 1 file gambar.".to_string());
    }

    let results: Result<Vec<(String, u64, Vec<u8>, String)>, String> = paths
        .par_iter()
        .map(|p| transform_single_image(p, tool, opts))
        .collect();
    let items = results?;

    if items.len() == 1 {
        let (fname, orig_len, data, ext) = items.into_iter().next().unwrap();
        let out_len = data.len() as u64;
        return Ok(ToolExecutionResult {
            tool,
            output_bytes: data,
            suggested_filename: fname.clone(),
            suggested_filter_name: "Gambar",
            suggested_extension: ext,
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: format!("Gambar '{}' selesai diproses.", fname),
            preview_text: None,
            file_stats: vec![PerFileStat {
                file_name: fname,
                original_size: orig_len,
                compressed_size: out_len,
            }],
        });
    }

    let total_orig: u64 = items.iter().map(|i| i.1).sum();
    let mut used = HashSet::new();
    let mut stats = Vec::with_capacity(items.len());
    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for (mut name, orig_len, data, ext) in items {
            if !used.insert(name.to_lowercase()) {
                for n in 2..9999 {
                    let cand = format!("{}_{n}.{ext}", name.trim_end_matches(&format!(".{ext}")));
                    if used.insert(cand.to_lowercase()) {
                        name = cand;
                        break;
                    }
                }
            }
            zw.start_file(&name, zopts)
                .map_err(|e| format!("Gagal menulis ke ZIP: {e}"))?;
            zw.write_all(&data)
                .map_err(|e| format!("Gagal menyimpan data gambar ke ZIP: {e}"))?;
            stats.push(PerFileStat {
                file_name: name,
                original_size: orig_len,
                compressed_size: data.len() as u64,
            });
        }
        zw.finish()
            .map_err(|e| format!("Gagal menutup arsip ZIP: {e}"))?;
    }

    let out_bytes = cur.into_inner();
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool,
        output_bytes: out_bytes,
        suggested_filename: "iLoveLOKAL_Gambar.zip".to_string(),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!("{} gambar selesai diproses ke dalam arsip ZIP.", stats.len()),
        preview_text: None,
        file_stats: stats,
    })
}

pub fn ocr_images_to_text(paths: &[PathBuf]) -> Result<ToolExecutionResult, String> {
    if paths.is_empty() {
        return Err("Pilih minimal 1 gambar untuk diekstrak teksnya.".to_string());
    }

    let mut total_orig = 0u64;
    let mut full_txt = String::new();
    for (idx, p) in paths.iter().enumerate() {
        let raw = fs::read(p).map_err(|e| format!("Gagal membaca gambar: {e}"))?;
        total_orig += raw.len() as u64;
        let img = image::load_from_memory(&raw)
            .map_err(|e| format!("Format gambar tidak didukung: {e}"))?;
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("gambar");
        if paths.len() > 1 {
            if idx > 0 {
                full_txt.push_str("\n\n");
            }
            full_txt.push_str(&format!("=== {} ===\n", fname));
        }
        let recognized = win_native::ocr_image_offline(&img)?;
        full_txt.push_str(recognized.trim());
    }

    let out_bytes = full_txt.clone().into_bytes();
    let out_len = out_bytes.len() as u64;
    let stem = paths[0]
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("hasil_ocr");

    Ok(ToolExecutionResult {
        tool: ToolId::OcrImage,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}_OCR.txt"),
        suggested_filter_name: "Dokumen Teks (*.txt)",
        suggested_extension: "txt".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!(
            "Berhasil mengekstrak {} kata dari {} gambar secara offline.",
            full_txt.split_whitespace().count(),
            paths.len()
        ),
        preview_text: Some(full_txt),
        file_stats: Vec::new(),
    })
}

/// Bundle multiple single-file `ToolExecutionResult`s into one `.zip` when a user runs a single-doc tool on >1 file!
fn run_per_file_or_bundle<F>(
    tool: ToolId,
    paths: &[PathBuf],
    bundle_name: &str,
    op: F,
) -> Result<ToolExecutionResult, String>
where
    F: Fn(&Path) -> Result<ToolExecutionResult, String> + Sync,
{
    if paths.len() == 1 {
        return op(&paths[0]);
    }
    let results: Result<Vec<ToolExecutionResult>, String> =
        paths.par_iter().map(|p| op(p)).collect();
    let list = results?;

    let total_orig: u64 = list.iter().map(|r| r.total_original_bytes).sum();
    let mut used = HashSet::new();
    let mut stats = Vec::with_capacity(list.len());
    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        for res in list {
            let mut fname = res.suggested_filename;
            if !used.insert(fname.to_lowercase()) {
                let ext = res.suggested_extension;
                let base = fname.trim_end_matches(&format!(".{ext}")).to_string();
                for n in 2..9999 {
                    let cand = format!("{base}_{n}.{ext}");
                    if used.insert(cand.to_lowercase()) {
                        fname = cand;
                        break;
                    }
                }
            }
            zw.start_file(&fname, zopts)
                .map_err(|e| format!("Gagal membundel hasil ke ZIP: {e}"))?;
            zw.write_all(&res.output_bytes)
                .map_err(|e| format!("Gagal menulis hasil ke ZIP: {e}"))?;
            stats.push(PerFileStat {
                file_name: fname,
                original_size: res.total_original_bytes,
                compressed_size: res.output_bytes.len() as u64,
            });
        }
        zw.finish()
            .map_err(|e| format!("Gagal menutup bundel ZIP: {e}"))?;
    }

    let out_bytes = cur.into_inner();
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool,
        output_bytes: out_bytes,
        suggested_filename: bundle_name.to_string(),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes: total_orig,
        total_output_bytes: out_len,
        summary_line: format!("{} file berhasil diproses secara paralel.", stats.len()),
        preview_text: None,
        file_stats: stats,
    })
}

/// Master dispatcher for all 37 tools in iLoveLOKAL.
pub fn execute_tool(
    tool: ToolId,
    paths: &[PathBuf],
    opts: &ToolOptions,
) -> Result<ToolExecutionResult, String> {
    if paths.is_empty() {
        return Err("Pilih minimal 1 file terlebih dahulu.".to_string());
    }

    match tool {
        ToolId::CompressPdf | ToolId::CompressImage | ToolId::CompressAllFiles => {
            let rep = compress_files_parallel(paths, opts.compression_level)?;
            let saved = rep.saved_percentage();
            Ok(ToolExecutionResult {
                tool,
                output_bytes: rep.output_bytes,
                suggested_filename: rep.suggested_filename,
                suggested_filter_name: rep.suggested_filter_name,
                suggested_extension: rep.suggested_extension,
                total_original_bytes: rep.total_original_bytes,
                total_output_bytes: rep.total_compressed_bytes,
                summary_line: if saved >= 1.0 {
                    format!("Ukuran file berkurang {:.0}% dari ukuran asli!", saved)
                } else {
                    "File sudah berada pada ukuran paling optimal.".to_string()
                },
                preview_text: None,
                file_stats: rep.file_stats,
            })
        }

        // ATUR PDF
        ToolId::MergePdf => pdf_ops::merge_pdfs(paths),
        ToolId::SplitPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Pisah_PDF.zip", |p| {
            pdf_ops::split_pdf(p, opts)
        }),
        ToolId::RemovePages | ToolId::ExtractPages | ToolId::OrganizePdf => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Halaman_PDF.zip", |p| {
                pdf_ops::manipulate_pdf_pages(p, tool, opts)
            })
        }
        ToolId::ScanToPdf | ToolId::ImageToPdf => {
            doc_convert::images_or_scan_to_pdf(paths, tool, opts)
        }

        // OPTIMALKAN PDF
        ToolId::RepairPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Perbaiki_PDF.zip", |p| {
            pdf_ops::repair_pdf(p)
        }),
        ToolId::OcrPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_OCR_PDF.zip", |p| {
            doc_convert::ocr_pdf_offline(p)
        }),

        // KONVERSI KE PDF
        ToolId::WordToPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Word_ke_PDF.zip", |p| {
            doc_convert::word_to_pdf(p)
        }),
        ToolId::PptxToPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PPTX_ke_PDF.zip", |p| {
            doc_convert::pptx_to_pdf(p)
        }),
        ToolId::ExcelToPdf => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Excel_ke_PDF.zip", |p| {
                doc_convert::excel_to_pdf(p)
            })
        }
        ToolId::HtmlToPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_HTML_ke_PDF.zip", |p| {
            doc_convert::html_or_text_to_pdf(p)
        }),

        // KONVERSI DARI PDF
        ToolId::PdfToJpg => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDF_ke_Gambar.zip", |p| {
            doc_convert::pdf_to_images(p, opts)
        }),
        ToolId::PdfToWord => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDF_ke_Word.zip", |p| {
            doc_convert::pdf_to_word_docx(p)
        }),
        ToolId::PdfToPptx => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDF_ke_PPTX.zip", |p| {
            doc_convert::pdf_to_pptx(p)
        }),
        ToolId::PdfToExcel => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDF_ke_Excel.zip", |p| {
                doc_convert::pdf_to_excel_xlsx(p)
            })
        }
        ToolId::PdfToPdfA => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDFA.zip", |p| {
            pdf_ops::convert_pdf_to_pdfa(p)
        }),
        ToolId::PdfToMarkdown => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_PDF_ke_Markdown.zip", |p| {
                doc_convert::pdf_to_markdown(p, opts)
            })
        }

        // EDIT PDF
        ToolId::RotatePdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Putar_PDF.zip", |p| {
            pdf_ops::rotate_pdf(p, opts)
        }),
        ToolId::PageNumbersPdf => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Nomor_Halaman.zip", |p| {
                pdf_ops::add_page_numbers_pdf(p, opts)
            })
        }
        ToolId::WatermarkPdf => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Watermark_PDF.zip", |p| {
                pdf_ops::add_watermark_pdf(p, opts)
            })
        }
        ToolId::CropPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Potong_PDF.zip", |p| {
            pdf_ops::crop_pdf(p, opts)
        }),

        // KEAMANAN PDF
        ToolId::ProtectPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Proteksi_PDF.zip", |p| {
            pdf_ops::protect_pdf(p, opts)
        }),
        ToolId::UnlockPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Terbuka_PDF.zip", |p| {
            pdf_ops::unlock_pdf(p, opts)
        }),
        ToolId::SignPdf => {
            run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Ditandatangani.zip", |p| {
                pdf_ops::sign_pdf(p, opts)
            })
        }
        ToolId::RedactPdf => run_per_file_or_bundle(tool, paths, "iLoveLOKAL_Disamarkan.zip", |p| {
            pdf_ops::redact_pdf(p, opts)
        }),
        ToolId::ComparePdf => pdf_ops::compare_two_pdfs(paths),

        // ALAT GAMBAR
        ToolId::ResizeImage
        | ToolId::CropImage
        | ToolId::ConvertImage
        | ToolId::RotateFlipImage
        | ToolId::WatermarkFilterImage => run_batch_image_tool(paths, tool, opts),
        ToolId::OcrImage => ocr_images_to_text(paths),
    }
}
