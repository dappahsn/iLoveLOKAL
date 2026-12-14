use color_quant::NeuQuant;
use image::{
    codecs::{jpeg::JpegEncoder, webp::WebPEncoder},
    imageops::FilterType,
    DynamicImage, ExtendedColorType, GrayImage, ImageEncoder, RgbImage, RgbaImage,
};
use lopdf::{Document, Object, ObjectId};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionLevel {
    Extreme,
    Recommended,
    Low,
}

impl CompressionLevel {
    pub fn title(self) -> &'static str {
        match self {
            Self::Extreme => "Kompresi ekstrem",
            Self::Recommended => "Kompresi yang disarankan",
            Self::Low => "Kompresi rendah",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Extreme => "Kualitas kurang, kompresi tinggi",
            Self::Recommended => "Kualitas bagus, kompresi bagus",
            Self::Low => "Kualitas tinggi, kompresi kurang",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PerFileStat {
    pub file_name: String,
    pub original_size: u64,
    pub compressed_size: u64,
}

#[derive(Debug, Clone)]
pub struct CompressionReport {
    pub output_bytes: Vec<u8>,
    pub suggested_filename: String,
    pub suggested_filter_name: &'static str,
    pub suggested_extension: String,
    pub total_original_bytes: u64,
    pub total_compressed_bytes: u64,
    pub file_stats: Vec<PerFileStat>,
}

impl CompressionReport {
    pub fn saved_percentage(&self) -> f32 {
        if self.total_original_bytes == 0 || self.total_compressed_bytes >= self.total_original_bytes
        {
            return 0.0;
        }
        let saved = (self.total_original_bytes - self.total_compressed_bytes) as f64;
        ((saved / self.total_original_bytes as f64) * 100.0) as f32
    }
}

#[derive(Debug)]
struct ProcessedItem {
    entry_name: String,
    original_size: u64,
    data: Vec<u8>,
    already_compressed_media: bool,
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.2} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

fn normalized_ext(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_supported_image_ext(ext: &str) -> bool {
    matches!(ext, "jpg" | "jpeg" | "png" | "webp")
}

/// Composite an RGBA image over solid white `#FFFFFF` to produce clean RGB for JPEG.
fn flatten_rgba_on_white(img: &DynamicImage) -> RgbImage {
    match img {
        DynamicImage::ImageRgb8(rgb) => rgb.clone(),
        _ => {
            let rgba: RgbaImage = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut rgb = RgbImage::new(w, h);
            for (src, dst) in rgba.pixels().zip(rgb.pixels_mut()) {
                let a = src[3] as u16;
                let inv_a = 255 - a;
                dst[0] = ((src[0] as u16 * a + 255 * inv_a) / 255) as u8;
                dst[1] = ((src[1] as u16 * a + 255 * inv_a) / 255) as u8;
                dst[2] = ((src[2] as u16 * a + 255 * inv_a) / 255) as u8;
            }
            rgb
        }
    }
}

fn resize_if_needed(img: DynamicImage, max_dim: Option<u32>) -> (DynamicImage, bool) {
    if let Some(limit) = max_dim {
        let (w, h) = (img.width(), img.height());
        if w > limit || h > limit {
            return (img.resize(limit, limit, FilterType::Lanczos3), true);
        }
    }
    (img, false)
}

fn encode_jpeg_rgb(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("Gagal encode JPEG: {e}"))?;
    Ok(out)
}

fn encode_jpeg_gray(gray: &GrayImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .write_image(
            gray.as_raw(),
            gray.width(),
            gray.height(),
            ExtendedColorType::L8,
        )
        .map_err(|e| format!("Gagal encode JPEG grayscale: {e}"))?;
    Ok(out)
}

fn encode_quantized_png(img: &DynamicImage, num_colors: usize, samplefac: i32) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.as_raw();
    if raw.is_empty() {
        return Err("Gambar PNG kosong".to_string());
    }

    let nq = NeuQuant::new(samplefac, num_colors.clamp(2, 256), raw);
    let cmap = nq.color_map_rgba();
    let palette_entries = cmap.len() / 4;

    let mut rgb_palette = Vec::with_capacity(palette_entries * 3);
    let mut alpha_palette = Vec::with_capacity(palette_entries);
    let mut has_non_opaque = false;

    for chunk in cmap.chunks_exact(4) {
        rgb_palette.push(chunk[0]);
        rgb_palette.push(chunk[1]);
        rgb_palette.push(chunk[2]);
        alpha_palette.push(chunk[3]);
        if chunk[3] < 255 {
            has_non_opaque = true;
        }
    }

    let indices: Vec<u8> = raw
        .chunks_exact(4)
        .map(|px| nq.index_of(px) as u8)
        .collect();

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Best);
        encoder.set_filter(png::FilterType::NoFilter);
        encoder.set_palette(rgb_palette);
        if has_non_opaque {
            encoder.set_trns(alpha_palette);
        }
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Gagal tulis header PNG: {e}"))?;
        writer
            .write_image_data(&indices)
            .map_err(|e| format!("Gagal tulis data PNG: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Gagal finalisasi PNG: {e}"))?;
    }

    Ok(out)
}

