use crate::win_native;
use flate2::{write::ZlibEncoder, Compression as FlateCompression};
use image::{
    codecs::webp::WebPEncoder, imageops::FilterType, DynamicImage, ExtendedColorType, GrayImage,
    ImageEncoder, RgbImage, RgbaImage,
};
use jpeg_encoder::{ColorType as MozColorType, Encoder as MozJpegEncoder, SamplingFactor};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::num::NonZeroU64;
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
            Self::Extreme => "Kualitas kurang, kompresi maksimal",
            Self::Recommended => "Kualitas bagus, kompresi optimal",
            Self::Low => "Kualitas tinggi, kompresi ringan",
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

fn is_openxml_office_ext(ext: &str) -> bool {
    matches!(ext, "docx" | "pptx" | "xlsx")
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

/// Smart tier-aware downscaler:
/// - `Low`: never resizes.
/// - `Recommended`: caps longest side to `1920px`.
/// - `Extreme`: caps longest side to `1200px`, AND if the image was already `<= 1200px` (but `> 480px`),
///   applies a proportional `0.74x` downscale (floored at `480px`) so Extreme always achieves deeper reduction than Recommended.
fn smart_resize_for_tier(img: DynamicImage, level: CompressionLevel, max_override: Option<u32>) -> (DynamicImage, bool) {
    let (w, h) = (img.width(), img.height());
    let longest = w.max(h);
    match level {
        CompressionLevel::Low => {
            if let Some(cap) = max_override {
                if longest > cap {
                    return (img.resize(cap, cap, FilterType::Lanczos3), true);
                }
            }
            (img, false)
        }
        CompressionLevel::Recommended => {
            let cap = max_override.unwrap_or(1920);
            if longest > cap {
                (img.resize(cap, cap, FilterType::Lanczos3), true)
            } else {
                (img, false)
            }
        }
        CompressionLevel::Extreme => {
            let cap = max_override.unwrap_or(1200);
            let target = if longest > cap {
                cap
            } else if longest > 480 {
                ((longest as f32 * 0.74).round() as u32).max(480)
            } else {
                longest
            };
            if target < longest {
                (img.resize(target, target, FilterType::Lanczos3), true)
            } else {
                (img, false)
            }
        }
    }
}

/// MozJPEG-class encoder: 4:2:0 / 4:2:2 chroma subsampling + 2-pass optimized Huffman tables + optional Progressive scans.
fn encode_modern_jpeg_rgb(
    rgb: &RgbImage,
    quality: u8,
    progressive: bool,
    sampling: SamplingFactor,
) -> Result<Vec<u8>, String> {
    let (w, h) = (rgb.width(), rgb.height());
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err("Dimensi gambar melebihi batas maksimum JPEG (65535px).".to_string());
    }
    let mut out = Vec::new();
    let mut enc = MozJpegEncoder::new(&mut out, quality.clamp(15, 98));
    enc.set_optimized_huffman_tables(true);
    enc.set_progressive(progressive);
    enc.set_sampling_factor(sampling);
    enc.encode(rgb.as_raw(), w as u16, h as u16, MozColorType::Rgb)
        .map_err(|e| format!("Gagal encode JPEG modern: {e}"))?;
    Ok(out)
}

fn encode_modern_jpeg_gray(
    gray: &GrayImage,
    quality: u8,
    progressive: bool,
) -> Result<Vec<u8>, String> {
    let (w, h) = (gray.width(), gray.height());
    if w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err("Dimensi gambar melebihi batas maksimum JPEG.".to_string());
    }
    let mut out = Vec::new();
    let mut enc = MozJpegEncoder::new(&mut out, quality.clamp(15, 98));
    enc.set_optimized_huffman_tables(true);
    enc.set_progressive(progressive);
    enc.encode(gray.as_raw(), w as u16, h as u16, MozColorType::Luma)
        .map_err(|e| format!("Gagal encode JPEG grayscale: {e}"))?;
    Ok(out)
}

/// Pack 8-bit palette indices into 1-bit, 2-bit, or 4-bit PNG rows when palette size <= 16!
fn pack_subbyte_png_rows(indices: &[u8], width: usize, height: usize, bits: u8) -> Vec<u8> {
    if bits == 8 {
        return indices.to_vec();
    }
    let pixels_per_byte = (8 / bits) as usize;
    let row_bytes = (width + pixels_per_byte - 1) / pixels_per_byte;
    let mut packed = Vec::with_capacity(row_bytes * height);

    for y in 0..height {
        let row = &indices[y * width..(y + 1) * width];
        for chunk in row.chunks(pixels_per_byte) {
            let mut byte = 0u8;
            for (i, &idx) in chunk.iter().enumerate() {
                let shift = 8 - bits * (i as u8 + 1);
                byte |= (idx & ((1 << bits) - 1)) << shift;
            }
            packed.push(byte);
        }
    }
    packed
}

