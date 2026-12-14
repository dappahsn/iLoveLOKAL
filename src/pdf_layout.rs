//! Deep PDF Content-Stream & Resource AST Parser (`src/pdf_layout.rs`).
//! Extracts exact font families, point sizes, bold/italic styles, 24-bit RGB text colors,
//! ToUnicode CMap glyph mappings, positioned embedded images (`XObject`), colored background
//! rectangles, table grids, headings, subheadings, and paragraph alignments per page.

use crate::pdf_ops::page_media_box;
use crate::win_native;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use image::{DynamicImage, GrayImage, RgbImage, RgbaImage};
use lopdf::{content::Content, Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read};

#[derive(Debug, Clone)]
pub struct PdfTextSpan {
    pub x: f32,
    pub y_top: f32,
    pub width: f32,
    pub font_size: f32,
    pub font_family: String,
    pub bold: bool,
    pub italic: bool,
    pub color: [u8; 3],
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct PdfPlacedImage {
    pub x: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub png_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct PdfColoredRect {
    pub x: f32,
    pub y_top: f32,
    pub width: f32,
    pub height: f32,
    pub fill_rgb: Option<[u8; 3]>,
    pub has_stroke: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone)]
pub struct StyledRun {
    pub text: String,
    pub font_family: String,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: [u8; 3],
}

#[derive(Debug, Clone)]
pub struct TableCellAst {
    pub runs: Vec<StyledRun>,
    pub bg_color: Option<[u8; 3]>,
    pub align: BlockAlign,
}

#[derive(Debug, Clone)]
pub enum PageSemanticItem {
    Heading1 {
        runs: Vec<StyledRun>,
        align: BlockAlign,
        y_top: f32,
    },
    Heading2 {
        runs: Vec<StyledRun>,
        align: BlockAlign,
        y_top: f32,
    },
    Paragraph {
        runs: Vec<StyledRun>,
        align: BlockAlign,
        indent_pt: f32,
        bg_color: Option<[u8; 3]>,
        y_top: f32,
    },
    Table {
        col_widths_pt: Vec<f32>,
        rows: Vec<Vec<TableCellAst>>,
        y_top: f32,
    },
    Image(PdfPlacedImage),
}

#[derive(Debug, Clone)]
pub struct ParsedPdfPage {
    pub width_pt: f32,
    pub height_pt: f32,
    pub spans: Vec<PdfTextSpan>,
    pub images: Vec<PdfPlacedImage>,
    pub rects: Vec<PdfColoredRect>,
    pub items: Vec<PageSemanticItem>,
}

#[derive(Debug, Clone)]
struct FontMeta {
    family: String,
    bold: bool,
    italic: bool,
    is_two_byte_cid: bool,
    to_unicode: HashMap<u32, String>,
}

impl Default for FontMeta {
    fn default() -> Self {
        Self {
            family: "Calibri".to_string(),
            bold: false,
            italic: false,
            is_two_byte_cid: false,
            to_unicode: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: [f32; 6],
    fill_rgb: [u8; 3],
    stroke_rgb: [u8; 3],
    font_key: Vec<u8>,
    font_size: f32,
    char_space: f32,
    word_space: f32,
    horiz_scale: f32,
    leading: f32,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_rgb: [0, 0, 0],
            stroke_rgb: [0, 0, 0],
            font_key: Vec::new(),
            font_size: 11.0,
            char_space: 0.0,
            word_space: 0.0,
            horiz_scale: 1.0,
            leading: 13.0,
        }
    }
}

fn mat_mul(m1: [f32; 6], m2: [f32; 6]) -> [f32; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn transform_pt(m: [f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn obj_f32(o: &Object) -> Option<f32> {
    match o {
        Object::Real(v) => Some(*v),
        Object::Integer(i) => Some(*i as f32),
        _ => None,
    }
}

fn resolve_obj<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    let mut cur = obj;
    for _ in 0..5 {
        if let Object::Reference(id) = cur {
            if let Ok(t) = doc.get_object(*id) {
                cur = t;
                continue;
            }
        }
        break;
    }
    cur
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve_obj(doc, obj) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn inflate_stream(stream: &Stream) -> Vec<u8> {
    if let Ok(d) = stream.decompressed_content() {
        if !d.is_empty() {
            return d;
        }
    }
    let mut out = Vec::new();
    if ZlibDecoder::new(stream.content.as_slice())
        .read_to_end(&mut out)
        .is_ok()
        && !out.is_empty()
    {
        return out;
    }
    out.clear();
    if DeflateDecoder::new(stream.content.as_slice())
        .read_to_end(&mut out)
        .is_ok()
        && !out.is_empty()
    {
        return out;
    }
    stream.content.clone()
}

// ============================================================================
// Font Name Normalization & ToUnicode CMap Parser
// ============================================================================

fn clean_pdf_font_name(raw_name: &str) -> (String, bool, bool) {
    // Strip subset tag like "BCDFEE+"
    let stripped = if let Some((_, after)) = raw_name.split_once('+') {
        after
    } else {
        raw_name
    };
    let lower = stripped.to_ascii_lowercase();
    let bold = lower.contains("bold")
        || lower.contains("black")
        || lower.contains("heavy")
        || lower.contains("semibold")
        || lower.contains("demi")
        || lower.contains("extrabold");
    let italic = lower.contains("italic") || lower.contains("oblique") || lower.contains("slant");

    let base_part = stripped
        .split(|c| c == '-' || c == ',')
        .next()
        .unwrap_or(stripped)
        .trim_end_matches("PSMT")
        .trim_end_matches("MT")
        .trim_end_matches("PS");

    let family = if base_part.eq_ignore_ascii_case("TimesNewRoman")
        || base_part.eq_ignore_ascii_case("Times")
    {
        "Times New Roman".to_string()
    } else if base_part.eq_ignore_ascii_case("Helvetica")
        || base_part.eq_ignore_ascii_case("Arial")
    {
        "Arial".to_string()
    } else if base_part.eq_ignore_ascii_case("Courier")
        || base_part.eq_ignore_ascii_case("CourierNew")
    {
        "Courier New".to_string()
    } else if base_part.is_empty() {
        "Calibri".to_string()
    } else {
        // Split CamelCase like "SegoeUI" -> "Segoe UI" if common
        if base_part.eq_ignore_ascii_case("SegoeUI") {
            "Segoe UI".to_string()
        } else {
            base_part.to_string()
        }
    };

    (family, bold, italic)
}

fn hex_to_u32(hex: &str) -> Option<(u32, usize)> {
    let clean: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if clean.is_empty() || clean.len() > 8 {
        return None;
    }
    let val = u32::from_str_radix(&clean, 16).ok()?;
    Some((val, clean.len() / 2))
}

fn hex_to_utf16_string(hex: &str) -> Option<String> {
    let clean: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if clean.is_empty() {
        return None;
    }
    if clean.len() == 2 {
        let b = u8::from_str_radix(&clean, 16).ok()?;
        return Some((b as char).to_string());
    }
    let mut u16s = Vec::new();
    let bytes: Vec<u8> = (0..clean.len())
        .step_by(2)
        .filter_map(|i| clean.get(i..i + 2).and_then(|s| u8::from_str_radix(s, 16).ok()))
        .collect();
    for pair in bytes.chunks(2) {
        if pair.len() == 2 {
            u16s.push(u16::from_be_bytes([pair[0], pair[1]]));
        } else {
            u16s.push(pair[0] as u16);
        }
    }
    String::from_utf16(&u16s).ok()
}

fn parse_tounicode_cmap(cmap_bytes: &[u8]) -> (HashMap<u32, String>, bool) {
    let text = String::from_utf8_lossy(cmap_bytes);
    let mut map = HashMap::new();
    let mut saw_two_byte = false;

    // Extract tokens enclosed in `<...>` or `[...]` or words
    let mut tokens: Vec<String> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '%' {
            while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
            }
        } else if c == '<' {
            if i + 1 < chars.len() && chars[i + 1] == '<' {
                tokens.push("<<".to_string());
                i += 2;
            } else {
                let start = i;
                i += 1;
                while i < chars.len() && chars[i] != '>' {
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
                tokens.push(chars[start..i].iter().collect());
            }
        } else if c == '>' && i + 1 < chars.len() && chars[i + 1] == '>' {
            tokens.push(">>".to_string());
            i += 2;
        } else if c == '[' || c == ']' {
            tokens.push(c.to_string());
            i += 1;
        } else {
            let start = i;
            while i < chars.len()
                && !chars[i].is_whitespace()
                && !matches!(chars[i], '<' | '>' | '[' | ']' | '%')
            {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        }
    }

    let mut idx = 0;
    while idx < tokens.len() {
        match tokens[idx].as_str() {
            "beginbfchar" => {
                idx += 1;
                while idx + 1 < tokens.len() && tokens[idx] != "endbfchar" {
                    let src = &tokens[idx];
                    let dst = &tokens[idx + 1];
                    if src.starts_with('<') && dst.starts_with('<') {
                        if let (Some((code, byte_len)), Some(s)) =
                            (hex_to_u32(src), hex_to_utf16_string(dst))
                        {
                            if byte_len >= 2 {
                                saw_two_byte = true;
                            }
                            map.insert(code, s);
                        }
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
            }
            "beginbfrange" => {
                idx += 1;
                while idx + 2 < tokens.len() && tokens[idx] != "endbfrange" {
                    let s_tok = &tokens[idx];
                    let e_tok = &tokens[idx + 1];
                    if s_tok.starts_with('<') && e_tok.starts_with('<') {
                        let Some((start_c, blen)) = hex_to_u32(s_tok) else {
                            idx += 1;
                            continue;
                        };
                        let Some((end_c, _)) = hex_to_u32(e_tok) else {
                            idx += 1;
                            continue;
                        };
                        if blen >= 2 {
                            saw_two_byte = true;
                        }
                        if tokens[idx + 2] == "[" {
                            idx += 3;
                            let mut cur_c = start_c;
                            while idx < tokens.len() && tokens[idx] != "]" {
                                if let Some(s) = hex_to_utf16_string(&tokens[idx]) {
                                    map.insert(cur_c, s);
                                }
                                cur_c = cur_c.saturating_add(1);
                                idx += 1;
                            }
                            if idx < tokens.len() && tokens[idx] == "]" {
                                idx += 1;
                            }
                        } else if tokens[idx + 2].starts_with('<') {
                            if let Some(base_str) = hex_to_utf16_string(&tokens[idx + 2]) {
                                let mut chars_vec: Vec<u32> =
                                    base_str.chars().map(|ch| ch as u32).collect();
                                let span = end_c.saturating_sub(start_c).min(4096);
                                for offset in 0..=span {
                                    if let Some(last) = chars_vec.last_mut() {
                                        let orig_last =
                                            base_str.chars().last().unwrap_or(' ') as u32;
                                        *last = orig_last + offset;
                                    }
                                    let mapped: String = chars_vec
                                        .iter()
                                        .filter_map(|&u| char::from_u32(u))
                                        .collect();
                                    if !mapped.is_empty() {
                                        map.insert(start_c + offset, mapped);
                                    }
                                }
                            }
                            idx += 3;
                        } else {
                            idx += 1;
                        }
                    } else {
                        idx += 1;
                    }
                }
            }
            _ => idx += 1,
        }
    }

    (map, saw_two_byte)
}

fn load_page_fonts(doc: &Document, res_dict: Option<&Dictionary>) -> HashMap<Vec<u8>, FontMeta> {
    let mut fonts = HashMap::new();
    let Some(res) = res_dict else {
        return fonts;
    };
    let Some(font_container) = res.get(b"Font").ok().and_then(|o| resolve_dict(doc, o)) else {
        return fonts;
    };

    for (key, fobj) in font_container.iter() {
        let Some(fdict) = resolve_dict(doc, fobj) else {
            continue;
        };

        let raw_base = fdict
            .get(b"BaseFont")
            .ok()
            .and_then(|o| resolve_obj(doc, o).as_name().ok())
            .map(|b| String::from_utf8_lossy(b).to_string())
            .unwrap_or_else(|| "Calibri".to_string());

        let (family, mut bold, mut italic) = clean_pdf_font_name(&raw_base);

        // Check FontDescriptor for FontWeight / ItalicAngle
        let mut desc_opt = fdict
            .get(b"FontDescriptor")
            .ok()
            .and_then(|o| resolve_dict(doc, o));

        let subtype = fdict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            .unwrap_or(b"");
        let mut is_two_byte_cid = subtype == b"Type0";

        let mut descendant_dict: Option<&Dictionary> = None;
        if subtype == b"Type0" {
            if let Ok(Object::Array(desc_arr)) =
                fdict.get(b"DescendantFonts").map(|o| resolve_obj(doc, o))
            {
                if let Some(first) = desc_arr.first().and_then(|o| resolve_dict(doc, o)) {
                    descendant_dict = Some(first);
                    if desc_opt.is_none() {
                        desc_opt = first
                            .get(b"FontDescriptor")
                            .ok()
                            .and_then(|o| resolve_dict(doc, o));
                    }
                }
            }
        }

        if let Some(fd) = desc_opt {
            if let Some(w) = fd.get(b"FontWeight").ok().and_then(obj_f32) {
                if w >= 600.0 {
                    bold = true;
                }
            }
            if let Some(ang) = fd.get(b"ItalicAngle").ok().and_then(obj_f32) {
                if ang.abs() > 1.0 {
                    italic = true;
                }
            }
        }

        let mut to_unicode = HashMap::new();
        let tu_obj = fdict
            .get(b"ToUnicode")
            .ok()
            .or_else(|| descendant_dict.and_then(|dd| dd.get(b"ToUnicode").ok()))
            .map(|o| resolve_obj(doc, o));
        if let Some(Object::Stream(tu_stream)) = tu_obj {
            let cmap_raw = inflate_stream(tu_stream);
            let (parsed_map, two_byte) = parse_tounicode_cmap(&cmap_raw);
            to_unicode = parsed_map;
            if two_byte {
                is_two_byte_cid = true;
            }
        }

        fonts.insert(
            key.clone(),
            FontMeta {
                family,
                bold,
                italic,
                is_two_byte_cid,
                to_unicode,
            },
        );
    }

    fonts
}

fn decode_pdf_string_with_font(bytes: &[u8], meta: Option<&FontMeta>) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        if let Ok(s) = String::from_utf16(&u16s) {
            return s;
        }
    }

    if let Some(fm) = meta {
        if !fm.to_unicode.is_empty() {
            if fm.is_two_byte_cid && bytes.len() % 2 == 0 {
                let mut out = String::new();
                for pair in bytes.chunks_exact(2) {
                    let code = u16::from_be_bytes([pair[0], pair[1]]) as u32;
                    if let Some(mapped) = fm.to_unicode.get(&code) {
                        out.push_str(mapped);
                    } else if (0x20..=0x7E).contains(&code) {
                        out.push(char::from_u32(code).unwrap_or(' '));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            } else {
                let mut out = String::new();
                for &b in bytes {
                    if let Some(mapped) = fm.to_unicode.get(&(b as u32)) {
                        out.push_str(mapped);
                    } else if b >= 0x20 {
                        out.push(win_ansi_byte_to_char(b));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
    }

    // Standard WinAnsi / Latin-1 fallback
    bytes
        .iter()
        .copied()
        .filter(|&b| b >= 0x20 || b == b'\t')
        .map(win_ansi_byte_to_char)
        .collect()
}

fn win_ansi_byte_to_char(b: u8) -> char {
    match b {
        0x80 => '€',
        0x85 => '…',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x99 => '™',
        _ => b as char,
    }
}

// ============================================================================
// Embedded PDF Image XObject Decoder (with Alpha /SMask compositing!)
// ============================================================================

fn decode_xobject_image_to_png(doc: &Document, stream: &Stream) -> Option<Vec<u8>> {
    let dict = &stream.dict;
    if dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok()) != Some(b"Image") {
        return None;
    }
    if matches!(dict.get(b"ImageMask"), Ok(Object::Boolean(true))) {
        return None;
    }

    let base_img: DynamicImage = if let Some((decoded, _)) =
        crate::compressor::decode_pdf_image_xobject(doc, stream)
    {
        decoded
    } else {
        let filters: Vec<Vec<u8>> = match dict.get(b"Filter").ok().map(|o| resolve_obj(doc, o)) {
            Some(Object::Name(n)) => vec![n.clone()],
            Some(Object::Array(arr)) => arr
                .iter()
                .filter_map(|o| resolve_obj(doc, o).as_name().ok().map(|s| s.to_vec()))
                .collect(),
            _ => Vec::new(),
        };

        if filters.iter().any(|f| f.as_slice() == b"DCTDecode") {
            image::load_from_memory(&stream.content)
                .or_else(|_| image::load_from_memory(&inflate_stream(stream)))
                .ok()?
        } else {
            let w = dict.get(b"Width").ok()?.as_i64().ok()? as u32;
            let h = dict.get(b"Height").ok()?.as_i64().ok()? as u32;
            let bpc = dict
                .get(b"BitsPerComponent")
                .ok()
                .and_then(|o| o.as_i64().ok())
                .unwrap_or(8);
            if bpc != 8 || w == 0 || h == 0 {
                return None;
            }
            let raw = inflate_stream(stream);
            let pixels = (w as usize).checked_mul(h as usize)?;
            if raw.len() == pixels * 3 {
                DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, raw)?)
            } else if raw.len() == pixels {
                DynamicImage::ImageLuma8(GrayImage::from_raw(w, h, raw)?)
            } else if raw.len() == pixels * 4 {
                let mut rgb = Vec::with_capacity(pixels * 3);
                for c in raw.chunks_exact(4) {
                    let k = 255u16 - c[3] as u16;
                    rgb.push((((255 - c[0] as u16) * k) / 255) as u8);
                    rgb.push((((255 - c[1] as u16) * k) / 255) as u8);
                    rgb.push((((255 - c[2] as u16) * k) / 255) as u8);
                }
                DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, rgb)?)
            } else {
                image::load_from_memory(&raw).ok()?
            }
        }
    };

    // Apply /SMask transparency if present (including PNG Predictor 10..15 unfiltered masks)
    let final_img = if let Some(Object::Stream(smask_stream)) =
        dict.get(b"SMask").ok().map(|o| resolve_obj(doc, o))
    {
        let mut rgba: RgbaImage = base_img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut mask_raw = inflate_stream(smask_stream);
        let mw = smask_stream
            .dict
            .get(b"Width")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(w as i64) as u32;
        let mh = smask_stream
            .dict
            .get(b"Height")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(h as i64) as u32;
        if mask_raw.len() != (mw as usize).saturating_mul(mh as usize) {
            if let Some(unfiltered) =
                crate::compressor::undo_png_scanline_filters(&mask_raw, mw as usize, mh as usize, 1)
            {
                mask_raw = unfiltered;
            }
        }
        if let Some(mask_gray) = GrayImage::from_raw(mw, mh, mask_raw) {
            let resized_mask = if (mw, mh) == (w, h) {
                mask_gray
            } else {
                image::imageops::resize(&mask_gray, w, h, image::imageops::FilterType::Triangle)
            };
            for (px, m) in rgba.pixels_mut().zip(resized_mask.pixels()) {
                px[3] = m[0];
            }
        }
        DynamicImage::ImageRgba8(rgba)
    } else {
        base_img
    };

    let mut png_buf = Vec::new();
    final_img
        .write_to(&mut Cursor::new(&mut png_buf), image::ImageFormat::Png)
        .ok()?;
    Some(png_buf)
}

// ============================================================================
// Page Content Stream Interpreter
// ============================================================================

fn collect_page_content_bytes(doc: &Document, page_id: ObjectId) -> Vec<u8> {
    if let Ok(bytes) = doc.get_page_content(page_id) {
        if !bytes.is_empty() {
            return bytes;
        }
    }
    Vec::new()
}

fn cmyk_to_rgb(c: f32, m: f32, y: f32, k: f32) -> [u8; 3] {
    let r = (1.0 - c.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0));
    let g = (1.0 - m.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0));
    let b = (1.0 - y.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0));
    [
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    ]
}

fn gray_to_rgb(g: f32) -> [u8; 3] {
    let v = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
    [v, v, v]
}

fn rgb_floats_to_u8(r: f32, g: f32, b: f32) -> [u8; 3] {
    [
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn parse_single_page(doc: &Document, page_id: ObjectId) -> ParsedPdfPage {
    let [x0, y0, x1, y1] = page_media_box(doc, page_id);
    let page_w = (x1 - x0).abs().max(72.0);
    let page_h = (y1 - y0).abs().max(72.0);

    // Resolve inherited Resources dictionary
    let mut res_dict_opt: Option<&Dictionary> = None;
    let mut cur_id = Some(page_id);
    let mut visited = HashSet::new();
    while let Some(id) = cur_id {
        if !visited.insert(id) {
            break;
        }
        if let Ok(d) = doc.get_dictionary(id) {
            if let Some(rd) = d.get(b"Resources").ok().and_then(|o| resolve_dict(doc, o)) {
                res_dict_opt = Some(rd);
                break;
            }
            cur_id = d.get(b"Parent").ok().and_then(|o| match o {
                Object::Reference(pid) => Some(*pid),
                _ => None,
            });
        } else {
            break;
        }
    }

    let content_bytes = collect_page_content_bytes(doc, page_id);
    let mut spans: Vec<PdfTextSpan> = Vec::new();
    let mut images: Vec<PdfPlacedImage> = Vec::new();
    let mut rects: Vec<PdfColoredRect> = Vec::new();

    interpret_content_stream(
        doc,
        &content_bytes,
        res_dict_opt,
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        x0,
        y0,
        page_w,
        page_h,
        0,
        &mut spans,
        &mut images,
        &mut rects,
    );

    let items = build_semantic_items(page_w, page_h, &spans, &images, &rects);

    ParsedPdfPage {
        width_pt: page_w,
        height_pt: page_h,
        spans,
        images,
        rects,
        items,
    }
}

#[allow(clippy::too_many_arguments)]
fn interpret_content_stream(
    doc: &Document,
    content_bytes: &[u8],
    res_dict_opt: Option<&Dictionary>,
    initial_ctm: [f32; 6],
    x0: f32,
    y0: f32,
    page_w: f32,
    page_h: f32,
    depth: usize,
    spans: &mut Vec<PdfTextSpan>,
    images: &mut Vec<PdfPlacedImage>,
    rects: &mut Vec<PdfColoredRect>,
) {
    if depth > 4 || content_bytes.is_empty() {
        return;
    }

    let fonts = load_page_fonts(doc, res_dict_opt);
    let xobjects = res_dict_opt
        .and_then(|r| r.get(b"XObject").ok())
        .and_then(|o| resolve_dict(doc, o));

    if let Ok(content) = Content::decode(content_bytes) {
        let mut gs_stack: Vec<GraphicsState> = Vec::new();
        let mut gs = GraphicsState {
            ctm: initial_ctm,
            ..GraphicsState::default()
        };
        let mut tm = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];
        let mut tlm = [1.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0];
        let mut pending_rects: Vec<[f32; 4]> = Vec::new();
        let mut path_pts: Vec<(f32, f32)> = Vec::new();

        for op in content.operations {
            let operands = &op.operands;
            match op.operator.as_str() {
                "q" => gs_stack.push(gs.clone()),
                "Q" => {
                    if let Some(prev) = gs_stack.pop() {
                        gs = prev;
                    }
                }
                "cm" if operands.len() == 6 => {
                    if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                        obj_f32(&operands[3]),
                        obj_f32(&operands[4]),
                        obj_f32(&operands[5]),
                    ) {
                        gs.ctm = mat_mul([a, b, c, d, e, f], gs.ctm);
                    }
                }
                // Fill colors
                "rg" | "sc" | "scn" if operands.len() == 3 => {
                    if let (Some(r), Some(g), Some(b)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                    ) {
                        gs.fill_rgb = rgb_floats_to_u8(r, g, b);
                    }
                }
                "g" | "sc" | "scn" if operands.len() == 1 => {
                    if let Some(gr) = obj_f32(&operands[0]) {
                        gs.fill_rgb = gray_to_rgb(gr);
                    }
                }
                "k" | "scn" if operands.len() == 4 => {
                    if let (Some(c), Some(m), Some(y), Some(k)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                        obj_f32(&operands[3]),
                    ) {
                        gs.fill_rgb = cmyk_to_rgb(c, m, y, k);
                    }
                }
                // Stroke colors
                "RG" | "SC" | "SCN" if operands.len() == 3 => {
                    if let (Some(r), Some(g), Some(b)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                    ) {
                        gs.stroke_rgb = rgb_floats_to_u8(r, g, b);
                    }
                }
                "G" if operands.len() == 1 => {
                    if let Some(gr) = obj_f32(&operands[0]) {
                        gs.stroke_rgb = gray_to_rgb(gr);
                    }
                }
                "K" if operands.len() == 4 => {
                    if let (Some(c), Some(m), Some(y), Some(k)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                        obj_f32(&operands[3]),
                    ) {
                        gs.stroke_rgb = cmyk_to_rgb(c, m, y, k);
                    }
                }
                // Path / Table boxes
                "re" if operands.len() == 4 => {
                    if let (Some(rx), Some(ry), Some(rw), Some(rh)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                        obj_f32(&operands[3]),
                    ) {
                        let (p0x, p0y) = transform_pt(gs.ctm, rx, ry);
                        let (p1x, p1y) = transform_pt(gs.ctm, rx + rw, ry + rh);
                        let min_x = p0x.min(p1x) - x0;
                        let max_x = p0x.max(p1x) - x0;
                        let min_y = p0y.min(p1y) - y0;
                        let max_y = p0y.max(p1y) - y0;
                        pending_rects.push([min_x, page_h - max_y, max_x - min_x, max_y - min_y]);
                    }
                }
                "m" | "l" if operands.len() == 2 => {
                    if let (Some(px), Some(py)) = (obj_f32(&operands[0]), obj_f32(&operands[1])) {
                        let (tx, ty) = transform_pt(gs.ctm, px, py);
                        path_pts.push((tx - x0, page_h - (ty - y0)));
                    }
                }
                "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "S" | "s" => {
                    let is_fill = matches!(
                        op.operator.as_str(),
                        "f" | "F" | "f*" | "B" | "B*" | "b" | "b*"
                    );
                    let is_stroke =
                        matches!(op.operator.as_str(), "S" | "s" | "B" | "B*" | "b" | "b*");

                    for r in pending_rects.drain(..) {
                        if r[2] > 1.5 && r[3] > 1.5 && (r[2] < page_w * 0.98 || r[3] < page_h * 0.98)
                        {
                            rects.push(PdfColoredRect {
                                x: r[0],
                                y_top: r[1],
                                width: r[2],
                                height: r[3],
                                fill_rgb: if is_fill { Some(gs.fill_rgb) } else { None },
                                has_stroke: is_stroke,
                            });
                        }
                    }
                    if is_stroke && path_pts.len() >= 2 {
                        let min_x = path_pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
                        let max_x = path_pts
                            .iter()
                            .map(|p| p.0)
                            .fold(f32::NEG_INFINITY, f32::max);
                        let min_y = path_pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
                        let max_y = path_pts
                            .iter()
                            .map(|p| p.1)
                            .fold(f32::NEG_INFINITY, f32::max);
                        if (max_x - min_x) > 15.0 || (max_y - min_y) > 12.0 {
                            rects.push(PdfColoredRect {
                                x: min_x,
                                y_top: min_y,
                                width: (max_x - min_x).max(1.0),
                                height: (max_y - min_y).max(1.0),
                                fill_rgb: None,
                                has_stroke: true,
                            });
                        }
                    }
                    path_pts.clear();
                }
                "n" => {
                    pending_rects.clear();
                    path_pts.clear();
                }

                // Text State & Positioning
                "BT" => {
                    tm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                    tlm = tm;
                }
                "Tf" if operands.len() >= 2 => {
                    if let Ok(name) = operands[0].as_name() {
                        gs.font_key = name.to_vec();
                    }
                    if let Some(sz) = obj_f32(&operands[1]) {
                        gs.font_size = sz;
                    }
                }
                "Tc" if !operands.is_empty() => {
                    if let Some(v) = obj_f32(&operands[0]) {
                        gs.char_space = v;
                    }
                }
                "Tw" if !operands.is_empty() => {
                    if let Some(v) = obj_f32(&operands[0]) {
                        gs.word_space = v;
                    }
                }
                "Tz" if !operands.is_empty() => {
                    if let Some(v) = obj_f32(&operands[0]) {
                        gs.horiz_scale = (v / 100.0).max(0.1);
                    }
                }
                "TL" if !operands.is_empty() => {
                    if let Some(v) = obj_f32(&operands[0]) {
                        gs.leading = v;
                    }
                }
                "Tm" if operands.len() == 6 => {
                    if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                        obj_f32(&operands[0]),
                        obj_f32(&operands[1]),
                        obj_f32(&operands[2]),
                        obj_f32(&operands[3]),
                        obj_f32(&operands[4]),
                        obj_f32(&operands[5]),
                    ) {
                        tm = [a, b, c, d, e, f];
                        tlm = tm;
                    }
                }
                "Td" if operands.len() == 2 => {
                    if let (Some(tx), Some(ty)) = (obj_f32(&operands[0]), obj_f32(&operands[1])) {
                        tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                        tm = tlm;
                    }
                }
                "TD" if operands.len() == 2 => {
                    if let (Some(tx), Some(ty)) = (obj_f32(&operands[0]), obj_f32(&operands[1])) {
                        gs.leading = -ty;
                        tlm = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], tlm);
                        tm = tlm;
                    }
                }
                "T*" => {
                    tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading], tlm);
                    tm = tlm;
                }
                "Tj" | "'" | "\"" | "TJ" => {
                    if op.operator == "'" || op.operator == "\"" {
                        tlm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading], tlm);
                        tm = tlm;
                    }
                    let fmeta = fonts.get(&gs.font_key);
                    let tm_scale = tm[0].hypot(tm[1]).max(tm[2].hypot(tm[3]));
                    let ctm_scale = gs.ctm[0].hypot(gs.ctm[1]).max(gs.ctm[2].hypot(gs.ctm[3]));
                    let eff_size = (gs.font_size.abs() * tm_scale * ctm_scale).clamp(5.0, 144.0);

                    let emit_bytes = |raw_bytes: &[u8],
                                      tm_ref: &mut [f32; 6],
                                      spans_out: &mut Vec<PdfTextSpan>| {
                        let decoded = decode_pdf_string_with_font(raw_bytes, fmeta);
                        if !decoded.is_empty() {
                            let m_now = mat_mul(*tm_ref, gs.ctm);
                            let px = m_now[4] - x0;
                            let py_bot = m_now[5] - y0;
                            let py_top = (page_h - py_bot - eff_size * 0.85).max(0.0);
                            let cur_tm_scale =
                                tm_ref[0].hypot(tm_ref[1]).max(tm_ref[2].hypot(tm_ref[3]));
                            let adv_user =
                                (decoded.chars().count() as f32 * gs.font_size.abs() * 0.52
                                    + gs.char_space * decoded.chars().count() as f32)
                                    * gs.horiz_scale;
                            let adv_pt =
                                (adv_user * cur_tm_scale * ctm_scale).max(eff_size * 0.3);

                            if !decoded.trim().is_empty() {
                                spans_out.push(PdfTextSpan {
                                    x: px,
                                    y_top: py_top,
                                    width: adv_pt,
                                    font_size: eff_size,
                                    font_family: fmeta
                                        .map(|m| m.family.clone())
                                        .unwrap_or_else(|| "Calibri".to_string()),
                                    bold: fmeta.map(|m| m.bold).unwrap_or(false),
                                    italic: fmeta.map(|m| m.italic).unwrap_or(false),
                                    color: gs.fill_rgb,
                                    text: decoded,
                                });
                            }
                            *tm_ref = mat_mul([1.0, 0.0, 0.0, 1.0, adv_user, 0.0], *tm_ref);
                        }
                    };

                    if op.operator == "TJ" {
                        if let Some(Object::Array(arr)) = operands.first() {
                            for item in arr {
                                match item {
                                    Object::String(b, _) => emit_bytes(b, &mut tm, spans),
                                    Object::Integer(kern) => {
                                        let shift =
                                            -(*kern as f32) * 0.001 * gs.font_size.abs() * gs.horiz_scale;
                                        tm = mat_mul([1.0, 0.0, 0.0, 1.0, shift, 0.0], tm);
                                    }
                                    Object::Real(kern) => {
                                        let shift = -(*kern) * 0.001 * gs.font_size.abs() * gs.horiz_scale;
                                        tm = mat_mul([1.0, 0.0, 0.0, 1.0, shift, 0.0], tm);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    } else if let Some(Object::String(b, _)) = operands.last() {
                        emit_bytes(b, &mut tm, spans);
                    }
                }

                // Embedded Image or Nested Form XObject (`Do`)
                "Do" if !operands.is_empty() => {
                    if let (Some(xobjs), Ok(xname)) = (xobjects, operands[0].as_name()) {
                        if let Some(Object::Stream(xstream)) =
                            xobjs.get(xname).ok().map(|o| resolve_obj(doc, o))
                        {
                            let sub = xstream
                                .dict
                                .get(b"Subtype")
                                .ok()
                                .and_then(|o| o.as_name().ok());
                            if sub == Some(b"Image") {
                                if let Some(png_bytes) = decode_xobject_image_to_png(doc, xstream) {
                                    let (p0x, p0y) = transform_pt(gs.ctm, 0.0, 0.0);
                                    let (p1x, p1y) = transform_pt(gs.ctm, 1.0, 1.0);
                                    let iw = (p1x - p0x).abs().max(8.0);
                                    let ih = (p1y - p0y).abs().max(8.0);
                                    let min_x = p0x.min(p1x) - x0;
                                    let max_y = p0y.max(p1y) - y0;
                                    images.push(PdfPlacedImage {
                                        x: min_x.max(0.0),
                                        y_top: (page_h - max_y).max(0.0),
                                        width: iw.min(page_w),
                                        height: ih.min(page_h),
                                        png_bytes,
                                    });
                                }
                            } else if sub == Some(b"Form") && depth < 4 {
                                let form_matrix = match xstream
                                    .dict
                                    .get(b"Matrix")
                                    .ok()
                                    .map(|o| resolve_obj(doc, o))
                                {
                                    Some(Object::Array(arr)) if arr.len() == 6 => {
                                        if let (
                                            Some(a),
                                            Some(b),
                                            Some(c),
                                            Some(d),
                                            Some(e),
                                            Some(f),
                                        ) = (
                                            obj_f32(&arr[0]),
                                            obj_f32(&arr[1]),
                                            obj_f32(&arr[2]),
                                            obj_f32(&arr[3]),
                                            obj_f32(&arr[4]),
                                            obj_f32(&arr[5]),
                                        ) {
                                            [a, b, c, d, e, f]
                                        } else {
                                            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
                                        }
                                    }
                                    _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                                };
                                let child_ctm = mat_mul(form_matrix, gs.ctm);
                                let form_res = xstream
                                    .dict
                                    .get(b"Resources")
                                    .ok()
                                    .and_then(|o| resolve_dict(doc, o))
                                    .or(res_dict_opt);
                                let form_bytes = inflate_stream(xstream);
                                interpret_content_stream(
                                    doc,
                                    &form_bytes,
                                    form_res,
                                    child_ctm,
                                    x0,
                                    y0,
                                    page_w,
                                    page_h,
                                    depth + 1,
                                    spans,
                                    images,
                                    rects,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

// ============================================================================
// Semantic Line, Heading, Subheading, & Multi-Column Table Reconstructor
// ============================================================================

#[derive(Debug, Clone)]
struct VisualLine {
    y_top: f32,
    max_size: f32,
    segments: Vec<ColumnSegment>,
}

#[derive(Debug, Clone)]
struct ColumnSegment {
    x_start: f32,
    x_end: f32,
    runs: Vec<StyledRun>,
}

fn find_bg_fill_behind(rects: &[PdfColoredRect], x: f32, y_top: f32, h: f32) -> Option<[u8; 3]> {
    let cy = y_top + h * 0.5;
    let cx = x + 6.0;
    let mut best: Option<(f32, [u8; 3])> = None;
    for r in rects {
        if let Some(rgb) = r.fill_rgb {
            // Skip pure white background clears
            if rgb[0] >= 250 && rgb[1] >= 250 && rgb[2] >= 250 {
                continue;
            }
            if cx >= r.x - 4.0
                && cx <= r.x + r.width + 4.0
                && cy >= r.y_top - 4.0
                && cy <= r.y_top + r.height + 4.0
            {
                let area = r.width * r.height;
                if best.map(|(a, _)| area < a).unwrap_or(true) {
                    best = Some((area, rgb));
                }
            }
        }
    }
    best.map(|(_, c)| c)
}

fn detect_alignment(x_start: f32, x_end: f32, page_w: f32) -> BlockAlign {
    let left_gap = x_start.max(0.0);
    let right_gap = (page_w - x_end).max(0.0);
    let line_w = (x_end - x_start).max(1.0);
    if line_w < page_w * 0.78 && left_gap > 48.0 && (left_gap - right_gap).abs() < 24.0 {
        BlockAlign::Center
    } else if line_w < page_w * 0.72 && left_gap > page_w * 0.42 && right_gap < 72.0 {
        BlockAlign::Right
    } else {
        BlockAlign::Left
    }
}

fn build_semantic_items(
    page_w: f32,
    _page_h: f32,
    spans: &[PdfTextSpan],
    images: &[PdfPlacedImage],
    rects: &[PdfColoredRect],
) -> Vec<PageSemanticItem> {
    if spans.is_empty() && images.is_empty() {
        return Vec::new();
    }

    // 1. Compute body median font size
    let mut sizes: Vec<i32> = spans
        .iter()
        .map(|s| (s.font_size * 10.0).round() as i32)
        .collect();
    sizes.sort_unstable();
    let body_size = sizes
        .get(sizes.len() / 2)
        .map(|&v| v as f32 / 10.0)
        .unwrap_or(11.0);

    // 2. Cluster spans into horizontal visual lines sorted top-to-bottom
    let mut sorted_spans = spans.to_vec();
    sorted_spans.sort_by(|a, b| {
        a.y_top
            .partial_cmp(&b.y_top)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut raw_lines: Vec<Vec<PdfTextSpan>> = Vec::new();
    for sp in sorted_spans {
        if let Some(last_line) = raw_lines.last_mut() {
            let avg_y = last_line.iter().map(|s| s.y_top).sum::<f32>() / last_line.len() as f32;
            let tol = last_line
                .iter()
                .map(|s| s.font_size)
                .fold(sp.font_size, f32::max)
                * 0.45;
            if (sp.y_top - avg_y).abs() <= tol.max(3.5) {
                last_line.push(sp);
                continue;
            }
        }
        raw_lines.push(vec![sp]);
    }

    let mut visual_lines: Vec<VisualLine> = Vec::with_capacity(raw_lines.len());
    for mut l_spans in raw_lines {
        l_spans.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        let y_top = l_spans.iter().map(|s| s.y_top).fold(f32::INFINITY, f32::min);
        let max_size = l_spans
            .iter()
            .map(|s| s.font_size)
            .fold(8.0_f32, f32::max);

        // Split into distinct column segments when horizontal gap exceeds `max_size * 1.65` (minimum 18pt)
        let col_gap_thresh = (max_size * 1.65).max(18.0);
        let mut segments: Vec<ColumnSegment> = Vec::new();

        for sp in l_spans {
            if let Some(seg) = segments.last_mut() {
                let gap = sp.x - seg.x_end;
                if gap <= col_gap_thresh {
                    // Same column segment: append space if word gap, merge run if style matches
                    let need_space = gap > sp.font_size * 0.16
                        && !seg
                            .runs
                            .last()
                            .map(|r| r.text.ends_with(' '))
                            .unwrap_or(false)
                        && !sp.text.starts_with(' ');
                    if let Some(prev_run) = seg.runs.last_mut() {
                        if prev_run.font_family == sp.font_family
                            && (prev_run.font_size - sp.font_size).abs() < 0.4
                            && prev_run.bold == sp.bold
                            && prev_run.italic == sp.italic
                            && prev_run.color == sp.color
                        {
                            if need_space {
                                prev_run.text.push(' ');
                            }
                            prev_run.text.push_str(&sp.text);
                        } else {
                            let mut t = String::new();
                            if need_space {
                                t.push(' ');
                            }
                            t.push_str(&sp.text);
                            seg.runs.push(StyledRun {
                                text: t,
                                font_family: sp.font_family,
                                font_size: sp.font_size,
                                bold: sp.bold,
                                italic: sp.italic,
                                color: sp.color,
                            });
                        }
                    }
                    seg.x_end = seg.x_end.max(sp.x + sp.width);
                    continue;
                }
            }

            segments.push(ColumnSegment {
                x_start: sp.x,
                x_end: sp.x + sp.width,
                runs: vec![StyledRun {
                    text: sp.text,
                    font_family: sp.font_family,
                    font_size: sp.font_size,
                    bold: sp.bold,
                    italic: sp.italic,
                    color: sp.color,
                }],
            });
        }

        if !segments.is_empty() {
            visual_lines.push(VisualLine {
                y_top,
                max_size,
                segments,
            });
        }
    }

    // 3. Group consecutive multi-column lines into Tables, and classify single-column lines into Heading1/Heading2/Paragraph
    let mut items: Vec<PageSemanticItem> = Vec::new();
    let mut idx = 0usize;

    while idx < visual_lines.len() {
        if visual_lines[idx].segments.len() >= 2 {
            // Check how many consecutive rows belong to this table region
            let start_idx = idx;
            let mut end_idx = idx + 1;
            while end_idx < visual_lines.len() {
                let cur_l = &visual_lines[end_idx];
                let prev_l = &visual_lines[end_idx - 1];
                let vgap = cur_l.y_top - prev_l.y_top;
                if cur_l.segments.len() >= 2 && vgap < 48.0 {
                    end_idx += 1;
                } else {
                    break;
                }
            }

            if end_idx - start_idx >= 2 || rects.iter().any(|r| r.has_stroke) {
                // Cluster column anchor X positions across `start_idx..end_idx`
                let mut col_anchors: Vec<f32> = Vec::new();
                for row_l in &visual_lines[start_idx..end_idx] {
                    for seg in &row_l.segments {
                        if let Some(existing) = col_anchors
                            .iter_mut()
                            .find(|&&mut ax| (ax - seg.x_start).abs() < 28.0)
                        {
                            *existing = (*existing + seg.x_start) * 0.5;
                        } else {
                            col_anchors.push(seg.x_start);
                        }
                    }
                }
                col_anchors.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let num_cols = col_anchors.len().clamp(2, 12);
                col_anchors.truncate(num_cols);

                let table_right = (page_w - 36.0).max(col_anchors.last().copied().unwrap_or(400.0) + 60.0);
                let mut col_widths = Vec::with_capacity(num_cols);
                for ci in 0..num_cols {
                    let left = col_anchors[ci];
                    let right = col_anchors.get(ci + 1).copied().unwrap_or(table_right);
                    col_widths.push((right - left).max(36.0));
                }

                let mut table_rows = Vec::with_capacity(end_idx - start_idx);
                for row_l in &visual_lines[start_idx..end_idx] {
                    let mut cells: Vec<TableCellAst> = (0..num_cols)
                        .map(|ci| TableCellAst {
                            runs: Vec::new(),
                            bg_color: find_bg_fill_behind(
                                rects,
                                col_anchors[ci],
                                row_l.y_top,
                                row_l.max_size,
                            ),
                            align: BlockAlign::Left,
                        })
                        .collect();

                    for seg in &row_l.segments {
                        // Assign segment to nearest column anchor
                        let best_col = col_anchors
                            .iter()
                            .enumerate()
                            .min_by(|(_, a), (_, b)| {
                                ((*a - seg.x_start).abs())
                                    .partial_cmp(&((**b - seg.x_start).abs()))
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            })
                            .map(|(i, _)| i)
                            .unwrap_or(0);

                        if !cells[best_col].runs.is_empty() {
                            if let Some(last_r) = cells[best_col].runs.last_mut() {
                                last_r.text.push(' ');
                            }
                        }
                        cells[best_col].runs.extend(seg.runs.clone());
                        if cells[best_col].bg_color.is_none() {
                            cells[best_col].bg_color =
                                find_bg_fill_behind(rects, seg.x_start, row_l.y_top, row_l.max_size);
                        }
                    }
                    table_rows.push(cells);
                }

                items.push(PageSemanticItem::Table {
                    col_widths_pt: col_widths,
                    rows: table_rows,
                    y_top: visual_lines[start_idx].y_top,
                });
                idx = end_idx;
                continue;
            }
        }

        // Single-flow line (or standalone 2-piece line): classify Heading 1, Heading 2, or Paragraph
        let vl = &visual_lines[idx];
        let x_start = vl.segments.first().map(|s| s.x_start).unwrap_or(40.0);
        let x_end = vl.segments.last().map(|s| s.x_end).unwrap_or(200.0);
        let mut merged_runs: Vec<StyledRun> = Vec::new();
        for (si, seg) in vl.segments.iter().enumerate() {
            if si > 0 {
                if let Some(last) = merged_runs.last_mut() {
                    last.text.push_str("    ");
                }
            }
            merged_runs.extend(seg.runs.clone());
        }

        let align = detect_alignment(x_start, x_end, page_w);
        let all_bold = !merged_runs.is_empty() && merged_runs.iter().all(|r| r.bold);
        let total_chars: usize = merged_runs.iter().map(|r| r.text.chars().count()).sum();
        let bg_color = find_bg_fill_behind(rects, x_start, vl.y_top, vl.max_size);

        if vl.max_size >= (body_size + 4.8).max(17.5) && total_chars <= 140 {
            items.push(PageSemanticItem::Heading1 {
                runs: merged_runs,
                align,
                y_top: vl.y_top,
            });
        } else if (vl.max_size >= (body_size + 1.8).max(13.2)
            || (all_bold && vl.max_size >= body_size + 0.5 && total_chars <= 100))
            && total_chars <= 160
        {
            items.push(PageSemanticItem::Heading2 {
                runs: merged_runs,
                align,
                y_top: vl.y_top,
            });
        } else {
            // Merge consecutive body lines belonging to the same paragraph!
            let mut para_runs = merged_runs;
            let para_y = vl.y_top;
            let indent_pt = (x_start - 45.0).max(0.0);
            let mut look = idx + 1;

            while look < visual_lines.len() {
                let nxt = &visual_lines[look];
                let prev = &visual_lines[look - 1];
                if nxt.segments.len() >= 2 {
                    break;
                }
                let v_dist = nxt.y_top - prev.y_top;
                let nxt_bold = nxt.segments.iter().flat_map(|s| &s.runs).all(|r| r.bold);
                if (nxt.max_size - vl.max_size).abs() > 1.2
                    || v_dist > vl.max_size * 1.75
                    || v_dist < -1.0
                    || (nxt_bold && !all_bold)
                {
                    break;
                }
                let nxt_txt = nxt
                    .segments
                    .first()
                    .and_then(|s| s.runs.first())
                    .map(|r| r.text.trim_start())
                    .unwrap_or("");
                if nxt_txt.starts_with("•")
                    || nxt_txt.starts_with("- ")
                    || nxt_txt.starts_with("* ")
                {
                    break;
                }

                if let Some(last_r) = para_runs.last_mut() {
                    if !last_r.text.ends_with(' ') {
                        last_r.text.push(' ');
                    }
                }
                for seg in &nxt.segments {
                    for r in &seg.runs {
                        if let Some(prev_r) = para_runs.last_mut() {
                            if prev_r.font_family == r.font_family
                                && (prev_r.font_size - r.font_size).abs() < 0.4
                                && prev_r.bold == r.bold
                                && prev_r.italic == r.italic
                                && prev_r.color == r.color
                            {
                                prev_r.text.push_str(&r.text);
                                continue;
                            }
                        }
                        para_runs.push(r.clone());
                    }
                }
                look += 1;
            }

            items.push(PageSemanticItem::Paragraph {
                runs: para_runs,
                align,
                indent_pt,
                bg_color,
                y_top: para_y,
            });
            idx = look;
            continue;
        }

        idx += 1;
    }

    // 4. Interleave Embedded Images by vertical `y_top` order!
    for im in images {
        items.push(PageSemanticItem::Image(im.clone()));
    }

    items.sort_by(|a, b| {
        let ya = match a {
            PageSemanticItem::Heading1 { y_top, .. }
            | PageSemanticItem::Heading2 { y_top, .. }
            | PageSemanticItem::Paragraph { y_top, .. }
            | PageSemanticItem::Table { y_top, .. } => *y_top,
            PageSemanticItem::Image(im) => im.y_top,
        };
        let yb = match b {
            PageSemanticItem::Heading1 { y_top, .. }
            | PageSemanticItem::Heading2 { y_top, .. }
            | PageSemanticItem::Paragraph { y_top, .. }
            | PageSemanticItem::Table { y_top, .. } => *y_top,
            PageSemanticItem::Image(im) => im.y_top,
        };
        ya.partial_cmp(&yb).unwrap_or(std::cmp::Ordering::Equal)
    });

    items
}

/// High-level entry point: parses every page of a PDF into rich semantic layout + coordinates.
/// Automatically falls back to offline WinRT rasterization + OCR on scanned/xref-compressed pages.
pub fn parse_pdf_full_layout(pdf_bytes: &[u8]) -> Result<Vec<ParsedPdfPage>, String> {
    if let Ok(doc) = Document::load_mem(pdf_bytes) {
        if !doc.is_encrypted() {
            let pages: BTreeMap<u32, ObjectId> = doc.get_pages();
            if !pages.is_empty() {
                let parsed: Vec<ParsedPdfPage> = pages
                    .values()
                    .map(|&pid| parse_single_page(&doc, pid))
                    .collect();
                let has_content = parsed
                    .iter()
                    .any(|p| !p.spans.is_empty() || !p.images.is_empty());
                if has_content {
                    // For scanned pages that have 1 big image and 0 text spans, enrich with offline OCR!
                    let mut enriched = Vec::with_capacity(parsed.len());
                    for (idx, mut p) in parsed.into_iter().enumerate() {
                        if p.spans.is_empty() {
                            if let Ok(mut rendered) = win_native::render_pdf_pages(
                                pdf_bytes,
                                Some(&[idx as u32]),
                                160.0,
                                None,
                            ) {
                                if let Some((_, img)) = rendered.pop() {
                                    if p.images.is_empty() {
                                        let mut png_bytes = Vec::new();
                                        if img
                                            .write_to(
                                                &mut Cursor::new(&mut png_bytes),
                                                image::ImageFormat::Png,
                                            )
                                            .is_ok()
                                        {
                                            p.images.push(PdfPlacedImage {
                                                x: 24.0,
                                                y_top: 24.0,
                                                width: p.width_pt - 48.0,
                                                height: p.height_pt - 48.0,
                                                png_bytes: png_bytes.clone(),
                                            });
                                            p.items.push(PageSemanticItem::Image(
                                                p.images[0].clone(),
                                            ));
                                        }
                                    }
                                    if let Ok(ocr_txt) = win_native::ocr_image_offline(&img) {
                                        for (li, line) in ocr_txt.lines().enumerate() {
                                            let trimmed = line.trim();
                                            if !trimmed.is_empty() {
                                                p.items.push(PageSemanticItem::Paragraph {
                                                    runs: vec![StyledRun {
                                                        text: trimmed.to_string(),
                                                        font_family: "Calibri".to_string(),
                                                        font_size: 11.0,
                                                        bold: false,
                                                        italic: false,
                                                        color: [35, 35, 42],
                                                    }],
                                                    align: BlockAlign::Left,
                                                    indent_pt: 0.0,
                                                    bg_color: None,
                                                    y_top: 36.0 + li as f32 * 14.0,
                                                });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        enriched.push(p);
                    }
                    return Ok(enriched);
                }
            }
        }
    }

    // Fallback for PDF 1.5+ cross-reference stream files or encrypted/scanned PDFs via WinRT renderer + OCR
    let rendered = win_native::render_pdf_pages(pdf_bytes, None, 160.0, None)?;
    let mut out = Vec::with_capacity(rendered.len());
    for (_, img) in rendered {
        let pw = (img.width() as f32 * 72.0 / 160.0).max(200.0);
        let ph = (img.height() as f32 * 72.0 / 160.0).max(200.0);
        let mut png_bytes = Vec::new();
        let _ = img.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png);
        let placed = PdfPlacedImage {
            x: 0.0,
            y_top: 0.0,
            width: pw,
            height: ph,
            png_bytes,
        };
        let mut items = vec![PageSemanticItem::Image(placed.clone())];
        if let Ok(ocr_txt) = win_native::ocr_image_offline(&img) {
            for (li, line) in ocr_txt.lines().enumerate() {
                let t = line.trim();
                if !t.is_empty() {
                    items.push(PageSemanticItem::Paragraph {
                        runs: vec![StyledRun {
                            text: t.to_string(),
                            font_family: "Calibri".to_string(),
                            font_size: 11.0,
                            bold: false,
                            italic: false,
                            color: [35, 35, 42],
                        }],
                        align: BlockAlign::Left,
                        indent_pt: 0.0,
                        bg_color: None,
                        y_top: 24.0 + li as f32 * 14.0,
                    });
                }
            }
        }
        out.push(ParsedPdfPage {
            width_pt: pw,
            height_pt: ph,
            spans: Vec::new(),
            images: vec![placed],
            rects: Vec::new(),
            items,
        });
    }
    Ok(out)
}