fn encode_lossless_png(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let has_alpha = rgba.pixels().any(|p| p[3] < 255);

    let mut out = Vec::new();
    if has_alpha {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Best);
        encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Gagal tulis header PNG: {e}"))?;
        writer
            .write_image_data(rgba.as_raw())
            .map_err(|e| format!("Gagal tulis data PNG: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Gagal finalisasi PNG: {e}"))?;
    } else {
        let rgb = img.to_rgb8();
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Best);
        encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Gagal tulis header PNG: {e}"))?;
        writer
            .write_image_data(rgb.as_raw())
            .map_err(|e| format!("Gagal tulis data PNG: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Gagal finalisasi PNG: {e}"))?;
    }
    Ok(out)
}

/// Compress JPG, JPEG, PNG, or WebP according to `CompressionLevel`.
pub fn compress_image_bytes(original: &[u8], ext: &str, level: CompressionLevel) -> Result<Vec<u8>, String> {
    let decoded = image::load_from_memory(original)
        .map_err(|e| format!("Gagal membaca gambar (.{ext}): {e}"))?;

    let (max_dim, quality) = match level {
        CompressionLevel::Extreme => (Some(1280u32), 45u8),
        CompressionLevel::Recommended => (Some(2048u32), 75u8),
        CompressionLevel::Low => (None, 90u8),
    };

    let (img, was_resized) = resize_if_needed(decoded, max_dim);

    let encoded = match ext {
        "jpg" | "jpeg" => {
            let rgb = flatten_rgba_on_white(&img);
            encode_jpeg_rgb(&rgb, quality)?
        }
        "png" => {
            match level {
                CompressionLevel::Extreme => {
                    // 45% quality profile: 96-color palette quantization + max deflate
                    let quant = encode_quantized_png(&img, 96, 10)?;
                    let lossless = encode_lossless_png(&img)?;
                    if quant.len() <= lossless.len() { quant } else { lossless }
                }
                CompressionLevel::Recommended => {
                    // 75% quality profile: 256-color palette quantization + max deflate
                    let quant = encode_quantized_png(&img, 256, 8)?;
                    let lossless = encode_lossless_png(&img)?;
                    if quant.len() <= lossless.len() { quant } else { lossless }
                }
                CompressionLevel::Low => {
                    // 90% quality profile: strip metadata & optimize lossless first,
                    // or high-precision 256-color palette if lossless gives <3% savings.
                    let lossless = encode_lossless_png(&img)?;
                    if lossless.len() * 100 < original.len() * 97 {
                        lossless
                    } else {
                        let quant = encode_quantized_png(&img, 256, 3)?;
                        if quant.len() < lossless.len() { quant } else { lossless }
                    }
                }
            }
        }
        "webp" => {
            let lossy_vec = match webp::Encoder::from_image(&img) {
                Ok(enc) => enc.encode(quality as f32).to_vec(),
                Err(_) => {
                    let rgba = img.to_rgba8();
                    webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height())
                        .encode(quality as f32)
                        .to_vec()
                }
            };

            let mut lossless_vec = Vec::new();
            let rgba = img.to_rgba8();
            if WebPEncoder::new_lossless(&mut lossless_vec)
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    ExtendedColorType::Rgba8,
                )
                .is_ok()
                && !lossless_vec.is_empty()
                && lossless_vec.len() < lossy_vec.len()
            {
                lossless_vec
            } else {
                lossy_vec
            }
        }
        _ => return Err(format!("Format gambar tidak didukung: {ext}")),
    };

    if !was_resized && encoded.len() >= original.len() {
        Ok(original.to_vec())
    } else {
        Ok(encoded)
    }
}