/// Perceptual PNG compressor powered by `imagequant` (official pure-Rust TinyPNG / pngquant engine)
/// with automatic 1/2/4/8-bit palette packing and maximum Deflate compression.
fn encode_imagequant_png(
    img: &DynamicImage,
    min_quality: u8,
    max_quality: u8,
    max_colors: u32,
    dither_level: f32,
) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.as_raw();
    if raw.is_empty() {
        return Err("Gambar PNG kosong.".to_string());
    }

    let mut liq = imagequant::new();
    let _ = liq.set_speed(3);
    let _ = liq.set_max_colors(max_colors.clamp(2, 256));
    // If strict quality target cannot be met, fall back without error by retrying with min=0
    let _ = liq.set_quality(min_quality, max_quality);

    let pixels: Vec<imagequant::RGBA> = raw
        .chunks_exact(4)
        .map(|c| imagequant::RGBA::new(c[0], c[1], c[2], c[3]))
        .collect();

    let mut iq_img = liq
        .new_image(pixels.clone(), w as usize, h as usize, 0.0)
        .map_err(|e| format!("Gagal inisialisasi imagequant: {e}"))?;

    let mut quantized = match liq.quantize(&mut iq_img) {
        Ok(q) => q,
        Err(_) => {
            let mut fallback = imagequant::new();
            let _ = fallback.set_speed(3);
            let _ = fallback.set_max_colors(max_colors.clamp(2, 256));
            let _ = fallback.set_quality(0, max_quality);
            let mut iq2 = fallback
                .new_image(pixels, w as usize, h as usize, 0.0)
                .map_err(|e| format!("Gagal imagequant fallback: {e}"))?;
            fallback
                .quantize(&mut iq2)
                .map_err(|e| format!("Gagal kuantisasi palet PNG: {e}"))?
        }
    };

    let _ = quantized.set_dithering_level(dither_level.clamp(0.0, 1.0));
    let (palette, indices) = quantized
        .remapped(&mut iq_img)
        .map_err(|e| format!("Gagal memetakan piksel PNG: {e}"))?;

    let pal_len = palette.len().max(1);
    let (bit_depth, bits_u8) = if pal_len <= 2 {
        (png::BitDepth::One, 1u8)
    } else if pal_len <= 4 {
        (png::BitDepth::Two, 2u8)
    } else if pal_len <= 16 {
        (png::BitDepth::Four, 4u8)
    } else {
        (png::BitDepth::Eight, 8u8)
    };

    let mut rgb_palette = Vec::with_capacity(pal_len * 3);
    let mut alpha_palette = Vec::with_capacity(pal_len);
    let mut has_alpha = false;
    for p in &palette {
        rgb_palette.push(p.r);
        rgb_palette.push(p.g);
        rgb_palette.push(p.b);
        alpha_palette.push(p.a);
        if p.a < 255 {
            has_alpha = true;
        }
    }

    let packed_data = pack_subbyte_png_rows(&indices, w as usize, h as usize, bits_u8);

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(bit_depth);
        encoder.set_compression(png::Compression::Best);
        encoder.set_filter(png::FilterType::NoFilter);
        encoder.set_palette(rgb_palette);
        if has_alpha {
            encoder.set_trns(alpha_palette);
        }
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Gagal menulis header PNG: {e}"))?;
        writer
            .write_image_data(&packed_data)
            .map_err(|e| format!("Gagal menulis stream PNG: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("Gagal memfinalisasi PNG: {e}"))?;
    }

    Ok(out)
}

fn encode_lossless_png(img: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let has_alpha = rgba.pixels().any(|p| p[3] < 255);

    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Best);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);

    if has_alpha {
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(rgba.as_raw())
            .map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
    } else {
        let rgb = img.to_rgb8();
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(rgb.as_raw())
            .map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Multi-pass Rate-Distortion WebP encoder (`method = 6`, `pass = 6`).
fn encode_advanced_webp(img: &DynamicImage, quality: f32) -> Result<Vec<u8>, String> {
    let mut cfg = webp::WebPConfig::new().map_err(|_| "Gagal inisialisasi WebPConfig".to_string())?;
    cfg.quality = quality.clamp(15.0, 98.0);
    cfg.method = 6; // Maximum RD compression efficiency
    cfg.pass = 6;
    cfg.sns_strength = 80;
    cfg.autofilter = 1;
    cfg.alpha_quality = if quality < 50.0 { 60 } else { 90 };

    let lossy = match webp::Encoder::from_image(img) {
        Ok(enc) => enc
            .encode_advanced(&cfg)
            .map(|m| m.to_vec())
            .unwrap_or_else(|_| enc.encode(cfg.quality).to_vec()),
        Err(_) => {
            let rgba = img.to_rgba8();
            let enc = webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height());
            enc.encode_advanced(&cfg)
                .map(|m| m.to_vec())
                .unwrap_or_else(|_| enc.encode(cfg.quality).to_vec())
        }
    };

    let mut lossless = Vec::new();
    let rgba = img.to_rgba8();
    if WebPEncoder::new_lossless(&mut lossless)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ExtendedColorType::Rgba8,
        )
        .is_ok()
        && !lossless.is_empty()
        && lossless.len() < lossy.len()
    {
        Ok(lossless)
    } else {
        Ok(lossy)
    }
}

/// Compress JPG, JPEG, PNG, or WebP using modern MozJPEG-style, TinyPNG (`imagequant`), and RD-6 WebP engines.
pub fn compress_image_bytes(
    original: &[u8],
    ext: &str,
    level: CompressionLevel,
) -> Result<Vec<u8>, String> {
    let decoded = image::load_from_memory(original)
        .map_err(|e| format!("Gagal membaca gambar (.{ext}): {e}"))?;

    let (img, was_resized) = smart_resize_for_tier(decoded, level, None);

    let encoded = match ext {
        "jpg" | "jpeg" => {
            let rgb = flatten_rgba_on_white(&img);
            match level {
                CompressionLevel::Extreme => {
                    encode_modern_jpeg_rgb(&rgb, 38, true, SamplingFactor::R_4_2_0)?
                }
                CompressionLevel::Recommended => {
                    let first = encode_modern_jpeg_rgb(&rgb, 72, true, SamplingFactor::R_4_2_0)?;
                    // If input JPEG was already pre-compressed and 72% saved <12%, step down cleanly to 60%
                    if !was_resized && first.len() * 100 > original.len() * 88 {
                        let second =
                            encode_modern_jpeg_rgb(&rgb, 60, true, SamplingFactor::R_4_2_0)?;
                        if second.len() < first.len() { second } else { first }
                    } else {
                        first
                    }
                }
                CompressionLevel::Low => {
                    encode_modern_jpeg_rgb(&rgb, 86, true, SamplingFactor::R_4_2_2)?
                }
            }
        }
        "png" => match level {
            CompressionLevel::Extreme => {
                let q48 = encode_imagequant_png(&img, 10, 45, 48, 0.55)?;
                let q16 = encode_imagequant_png(&img, 5, 35, 16, 0.45)?;
                // If 16-color 4-bit PNG is substantially smaller, prefer it in Extreme mode
                if q16.len() * 100 < q48.len() * 82 {
                    q16
                } else {
                    q48
                }
            }
            CompressionLevel::Recommended => {
                let quant = encode_imagequant_png(&img, 40, 78, 160, 0.45)?;
                let lossless = encode_lossless_png(&img)?;
                if quant.len() <= lossless.len() { quant } else { lossless }
            }
            CompressionLevel::Low => {
                let lossless = encode_lossless_png(&img)?;
                if lossless.len() * 100 < original.len() * 90 {
                    lossless
                } else {
                    let quant = encode_imagequant_png(&img, 72, 95, 256, 0.90)?;
                    if quant.len() < lossless.len() { quant } else { lossless }
                }
            }
        },
        "webp" => {
            let q = match level {
                CompressionLevel::Extreme => 38.0,
                CompressionLevel::Recommended => 72.0,
                CompressionLevel::Low => 88.0,
            };
            let first = encode_advanced_webp(&img, q)?;
            if level == CompressionLevel::Recommended
                && !was_resized
                && first.len() * 100 > original.len() * 88
            {
                let second = encode_advanced_webp(&img, 58.0)?;
                if second.len() < first.len() { second } else { first }
            } else {
                first
            }
        }
        _ => return Err(format!("Format gambar tidak didukung: {ext}")),
    };

    if encoded.len() < original.len() {
        Ok(encoded)
    } else {
        Ok(original.to_vec())
    }
}

// ============================================================================
// Next-Gen Multi-Pass Deep PDF Compression Engine
// ============================================================================

#[derive(Debug, Clone)]
enum PdfResolvedColor {
    Gray,
    Rgb,
    Cmyk,
    IndexedRgb(Vec<u8>), // Palette bytes [R, G, B, ...]
}

fn dict_get_u32(dict: &lopdf::Dictionary, key: &[u8]) -> Option<u32> {
    match dict.get(key).ok()? {
        Object::Integer(v) if *v >= 0 => Some(*v as u32),
        _ => None,
    }
}

fn resolve_object<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    let mut cur = obj;
    for _ in 0..4 {
        if let Object::Reference(id) = cur {
            if let Ok(target) = doc.get_object(*id) {
                cur = target;
                continue;
            }
        }
        break;
    }
    cur
}

fn resolve_pdf_colorspace(doc: &Document, dict: &lopdf::Dictionary) -> Option<PdfResolvedColor> {
    let cs_obj = dict.get(b"ColorSpace").ok()?;
    parse_colorspace_obj(doc, cs_obj)
}