fn dict_get_u32(dict: &lopdf::Dictionary, key: &[u8]) -> Option<u32> {
    match dict.get(key).ok()? {
        Object::Integer(v) if *v > 0 => Some(*v as u32),
        _ => None,
    }
}

fn dict_get_name<'a>(dict: &'a lopdf::Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    match dict.get(key).ok()? {
        Object::Name(n) => Some(n.as_slice()),
        _ => None,
    }
}

fn stream_has_dct_filter(dict: &lopdf::Dictionary) -> bool {
    match dict.get(b"Filter") {
        Ok(Object::Name(name)) => name.as_slice() == b"DCTDecode",
        Ok(Object::Array(arr)) => arr
            .iter()
            .any(|o| matches!(o, Object::Name(n) if n.as_slice() == b"DCTDecode")),
        _ => false,
    }
}

fn decode_pdf_image_stream(stream: &lopdf::Stream) -> Option<(DynamicImage, bool)> {
    let dict = &stream.dict;

    // Skip 1-bit stencil masks and explicit color-key masked images
    if matches!(dict.get(b"ImageMask"), Ok(Object::Boolean(true))) || dict.has(b"Mask") {
        return None;
    }

    let cs_name = dict_get_name(dict, b"ColorSpace");
    let is_gray_cs = cs_name == Some(b"DeviceGray");

    // 1. Direct DCTDecode (JPEG) stream
    if stream_has_dct_filter(dict) {
        if let Ok(img) = image::load_from_memory(&stream.content) {
            return Some((img, is_gray_cs));
        }
        if let Ok(decomp) = stream.decompressed_content() {
            if let Ok(img) = image::load_from_memory(&decomp) {
                return Some((img, is_gray_cs));
            }
        }
        return None;
    }

    // 2. Decompress Flate / raw pixel stream
    let raw = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());

    if let Ok(img) = image::load_from_memory(&raw) {
        return Some((img, is_gray_cs));
    }

    // 3. Raw pixel buffer (8 bits per component) without PNG predictor
    if dict.has(b"DecodeParms") {
        // Check if Predictor > 1 exists in DecodeParms; if so, skip raw buffer fallback unless predictor == 1
        if let Ok(Object::Dictionary(dp)) = dict.get(b"DecodeParms") {
            if let Some(pred) = dict_get_u32(dp, b"Predictor") {
                if pred > 1 {
                    return None;
                }
            }
        } else {
            return None;
        }
    }

    let w = dict_get_u32(dict, b"Width")?;
    let h = dict_get_u32(dict, b"Height")?;
    let bpc = dict_get_u32(dict, b"BitsPerComponent").unwrap_or(8);
    if bpc != 8 {
        return None;
    }

    let pixels = (w as usize).checked_mul(h as usize)?;
    match cs_name {
        Some(b"DeviceRGB") if raw.len() == pixels * 3 => {
            let rgb = RgbImage::from_raw(w, h, raw)?;
            Some((DynamicImage::ImageRgb8(rgb), false))
        }
        Some(b"DeviceGray") if raw.len() == pixels => {
            let gray = GrayImage::from_raw(w, h, raw)?;
            Some((DynamicImage::ImageLuma8(gray), true))
        }
        Some(b"DeviceCMYK") if raw.len() == pixels * 4 => {
            let mut rgb_bytes = Vec::with_capacity(pixels * 3);
            for cmyk in raw.chunks_exact(4) {
                let c = 255u16 - cmyk[0] as u16;
                let m = 255u16 - cmyk[1] as u16;
                let y = 255u16 - cmyk[2] as u16;
                let k = 255u16 - cmyk[3] as u16;
                rgb_bytes.push(((c * k) / 255) as u8);
                rgb_bytes.push(((m * k) / 255) as u8);
                rgb_bytes.push(((y * k) / 255) as u8);
            }
            let rgb = RgbImage::from_raw(w, h, rgb_bytes)?;
            Some((DynamicImage::ImageRgb8(rgb), false))
        }
        _ => None,
    }
}