fn parse_colorspace_obj(doc: &Document, obj: &Object) -> Option<PdfResolvedColor> {
    match resolve_object(doc, obj) {
        Object::Name(name) => match name.as_slice() {
            b"DeviceRGB" | b"CalRGB" => Some(PdfResolvedColor::Rgb),
            b"DeviceGray" | b"CalGray" => Some(PdfResolvedColor::Gray),
            b"DeviceCMYK" => Some(PdfResolvedColor::Cmyk),
            _ => None,
        },
        Object::Array(arr) if !arr.is_empty() => {
            let head = resolve_object(doc, &arr[0]).as_name().ok()?;
            match head {
                b"ICCBased" if arr.len() >= 2 => {
                    if let Object::Stream(icc_stream) = resolve_object(doc, &arr[1]) {
                        match dict_get_u32(&icc_stream.dict, b"N")? {
                            1 => Some(PdfResolvedColor::Gray),
                            3 => Some(PdfResolvedColor::Rgb),
                            4 => Some(PdfResolvedColor::Cmyk),
                            _ => None,
                        }
                    } else {
                        Some(PdfResolvedColor::Rgb)
                    }
                }
                b"CalRGB" => Some(PdfResolvedColor::Rgb),
                b"CalGray" => Some(PdfResolvedColor::Gray),
                b"Indexed" if arr.len() >= 4 => {
                    let base = parse_colorspace_obj(doc, &arr[1])?;
                    if !matches!(base, PdfResolvedColor::Rgb | PdfResolvedColor::Gray) {
                        return None;
                    }
                    let palette_bytes = match resolve_object(doc, &arr[3]) {
                        Object::String(b, _) => b.clone(),
                        Object::Stream(s) => s
                            .decompressed_content()
                            .unwrap_or_else(|_| s.content.clone()),
                        _ => return None,
                    };
                    if matches!(base, PdfResolvedColor::Gray) {
                        let mut rgb_pal = Vec::with_capacity(palette_bytes.len() * 3);
                        for &g in &palette_bytes {
                            rgb_pal.extend_from_slice(&[g, g, g]);
                        }
                        Some(PdfResolvedColor::IndexedRgb(rgb_pal))
                    } else {
                        Some(PdfResolvedColor::IndexedRgb(palette_bytes))
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn stream_filter_names(doc: &Document, dict: &lopdf::Dictionary) -> Vec<Vec<u8>> {
    let Ok(fobj) = dict.get(b"Filter") else {
        return Vec::new();
    };
    match resolve_object(doc, fobj) {
        Object::Name(n) => vec![n.clone()],
        Object::Array(arr) => arr
            .iter()
            .filter_map(|o| resolve_object(doc, o).as_name().ok().map(|s| s.to_vec()))
            .collect(),
        _ => Vec::new(),
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Undo PNG scanline filter rows (`0=None, 1=Sub, 2=Up, 3=Avg, 4=Paeth`) if `decompressed_content` left the filter bytes in place.
pub(crate) fn undo_png_scanline_filters(
    raw: &[u8],
    width: usize,
    height: usize,
    bpp: usize,
) -> Option<Vec<u8>> {
    let row_len = width.checked_mul(bpp)?;
    let filtered_row_len = row_len + 1;
    if raw.len() != filtered_row_len.checked_mul(height)? {
        return None;
    }

    let mut out = vec![0u8; row_len * height];
    for y in 0..height {
        let src_row = &raw[y * filtered_row_len..(y + 1) * filtered_row_len];
        let filter_type = src_row[0];
        let src = &src_row[1..];
        let dst_start = y * row_len;

        for i in 0..row_len {
            let left = if i >= bpp { out[dst_start + i - bpp] } else { 0 };
            let up = if y > 0 { out[dst_start - row_len + i] } else { 0 };
            let up_left = if y > 0 && i >= bpp {
                out[dst_start - row_len + i - bpp]
            } else {
                0
            };

            let recon = match filter_type {
                0 => src[i],
                1 => src[i].wrapping_add(left),
                2 => src[i].wrapping_add(up),
                3 => src[i].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => src[i].wrapping_add(paeth_predictor(left, up, up_left)),
                _ => return None,
            };
            out[dst_start + i] = recon;
        }
    }
    Some(out)
}

/// Inflate a Zlib/Deflate byte slice directly using `flate2`.
fn inflate_zlib_raw(compressed: &[u8]) -> Option<Vec<u8>> {
    let mut dec = flate2::read::ZlibDecoder::new(compressed);
    let mut out = Vec::new();
    if dec.read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Some(out);
    }
    let mut raw_dec = flate2::read::DeflateDecoder::new(compressed);
    out.clear();
    if raw_dec.read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Some(out);
    }
    None
}

/// Deflate bytes using Zlib framing with either Google `zopfli` (Extreme, <= 350 KB) or `flate2` Level 9 Best.
fn deflate_zlib_optimal(uncompressed: &[u8], use_zopfli: bool) -> Result<Vec<u8>, String> {
    if use_zopfli && uncompressed.len() <= 350_000 {
        let mut out = Vec::new();
        let opts = zopfli::Options {
            iteration_count: NonZeroU64::new(8).unwrap(),
            ..Default::default()
        };
        if zopfli::compress(opts, zopfli::Format::Zlib, uncompressed, &mut out).is_ok()
            && !out.is_empty()
        {
            return Ok(out);
        }
    }

    let mut enc = ZlibEncoder::new(Vec::new(), FlateCompression::best());
    enc.write_all(uncompressed)
        .map_err(|e| format!("Gagal kompresi Zlib: {e}"))?;
    enc.finish().map_err(|e| format!("Gagal finalisasi Zlib: {e}"))
}

pub(crate) fn decode_pdf_image_xobject(doc: &Document, stream: &Stream) -> Option<(DynamicImage, bool)> {
    let dict = &stream.dict;
    if matches!(dict.get(b"ImageMask"), Ok(Object::Boolean(true))) || dict.has(b"Mask") {
        return None;
    }

    let filters = stream_filter_names(doc, dict);
    let resolved_cs = resolve_pdf_colorspace(doc, dict);
    let is_gray = matches!(resolved_cs, Some(PdfResolvedColor::Gray));

    // 1. DCTDecode (JPEG) stream (including [FlateDecode, DCTDecode] chains)
    if filters.iter().any(|f| f.as_slice() == b"DCTDecode") {
        if let Ok(img) = image::load_from_memory(&stream.content) {
            return Some((img, is_gray));
        }
        if let Some(inflated) = inflate_zlib_raw(&stream.content) {
            if let Ok(img) = image::load_from_memory(&inflated) {
                return Some((img, is_gray));
            }
        }
        return None;
    }

    // Skip exotic codecs that `lopdf` cannot decode directly (handled by adaptive Extreme fallback if needed)
    if filters
        .iter()
        .any(|f| !matches!(f.as_slice(), b"FlateDecode"))
    {
        return None;
    }

    let w = dict_get_u32(dict, b"Width")?;
    let h = dict_get_u32(dict, b"Height")?;
    let bpc = dict_get_u32(dict, b"BitsPerComponent").unwrap_or(8);
    if bpc != 8 || w == 0 || h == 0 {
        return None;
    }

    let cs = resolved_cs?;
    let channels: usize = match cs {
        PdfResolvedColor::Gray | PdfResolvedColor::IndexedRgb(_) => 1,
        PdfResolvedColor::Rgb => 3,
        PdfResolvedColor::Cmyk => 4,
    };
    let expected_len = (w as usize).checked_mul(h as usize)?.checked_mul(channels)?;

    // Try lopdf's built-in decompressor (which handles Predictor 2 & 10..15) AND raw zlib + our PNG un-filter!
    let mut pixel_bytes: Option<Vec<u8>> = None;
    if let Ok(decomp) = stream.decompressed_content() {
        if decomp.len() == expected_len {
            pixel_bytes = Some(decomp);
        } else if let Some(unfiltered) =
            undo_png_scanline_filters(&decomp, w as usize, h as usize, channels)
        {
            pixel_bytes = Some(unfiltered);
        }
    }

    if pixel_bytes.is_none() {
        let raw_inflated = if filters.is_empty() {
            Some(stream.content.clone())
        } else {
            inflate_zlib_raw(&stream.content)
        };
        if let Some(buf) = raw_inflated {
            if buf.len() == expected_len {
                pixel_bytes = Some(buf);
            } else if let Some(unfiltered) =
                undo_png_scanline_filters(&buf, w as usize, h as usize, channels)
            {
                pixel_bytes = Some(unfiltered);
            }
        }
    }

    let raw = pixel_bytes?;

    match cs {
        PdfResolvedColor::Rgb => {
            let rgb = RgbImage::from_raw(w, h, raw)?;
            Some((DynamicImage::ImageRgb8(rgb), false))
        }
        PdfResolvedColor::Gray => {
            let gray = GrayImage::from_raw(w, h, raw)?;
            Some((DynamicImage::ImageLuma8(gray), true))
        }
        PdfResolvedColor::Cmyk => {
            let mut rgb_bytes = Vec::with_capacity((w as usize) * (h as usize) * 3);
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
        PdfResolvedColor::IndexedRgb(pal) => {
            let mut rgb_bytes = Vec::with_capacity((w as usize) * (h as usize) * 3);
            for &idx in &raw {
                let base = (idx as usize) * 3;
                if base + 2 < pal.len() {
                    rgb_bytes.push(pal[base]);
                    rgb_bytes.push(pal[base + 1]);
                    rgb_bytes.push(pal[base + 2]);
                } else {
                    rgb_bytes.extend_from_slice(&[0, 0, 0]);
                }
            }
            let rgb = RgbImage::from_raw(w, h, rgb_bytes)?;
            Some((DynamicImage::ImageRgb8(rgb), false))
        }
    }
}

/// Build an ultra-compact rasterized PDF fallback for Extreme mode when a PDF consists of
/// bloated vector meshes, unsubsetted 1MB+ fonts, or exotic `/JPXDecode` streams.
fn build_extreme_raster_fallback_pdf(original: &[u8]) -> Option<Vec<u8>> {
    let rendered = win_native::render_pdf_pages(original, None, 118.0, None).ok()?;
    if rendered.is_empty() {
        return None;
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids: Vec<Object> = Vec::with_capacity(rendered.len());

    for (_, img) in rendered {
        let (resized, _) = smart_resize_for_tier(img, CompressionLevel::Extreme, Some(1050));
        let rgb = flatten_rgba_on_white(&resized);
        let (iw, ih) = (rgb.width(), rgb.height());
        let jpg_bytes =
            encode_modern_jpeg_rgb(&rgb, 42, false, SamplingFactor::R_4_2_0).ok()?;

        // Map 118 DPI dimensions back to 72pt PDF user space
        let pw = (iw as f32 * 72.0 / 118.0).max(72.0);
        let ph = (ih as f32 * 72.0 / 118.0).max(72.0);

        let img_id = doc.add_object(Stream::new(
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
        ));
        let ops = format!("q {:.2} 0 0 {:.2} 0 0 cm /Im0 Do Q\n", pw, ph);
        let mut cstream = Stream::new(dictionary! {}, ops.into_bytes());
        let _ = cstream.compress();
        let cid = doc.add_object(cstream);
        let rid = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => img_id }
        });
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(pw), Object::Real(ph)],
            "Resources" => rid,
            "Contents" => cid,
        });
        kids.push(pid.into());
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
    let cat_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", cat_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).ok()?;
    Some(out)
}

/// Deep multi-pass PDF compression engine (`lopdf` + `jpeg-encoder` 4:2:0 Huffman + `flate2`/`zopfli` + adaptive Extreme fallback).
pub fn compress_pdf_bytes(original: &[u8], level: CompressionLevel) -> Result<Vec<u8>, String> {
    let mut doc = match Document::load_mem(original) {
        Ok(d) => d,
        Err(_) => {
            if level == CompressionLevel::Extreme {
                if let Some(ras) = build_extreme_raster_fallback_pdf(original) {
                    if ras.len() < original.len() {
                        return Ok(ras);
                    }
                }
            }
            return Ok(original.to_vec());
        }
    };

    if doc.is_encrypted() {
        return Ok(original.to_vec());
    }

    let (img_max_dim, jpeg_quality, sampling, use_zopfli) = match level {
        CompressionLevel::Extreme => (900u32, 36u8, SamplingFactor::R_4_2_0, true),
        CompressionLevel::Recommended => (1500u32, 68u8, SamplingFactor::R_4_2_0, false),
        CompressionLevel::Low => (2560u32, 86u8, SamplingFactor::R_4_2_2, false),
    };

    // Strip hidden editing bloat (/PieceInfo, /Thumb, and XMP padding in Extreme)
    if level != CompressionLevel::Low {
        for obj in doc.objects.values_mut() {
            if let Object::Dictionary(ref mut d) = obj {
                d.remove(b"PieceInfo");
                d.remove(b"Thumb");
                if level == CompressionLevel::Extreme && d.get(b"Type").ok().and_then(|t| t.as_name().ok()) == Some(b"Catalog") {
                    d.remove(b"Metadata");
                }
            }
        }
    }

    // Collect /SMask IDs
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

    // Pre-decode eligible Image XObjects (need immutable `doc` borrow for resolving indirect ColorSpaces)
    let all_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    let mut image_replacements: Vec<(ObjectId, Vec<u8>, u32, u32, &'static [u8], bool)> = Vec::new();
    let mut compressed_any_image = false;

    for oid in &all_ids {
        let Some(Object::Stream(stream)) = doc.objects.get(oid) else {
            continue;
        };
        if stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            != Some(b"Image")
        {
            continue;
        }

        let is_smask = smask_ids.contains(oid);
        let Some((decoded_img, is_gray)) = decode_pdf_image_xobject(&doc, stream) else {
            continue;
        };

        if is_smask {
            // Downscale oversized alpha soft-masks and keep lossless Zlib compression (no JPEG artifacts on transparency!)
            if level != CompressionLevel::Low
                && (decoded_img.width() > img_max_dim || decoded_img.height() > img_max_dim)
            {
                let resized = decoded_img.resize(img_max_dim, img_max_dim, FilterType::Lanczos3);
                let gray = resized.to_luma8();
                if let Ok(zlib_bytes) = deflate_zlib_optimal(gray.as_raw(), use_zopfli) {
                    if zlib_bytes.len() < stream.content.len() {
                        image_replacements.push((
                            *oid,
                            zlib_bytes,
                            gray.width(),
                            gray.height(),
                            b"DeviceGray",
                            true, // FlateDecode
                        ));
                    }
                }
            }
            continue;
        }

        let (resized_img, _) = smart_resize_for_tier(decoded_img, level, Some(img_max_dim));
        let new_w = resized_img.width();
        let new_h = resized_img.height();

        let (jpeg_bytes, out_cs): (Vec<u8>, &'static [u8]) = if is_gray {
            let gray = resized_img.to_luma8();
            let Ok(buf) = encode_modern_jpeg_gray(&gray, jpeg_quality, false) else {
                continue;
            };
            (buf, b"DeviceGray")
        } else {
            let rgb = flatten_rgba_on_white(&resized_img);
            let Ok(buf) = encode_modern_jpeg_rgb(&rgb, jpeg_quality, false, sampling) else {
                continue;
            };
            (buf, b"DeviceRGB")
        };

        if jpeg_bytes.len() < stream.content.len() {
            compressed_any_image = true;
            image_replacements.push((*oid, jpeg_bytes, new_w, new_h, out_cs, false));
        }
    }

    for (oid, new_bytes, nw, nh, cs_name, is_flate) in image_replacements {
        if let Some(Object::Stream(ref mut stream)) = doc.objects.get_mut(&oid) {
            let new_len = new_bytes.len() as i64;
            stream.content = new_bytes;
            stream.dict.set("Width", Object::Integer(nw as i64));
            stream.dict.set("Height", Object::Integer(nh as i64));
            stream.dict.set("BitsPerComponent", Object::Integer(8));
            stream
                .dict
                .set("ColorSpace", Object::Name(cs_name.to_vec()));
            stream.dict.set(
                "Filter",
                Object::Name(if is_flate {
                    b"FlateDecode".to_vec()
                } else {
                    b"DCTDecode".to_vec()
                }),
            );
            stream.dict.set("Length", Object::Integer(new_len));
            stream.dict.remove(b"DecodeParms");
            stream.dict.remove(b"Decode");
        }
    }

    doc.delete_zero_length_streams();
    doc.prune_objects();

    // Re-deflate ALL uncompressed and weak-zlib /FlateDecode streams (fonts, vector content, ICC profiles)
    // with Maximum Level-9 Zlib (or Google Zopfli in Extreme mode!)
    let remaining_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    for oid in remaining_ids {
        let recompressed_opt: Option<Vec<u8>> = {
            let Some(Object::Stream(stream)) = doc.objects.get(&oid) else {
                continue;
            };
            if stream.dict.has(b"DecodeParms") {
                None
            } else {
                let filters = stream_filter_names(&doc, &stream.dict);
                if filters.is_empty() && !stream.content.is_empty() {
                    deflate_zlib_optimal(&stream.content, use_zopfli).ok()
                } else if filters.len() == 1 && filters[0].as_slice() == b"FlateDecode" {
                    inflate_zlib_raw(&stream.content)
                        .and_then(|raw| deflate_zlib_optimal(&raw, use_zopfli).ok())
                } else {
                    None
                }
            }
        };

        if let Some(best_zlib) = recompressed_opt {
            if let Some(Object::Stream(ref mut stream)) = doc.objects.get_mut(&oid) {
                let had_filter = stream.dict.has(b"Filter");
                if !had_filter || best_zlib.len() < stream.content.len() {
                    stream.dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                    stream.dict.set("Length", Object::Integer(best_zlib.len() as i64));
                    stream.content = best_zlib;
                }
            }
        }
    }

    doc.renumber_objects();

    let mut vector_out = Vec::with_capacity(original.len());
    doc.save_to(&mut vector_out)
        .map_err(|e| format!("Gagal menyimpan PDF hasil kompresi: {e}"))?;

    // In Extreme mode, if the PDF had zero decodable images (e.g. bloated vector art, huge unsubsetted fonts,
    // or exotic /JPXDecode JPEG2000 images) and vector pass saved < 32%, also benchmark adaptive rasterized PDF!
    if level == CompressionLevel::Extreme
        && (!compressed_any_image || vector_out.len() * 100 > original.len() * 68)
    {
        if let Some(raster_out) = build_extreme_raster_fallback_pdf(original) {
            // Pick raster_out only if it achieves meaningfully smaller size (at least 12% smaller than vector_out)
            if raster_out.len() * 100 < vector_out.len() * 88 && raster_out.len() < original.len() {
                return Ok(raster_out);
            }
        }
    }

    if vector_out.len() < original.len() {
        Ok(vector_out)
    } else {
        Ok(original.to_vec())
    }
}

// ============================================================================
// Native OpenXML Office Document Compressor (.docx, .pptx, .xlsx)
// ============================================================================

/// Compresses embedded media (`word/media/*`, `ppt/media/*`, `xl/media/*`) inside `.docx`/`.pptx`/`.xlsx`
/// and re-deflates all XML streams at maximum level 9 while keeping native Office compatibility!
pub fn compress_openxml_office_bytes(
    original: &[u8],
    level: CompressionLevel,
) -> Result<Vec<u8>, String> {
    let Ok(mut archive) = ZipArchive::new(Cursor::new(original)) else {
        return Ok(original.to_vec());
    };

    let xml_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(9));

    let mut out_cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_cursor);
        for idx in 0..archive.len() {
            let mut entry = archive
                .by_index(idx)
                .map_err(|e| format!("Gagal membaca entri dokumen Office: {e}"))?;
            let name = entry.name().to_string();
            if entry.is_dir() {
                let _ = writer.add_directory(name, SimpleFileOptions::default());
                continue;
            }

            let mut buf = Vec::with_capacity(entry.size() as usize);
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("Gagal mengekstrak entri Office: {e}"))?;

            let lower = name.to_ascii_lowercase();
            let is_media = lower.contains("/media/");
            let ext = Path::new(&lower)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("");

            let final_data = if is_media && is_supported_image_ext(ext) {
                match compress_image_bytes(&buf, ext, level) {
                    Ok(comp) if comp.len() < buf.len() => comp,
                    _ => buf,
                }
            } else {
                buf
            };

            writer
                .start_file(name, xml_opts)
                .map_err(|e| format!("Gagal menulis entri Office: {e}"))?;
            writer
                .write_all(&final_data)
                .map_err(|e| format!("Gagal menyimpan data Office: {e}"))?;
        }
        writer
            .finish()
            .map_err(|e| format!("Gagal menutup paket Office: {e}"))?;
    }

    let repacked = out_cursor.into_inner();
    if repacked.len() < original.len() {
        Ok(repacked)
    } else {
        Ok(original.to_vec())
    }
}

// ============================================================================
// General Files & Zstandard Ultra / Deflate ZIP Engine
// ============================================================================

fn zip_options_for_level(level: CompressionLevel) -> SimpleFileOptions {
    match level {
        CompressionLevel::Extreme => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Zstd)
            .compression_level(Some(21)),
        CompressionLevel::Recommended => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Zstd)
            .compression_level(Some(11)),
        CompressionLevel::Low => SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6)),
    }
}

fn recompress_existing_zip(
    original: &[u8],
    fallback_name: &str,
    level: CompressionLevel,
) -> Result<Vec<u8>, String> {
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

                // If Extreme/Recommended and the ZIP contains compressible images/PDFs, optimize them too!
                let ext = normalized_ext(Path::new(&name));
                let payload = if level != CompressionLevel::Low && is_supported_image_ext(&ext) {
                    compress_image_bytes(&buf, &ext, level).unwrap_or(buf)
                } else if level != CompressionLevel::Low && ext == "pdf" {
                    compress_pdf_bytes(&buf, level).unwrap_or(buf)
                } else {
                    buf
                };

                writer
                    .start_file(name, options)
                    .map_err(|e| format!("Gagal membuat entri ZIP: {e}"))?;
                writer
                    .write_all(&payload)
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

fn process_one_file(
    path: &Path,
    level: CompressionLevel,
    is_batch: bool,
) -> Result<ProcessedItem, String> {
    let original =
        fs::read(path).map_err(|e| format!("Gagal membaca file '{}': {e}", path.display()))?;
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
    } else if is_openxml_office_ext(&ext) {
        let data = compress_openxml_office_bytes(&original, level)?;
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

        let (suggested_filename, filter_name, suggested_ext) = if is_supported_image_ext(&orig_ext)
        {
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
        } else if is_openxml_office_ext(&orig_ext) {
            (
                format!("{stem}_kompres.{orig_ext}"),
                "Dokumen Office",
                orig_ext.clone(),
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
    use image::Rgba;

    fn sample_photo_rgba(w: u32, h: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let wave = ((fx * 19.0).sin() * (fy * 17.0).cos() * 45.0) as i32;
                let r = ((fx * 210.0) as i32 + wave).clamp(0, 255) as u8;
                let g = ((fy * 195.0) as i32 - wave / 2).clamp(0, 255) as u8;
                let b = (((1.0 - fx) * 220.0) as i32 + wave / 3).clamp(0, 255) as u8;
                let a = if (x + y) % 23 == 0 { 210 } else { 255 };
                img.put_pixel(x, y, Rgba([r, g, b, a]));
            }
        }
        img
    }

    #[test]
    fn test_jpeg_compression_levels_strictly_monotonic() {
        // Test BOTH high-res (2400x1800) AND medium-res (1000x750, <= 1200px!)
        for (w, h) in [(2400, 1800), (1000, 750)] {
            let img = DynamicImage::ImageRgba8(sample_photo_rgba(w, h));
            let rgb = flatten_rgba_on_white(&img);
            let orig_jpeg = encode_modern_jpeg_rgb(&rgb, 96, false, SamplingFactor::R_4_4_4).unwrap();

            let low = compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Low).unwrap();
            let rec =
                compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Recommended).unwrap();
            let ext = compress_image_bytes(&orig_jpeg, "jpg", CompressionLevel::Extreme).unwrap();

            println!(
                "JPEG {w}x{h}: orig={} -> low={} -> rec={} -> ext={}",
                orig_jpeg.len(),
                low.len(),
                rec.len(),
                ext.len()
            );
            assert!(ext.len() < rec.len(), "Extreme JPEG must be smaller than Recommended");
            assert!(rec.len() < low.len(), "Recommended JPEG must be smaller than Low");
            assert!(low.len() < orig_jpeg.len(), "Low JPEG must be smaller than Original");
        }
    }

    #[test]
    fn test_png_imagequant_and_webp_strictly_monotonic() {
        // Medium 1000x750 PNG where naive 1280px cap previously failed to differentiate Extreme vs Recommended!
        let img = DynamicImage::ImageRgba8(sample_photo_rgba(1000, 750));
        let mut orig_png = Vec::new();
        img.write_to(&mut Cursor::new(&mut orig_png), image::ImageFormat::Png)
            .unwrap();

        let low_png = compress_image_bytes(&orig_png, "png", CompressionLevel::Low).unwrap();
        let rec_png =
            compress_image_bytes(&orig_png, "png", CompressionLevel::Recommended).unwrap();
        let ext_png = compress_image_bytes(&orig_png, "png", CompressionLevel::Extreme).unwrap();

        println!(
            "PNG 1000x750: orig={} -> low={} -> rec={} -> ext={}",
            orig_png.len(),
            low_png.len(),
            rec_png.len(),
            ext_png.len()
        );
        assert!(ext_png.len() < rec_png.len(), "Extreme PNG must be smaller than Recommended");
        assert!(rec_png.len() < orig_png.len() / 2);
        let _ = image::load_from_memory(&ext_png).unwrap();

        let orig_webp = webp::Encoder::from_image(&img).unwrap().encode(96.0).to_vec();
        let rec_webp =
            compress_image_bytes(&orig_webp, "webp", CompressionLevel::Recommended).unwrap();
        let ext_webp =
            compress_image_bytes(&orig_webp, "webp", CompressionLevel::Extreme).unwrap();
        println!(
            "WebP 1000x750: orig={} -> rec={} -> ext={}",
            orig_webp.len(),
            rec_webp.len(),
            ext_webp.len()
        );
        assert!(ext_webp.len() < rec_webp.len());
    }

    #[test]
    fn test_pdf_iccbased_png_predictor_and_extreme_differentiation() {
        // Construct a realistic modern PDF like Word/Canva:
        // Indirect [/ICCBased ref] ColorSpace + FlateDecode with PNG Predictor=12!
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        let icc_stream = Stream::new(dictionary! { "N" => 3 }, vec![0u8; 256]);
        let icc_id = doc.add_object(icc_stream);
        let cs_id = doc.add_object(Object::Array(vec![
            Object::Name(b"ICCBased".to_vec()),
            icc_id.into(),
        ]));

        let (w, h) = (1400usize, 1000usize);
        let rgb = DynamicImage::ImageRgba8(sample_photo_rgba(w as u32, h as u32)).to_rgb8();
        let raw_rgb = rgb.into_raw();

        // Apply PNG Sub-filter (filter byte = 1) per row just like Word/Canva PDF exporters!
        let row_bytes = w * 3;
        let mut png_predicted = Vec::with_capacity((row_bytes + 1) * h);
        for y in 0..h {
            png_predicted.push(1u8); // PNG Sub filter
            let row = &raw_rgb[y * row_bytes..(y + 1) * row_bytes];
            for i in 0..row_bytes {
                let left = if i >= 3 { row[i - 3] } else { 0 };
                png_predicted.push(row[i].wrapping_sub(left));
            }
        }
        let zlib_img = deflate_zlib_optimal(&png_predicted, false).unwrap();

        let img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => w as i64,
                "Height" => h as i64,
                "ColorSpace" => cs_id,
                "BitsPerComponent" => 8,
                "Filter" => "FlateDecode",
                "DecodeParms" => dictionary! {
                    "Predictor" => 12,
                    "Colors" => 3,
                    "BitsPerComponent" => 8,
                    "Columns" => w as i64,
                },
            },
            zlib_img,
        );
        let img_id = doc.add_object(img_stream);

        // Also attach 250 KB of fake /PieceInfo Illustrator bloat to verify stripping
        let piece_bloat = doc.add_object(Stream::new(dictionary! {}, vec![b'P'; 250_000]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 500 0 0 350 45 420 cm /Im0 Do Q".to_vec(),
        ));
        let res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Im0" => img_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content_id,
            "Resources" => res_id,
            "PieceInfo" => piece_bloat,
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

        let low_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Low).unwrap();
        let rec_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Recommended).unwrap();
        let ext_pdf = compress_pdf_bytes(&raw_pdf, CompressionLevel::Extreme).unwrap();

        println!(
            "Modern ICCBased+Predictor12 PDF: orig={} -> low={} -> rec={} -> ext={}",
            raw_pdf.len(),
            low_pdf.len(),
            rec_pdf.len(),
            ext_pdf.len()
        );

        assert!(ext_pdf.len() < rec_pdf.len() * 75 / 100, "Extreme PDF must be >25% smaller than Recommended PDF!");
        assert!(rec_pdf.len() < low_pdf.len(), "Recommended PDF must be smaller than Low PDF!");
        assert!(low_pdf.len() < raw_pdf.len(), "Low PDF must be smaller than Original PDF!");
    }

    #[test]
    fn test_openxml_docx_media_and_general_zip() {
        // Build a synthetic .docx containing an embedded PNG inside word/media/image1.png
        let img = DynamicImage::ImageRgba8(sample_photo_rgba(1200, 900));
        let mut png_buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_buf), image::ImageFormat::Png)
            .unwrap();

        let mut docx_cur = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut docx_cur);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(b"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>")
                .unwrap();
            zw.start_file("word/media/image1.png", opts).unwrap();
            zw.write_all(&png_buf).unwrap();
            zw.finish().unwrap();
        }
        let orig_docx = docx_cur.into_inner();
        let rec_docx =
            compress_openxml_office_bytes(&orig_docx, CompressionLevel::Recommended).unwrap();
        let ext_docx =
            compress_openxml_office_bytes(&orig_docx, CompressionLevel::Extreme).unwrap();

        println!(
            "DOCX with embedded PNG: orig={} -> rec={} -> ext={}",
            orig_docx.len(),
            rec_docx.len(),
            ext_docx.len()
        );
        assert!(ext_docx.len() < rec_docx.len() / 2);
        assert!(rec_docx.len() < orig_docx.len() * 75 / 100);

        let payload = "iLoveLOKAL Next-Gen Offline Compression Engine! ".repeat(2000);
        let zstd_zip = compress_single_general_to_zip(
            payload.as_bytes(),
            "catatan.txt",
            CompressionLevel::Recommended,
        )
        .unwrap();
        let defl_zip = compress_single_general_to_zip(
            payload.as_bytes(),
            "catatan.txt",
            CompressionLevel::Low,
        )
        .unwrap();
        assert!(zstd_zip.len() < payload.len() / 10);
        assert!(defl_zip.len() < payload.len() / 10);
    }
}