/// Compress PDF document streams and embedded Image XObjects using `lopdf` + `image`.
pub fn compress_pdf_bytes(original: &[u8], level: CompressionLevel) -> Result<Vec<u8>, String> {
    let mut doc = match Document::load_mem(original) {
        Ok(d) => d,
        Err(e) => return Err(format!("Gagal membaca struktur PDF: {e}")),
    };

    if matches!(level, CompressionLevel::Extreme | CompressionLevel::Recommended) {
        let (max_dim, jpeg_quality) = match level {
            CompressionLevel::Extreme => (1000u32, 45u8),
            CompressionLevel::Recommended => (1600u32, 72u8),
            CompressionLevel::Low => unreachable!(),
        };

        // Collect object IDs referenced as /SMask (alpha masks) so we don't introduce lossy artifacts into alpha masks
        let smask_ids: HashSet<ObjectId> = doc
            .objects
            .values()
            .filter_map(|obj| match obj {
                Object::Stream(s) => match s.dict.get(b"SMask") {
                    Ok(Object::Reference(id)) => Some(*id),
                    _ => None,
                },
                _ => None,
            })
            .collect();

        for (obj_id, object) in doc.objects.iter_mut() {
            if smask_ids.contains(obj_id) {
                continue;
            }
            let Object::Stream(ref mut stream) = object else {
                continue;
            };
            if dict_get_name(&stream.dict, b"Subtype") != Some(b"Image") {
                continue;
            }

            let Some((decoded_img, is_gray)) = decode_pdf_image_stream(stream) else {
                continue;
            };

            let (resized_img, _) = resize_if_needed(decoded_img, Some(max_dim));
            let new_w = resized_img.width();
            let new_h = resized_img.height();

            let (jpeg_bytes, out_cs_name): (Vec<u8>, &[u8]) = if is_gray {
                let gray = resized_img.to_luma8();
                let Ok(buf) = encode_jpeg_gray(&gray, jpeg_quality) else {
                    continue;
                };
                (buf, b"DeviceGray")
            } else {
                let rgb = flatten_rgba_on_white(&resized_img);
                let Ok(buf) = encode_jpeg_rgb(&rgb, jpeg_quality) else {
                    continue;
                };
                (buf, b"DeviceRGB")
            };

            if jpeg_bytes.len() < stream.content.len() {
                let new_len = jpeg_bytes.len() as i64;
                stream.content = jpeg_bytes;
                stream.dict.set("Width", Object::Integer(new_w as i64));
                stream.dict.set("Height", Object::Integer(new_h as i64));
                stream.dict.set("BitsPerComponent", Object::Integer(8));
                stream
                    .dict
                    .set("ColorSpace", Object::Name(out_cs_name.to_vec()));
                stream
                    .dict
                    .set("Filter", Object::Name(b"DCTDecode".to_vec()));
                stream.dict.set("Length", Object::Integer(new_len));
                stream.dict.remove(b"DecodeParms");
                stream.dict.remove(b"Decode");
            }
        }
    }

    doc.delete_zero_length_streams();
    doc.prune_objects();
    doc.compress();

    let mut out = Vec::with_capacity(original.len());
    doc.save_to(&mut out)
        .map_err(|e| format!("Gagal menyimpan PDF hasil kompresi: {e}"))?;

    if out.len() < original.len() {
        Ok(out)
    } else {
        Ok(original.to_vec())
    }
}

fn zip_options_for_level(level: CompressionLevel) -> SimpleFileOptions {
    match level {
        CompressionLevel::Extreme => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Zstd)
            .compression_level(Some(19)),
        CompressionLevel::Recommended => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Zstd)
            .compression_level(Some(9)),
        CompressionLevel::Low => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6)),
    }
}

/// Re-pack an existing `.zip` archive with Zstd (Extreme/Recommended) or Deflate (Low),
/// or fall back to compressing the raw file into a `.zip` if encrypted/unsupported.
fn recompress_existing_zip(original: &[u8], fallback_name: &str, level: CompressionLevel) -> Result<Vec<u8>, String> {
    let reader = Cursor::new(original);
    let Ok(mut archive) = ZipArchive::new(reader) else {
        return compress_single_general_to_zip(original, fallback_name, level);
    };

    let options = zip_options_for_level(level);
    let mut out_cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_cursor);
        for idx in 0..archive.len() {
            let Ok(mut entry) = archive.by_index(idx) else {
                return compress_single_general_to_zip(original, fallback_name, level);
            };
            let name = entry.name().to_string();
            if entry.is_dir() {
                let _ = writer.add_directory(name, SimpleFileOptions::default());
            } else {
                let mut buf = Vec::with_capacity(entry.size() as usize);
                if entry.read_to_end(&mut buf).is_err() {
                    return compress_single_general_to_zip(original, fallback_name, level);
                }
                writer
                    .start_file(name, options)
                    .map_err(|e| format!("Gagal membuat entri ZIP: {e}"))?;
                writer
                    .write_all(&buf)
                    .map_err(|e| format!("Gagal menulis entri ZIP: {e}"))?;
            }
        }
        writer
            .finish()
            .map_err(|e| format!("Gagal menyelesaikan arsip ZIP: {e}"))?;
    }

    let repacked = out_cursor.into_inner();
    if repacked.len() < original.len() {
        Ok(repacked)
    } else {
        Ok(original.to_vec())
    }
}

/// Compress any general file losslessly into a single-entry `.zip` using Zstd or Deflated.
pub fn compress_single_general_to_zip(
    original: &[u8],
    inner_filename: &str,
    level: CompressionLevel,
) -> Result<Vec<u8>, String> {
    let options = zip_options_for_level(level);
    let mut out_cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_cursor);
        writer
            .start_file(inner_filename, options)
            .map_err(|e| format!("Gagal membuat arsip ZIP: {e}"))?;
        writer
            .write_all(original)
            .map_err(|e| format!("Gagal menulis data ke ZIP: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Gagal menutup arsip ZIP: {e}"))?;
    }
    Ok(out_cursor.into_inner())
}

fn make_unique_entry_name(desired: &str, used: &mut HashSet<String>) -> String {
    if used.insert(desired.to_lowercase()) {
        return desired.to_string();
    }
    let path = Path::new(desired);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = path.extension().and_then(|s| s.to_str());

    for n in 2..100_000 {
        let candidate = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    desired.to_string()
}

fn process_one_file(path: &Path, level: CompressionLevel, is_batch: bool) -> Result<ProcessedItem, String> {
    let original = fs::read(path)
        .map_err(|e| format!("Gagal membaca file '{}': {e}", path.display()))?;
    let original_size = original.len() as u64;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = normalized_ext(path);

    if is_supported_image_ext(&ext) {
        let data = compress_image_bytes(&original, &ext, level)?;
        Ok(ProcessedItem {
            entry_name: file_name,
            original_size,
            data,
            already_compressed_media: true,
        })
    } else if ext == "pdf" {
        let data = compress_pdf_bytes(&original, level)?;
        Ok(ProcessedItem {
            entry_name: file_name,
            original_size,
            data,
            already_compressed_media: true,
        })
    } else if ext == "zip" {
        let data = recompress_existing_zip(&original, &file_name, level)?;
        Ok(ProcessedItem {
            entry_name: file_name,
            original_size,
            data,
            already_compressed_media: true,
        })
    } else if is_batch {
        // In multi-file batch mode, general files are compressed directly into the final ZIP
        // with Zstd (Extreme/Recommended) or Deflated (Low) so the user doesn't get nested .zip-in-.zip.
        Ok(ProcessedItem {
            entry_name: file_name,
            original_size,
            data: original,
            already_compressed_media: false,
        })
    } else {
        let zipped = compress_single_general_to_zip(&original, &file_name, level)?;
        Ok(ProcessedItem {
            entry_name: format!("{file_name}.zip"),
            original_size,
            data: zipped,
            already_compressed_media: true,
        })
    }
}

/// Compress one or multiple files in parallel using `rayon`.
/// If more than 1 file is provided, bundles all outputs into a single `.zip` archive.
pub fn compress_files_parallel(
    paths: &[PathBuf],
    level: CompressionLevel,
) -> Result<CompressionReport, String> {
    if paths.is_empty() {
        return Err("Tidak ada file yang dipilih.".to_string());
    }

    let is_batch = paths.len() > 1;

    let results: Result<Vec<ProcessedItem>, String> = paths
        .par_iter()
        .map(|p| process_one_file(p, level, is_batch))
        .collect();
    let items = results?;

    if !is_batch {
        let item = items.into_iter().next().unwrap();
        let orig_path = &paths[0];
        let orig_ext = normalized_ext(orig_path);
        let stem = orig_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("hasil");

        let (suggested_filename, filter_name, suggested_ext) =
            if is_supported_image_ext(&orig_ext) {
                (
                    format!("{stem}_kompres.{orig_ext}"),
                    "Gambar",
                    orig_ext.clone(),
                )
            } else if orig_ext == "pdf" {
                (
                    format!("{stem}_kompres.pdf"),
                    "Dokumen PDF",
                    "pdf".to_string(),
                )
            } else if orig_ext == "zip" {
                (
                    format!("{stem}_kompres.zip"),
                    "Arsip ZIP",
                    "zip".to_string(),
                )
            } else {
                (item.entry_name.clone(), "Arsip ZIP", "zip".to_string())
            };

        let compressed_size = item.data.len() as u64;
        let stat = PerFileStat {
            file_name: item.entry_name,
            original_size: item.original_size,
            compressed_size,
        };

        return Ok(CompressionReport {
            output_bytes: item.data,
            suggested_filename,
            suggested_filter_name: filter_name,
            suggested_extension: suggested_ext,
            total_original_bytes: item.original_size,
            total_compressed_bytes: compressed_size,
            file_stats: vec![stat],
        });
    }

    // Multi-file (> 1): bundle everything into a single `.zip`
    let total_original_bytes: u64 = items.iter().map(|i| i.original_size).sum();
    let general_options = zip_options_for_level(level);
    let media_options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6));

    let mut used_names = HashSet::new();
    let mut file_stats = Vec::with_capacity(items.len());
    let mut zip_cursor = Cursor::new(Vec::new());

    {
        let mut writer = ZipWriter::new(&mut zip_cursor);
        for item in items {
            let unique_name = make_unique_entry_name(&item.entry_name, &mut used_names);
            let opts = if item.already_compressed_media {
                media_options
            } else {
                general_options
            };
            let before_pos = writer
                .flush()
                .ok()
                .and_then(|_| None::<u64>)
                .unwrap_or(0);
            let _ = before_pos;

            writer
                .start_file(&unique_name, opts)
                .map_err(|e| format!("Gagal menulis file ke bundel ZIP: {e}"))?;
            writer
                .write_all(&item.data)
                .map_err(|e| format!("Gagal menyimpan isi ke bundel ZIP: {e}"))?;

            file_stats.push(PerFileStat {
                file_name: unique_name,
                original_size: item.original_size,
                compressed_size: item.data.len() as u64,
            });
        }
        writer
            .finish()
            .map_err(|e| format!("Gagal memfinalisasi bundel ZIP: {e}"))?;
    }

    let output_bytes = zip_cursor.into_inner();
    let total_compressed_bytes = output_bytes.len() as u64;

    Ok(CompressionReport {
        output_bytes,
        suggested_filename: "iLoveLOKAL_Hasil.zip".to_string(),
        suggested_filter_name: "Arsip ZIP",
        suggested_extension: "zip".to_string(),
        total_original_bytes,
        total_compressed_bytes,
        file_stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, Rgba};
    use lopdf::{dictionary, Stream};

    fn sample_large_rgba_image(w: u32, h: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 255) / w) as u8;
                let g = ((y * 255) / h) as u8;
                let b = (((x + y) * 127) / (w + h)) as u8;
                let a = if (x + y) % 17 == 0 { 180 } else { 255 };
                img.put_pixel(x, y, Rgba([r, g, b, a]));
            }
        }
        img
    }

    #[test]
    fn test_jpeg_compression_levels() {
        let img = DynamicImage::ImageRgba8(sample_large_rgba_image(2400, 1800));
        let rgb = flatten_rgba_on_white(&img);
        let orig_jpeg = encode_jpeg_rgb(&rgb, 98).unwrap();

        let ext_bytes = compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Extreme).unwrap();
        let rec_bytes =
            compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Recommended).unwrap();
        let low_bytes = compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Low).unwrap();

        let ext_img = image::load_from_memory(&ext_bytes).unwrap();
        assert_eq!(ext_img.dimensions().0.max(ext_img.dimensions().1), 1280);

        let rec_img = image::load_from_memory(&rec_bytes).unwrap();
        assert_eq!(rec_img.dimensions().0.max(rec_img.dimensions().1), 2048);

        let low_img = image::load_from_memory(&low_bytes).unwrap();
        assert_eq!(low_img.dimensions(), (2400, 1800));

        assert!(ext_bytes.len() < rec_bytes.len());
        assert!(rec_bytes.len() < low_bytes.len());
        assert!(low_bytes.len() < orig_jpeg.len());
    }

    #[test]
    fn test_png_and_webp_compression() {
        let img = DynamicImage::ImageRgba8(sample_large_rgba_image(1600, 1200));
        let mut orig_png = Vec::new();
        img.write_to(&mut Cursor::new(&mut orig_png), image::ImageFormat::Png)
            .unwrap();

        let comp_png =
            compress_image_bytes(&orig_png, "png", CompressionLevel::Recommended).unwrap();
        assert!(comp_png.len() < orig_png.len());
        let decoded_png = image::load_from_memory(&comp_png).unwrap();
        assert_eq!(decoded_png.dimensions(), (1600, 1200));

        let orig_webp = webp::Encoder::from_image(&img)
            .unwrap()
            .encode(98.0)
            .to_vec();
        let comp_webp =
            compress_image_bytes(&orig_webp, "webp", CompressionLevel::Extreme).unwrap();
        assert!(comp_webp.len() < orig_webp.len());
        let decoded_webp = image::load_from_memory(&comp_webp).unwrap();
        assert_eq!(
            decoded_webp.dimensions().0.max(decoded_webp.dimensions().1),
            1280
        );
    }

    #[test]
    fn test_pdf_image_and_stream_compression() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        // Build an uncompressed 1800x1200 RGB image stream inside PDF
        let rgb = DynamicImage::ImageRgba8(sample_large_rgba_image(1800, 1200)).to_rgb8();
        let raw_pixels = rgb.into_raw();
        let img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1800,
                "Height" => 1200,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            raw_pixels,
        );
        let img_id = doc.add_object(img_stream);

        // Add an orphan object to verify prune_objects removes it
        let _orphan_id = doc.add_object(Stream::new(dictionary! {}, vec![b'X'; 50_000]));

        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 500 0 0 333 50 400 cm /Im0 Do Q".to_vec(),
        ));
        let resources_id = doc.add_object(dictionary! {
            "XObject" => dictionary! {
                "Im0" => img_id,
            },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => resources_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut raw_pdf = Vec::new();
        doc.save_to(&mut raw_pdf).unwrap();

        let rec_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Recommended).unwrap();
        let ext_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Extreme).unwrap();
        let low_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Low).unwrap();

        assert!(ext_pdf.len() < rec_pdf.len());
        assert!(rec_pdf.len() < low_pdf.len());
        assert!(low_pdf.len() < raw_pdf.len());

        // Verify valid PDF after compression
        let parsed = Document::load_mem(&ext_pdf).unwrap();
        assert_eq!(parsed.get_pages().len(), 1);
    }

    #[test]
    fn test_general_zip_zstd_and_deflate_and_batch() {
        let payload = "iLoveLOKAL 100% Offline Rust Native Desktop App! ".repeat(2000);
        let zstd_zip =
            compress_single_general_to_zip(payload.as_bytes(), "catatan.txt", CompressionLevel::Recommended)
                .unwrap();
        let defl_zip =
            compress_single_general_to_zip(payload.as_bytes(), "catatan.txt", CompressionLevel::Low)
                .unwrap();

        assert!(zstd_zip.len() < payload.len() / 10);
        assert!(defl_zip.len() < payload.len() / 10);

        let mut arch_zstd = ZipArchive::new(Cursor::new(zstd_zip)).unwrap();
        assert_eq!(arch_zstd.by_index(0).unwrap().compression(), CompressionMethod::Zstd);

        let mut arch_defl = ZipArchive::new(Cursor::new(defl_zip)).unwrap();
        assert_eq!(arch_defl.by_index(0).unwrap().compression(), CompressionMethod::Deflated);

        // Multi-file parallel batch test
        let tmp = std::env::temp_dir().join("ilovelokal_unit_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let txt_path = tmp.join("data.txt");
        fs::write(&txt_path, payload.as_bytes()).unwrap();

        let img_path = tmp.join("photo.jpg");
        let rgb = DynamicImage::ImageRgba8(sample_large_rgba_image(1500, 1000)).to_rgb8();
        fs::write(&img_path, encode_jpeg_rgb(&rgb, 96).unwrap()).unwrap();

        let report =
            compress_files_parallel(&[txt_path, img_path], CompressionLevel::Recommended).unwrap();
        assert_eq!(report.suggested_extension, "zip");
        assert!(report.total_compressed_bytes < report.total_original_bytes);
        assert!(report.saved_percentage() > 30.0);

        let bundle = ZipArchive::new(Cursor::new(&report.output_bytes)).unwrap();
        assert_eq!(bundle.len(), 2);

        let _ = fs::remove_dir_all(&tmp);
    }
}
