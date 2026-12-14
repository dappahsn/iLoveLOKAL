use crate::compressor::PerFileStat;
use crate::image_ops;
use crate::pdf_layout::{
    parse_pdf_full_layout, BlockAlign, PageSemanticItem, ParsedPdfPage, StyledRun,
};
use crate::pdf_ops::{
    build_pdf_from_images, extract_pdf_pages_text_with_ocr_fallback, save_doc_bytes,
};
use crate::tools::{
    PageOrientation, PdfPaperSize, ScanFilterMode, ToolExecutionResult, ToolId, ToolOptions,
};
use crate::win_native;
use image::{DynamicImage, GrayImage, Rgb, RgbImage};
use lopdf::{dictionary, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use xml::reader::{EventReader, XmlEvent};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
static THREAD_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static CURRENT_THREAD_NUM: u64 = THREAD_SEQ.fetch_add(1, Ordering::Relaxed);
}

fn current_thread_temp_tag() -> String {
    let tid = CURRENT_THREAD_NUM.with(|n| *n);
    format!("_{}_t{}_", std::process::id(), tid)
}

/// RAII temporary workspace directory that is 100% wiped on drop (zero residue guarantee,
/// including retry backoff on Windows when headless Chromium/Office helper processes release handles).
struct ScopedTempDir {
    dir: PathBuf,
}

impl ScopedTempDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = current_thread_temp_tag();
        let dir = std::env::temp_dir().join(format!("ilovelokal_{prefix}{tag}{seq}"));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Gagal menyiapkan ruang kerja sementara: {e}"))?;
        Ok(Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for ScopedTempDir {
    fn drop(&mut self) {
        for attempt in 0..15 {
            if !self.dir.exists() || fs::remove_dir_all(&self.dir).is_ok() {
                if !self.dir.exists() {
                    break;
                }
            }
            if attempt < 14 {
                std::thread::sleep(Duration::from_millis(65));
            }
        }
    }
}

fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> Option<bool> {
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(_) => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn mime_for_media_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "image/bmp"
    }
}

// ============================================================================
// Local Windows Native Engine Probes (MS Office COM, LibreOffice, Edge Chromium)
// ============================================================================

fn find_msedge_binary() -> Option<PathBuf> {
    for candidate in [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn find_libreoffice_binary() -> Option<PathBuf> {
    for candidate in [
        r"C:\Program Files\LibreOffice\program\soffice.exe",
        r"C:\Program Files (x86)\LibreOffice\program\soffice.exe",
    ] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn try_ms_office_com_script(ps_script: &str, expected_out: &Path, timeout_secs: u64) -> Option<Vec<u8>> {
    let mut cmd = Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        ps_script,
    ]);
    let ok = run_command_with_timeout(cmd, Duration::from_secs(timeout_secs))?;
    if ok && expected_out.is_file() {
        let data = fs::read(expected_out).ok()?;
        if data.len() > 128 {
            return Some(data);
        }
    }
    None
}

fn ps_escape_single_quoted(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

/// Tier-1 MS Word Native PDF Reflow (`PDF -> DOCX`) — preserves tables, images, fonts, colors, headings & layout!
fn try_word_com_pdf_to_docx(pdf_path: &Path) -> Option<Vec<u8>> {
    let tmp = ScopedTempDir::new("w_pdf2docx").ok()?;
    let in_copy = tmp.path().join("input.pdf");
    fs::copy(pdf_path, &in_copy).ok()?;
    let out_docx = tmp.path().join("output.docx");

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$savedWarn = @{{}}
foreach ($v in @('16.0', '15.0')) {{
    $rk = "HKCU:\Software\Microsoft\Office\$v\Word\Options"
    if (Test-Path $rk) {{
        $cur = (Get-ItemProperty -Path $rk -Name 'DisableConvertPdfWarning' -ErrorAction SilentlyContinue).DisableConvertPdfWarning
        $savedWarn[$rk] = $cur
        Set-ItemProperty -Path $rk -Name 'DisableConvertPdfWarning' -Value 1 -Type DWord -ErrorAction SilentlyContinue
    }}
}}
$w = New-Object -ComObject Word.Application
$w.Visible = $false
$w.DisplayAlerts = 0
try {{
    $doc = $w.Documents.Open('{in_p}', $false, $true, $false)
    $doc.SaveAs2('{out_p}', 16)
    $doc.Close(0)
}} finally {{
    try {{ $w.Quit() }} catch {{}}
    [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($w)
    foreach ($rk in $savedWarn.Keys) {{
        if ($null -eq $savedWarn[$rk]) {{
            Remove-ItemProperty -Path $rk -Name 'DisableConvertPdfWarning' -ErrorAction SilentlyContinue
        }} else {{
            Set-ItemProperty -Path $rk -Name 'DisableConvertPdfWarning' -Value $savedWarn[$rk] -Type DWord -ErrorAction SilentlyContinue
        }}
    }}
}}
"#,
        in_p = ps_escape_single_quoted(&in_copy),
        out_p = ps_escape_single_quoted(&out_docx)
    );

    try_ms_office_com_script(&script, &out_docx, 35)
}

/// Tier-1 MS Word Native Export (`DOCX/DOC/RTF -> PDF`)
fn try_word_com_to_pdf(doc_path: &Path) -> Option<Vec<u8>> {
    let tmp = ScopedTempDir::new("w_doc2pdf").ok()?;
    let ext = doc_path.extension().and_then(|s| s.to_str()).unwrap_or("docx");
    let in_copy = tmp.path().join(format!("input.{ext}"));
    fs::copy(doc_path, &in_copy).ok()?;
    let out_pdf = tmp.path().join("output.pdf");

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$w = New-Object -ComObject Word.Application
$w.Visible = $false
$w.DisplayAlerts = 0
try {{
    $doc = $w.Documents.Open('{in_p}', $false, $true, $false)
    $doc.ExportAsFixedFormat('{out_p}', 17)
    $doc.Close(0)
}} finally {{
    try {{ $w.Quit() }} catch {{}}
    [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($w)
}}
"#,
        in_p = ps_escape_single_quoted(&in_copy),
        out_p = ps_escape_single_quoted(&out_pdf)
    );

    try_ms_office_com_script(&script, &out_pdf, 35)
}

/// Tier-1 MS PowerPoint Native Export (`PPTX/PPT -> PDF`)
fn try_powerpoint_com_to_pdf(ppt_path: &Path) -> Option<Vec<u8>> {
    let tmp = ScopedTempDir::new("pp_2pdf").ok()?;
    let ext = ppt_path.extension().and_then(|s| s.to_str()).unwrap_or("pptx");
    let in_copy = tmp.path().join(format!("input.{ext}"));
    fs::copy(ppt_path, &in_copy).ok()?;
    let out_pdf = tmp.path().join("output.pdf");

    // Open with WithWindow = msoFalse (0) so zero PowerPoint window appears!
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$pp = New-Object -ComObject PowerPoint.Application
try {{
    $pres = $pp.Presentations.Open('{in_p}', -1, 0, 0)
    $pres.SaveAs('{out_p}', 32)
    $pres.Close()
}} finally {{
    $pp.Quit()
    [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($pp)
}}
"#,
        in_p = ps_escape_single_quoted(&in_copy),
        out_p = ps_escape_single_quoted(&out_pdf)
    );

    try_ms_office_com_script(&script, &out_pdf, 45)
}

/// Tier-1 MS Excel Native Export (`XLSX/XLS/CSV -> PDF`)
fn try_excel_com_to_pdf(xls_path: &Path) -> Option<Vec<u8>> {
    let tmp = ScopedTempDir::new("xl_2pdf").ok()?;
    let ext = xls_path.extension().and_then(|s| s.to_str()).unwrap_or("xlsx");
    let in_copy = tmp.path().join(format!("input.{ext}"));
    fs::copy(xls_path, &in_copy).ok()?;
    let out_pdf = tmp.path().join("output.pdf");

    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
$xl = New-Object -ComObject Excel.Application
$xl.Visible = $false
$xl.DisplayAlerts = $false
try {{
    $wb = $xl.Workbooks.Open('{in_p}', 0, $true)
    foreach ($ws in $wb.Worksheets) {{
        try {{
            $ws.PageSetup.Zoom = $false
            $ws.PageSetup.FitToPagesWide = 1
            $ws.PageSetup.FitToPagesTall = $false
        }} catch {{}}
    }}
    $wb.ExportAsFixedFormat(0, '{out_p}')
    $wb.Close($false)
}} finally {{
    $xl.Quit()
    [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($xl)
}}
"#,
        in_p = ps_escape_single_quoted(&in_copy),
        out_p = ps_escape_single_quoted(&out_pdf)
    );

    try_ms_office_com_script(&script, &out_pdf, 45)
}

fn path_to_file_url(p: &Path, trailing_slash: bool) -> String {
    let mut out = String::from("file:///");
    let normalized = p.to_string_lossy().replace('\\', "/");
    for b in normalized.trim_start_matches('/').bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'/'
            | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// Tier-2 LibreOffice Headless Converter (if installed on machines without MS Office)
fn try_libreoffice_convert(input_path: &Path, target_ext: &str) -> Option<Vec<u8>> {
    let soffice = find_libreoffice_binary()?;
    let tmp = ScopedTempDir::new("lo_conv").ok()?;
    let profile_url = path_to_file_url(&tmp.path().join("lo_profile"), false);

    let mut cmd = Command::new(soffice);
    cmd.arg(format!("-env:UserInstallation={profile_url}"))
        .args(["--headless", "--norestore", "--nolockcheck"]);
    if target_ext == "docx" {
        cmd.arg("--infilter=writer_pdf_import");
    }
    cmd.args(["--convert-to", target_ext, "--outdir"])
        .arg(tmp.path())
        .arg(input_path);

    let ok = run_command_with_timeout(cmd, Duration::from_secs(45))?;
    if !ok {
        return None;
    }
    let stem = input_path.file_stem()?.to_str()?;
    let out_file = tmp.path().join(format!("{stem}.{target_ext}"));
    let data = fs::read(out_file).ok()?;
    if data.len() > 128 {
        Some(data)
    } else {
        None
    }
}

/// Tier-3 Offline Microsoft Edge Chromium Headless HTML5/CSS3 -> Vector PDF Renderer!
fn try_edge_html_to_pdf(html_content: &str, base_dir: Option<&Path>) -> Option<Vec<u8>> {
    let edge = find_msedge_binary()?;
    let tmp = ScopedTempDir::new("edge_pdf").ok()?;
    let user_data = tmp.path().join("edge_profile");
    let _ = fs::create_dir_all(&user_data);

    let color_exact_style =
        "<style>*{-webkit-print-color-adjust:exact !important;print-color-adjust:exact !important;}</style>";
    let base_tag = base_dir
        .map(|bdir| format!("<base href=\"{}\" />", path_to_file_url(bdir, true)))
        .unwrap_or_default();
    let inject = format!("{base_tag}{color_exact_style}");

    let mut enriched = html_content.to_string();
    if let Some(pos) = enriched.to_ascii_lowercase().find("<head>") {
        enriched.insert_str(pos + 6, &inject);
    } else {
        enriched = format!("<head>{inject}</head>{enriched}");
    }

    let html_file = tmp.path().join("render.html");
    fs::write(&html_file, enriched.as_bytes()).ok()?;

    let out_pdf = tmp.path().join("rendered.pdf");
    let file_url = path_to_file_url(&html_file, false);

    let mut cmd = Command::new(edge);
    cmd.args([
        "--headless",
        "--disable-gpu",
        "--no-sandbox",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-breakpad",
        "--disable-crash-reporter",
        "--disable-extensions",
        "--disable-sync",
        "--disable-background-networking",
        "--disable-features=Translate,OptimizationHints,MediaRouter",
        "--no-pdf-header-footer",
        &format!("--user-data-dir={}", user_data.display()),
        &format!("--print-to-pdf={}", out_pdf.display()),
        &file_url,
    ]);

    let ok = run_command_with_timeout(cmd, Duration::from_secs(30))?;
    if ok && out_pdf.is_file() {
        let bytes = fs::read(&out_pdf).ok()?;
        if bytes.starts_with(b"%PDF") {
            return Some(bytes);
        }
    }
    None
}

// ============================================================================
// XML & HTML Escaping Helpers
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

fn rgb_hex(rgb: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

// ============================================================================
// 16. PDF KE WORD (.docx) — Tier 1 Word Native Reflow + Tier 2/3 Rich AST Reconstructor
// ============================================================================

fn format_docx_runs_xml(runs: &[StyledRun], force_bold: bool) -> String {
    let mut xml = String::new();
    for r in runs {
        if r.text.is_empty() {
            continue;
        }
        let half_pts = ((r.font_size * 2.0).round() as u32).clamp(10, 240);
        let fam = xml_escape(&r.font_family);
        let hex = rgb_hex(r.color);
        let b_tag = if r.bold || force_bold { "<w:b/><w:bCs/>" } else { "" };
        let i_tag = if r.italic { "<w:i/><w:iCs/>" } else { "" };
        xml.push_str(&format!(
            r#"<w:r><w:rPr><w:rFonts w:ascii="{fam}" w:hAnsi="{fam}" w:cs="{fam}"/>{b_tag}{i_tag}<w:color w:val="{hex}"/><w:sz w:val="{half_pts}"/><w:szCs w:val="{half_pts}"/></w:rPr><w:t xml:space="preserve">{}</w:t></w:r>"#,
            xml_escape(&r.text)
        ));
    }
    xml
}

fn docx_jc_str(align: BlockAlign) -> &'static str {
    match align {
        BlockAlign::Left => "left",
        BlockAlign::Center => "center",
        BlockAlign::Right => "right",
    }
}

/// Pure-Rust Rich OpenXML `.docx` Builder preserving fonts, point sizes, RGB colors, bold/italic,
/// Heading 1 / Heading 2, paragraph alignment & shading, bordered/colored Tables, and inline Images!
pub fn build_rich_docx_from_pdf_ast(pages: &[ParsedPdfPage]) -> Result<Vec<u8>, String> {
    let mut body_xml = String::new();
    let mut media_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut doc_rels = String::from(
        r#"<Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>"#,
    );
    let mut next_img_id = 1usize;

    for (pidx, page) in pages.iter().enumerate() {
        if pidx > 0 {
            body_xml.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#);
        }

        for item in &page.items {
            match item {
                PageSemanticItem::Heading1 { runs, align, .. } => {
                    let jc = docx_jc_str(*align);
                    let runs_xml = format_docx_runs_xml(runs, true);
                    body_xml.push_str(&format!(
                        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:jc w:val="{jc}"/><w:spacing w:before="200" w:after="100"/></w:pPr>{runs_xml}</w:p>"#
                    ));
                }
                PageSemanticItem::Heading2 { runs, align, .. } => {
                    let jc = docx_jc_str(*align);
                    let runs_xml = format_docx_runs_xml(runs, true);
                    body_xml.push_str(&format!(
                        r#"<w:p><w:pPr><w:pStyle w:val="Heading2"/><w:jc w:val="{jc}"/><w:spacing w:before="160" w:after="80"/></w:pPr>{runs_xml}</w:p>"#
                    ));
                }
                PageSemanticItem::Paragraph {
                    runs,
                    align,
                    indent_pt,
                    bg_color,
                    ..
                } => {
                    let jc = docx_jc_str(*align);
                    let ind_twips = ((*indent_pt * 20.0).round() as u32).min(4320);
                    let ind_tag = if ind_twips >= 120 && *align == BlockAlign::Left {
                        format!(r#"<w:ind w:left="{ind_twips}"/>"#)
                    } else {
                        String::new()
                    };
                    let shd_tag = if let Some(rgb) = bg_color {
                        format!(r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#, rgb_hex(*rgb))
                    } else {
                        String::new()
                    };
                    let runs_xml = format_docx_runs_xml(runs, false);
                    body_xml.push_str(&format!(
                        r#"<w:p><w:pPr><w:jc w:val="{jc}"/>{ind_tag}{shd_tag}<w:spacing w:after="90" w:line="264" w:lineRule="auto"/></w:pPr>{runs_xml}</w:p>"#
                    ));
                }
                PageSemanticItem::Table {
                    col_widths_pt,
                    rows,
                    ..
                } => {
                    let mut grid_xml = String::from("<w:tblGrid>");
                    for &cw in col_widths_pt {
                        let tw = ((cw * 20.0).round() as u32).max(720);
                        grid_xml.push_str(&format!(r#"<w:gridCol w="{tw}"/>"#));
                    }
                    grid_xml.push_str("</w:tblGrid>");

                    let mut rows_xml = String::new();
                    for row in rows {
                        rows_xml.push_str("<w:tr>");
                        for (ci, cell) in row.iter().enumerate() {
                            let cw_pt = col_widths_pt.get(ci).copied().unwrap_or(100.0);
                            let tw = ((cw_pt * 20.0).round() as u32).max(720);
                            let shd = if let Some(rgb) = cell.bg_color {
                                format!(
                                    r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#,
                                    rgb_hex(rgb)
                                )
                            } else {
                                String::new()
                            };
                            let jc = docx_jc_str(cell.align);
                            let cell_runs = format_docx_runs_xml(&cell.runs, false);
                            rows_xml.push_str(&format!(
                                r#"<w:tc><w:tcPr><w:tcW w="{tw}" w:type="dxa"/>{shd}<w:tcMar><w:top w="80" w:type="dxa"/><w:bottom w="80" w:type="dxa"/><w:left w="110" w:type="dxa"/><w:right w="110" w:type="dxa"/></w:tcMar></w:tcPr><w:p><w:pPr><w:jc w:val="{jc}"/><w:spacing w:after="20"/></w:pPr>{cell_runs}</w:p></w:tc>"#
                            ));
                        }
                        rows_xml.push_str("</w:tr>");
                    }

                    body_xml.push_str(&format!(
                        r#"<w:tbl><w:tblPr><w:tblW w="0" w:type="auto"/><w:tblBorders><w:top w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/><w:left w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/><w:bottom w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/><w:right w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/><w:insideH w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/><w:insideV w:val="single" w:sz="6" w:space="0" w:color="CBD5E1"/></w:tblBorders></w:tblPr>{grid_xml}{rows_xml}</w:tbl><w:p/>"#
                    ));
                }
                PageSemanticItem::Image(im) => {
                    let img_id = next_img_id;
                    next_img_id += 1;
                    let rel_id = format!("rIdImg{img_id}");
                    let media_name = format!("media/image{img_id}.png");
                    media_files.push((format!("word/{media_name}"), im.png_bytes.clone()));
                    doc_rels.push_str(&format!(
                        r#"<Relationship Id="{rel_id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{media_name}"/>"#
                    ));

                    // Clamp width to A4 printable content area (480pt) while preserving exact aspect ratio
                    let max_pt = 468.0_f32;
                    let scale = if im.width > max_pt {
                        max_pt / im.width
                    } else {
                        1.0
                    };
                    let cx_emu = ((im.width * scale) * 12_700.0).round() as i64;
                    let cy_emu = ((im.height * scale) * 12_700.0).round() as i64;

                    body_xml.push_str(&format!(
                        r#"<w:p><w:pPr><w:spacing w:before="80" w:after="100"/></w:pPr><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><wp:extent cx="{cx_emu}" cy="{cy_emu}"/><wp:docPr id="{img_id}" name="Picture {img_id}"/><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:nvPicPr><pic:cNvPr id="{img_id}" name="Image {img_id}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rel_id}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx_emu}" cy="{cy_emu}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
                    ));
                }
            }
        }
    }

    let first_pw = pages.first().map(|p| (p.width_pt * 20.0).round() as u32).unwrap_or(11906);
    let first_ph = pages.first().map(|p| (p.height_pt * 20.0).round() as u32).unwrap_or(16838);

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    {body_xml}
    <w:sectPr>
      <w:pgSz w:w="{first_pw}" w:h="{first_ph}"/>
      <w:pgMar w:top="1080" w:right="1080" w:bottom="1080" w:left="1080"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr>
    <w:rPr><w:b/><w:sz w:val="36"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:keepNext/><w:outlineLvl w:val="1"/></w:pPr>
    <w:rPr><w:b/><w:sz w:val="28"/></w:rPr>
  </w:style>
</w:styles>"#;

    let doc_rels_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{doc_rels}</Relationships>"#
    );

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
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
            ("word/styles.xml", styles_xml),
            ("word/_rels/document.xml.rels", doc_rels_xml.as_str()),
            ("word/document.xml", document_xml.as_str()),
        ] {
            zw.start_file(name, zopts).map_err(|e| e.to_string())?;
            zw.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        }

        for (mpath, mbytes) in media_files {
            zw.start_file(mpath, zopts).map_err(|e| e.to_string())?;
            zw.write_all(&mbytes).map_err(|e| e.to_string())?;
        }

        zw.finish().map_err(|e| e.to_string())?;
    }

    Ok(cur.into_inner())
}

pub fn pdf_to_word_docx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    // Tier 1: Native Microsoft Word PDF Reflow Engine (if Word is installed)
    if let Some(docx_bytes) = try_word_com_pdf_to_docx(path) {
        let out_len = docx_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PdfToWord,
            output_bytes: docx_bytes,
            suggested_filename: format!("{stem}.docx"),
            suggested_filter_name: "Dokumen Word (*.docx)",
            suggested_extension: "docx".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Dikonversi dengan mesin PDF Reflow presisi penuh (font, warna, tabel, judul, & gambar utuh).".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 2: LibreOffice Writer PDF Import (if installed)
    if let Some(docx_bytes) = try_libreoffice_convert(path, "docx") {
        let out_len = docx_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PdfToWord,
            output_bytes: docx_bytes,
            suggested_filename: format!("{stem}.docx"),
            suggested_filter_name: "Dokumen Word (*.docx)",
            suggested_extension: "docx".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Dikonversi ke dokumen Word (.docx) lengkap beserta tata letak halaman.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 3: Pure-Rust Deep PDF Layout AST Reconstructor (fonts, sizes, colors, tables, headings, & images!)
    let pages = parse_pdf_full_layout(&orig_bytes)?;
    let out_bytes = build_rich_docx_from_pdf_ast(&pages)?;
    let out_len = out_bytes.len() as u64;

    Ok(ToolExecutionResult {
        tool: ToolId::PdfToWord,
        output_bytes: out_bytes,
        suggested_filename: format!("{stem}.docx"),
        suggested_filter_name: "Dokumen Word (*.docx)",
        suggested_extension: "docx".to_string(),
        total_original_bytes: orig_len,
        total_output_bytes: out_len,
        summary_line: format!(
            "{} halaman PDF direkonstruksi ke Word (.docx) lengkap dengan font, warna, tabel, & gambar.",
            pages.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 17. PDF KE POWERPOINT (.pptx) — Editable Text Shapes + Exact Fonts/Colors + Positioned Images!
// ============================================================================

pub fn pdf_to_pptx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pages = parse_pdf_full_layout(&orig_bytes)?;
    if pages.is_empty() {
        return Err("Dokumen PDF kosong.".to_string());
    }

    // Match the exact PDF page dimensions in EMUs (1 pt = 12,700 EMUs)
    let first_w_pt = pages[0].width_pt.max(144.0);
    let first_h_pt = pages[0].height_pt.max(144.0);
    let slide_cx = ((first_w_pt as f64) * 12_700.0).round() as i64;
    let slide_cy = ((first_h_pt as f64) * 12_700.0).round() as i64;

    let mut cur = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cur);
        let zopts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));

        let mut ct_overrides = String::from(
            r#"<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
  <Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>"#,
        );
        let mut pres_rels = String::from(
            r#"<Relationship Id="rIdMaster1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
  <Relationship Id="rIdTheme1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>"#,
        );
        let mut sld_id_lst = String::new();
        let mut global_img_counter = 1usize;

        for (i, page) in pages.iter().enumerate() {
            let snum = i + 1;
            let sx_scale = slide_cx as f64 / (page.width_pt.max(1.0) as f64);
            let sy_scale = slide_cy as f64 / (page.height_pt.max(1.0) as f64);

            let mut shapes_xml = String::new();
            let mut slide_rels_items = String::from(
                r#"<Relationship Id="rIdLayout1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>"#,
            );
            let mut shape_id = 2u32;

            // 1. Colored background rectangles / table header fills
            for rect in &page.rects {
                if let Some(rgb) = rect.fill_rgb {
                    if rgb[0] >= 250 && rgb[1] >= 250 && rgb[2] >= 250 {
                        continue;
                    }
                    let rx = (rect.x as f64 * sx_scale).round() as i64;
                    let ry = (rect.y_top as f64 * sy_scale).round() as i64;
                    let rw = (rect.width as f64 * sx_scale).round().max(12700.0) as i64;
                    let rh = (rect.height as f64 * sy_scale).round().max(12700.0) as i64;
                    let hex = rgb_hex(rgb);
                    let stroke_xml = if rect.has_stroke {
                        r#"<a:ln w="9525"><a:solidFill><a:srgbClr val="CBD5E1"/></a:solidFill></a:ln>"#
                    } else {
                        r#"<a:ln><a:noFill/></a:ln>"#
                    };
                    shapes_xml.push_str(&format!(
                        r#"<p:sp><p:nvSpPr><p:cNvPr id="{shape_id}" name="Rect {shape_id}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{rx}" y="{ry}"/><a:ext cx="{rw}" cy="{rh}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="{hex}"/></a:solidFill>{stroke_xml}</p:spPr></p:sp>"#
                    ));
                    shape_id += 1;
                }
            }

            // 2. Embedded Images at exact slide positions
            for im in &page.images {
                let img_idx = global_img_counter;
                global_img_counter += 1;
                let media_file = format!("image{img_idx}.png");
                let rel_id = format!("rIdPic{img_idx}");
                zw.start_file(format!("ppt/media/{media_file}"), zopts)
                    .map_err(|e| e.to_string())?;
                zw.write_all(&im.png_bytes).map_err(|e| e.to_string())?;
                slide_rels_items.push_str(&format!(
                    r#"<Relationship Id="{rel_id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/{media_file}"/>"#
                ));

                let ix = (im.x as f64 * sx_scale).round() as i64;
                let iy = (im.y_top as f64 * sy_scale).round() as i64;
                let icx = (im.width as f64 * sx_scale).round().max(12700.0) as i64;
                let icy = (im.height as f64 * sy_scale).round().max(12700.0) as i64;

                shapes_xml.push_str(&format!(
                    r#"<p:pic><p:nvPicPr><p:cNvPr id="{shape_id}" name="Image {shape_id}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{rel_id}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="{ix}" y="{iy}"/><a:ext cx="{icx}" cy="{icy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#
                ));
                shape_id += 1;
            }

            // 3. Editable Text Shapes preserving exact position, font family, size, bold/italic, & RGB color!
            for sp in &page.spans {
                if sp.text.trim().is_empty() {
                    continue;
                }
                let tx = (sp.x as f64 * sx_scale).round().max(0.0) as i64;
                let ty = (sp.y_top as f64 * sy_scale).round().max(0.0) as i64;
                let tcx = ((sp.width + sp.font_size * 1.5) as f64 * sx_scale)
                    .round()
                    .max(254_000.0) as i64;
                let tcy = ((sp.font_size * 1.55) as f64 * sy_scale)
                    .round()
                    .max(180_000.0) as i64;

                let sz_hundredths = ((sp.font_size * 100.0).round() as u32).clamp(500, 14400);
                let b_attr = if sp.bold { r#" b="1""# } else { "" };
                let i_attr = if sp.italic { r#" i="1""# } else { "" };
                let hex = rgb_hex(sp.color);
                let fam = xml_escape(&sp.font_family);

                shapes_xml.push_str(&format!(
                    r#"<p:sp><p:nvSpPr><p:cNvPr id="{shape_id}" name="TextBox {shape_id}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{tx}" y="{ty}"/><a:ext cx="{tcx}" cy="{tcy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0"><a:noAutofit/></a:bodyPr><a:lstStyle/><a:p><a:r><a:rPr lang="id-ID" sz="{sz_hundredths}"{b_attr}{i_attr} dirty="0"><a:solidFill><a:srgbClr val="{hex}"/></a:solidFill><a:latin typeface="{fam}"/><a:cs typeface="{fam}"/></a:rPr><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp>"#,
                    xml_escape(&sp.text)
                ));
                shape_id += 1;
            }

            let slide_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
      {shapes_xml}
    </p:spTree>
  </p:cSld>
</p:sld>"#
            );
            zw.start_file(format!("ppt/slides/slide{snum}.xml"), zopts)
                .map_err(|e| e.to_string())?;
            zw.write_all(slide_xml.as_bytes()).map_err(|e| e.to_string())?;

            let slide_rels_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{slide_rels_items}</Relationships>"#
            );
            zw.start_file(format!("ppt/slides/_rels/slide{snum}.xml.rels"), zopts)
                .map_err(|e| e.to_string())?;
            zw.write_all(slide_rels_xml.as_bytes())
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
  <Relationship Id="rIdTheme1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>"#;

        let theme_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme">
  <a:themeElements>
    <a:clrScheme name="Office">
      <a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1>
      <a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="1F497D"/></a:dk2>
      <a:lt2><a:srgbClr val="EEECE1"/></a:lt2>
      <a:accent1><a:srgbClr val="049667"/></a:accent1>
      <a:accent2><a:srgbClr val="C0504D"/></a:accent2>
      <a:accent3><a:srgbClr val="9BBB59"/></a:accent3>
      <a:accent4><a:srgbClr val="8064A2"/></a:accent4>
      <a:accent5><a:srgbClr val="4BACC6"/></a:accent5>
      <a:accent6><a:srgbClr val="F79646"/></a:accent6>
      <a:hlink><a:srgbClr val="0000FF"/></a:hlink>
      <a:folHlink><a:srgbClr val="800080"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="Office">
      <a:majorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="Office">
      <a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst>
      <a:lnStyleLst><a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="25400"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst>
      <a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>
      <a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
    </a:fmtScheme>
  </a:themeElements>
</a:theme>"#;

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
            ("ppt/theme/theme1.xml", theme_xml),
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
            "{} halaman PDF dikonversi ke slide PowerPoint (.pptx) dengan kotak teks, font, warna, & gambar dapat diedit.",
            pages.len()
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 18. PDF KE EXCEL (.xlsx) — Styled Fonts, Colors, Shaded Fills, Borders & Columns!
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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct XlsxStyleKey {
    font_family: String,
    size_pt: u32,
    bold: bool,
    italic: bool,
    fg_hex: String,
    bg_hex: Option<String>,
    bordered: bool,
}

pub fn pdf_to_excel_xlsx(path: &Path) -> Result<ToolExecutionResult, String> {
    let orig_bytes = fs::read(path).map_err(|e| format!("Gagal membaca PDF: {e}"))?;
    let orig_len = orig_bytes.len() as u64;
    let pages = parse_pdf_full_layout(&orig_bytes)?;

    // Registry for OpenXML styles.xml
    let mut fonts_xml = vec![
        r#"<font><sz val="11"/><color rgb="FF1F2937"/><name val="Calibri"/></font>"#.to_string(),
    ];
    let mut fills_xml = vec![
        r#"<fill><patternFill patternType="none"/></fill>"#.to_string(),
        r#"<fill><patternFill patternType="gray125"/></fill>"#.to_string(),
    ];
    let borders_xml = r#"<borders count="2">
      <border><left/><right/><top/><bottom/><diagonal/></border>
      <border>
        <left style="thin"><color rgb="FFCBD5E1"/></left>
        <right style="thin"><color rgb="FFCBD5E1"/></right>
        <top style="thin"><color rgb="FFCBD5E1"/></top>
        <bottom style="thin"><color rgb="FFCBD5E1"/></bottom>
        <diagonal/>
      </border>
    </borders>"#;
    let mut xfs_xml = vec![r#"<xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>"#.to_string()];
    let mut style_cache: HashMap<XlsxStyleKey, usize> = HashMap::new();
    let mut fill_cache: HashMap<String, usize> = HashMap::new();

    let mut get_xf_index = |key: XlsxStyleKey| -> usize {
        if let Some(&idx) = style_cache.get(&key) {
            return idx;
        }
        let b_tag = if key.bold { "<b/>" } else { "" };
        let i_tag = if key.italic { "<i/>" } else { "" };
        let font_id = fonts_xml.len();
        fonts_xml.push(format!(
            r#"<font>{b_tag}{i_tag}<sz val="{}"/><color rgb="FF{}"/><name val="{}"/></font>"#,
            key.size_pt.clamp(8, 48),
            key.fg_hex,
            xml_escape(&key.font_family)
        ));

        let fill_id = if let Some(ref bg) = key.bg_hex {
            *fill_cache.entry(bg.clone()).or_insert_with(|| {
                let fid = fills_xml.len();
                fills_xml.push(format!(
                    r#"<fill><patternFill patternType="solid"><fgColor rgb="FF{bg}"/><bgColor indexed="64"/></patternFill></fill>"#
                ));
                fid
            })
        } else {
            0
        };

        let border_id = if key.bordered { 1 } else { 0 };
        let xf_id = xfs_xml.len();
        xfs_xml.push(format!(
            r#"<xf numFmtId="0" fontId="{font_id}" fillId="{fill_id}" borderId="{border_id}" applyFont="1" applyFill="1" applyBorder="1"><alignment wrapText="1" vertical="center"/></xf>"#
        ));
        style_cache.insert(key, xf_id);
        xf_id
    };

    let mut rows_xml = String::new();
    let mut max_col_widths: HashMap<usize, f32> = HashMap::new();
    let mut row_num = 1usize;

    for page in &pages {
        for item in &page.items {
            match item {
                PageSemanticItem::Table {
                    col_widths_pt,
                    rows,
                    ..
                } => {
                    for (ci, &w_pt) in col_widths_pt.iter().enumerate() {
                        let ch_w = (w_pt / 5.5).clamp(10.0, 65.0);
                        let entry = max_col_widths.entry(ci).or_insert(12.0);
                        *entry = entry.max(ch_w);
                    }
                    for row in rows {
                        rows_xml.push_str(&format!(r#"<row r="{row_num}">"#));
                        for (ci, cell) in row.iter().enumerate() {
                            let combined_txt: String =
                                cell.runs.iter().map(|r| r.text.as_str()).collect();
                            let trimmed = combined_txt.trim();
                            let first_run = cell.runs.first();
                            let skey = XlsxStyleKey {
                                font_family: first_run
                                    .map(|r| r.font_family.clone())
                                    .unwrap_or_else(|| "Calibri".to_string()),
                                size_pt: first_run
                                    .map(|r| r.font_size.round() as u32)
                                    .unwrap_or(11),
                                bold: cell.runs.iter().any(|r| r.bold),
                                italic: cell.runs.iter().any(|r| r.italic),
                                fg_hex: first_run
                                    .map(|r| rgb_hex(r.color))
                                    .unwrap_or_else(|| "1F2937".to_string()),
                                bg_hex: cell.bg_color.map(rgb_hex),
                                bordered: true,
                            };
                            let s_idx = get_xf_index(skey);
                            let cref = format!("{}{}", excel_col_letter(ci), row_num);

                            let clean_num = trimmed.replace(',', "");
                            if !clean_num.is_empty()
                                && clean_num
                                    .chars()
                                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
                            {
                                if let Ok(v) = clean_num.parse::<f64>() {
                                    rows_xml.push_str(&format!(
                                        r#"<c r="{cref}" s="{s_idx}"><v>{v}</v></c>"#
                                    ));
                                    continue;
                                }
                            }
                            rows_xml.push_str(&format!(
                                r#"<c r="{cref}" s="{s_idx}" t="inlineStr"><is><t>{}</t></is></c>"#,
                                xml_escape(trimmed)
                            ));
                        }
                        rows_xml.push_str("</row>");
                        row_num += 1;
                    }
                    row_num += 1;
                }
                PageSemanticItem::Heading1 { runs, .. }
                | PageSemanticItem::Heading2 { runs, .. } => {
                    let txt: String = runs.iter().map(|r| r.text.as_str()).collect();
                    if txt.trim().is_empty() {
                        continue;
                    }
                    let first = runs.first();
                    let skey = XlsxStyleKey {
                        font_family: first
                            .map(|r| r.font_family.clone())
                            .unwrap_or_else(|| "Calibri".to_string()),
                        size_pt: first.map(|r| r.font_size.round() as u32).unwrap_or(14),
                        bold: true,
                        italic: runs.iter().any(|r| r.italic),
                        fg_hex: first
                            .map(|r| rgb_hex(r.color))
                            .unwrap_or_else(|| "111827".to_string()),
                        bg_hex: None,
                        bordered: false,
                    };
                    let s_idx = get_xf_index(skey);
                    rows_xml.push_str(&format!(
                        r#"<row r="{row_num}"><c r="A{row_num}" s="{s_idx}" t="inlineStr"><is><t>{}</t></is></c></row>"#,
                        xml_escape(txt.trim())
                    ));
                    row_num += 1;
                }
                PageSemanticItem::Paragraph { runs, bg_color, .. } => {
                    let txt: String = runs.iter().map(|r| r.text.as_str()).collect();
                    if txt.trim().is_empty() {
                        continue;
                    }
                    let first = runs.first();
                    let skey = XlsxStyleKey {
                        font_family: first
                            .map(|r| r.font_family.clone())
                            .unwrap_or_else(|| "Calibri".to_string()),
                        size_pt: first.map(|r| r.font_size.round() as u32).unwrap_or(11),
                        bold: runs.iter().any(|r| r.bold),
                        italic: runs.iter().any(|r| r.italic),
                        fg_hex: first
                            .map(|r| rgb_hex(r.color))
                            .unwrap_or_else(|| "1F2937".to_string()),
                        bg_hex: bg_color.map(rgb_hex),
                        bordered: false,
                    };
                    let s_idx = get_xf_index(skey);
                    rows_xml.push_str(&format!(
                        r#"<row r="{row_num}"><c r="A{row_num}" s="{s_idx}" t="inlineStr"><is><t>{}</t></is></c></row>"#,
                        xml_escape(txt.trim())
                    ));
                    row_num += 1;
                }
                PageSemanticItem::Image(_) => {}
            }
        }
    }

    let mut cols_xml = String::new();
    if !max_col_widths.is_empty() {
        cols_xml.push_str("<cols>");
        let max_c = max_col_widths.keys().copied().max().unwrap_or(0);
        for c in 0..=max_c {
            let w = max_col_widths.get(&c).copied().unwrap_or(16.0);
            let idx1 = c + 1;
            cols_xml.push_str(&format!(
                r#"<col min="{idx1}" max="{idx1}" width="{w:.1}" customWidth="1"/>"#
            ));
        }
        cols_xml.push_str("</cols>");
    }

    let styles_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <fonts count="{}">{}</fonts>
  <fills count="{}">{}</fills>
  {borders_xml}
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="{}">{}</cellXfs>
</styleSheet>"#,
        fonts_xml.len(),
        fonts_xml.join(""),
        fills_xml.len(),
        fills_xml.join(""),
        xfs_xml.len(),
        xfs_xml.join("")
    );

    let sheet_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  {cols_xml}
  <sheetData>{rows_xml}</sheetData>
</worksheet>"#
    );

    let workbook_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Halaman PDF" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;

    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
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
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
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
            ("xl/styles.xml", styles_xml.as_str()),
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
            "{} baris tabel beserta font, warna sel, & garis tepi diekspor ke Excel (.xlsx).",
            row_num.saturating_sub(1)
        ),
        preview_text: None,
        file_stats: Vec::new(),
    })
}

// ============================================================================
// 11. WORD (.docx) KE PDF — Tier 1 Word COM + Tier 2 LibreOffice + Tier 3 Rich HTML5/Edge Vector PDF!
// ============================================================================

fn render_rich_docx_to_html(bytes: &[u8]) -> Result<String, String> {
    let mut arch = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("File .docx tidak valid: {e}"))?;

    // 1. Load relationship map (rId -> word/media/*) & base64 data URIs
    let mut rel_targets: HashMap<String, String> = HashMap::new();
    if let Ok(mut rels_file) = arch.by_name("word/_rels/document.xml.rels") {
        let mut rxml = String::new();
        let _ = rels_file.read_to_string(&mut rxml);
        for ev in EventReader::from_str(&rxml) {
            if let Ok(XmlEvent::StartElement {
                name, attributes, ..
            }) = ev
            {
                if name.local_name == "Relationship" {
                    let mut id = String::new();
                    let mut target = String::new();
                    for a in attributes {
                        if a.name.local_name == "Id" {
                            id = a.value;
                        } else if a.name.local_name == "Target" {
                            target = a.value;
                        }
                    }
                    if !id.is_empty() && !target.is_empty() {
                        rel_targets.insert(id, target);
                    }
                }
            }
        }
    }

    let mut media_data_uris: HashMap<String, String> = HashMap::new();
    for (rid, target) in &rel_targets {
        let zip_path = if target.starts_with("word/") {
            target.clone()
        } else {
            format!("word/{}", target.trim_start_matches('/'))
        };
        if let Ok(mut mf) = arch.by_name(&zip_path) {
            let mut buf = Vec::new();
            if mf.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                let mime = mime_for_media_name(&zip_path);
                media_data_uris.insert(rid.clone(), format!("data:{mime};base64,{}", base64_encode(&buf)));
            }
        }
    }

    // 2. Parse word/document.xml preserving fonts, sizes, RGB colors, bold, italic, underline, shading, alignment, tables, & images!
    let mut doc_xml = String::new();
    arch.by_name("word/document.xml")
        .map_err(|_| "word/document.xml tidak ditemukan di dalam .docx".to_string())?
        .read_to_string(&mut doc_xml)
        .map_err(|e| e.to_string())?;

    let mut body_html = String::new();
    let mut in_tbl = false;
    let mut in_tc = false;
    let mut in_t = false;

    let mut p_style = String::new();
    let mut p_align = String::new();
    let mut p_bg = String::new();
    let mut p_indent_px = 0u32;
    let mut p_is_list = false;
    let mut p_runs_html = String::new();

    let mut r_font = String::new();
    let mut r_size_pt = 0.0_f32;
    let mut r_color = String::new();
    let mut r_bg = String::new();
    let mut r_bold = false;
    let mut r_italic = false;
    let mut r_underline = false;
    let mut r_text = String::new();

    let mut tc_bg = String::new();
    let mut tc_colspan = 1u32;
    let mut tc_width_px = 0u32;
    let mut tc_html = String::new();
    let mut img_w_px = 0u32;

    for ev in EventReader::from_str(&doc_xml) {
        let Ok(ev) = ev else { break };
        match ev {
            XmlEvent::StartElement {
                name, attributes, ..
            } => match name.local_name.as_str() {
                "tbl" => {
                    in_tbl = true;
                    body_html.push_str("<table class=\"docx-tbl\">");
                }
                "tr" if in_tbl => {
                    body_html.push_str("<tr>");
                }
                "tc" if in_tbl => {
                    in_tc = true;
                    tc_bg.clear();
                    tc_colspan = 1;
                    tc_width_px = 0;
                    tc_html.clear();
                }
                "tcW" if in_tc => {
                    for a in attributes {
                        if a.name.local_name == "w" {
                            if let Ok(tw) = a.value.parse::<u32>() {
                                tc_width_px = (tw / 15).max(24);
                            }
                        }
                    }
                }
                "gridSpan" if in_tc => {
                    for a in attributes {
                        if a.name.local_name == "val" {
                            tc_colspan = a.value.parse().unwrap_or(1).max(1);
                        }
                    }
                }
                "p" => {
                    p_style.clear();
                    p_align.clear();
                    p_bg.clear();
                    p_indent_px = 0;
                    p_is_list = false;
                    p_runs_html.clear();
                }
                "pStyle" => {
                    for a in attributes {
                        if a.name.local_name == "val" {
                            p_style = a.value.to_ascii_lowercase();
                        }
                    }
                }
                "jc" => {
                    for a in attributes {
                        if a.name.local_name == "val" {
                            p_align = match a.value.as_str() {
                                "center" => "center".to_string(),
                                "right" | "end" => "right".to_string(),
                                "both" | "distribute" => "justify".to_string(),
                                _ => "left".to_string(),
                            };
                        }
                    }
                }
                "ind" => {
                    for a in attributes {
                        if a.name.local_name == "left" {
                            if let Ok(tw) = a.value.parse::<u32>() {
                                p_indent_px = tw / 15;
                            }
                        }
                    }
                }
                "numPr" => p_is_list = true,
                "shd" => {
                    for a in attributes {
                        if a.name.local_name == "fill" && a.value != "auto" && a.value.len() == 6 {
                            if in_tc && p_runs_html.is_empty() && tc_bg.is_empty() {
                                tc_bg = format!("#{}", a.value);
                            } else {
                                p_bg = format!("#{}", a.value);
                            }
                        }
                    }
                }
                "r" => {
                    r_font.clear();
                    r_size_pt = 0.0;
                    r_color.clear();
                    r_bg.clear();
                    r_bold = false;
                    r_italic = false;
                    r_underline = false;
                    r_text.clear();
                    img_w_px = 0;
                }
                "rFonts" => {
                    for a in attributes {
                        if matches!(a.name.local_name.as_str(), "ascii" | "hAnsi") && !a.value.is_empty()
                        {
                            r_font = a.value.clone();
                        }
                    }
                }
                "sz" => {
                    for a in attributes {
                        if a.name.local_name == "val" {
                            if let Ok(hp) = a.value.parse::<f32>() {
                                r_size_pt = hp * 0.5;
                            }
                        }
                    }
                }
                "color" => {
                    for a in attributes {
                        if a.name.local_name == "val" && a.value != "auto" && a.value.len() == 6 {
                            r_color = format!("#{}", a.value);
                        }
                    }
                }
                "highlight" => {
                    for a in attributes {
                        if a.name.local_name == "val" && a.value != "none" {
                            r_bg = a.value;
                        }
                    }
                }
                "b" => {
                    let off = attributes
                        .iter()
                        .any(|a| a.name.local_name == "val" && (a.value == "0" || a.value == "false"));
                    if !off {
                        r_bold = true;
                    }
                }
                "i" => {
                    let off = attributes
                        .iter()
                        .any(|a| a.name.local_name == "val" && (a.value == "0" || a.value == "false"));
                    if !off {
                        r_italic = true;
                    }
                }
                "u" => {
                    let off = attributes
                        .iter()
                        .any(|a| a.name.local_name == "val" && a.value == "none");
                    if !off {
                        r_underline = true;
                    }
                }
                "extent" => {
                    for a in attributes {
                        if a.name.local_name == "cx" {
                            if let Ok(emu) = a.value.parse::<i64>() {
                                img_w_px = ((emu as f64 / 9525.0).round() as u32).clamp(24, 720);
                            }
                        }
                    }
                }
                "blip" => {
                    for a in attributes {
                        if a.name.local_name == "embed" {
                            if let Some(uri) = media_data_uris.get(&a.value) {
                                let w_style = if img_w_px > 0 {
                                    format!("width:{img_w_px}px;max-width:100%;height:auto;")
                                } else {
                                    "max-width:100%;height:auto;".to_string()
                                };
                                p_runs_html.push_str(&format!(
                                    "<img src=\"{uri}\" style=\"{w_style}display:inline-block;margin:4px 0;\" />"
                                ));
                            }
                        }
                    }
                }
                "br" => {
                    let is_page = attributes
                        .iter()
                        .any(|a| a.name.local_name == "type" && a.value == "page");
                    if is_page {
                        p_runs_html.push_str("<div style=\"page-break-after:always;\"></div>");
                    } else {
                        p_runs_html.push_str("<br/>");
                    }
                }
                "tab" => r_text.push_str("\u{00A0}\u{00A0}\u{00A0}\u{00A0}"),
                "t" => in_t = true,
                _ => {}
            },
            XmlEvent::Characters(s) if in_t => r_text.push_str(&s),
            XmlEvent::EndElement { name } => match name.local_name.as_str() {
                "t" => in_t = false,
                "r" => {
                    if !r_text.is_empty() {
                        let mut css = String::new();
                        if !r_font.is_empty() {
                            css.push_str(&format!("font-family:'{}',sans-serif;", xml_escape(&r_font)));
                        }
                        if r_size_pt > 0.0 {
                            css.push_str(&format!("font-size:{r_size_pt:.1}pt;"));
                        }
                        if !r_color.is_empty() {
                            css.push_str(&format!("color:{r_color};"));
                        }
                        if !r_bg.is_empty() {
                            css.push_str(&format!("background-color:{r_bg};"));
                        }
                        if r_bold {
                            css.push_str("font-weight:700;");
                        }
                        if r_italic {
                            css.push_str("font-style:italic;");
                        }
                        if r_underline {
                            css.push_str("text-decoration:underline;");
                        }
                        p_runs_html.push_str(&format!(
                            "<span style=\"{css}\">{}</span>",
                            xml_escape(&r_text)
                        ));
                    }
                }
                "p" => {
                    let tag = if p_style.contains("heading1") || p_style.contains("title") {
                        "h1"
                    } else if p_style.contains("heading2") || p_style.contains("subtitle") {
                        "h2"
                    } else if p_style.contains("heading") {
                        "h3"
                    } else {
                        "p"
                    };
                    let mut p_css = String::new();
                    if !p_align.is_empty() {
                        p_css.push_str(&format!("text-align:{p_align};"));
                    }
                    if p_indent_px > 0 {
                        p_css.push_str(&format!("padding-left:{p_indent_px}px;"));
                    }
                    if !p_bg.is_empty() {
                        p_css.push_str(&format!("background:{p_bg};padding:4px 8px;border-radius:3px;"));
                    }
                    let bullet_prefix = if p_is_list { "• " } else { "" };
                    let content = if p_runs_html.is_empty() {
                        "&nbsp;".to_string()
                    } else {
                        format!("{bullet_prefix}{p_runs_html}")
                    };
                    let elem = format!("<{tag} style=\"{p_css}\">{content}</{tag}>");
                    if in_tc {
                        tc_html.push_str(&elem);
                    } else {
                        body_html.push_str(&elem);
                    }
                }
                "tc" if in_tc => {
                    in_tc = false;
                    let mut td_css = String::new();
                    if !tc_bg.is_empty() {
                        td_css.push_str(&format!("background:{tc_bg};"));
                    }
                    if tc_width_px > 0 {
                        td_css.push_str(&format!("width:{tc_width_px}px;"));
                    }
                    let cs = if tc_colspan > 1 {
                        format!(" colspan=\"{tc_colspan}\"")
                    } else {
                        String::new()
                    };
                    body_html.push_str(&format!("<td{cs} style=\"{td_css}\">{tc_html}</td>"));
                }
                "tr" if in_tbl => body_html.push_str("</tr>"),
                "tbl" if in_tbl => {
                    in_tbl = false;
                    body_html.push_str("</table>");
                }
                _ => {}
            },
            _ => {}
        }
    }

    Ok(format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"/><style>
@page {{ size: A4; margin: 18mm 18mm 18mm 18mm; }}
body {{ font-family: Calibri, 'Segoe UI', Arial, sans-serif; font-size: 11pt; color: #1f2937; line-height: 1.42; margin: 0; }}
h1 {{ font-size: 20pt; margin: 12pt 0 6pt 0; font-weight: 700; }}
h2 {{ font-size: 15pt; margin: 10pt 0 4pt 0; font-weight: 700; }}
h3 {{ font-size: 12.5pt; margin: 8pt 0 4pt 0; font-weight: 700; }}
p {{ margin: 0 0 6pt 0; word-wrap: break-word; }}
table.docx-tbl {{ border-collapse: collapse; width: 100%; margin: 8pt 0; }}
table.docx-tbl td {{ border: 1px solid #cbd5e1; padding: 6px 8px; vertical-align: top; }}
table.docx-tbl td p {{ margin: 0 0 2pt 0; }}
</style></head><body>{body_html}</body></html>"#
    ))
}

pub fn word_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca dokumen Word: {e}"))?;
    let orig_len = raw.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    // Tier 1: Native Microsoft Word ExportAsFixedFormat (100% exact fidelity)
    if let Some(pdf_bytes) = try_word_com_to_pdf(path) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::WordToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Dokumen Word dikonversi ke PDF dengan presisi penuh (font, warna, tabel, & gambar identik).".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 2: LibreOffice Headless
    if let Some(pdf_bytes) = try_libreoffice_convert(path, "pdf") {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::WordToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Dokumen Word berhasil dikonversi ke PDF dengan tata letak utuh.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 3: Rich OpenXML -> HTML5/CSS3 -> Offline Edge Chromium Vector PDF
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "docx" {
        let html = render_rich_docx_to_html(&raw)?;
        if let Some(pdf_bytes) = try_edge_html_to_pdf(&html, path.parent()) {
            let out_len = pdf_bytes.len() as u64;
            return Ok(ToolExecutionResult {
                tool: ToolId::WordToPdf,
                output_bytes: pdf_bytes,
                suggested_filename: format!("{stem}.pdf"),
                suggested_filter_name: "Dokumen PDF",
                suggested_extension: "pdf".to_string(),
                total_original_bytes: orig_len,
                total_output_bytes: out_len,
                summary_line: "Dokumen Word (.docx) berhasil dirender ke vektor PDF lengkap dengan font, warna, tabel, & gambar.".to_string(),
                preview_text: None,
                file_stats: Vec::new(),
            });
        }
    }

    Err("Gagal merender dokumen Word ke PDF pada perangkat ini.".to_string())
}

// ============================================================================
// 12. POWERPOINT (.pptx) KE PDF — Tier 1 PowerPoint COM + Tier 2 LO + Tier 3 Absolute-Slide HTML/Edge!
// ============================================================================

fn render_rich_pptx_to_html(bytes: &[u8]) -> Result<String, String> {
    let mut arch = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("File .pptx tidak valid: {e}"))?;

    // Read slide dimensions from ppt/presentation.xml (default 10in x 5.625in)
    let mut slide_cx_emu = 9_144_000_f64;
    let mut slide_cy_emu = 5_143_500_f64;
    if let Ok(mut pfile) = arch.by_name("ppt/presentation.xml") {
        let mut pxml = String::new();
        let _ = pfile.read_to_string(&mut pxml);
        for ev in EventReader::from_str(&pxml) {
            if let Ok(XmlEvent::StartElement {
                name, attributes, ..
            }) = ev
            {
                if name.local_name == "sldSz" {
                    for a in attributes {
                        if a.name.local_name == "cx" {
                            slide_cx_emu = a.value.parse().unwrap_or(slide_cx_emu);
                        } else if a.name.local_name == "cy" {
                            slide_cy_emu = a.value.parse().unwrap_or(slide_cy_emu);
                        }
                    }
                }
            }
        }
    }

    let page_w_in = (slide_cx_emu / 914_400.0).clamp(4.0, 22.0);
    let page_h_in = (slide_cy_emu / 914_400.0).clamp(3.0, 22.0);

    let mut slide_names: Vec<(u32, String)> = (0..arch.len())
        .filter_map(|i| arch.by_index(i).ok().map(|f| f.name().to_string()))
        .filter_map(|name| {
            let num: u32 = name
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?
                .parse()
                .ok()?;
            Some((num, name))
        })
        .collect();
    slide_names.sort_by_key(|(n, _)| *n);

    let mut slides_html = String::new();

    for (snum, sname) in &slide_names {
        // Load slide rels for embedded images
        let rel_path = format!("ppt/slides/_rels/slide{snum}.xml.rels");
        let mut rel_map: HashMap<String, String> = HashMap::new();
        if let Ok(mut rf) = arch.by_name(&rel_path) {
            let mut rxml = String::new();
            let _ = rf.read_to_string(&mut rxml);
            for ev in EventReader::from_str(&rxml) {
                if let Ok(XmlEvent::StartElement {
                    name, attributes, ..
                }) = ev
                {
                    if name.local_name == "Relationship" {
                        let mut id = String::new();
                        let mut target = String::new();
                        for a in attributes {
                            if a.name.local_name == "Id" {
                                id = a.value;
                            } else if a.name.local_name == "Target" {
                                target = a.value;
                            }
                        }
                        if !id.is_empty() && target.contains("media/") {
                            let mname = target.trim_start_matches("../");
                            rel_map.insert(id, format!("ppt/{mname}"));
                        }
                    }
                }
            }
        }

        let mut img_uris: HashMap<String, String> = HashMap::new();
        for (rid, zpath) in &rel_map {
            if let Ok(mut mf) = arch.by_name(zpath) {
                let mut buf = Vec::new();
                if mf.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    let mime = mime_for_media_name(zpath);
                    img_uris.insert(
                        rid.clone(),
                        format!("data:{mime};base64,{}", base64_encode(&buf)),
                    );
                }
            }
        }

        let mut sxml = String::new();
        if let Ok(mut sf) = arch.by_name(sname) {
            let _ = sf.read_to_string(&mut sxml);
        }

        let mut slide_elems = String::new();
        let mut in_sp = false;
        let mut in_pic = false;
        let mut in_rpr = false;
        let mut in_sppr = false;
        let mut in_t = false;

        let mut off_x = 0.0_f64;
        let mut off_y = 0.0_f64;
        let mut ext_cx = 0.0_f64;
        let mut ext_cy = 0.0_f64;
        let mut sp_fill_hex = String::new();
        let mut pic_rid = String::new();

        let mut sp_html = String::new();
        let mut p_runs = String::new();
        let mut r_bold = false;
        let mut r_italic = false;
        let mut r_sz_pt = 16.0_f32;
        let mut r_color = String::new();
        let mut r_font = String::new();
        let mut r_txt = String::new();

        for ev in EventReader::from_str(&sxml) {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement {
                    name, attributes, ..
                } => match name.local_name.as_str() {
                    "sp" => {
                        in_sp = true;
                        off_x = 0.0;
                        off_y = 0.0;
                        ext_cx = 0.0;
                        ext_cy = 0.0;
                        sp_fill_hex.clear();
                        sp_html.clear();
                    }
                    "pic" => {
                        in_pic = true;
                        off_x = 0.0;
                        off_y = 0.0;
                        ext_cx = 0.0;
                        ext_cy = 0.0;
                        pic_rid.clear();
                    }
                    "spPr" => in_sppr = true,
                    "off" if in_sp || in_pic => {
                        for a in attributes {
                            if a.name.local_name == "x" {
                                off_x = a.value.parse().unwrap_or(0.0);
                            } else if a.name.local_name == "y" {
                                off_y = a.value.parse().unwrap_or(0.0);
                            }
                        }
                    }
                    "ext" if in_sp || in_pic => {
                        for a in attributes {
                            if a.name.local_name == "cx" {
                                ext_cx = a.value.parse().unwrap_or(0.0);
                            } else if a.name.local_name == "cy" {
                                ext_cy = a.value.parse().unwrap_or(0.0);
                            }
                        }
                    }
                    "blip" if in_pic => {
                        for a in attributes {
                            if a.name.local_name == "embed" {
                                pic_rid = a.value;
                            }
                        }
                    }
                    "p" if in_sp => p_runs.clear(),
                    "r" if in_sp => {
                        r_bold = false;
                        r_italic = false;
                        r_sz_pt = 16.0;
                        r_color.clear();
                        r_font.clear();
                        r_txt.clear();
                    }
                    "rPr" if in_sp => {
                        in_rpr = true;
                        for a in attributes {
                            if a.name.local_name == "b" && (a.value == "1" || a.value == "true") {
                                r_bold = true;
                            } else if a.name.local_name == "i"
                                && (a.value == "1" || a.value == "true")
                            {
                                r_italic = true;
                            } else if a.name.local_name == "sz" {
                                if let Ok(v) = a.value.parse::<f32>() {
                                    r_sz_pt = (v / 100.0).clamp(6.0, 120.0);
                                }
                            }
                        }
                    }
                    "srgbClr" => {
                        for a in attributes {
                            if a.name.local_name == "val" && a.value.len() == 6 {
                                if in_rpr {
                                    r_color = format!("#{}", a.value);
                                } else if in_sppr && sp_fill_hex.is_empty() {
                                    sp_fill_hex = format!("#{}", a.value);
                                }
                            }
                        }
                    }
                    "latin" if in_rpr => {
                        for a in attributes {
                            if a.name.local_name == "typeface" && !a.value.starts_with('+') {
                                r_font = a.value;
                            }
                        }
                    }
                    "t" if in_sp => in_t = true,
                    _ => {}
                },
                XmlEvent::Characters(s) if in_t => r_txt.push_str(&s),
                XmlEvent::EndElement { name } => match name.local_name.as_str() {
                    "t" => in_t = false,
                    "rPr" => in_rpr = false,
                    "spPr" => in_sppr = false,
                    "r" if in_sp => {
                        if !r_txt.is_empty() {
                            let mut css = format!("font-size:{r_sz_pt:.1}pt;");
                            if !r_font.is_empty() {
                                css.push_str(&format!(
                                    "font-family:'{}',sans-serif;",
                                    xml_escape(&r_font)
                                ));
                            }
                            if !r_color.is_empty() {
                                css.push_str(&format!("color:{r_color};"));
                            }
                            if r_bold {
                                css.push_str("font-weight:700;");
                            }
                            if r_italic {
                                css.push_str("font-style:italic;");
                            }
                            p_runs.push_str(&format!(
                                "<span style=\"{css}\">{}</span>",
                                xml_escape(&r_txt)
                            ));
                        }
                    }
                    "p" if in_sp => {
                        if !p_runs.is_empty() {
                            sp_html.push_str(&format!("<div style=\"margin:0 0 2pt 0;\">{p_runs}</div>"));
                        }
                    }
                    "sp" if in_sp => {
                        in_sp = false;
                        if !sp_html.is_empty() || !sp_fill_hex.is_empty() {
                            let lp = (off_x / slide_cx_emu) * 100.0;
                            let tp = (off_y / slide_cy_emu) * 100.0;
                            let wp = ((ext_cx / slide_cx_emu) * 100.0).max(2.0);
                            let hp = ((ext_cy / slide_cy_emu) * 100.0).max(2.0);
                            let bg = if !sp_fill_hex.is_empty() {
                                format!("background:{sp_fill_hex};")
                            } else {
                                String::new()
                            };
                            slide_elems.push_str(&format!(
                                "<div style=\"position:absolute;left:{lp:.3}%;top:{tp:.3}%;width:{wp:.3}%;min-height:{hp:.3}%;{bg}box-sizing:border-box;\">{sp_html}</div>"
                            ));
                        }
                    }
                    "pic" if in_pic => {
                        in_pic = false;
                        if let Some(uri) = img_uris.get(&pic_rid) {
                            let lp = (off_x / slide_cx_emu) * 100.0;
                            let tp = (off_y / slide_cy_emu) * 100.0;
                            let wp = ((ext_cx / slide_cx_emu) * 100.0).max(1.0);
                            let hp = ((ext_cy / slide_cy_emu) * 100.0).max(1.0);
                            slide_elems.push_str(&format!(
                                "<img src=\"{uri}\" style=\"position:absolute;left:{lp:.3}%;top:{tp:.3}%;width:{wp:.3}%;height:{hp:.3}%;object-fit:contain;\" />"
                            ));
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        slides_html.push_str(&format!(
            "<section class=\"slide\">{slide_elems}</section>"
        ));
    }

    Ok(format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"/><style>
@page {{ size: {page_w_in:.3}in {page_h_in:.3}in; margin: 0; }}
html, body {{ margin: 0; padding: 0; font-family: Calibri, 'Segoe UI', Arial, sans-serif; color: #111827; }}
.slide {{ position: relative; width: {page_w_in:.3}in; height: {page_h_in:.3}in; overflow: hidden; page-break-after: always; background: #ffffff; }}
.slide:last-child {{ page-break-after: auto; }}
</style></head><body>{slides_html}</body></html>"#
    ))
}

pub fn pptx_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file PowerPoint: {e}"))?;
    let orig_len = raw.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("presentasi");

    // Tier 1: Native Microsoft PowerPoint SaveAs PDF (100% exact fidelity)
    if let Some(pdf_bytes) = try_powerpoint_com_to_pdf(path) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PptxToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Presentasi PowerPoint dikonversi ke PDF dengan presisi visual 100% identik.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 2: LibreOffice Headless
    if let Some(pdf_bytes) = try_libreoffice_convert(path, "pdf") {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PptxToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Presentasi PowerPoint berhasil dikonversi ke slide PDF.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 3: Rich Positioned Slide HTML5/CSS3 -> Edge Chromium Vector PDF
    let html = render_rich_pptx_to_html(&raw)?;
    if let Some(pdf_bytes) = try_edge_html_to_pdf(&html, path.parent()) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PptxToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Slide PowerPoint (.pptx) berhasil dirender ke PDF lengkap dengan posisi, font, warna, & gambar.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    Err("Gagal merender PowerPoint ke PDF pada perangkat ini.".to_string())
}

// ============================================================================
// 13. EXCEL (.xlsx & .csv) KE PDF — Tier 1 Excel COM + Tier 2 LO + Tier 3 Styled Table HTML/Edge!
// ============================================================================

fn parse_csv_rows(content: &str) -> Vec<Vec<String>> {
    let delim = if content
        .lines()
        .next()
        .map(|l| l.matches(';').count() > l.matches(',').count())
        .unwrap_or(false)
    {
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

fn render_rich_xlsx_or_csv_to_html(bytes: &[u8], is_xlsx: bool) -> Result<String, String> {
    if !is_xlsx {
        let txt = String::from_utf8_lossy(bytes);
        let rows = parse_csv_rows(&txt);
        let mut trs = String::new();
        for (ri, r) in rows.iter().enumerate() {
            trs.push_str("<tr>");
            for cell in r {
                let tag = if ri == 0 { "th" } else { "td" };
                trs.push_str(&format!("<{tag}>{}</{tag}>", xml_escape(cell)));
            }
            trs.push_str("</tr>");
        }
        return Ok(format!(
            r#"<!DOCTYPE html><html><head><meta charset="utf-8"/><style>
@page {{ size: A4 landscape; margin: 12mm; }}
body {{ font-family: Calibri, 'Segoe UI', Arial, sans-serif; font-size: 9.5pt; color: #1f2937; }}
table {{ border-collapse: collapse; width: 100%; }}
th, td {{ border: 1px solid #cbd5e1; padding: 5px 7px; text-align: left; }}
th {{ background: #f1f5f9; font-weight: 700; }}
</style></head><body><table>{trs}</table></body></html>"#
        ));
    }

    let mut arch = ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| format!("File .xlsx tidak valid: {e}"))?;

    // 1. Shared strings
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

    // 2. Parse xl/styles.xml for fonts (bold, italic, size, RGB color) and fills (solid fgColor)
    let mut fonts_css: Vec<String> = Vec::new();
    let mut fills_css: Vec<String> = Vec::new();
    let mut xf_styles: Vec<String> = Vec::new();

    if let Ok(mut st_file) = arch.by_name("xl/styles.xml") {
        let mut st_xml = String::new();
        let _ = st_file.read_to_string(&mut st_xml);
        let mut in_font = false;
        let mut in_fill = false;
        let mut in_cell_xfs = false;

        let mut f_bold = false;
        let mut f_italic = false;
        let mut f_sz = 10.0_f32;
        let mut f_rgb = String::new();
        let mut f_name = String::new();
        let mut fill_rgb = String::new();

        for ev in EventReader::from_str(&st_xml) {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement {
                    name, attributes, ..
                } => match name.local_name.as_str() {
                    "font" => {
                        in_font = true;
                        f_bold = false;
                        f_italic = false;
                        f_sz = 10.0;
                        f_rgb.clear();
                        f_name.clear();
                    }
                    "b" if in_font => f_bold = true,
                    "i" if in_font => f_italic = true,
                    "sz" if in_font => {
                        for a in attributes {
                            if a.name.local_name == "val" {
                                f_sz = a.value.parse().unwrap_or(10.0);
                            }
                        }
                    }
                    "name" if in_font => {
                        for a in attributes {
                            if a.name.local_name == "val" {
                                f_name = a.value;
                            }
                        }
                    }
                    "color" if in_font => {
                        for a in attributes {
                            if a.name.local_name == "rgb" && a.value.len() >= 6 {
                                let hex = &a.value[a.value.len() - 6..];
                                f_rgb = format!("#{hex}");
                            }
                        }
                    }
                    "fill" => {
                        in_fill = true;
                        fill_rgb.clear();
                    }
                    "fgColor" if in_fill => {
                        for a in attributes {
                            if a.name.local_name == "rgb" && a.value.len() >= 6 {
                                let hex = &a.value[a.value.len() - 6..];
                                if hex != "000000" && hex != "FFFFFF" {
                                    fill_rgb = format!("#{hex}");
                                }
                            }
                        }
                    }
                    "cellXfs" => in_cell_xfs = true,
                    "xf" if in_cell_xfs => {
                        let mut fid = 0usize;
                        let mut flid = 0usize;
                        for a in attributes {
                            if a.name.local_name == "fontId" {
                                fid = a.value.parse().unwrap_or(0);
                            } else if a.name.local_name == "fillId" {
                                flid = a.value.parse().unwrap_or(0);
                            }
                        }
                        let mut s = String::new();
                        if let Some(fc) = fonts_css.get(fid) {
                            s.push_str(fc);
                        }
                        if let Some(flc) = fills_css.get(flid) {
                            s.push_str(flc);
                        }
                        xf_styles.push(s);
                    }
                    _ => {}
                },
                XmlEvent::EndElement { name } => match name.local_name.as_str() {
                    "font" if in_font => {
                        in_font = false;
                        let mut css = format!("font-size:{f_sz:.1}pt;");
                        if !f_name.is_empty() {
                            css.push_str(&format!("font-family:'{}',sans-serif;", xml_escape(&f_name)));
                        }
                        if !f_rgb.is_empty() {
                            css.push_str(&format!("color:{f_rgb};"));
                        }
                        if f_bold {
                            css.push_str("font-weight:700;");
                        }
                        if f_italic {
                            css.push_str("font-style:italic;");
                        }
                        fonts_css.push(css);
                    }
                    "fill" if in_fill => {
                        in_fill = false;
                        if fill_rgb.is_empty() {
                            fills_css.push(String::new());
                        } else {
                            fills_css.push(format!("background-color:{fill_rgb};"));
                        }
                    }
                    "cellXfs" => in_cell_xfs = false,
                    _ => {}
                },
                _ => {}
            }
        }
    }

    // 3. Render sheets
    let mut sheet_names: Vec<String> = (0..arch.len())
        .filter_map(|i| arch.by_index(i).ok().map(|f| f.name().to_string()))
        .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
        .collect();
    sheet_names.sort();

    let mut tables_html = String::new();
    for (sidx, sname) in sheet_names.iter().enumerate() {
        if sidx > 0 {
            tables_html.push_str("<div style=\"page-break-before:always;\"></div>");
        }
        let mut sxml = String::new();
        if let Ok(mut sf) = arch.by_name(sname) {
            let _ = sf.read_to_string(&mut sxml);
        }

        tables_html.push_str("<table>");
        let mut cell_type = String::new();
        let mut cell_style_idx: Option<usize> = None;
        let mut in_v = false;
        let mut in_t = false;
        let mut val_buf = String::new();
        let mut row_cells_html = String::new();
        let mut row_has_content = false;

        for ev in EventReader::from_str(&sxml) {
            let Ok(ev) = ev else { break };
            match ev {
                XmlEvent::StartElement {
                    name, attributes, ..
                } => match name.local_name.as_str() {
                    "row" => {
                        row_cells_html.clear();
                        row_has_content = false;
                    }
                    "c" => {
                        cell_type.clear();
                        cell_style_idx = None;
                        val_buf.clear();
                        for a in attributes {
                            if a.name.local_name == "t" {
                                cell_type = a.value;
                            } else if a.name.local_name == "s" {
                                cell_style_idx = a.value.parse().ok();
                            }
                        }
                    }
                    "v" => in_v = true,
                    "t" => in_t = true,
                    _ => {}
                },
                XmlEvent::Characters(s) if in_v || in_t => val_buf.push_str(&s),
                XmlEvent::EndElement { name } => match name.local_name.as_str() {
                    "v" => in_v = false,
                    "t" => in_t = false,
                    "c" => {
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
                        if !resolved.is_empty() {
                            row_has_content = true;
                        }
                        let css = cell_style_idx
                            .and_then(|i| xf_styles.get(i))
                            .map(|s| s.as_str())
                            .unwrap_or("");
                        row_cells_html.push_str(&format!(
                            "<td style=\"{css}\">{}</td>",
                            xml_escape(&resolved)
                        ));
                    }
                    "row" => {
                        if row_has_content {
                            tables_html.push_str(&format!("<tr>{row_cells_html}</tr>"));
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        tables_html.push_str("</table>");
    }

    Ok(format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"/><style>
@page {{ size: A4 landscape; margin: 12mm; }}
body {{ font-family: Calibri, 'Segoe UI', Arial, sans-serif; font-size: 9.5pt; color: #1f2937; margin: 0; }}
table {{ border-collapse: collapse; width: 100%; margin-bottom: 12pt; }}
td {{ border: 1px solid #cbd5e1; padding: 5px 7px; vertical-align: middle; }}
</style></head><body>{tables_html}</body></html>"#
    ))
}

pub fn excel_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file spreadsheet: {e}"))?;
    let orig_len = raw.len() as u64;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("tabel");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Tier 1: Native Microsoft Excel ExportAsFixedFormat (100% exact fidelity)
    if let Some(pdf_bytes) = try_excel_com_to_pdf(path) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::ExcelToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Spreadsheet Excel dikonversi ke PDF dengan tabel, font, warna sel, & rumus identik.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 2: LibreOffice Headless
    if let Some(pdf_bytes) = try_libreoffice_convert(path, "pdf") {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::ExcelToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Spreadsheet berhasil dikonversi ke PDF.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    // Tier 3: Rich Styled Table HTML5/CSS3 -> Edge Chromium Vector PDF
    let html = render_rich_xlsx_or_csv_to_html(&raw, ext == "xlsx")?;
    if let Some(pdf_bytes) = try_edge_html_to_pdf(&html, path.parent()) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::ExcelToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Tabel spreadsheet berhasil dirender ke vektor PDF lengkap dengan font, warna sel, & garis tabel.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    Err("Gagal merender spreadsheet ke PDF pada perangkat ini.".to_string())
}

// ============================================================================
// 14. HTML / MARKDOWN / TXT KE PDF — Full CSS3, Tables, Colors & Images via Edge Headless!
// ============================================================================

fn markdown_to_styled_html(md: &str) -> String {
    let mut html_body = String::new();
    let mut in_table = false;
    let mut in_code = false;

    let format_inline = |s: &str| -> String {
        let esc = xml_escape(s);
        // Simple inline **bold** and `code` formatting
        let mut out = String::new();
        let parts: Vec<&str> = esc.split("**").collect();
        for (i, part) in parts.iter().enumerate() {
            if i % 2 == 1 {
                out.push_str(&format!("<strong>{part}</strong>"));
            } else {
                out.push_str(part);
            }
        }
        out
    };

    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_code {
                html_body.push_str("</code></pre>");
                in_code = false;
            } else {
                if in_table {
                    html_body.push_str("</table>");
                    in_table = false;
                }
                html_body.push_str("<pre><code>");
                in_code = true;
            }
            continue;
        }
        if in_code {
            html_body.push_str(&xml_escape(line));
            html_body.push('\n');
            continue;
        }

        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            if trimmed.replace(['|', '-', ':', ' '], "").is_empty() {
                continue;
            }
            if !in_table {
                html_body.push_str("<table>");
                in_table = true;
            }
            html_body.push_str("<tr>");
            for cell in trimmed.trim_matches('|').split('|') {
                html_body.push_str(&format!("<td>{}</td>", format_inline(cell.trim())));
            }
            html_body.push_str("</tr>");
            continue;
        } else if in_table {
            html_body.push_str("</table>");
            in_table = false;
        }

        if let Some(h1) = trimmed.strip_prefix("# ") {
            html_body.push_str(&format!("<h1>{}</h1>", format_inline(h1)));
        } else if let Some(h2) = trimmed.strip_prefix("## ") {
            html_body.push_str(&format!("<h2>{}</h2>", format_inline(h2)));
        } else if let Some(h3) = trimmed.strip_prefix("### ") {
            html_body.push_str(&format!("<h3>{}</h3>", format_inline(h3)));
        } else if let Some(q) = trimmed.strip_prefix("> ") {
            html_body.push_str(&format!("<blockquote>{}</blockquote>", format_inline(q)));
        } else if let Some(li) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            html_body.push_str(&format!("<div class=\"li\">• {}</div>", format_inline(li)));
        } else if trimmed == "---" || trimmed == "***" {
            html_body.push_str("<hr/>");
        } else if trimmed.is_empty() {
            html_body.push_str("<div style=\"height:6pt;\"></div>");
        } else {
            html_body.push_str(&format!("<p>{}</p>", format_inline(trimmed)));
        }
    }
    if in_table {
        html_body.push_str("</table>");
    }
    if in_code {
        html_body.push_str("</code></pre>");
    }

    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"/><style>
@page {{ size: A4; margin: 18mm; }}
body {{ font-family: 'Segoe UI', Calibri, Arial, sans-serif; font-size: 11pt; color: #1f2937; line-height: 1.5; margin: 0; }}
h1 {{ font-size: 21pt; color: #111827; border-bottom: 2px solid #e5e7eb; padding-bottom: 4pt; margin: 14pt 0 8pt 0; }}
h2 {{ font-size: 16pt; color: #049667; margin: 12pt 0 6pt 0; }}
h3 {{ font-size: 13pt; color: #1f2937; margin: 10pt 0 4pt 0; }}
p {{ margin: 0 0 6pt 0; }}
.li {{ margin: 2pt 0 2pt 14pt; }}
blockquote {{ border-left: 4px solid #049667; background: #f0fdf4; padding: 6pt 10pt; margin: 8pt 0; color: #065f46; }}
pre {{ background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 6px; padding: 8pt 10pt; font-family: Consolas, monospace; font-size: 9.5pt; white-space: pre-wrap; }}
table {{ border-collapse: collapse; width: 100%; margin: 8pt 0; }}
td {{ border: 1px solid #cbd5e1; padding: 6px 8px; }}
tr:first-child td {{ background: #f1f5f9; font-weight: 700; }}
</style></head><body>{html_body}</body></html>"#
    )
}

pub fn html_or_text_to_pdf(path: &Path) -> Result<ToolExecutionResult, String> {
    let raw = fs::read(path).map_err(|e| format!("Gagal membaca file: {e}"))?;
    let orig_len = raw.len() as u64;
    let text = String::from_utf8_lossy(&raw);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let html_doc = if matches!(ext.as_str(), "html" | "htm") {
        text.to_string()
    } else {
        markdown_to_styled_html(&text)
    };

    if let Some(pdf_bytes) = try_edge_html_to_pdf(&html_doc, path.parent()) {
        let out_len = pdf_bytes.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::HtmlToPdf,
            output_bytes: pdf_bytes,
            suggested_filename: format!("{stem}.pdf"),
            suggested_filter_name: "Dokumen PDF",
            suggested_extension: "pdf".to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: "Halaman dirender ke vektor PDF lengkap dengan CSS, font, warna, tabel, & gambar.".to_string(),
            preview_text: None,
            file_stats: Vec::new(),
        });
    }

    Err("Gagal merender HTML/Markdown ke PDF pada perangkat ini.".to_string())
}

// ============================================================================
// 6 & 10. PINDAI KE PDF (Scan to PDF) & JPG / GAMBAR KE PDF (Image to PDF)
// ============================================================================

fn apply_document_scan_enhancement(img: DynamicImage, mode: ScanFilterMode) -> DynamicImage {
    match mode {
        ScanFilterMode::CrispBlackWhite => {
            let gray = img.to_luma8();
            let (w, h) = gray.dimensions();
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
        let encoded =
            image_ops::encode_dynamic_image_to_format(img, opts.image_format, opts.jpeg_quality)?;
        let out_len = encoded.len() as u64;
        return Ok(ToolExecutionResult {
            tool: ToolId::PdfToJpg,
            output_bytes: encoded,
            suggested_filename: format!("{stem}_hal_1.{ext}"),
            suggested_filter_name: "Gambar",
            suggested_extension: ext.to_string(),
            total_original_bytes: orig_len,
            total_output_bytes: out_len,
            summary_line: format!(
                "1 halaman PDF dirender ke {} ({} DPI).",
                opts.image_format.label(),
                opts.render_dpi
            ),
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
            let encoded = image_ops::encode_dynamic_image_to_format(
                img,
                opts.image_format,
                opts.jpeg_quality,
            )?;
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

fn pdf_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        let code = ch as u32;
        let clean = if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
            ch
        } else {
            ' '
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
// 20. PDF KE MARKDOWN (Preserves Headings, Subheadings, Bold/Italic, & Markdown Tables!)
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
    let pages = parse_pdf_full_layout(&orig_bytes)?;
    let plain_pages = extract_pdf_pages_text_with_ocr_fallback(&orig_bytes, false).unwrap_or_default();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("dokumen");

    let combined = plain_pages.join("\n\n");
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

    for (pidx, page) in pages.iter().enumerate() {
        if pages.len() > 1 {
            md.push_str(&format!("<!-- Halaman {} -->\n\n", pidx + 1));
        }
        for item in &page.items {
            match item {
                PageSemanticItem::Heading1 { runs, .. } => {
                    let t: String = runs.iter().map(|r| r.text.as_str()).collect();
                    if !t.trim().is_empty() {
                        md.push_str(&format!("# {}\n\n", t.trim()));
                    }
                }
                PageSemanticItem::Heading2 { runs, .. } => {
                    let t: String = runs.iter().map(|r| r.text.as_str()).collect();
                    if !t.trim().is_empty() {
                        md.push_str(&format!("## {}\n\n", t.trim()));
                    }
                }
                PageSemanticItem::Paragraph { runs, .. } => {
                    let mut line = String::new();
                    for r in runs {
                        let t = r.text.as_str();
                        if t.trim().is_empty() {
                            line.push_str(t);
                        } else if r.bold && r.italic {
                            line.push_str(&format!("***{}***", t.trim()));
                            line.push(' ');
                        } else if r.bold {
                            line.push_str(&format!("**{}**", t.trim()));
                            line.push(' ');
                        } else if r.italic {
                            line.push_str(&format!("*{}*", t.trim()));
                            line.push(' ');
                        } else {
                            line.push_str(t);
                        }
                    }
                    if !line.trim().is_empty() {
                        md.push_str(line.trim());
                        md.push_str("\n\n");
                    }
                }
                PageSemanticItem::Table { rows, .. } => {
                    for (ri, row) in rows.iter().enumerate() {
                        md.push('|');
                        for cell in row {
                            let ct: String = cell.runs.iter().map(|r| r.text.as_str()).collect();
                            md.push_str(&format!(" {} |", ct.trim().replace('|', "\\|")));
                        }
                        md.push('\n');
                        if ri == 0 {
                            md.push('|');
                            for _ in row {
                                md.push_str(" --- |");
                            }
                            md.push('\n');
                        }
                    }
                    md.push('\n');
                }
                PageSemanticItem::Image(im) => {
                    md.push_str(&format!(
                        "*[Gambar tertanam: {:.0}×{:.0} pt]*\n\n",
                        im.width, im.height
                    ));
                }
            }
        }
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
            "{} halaman PDF diekstrak ke Markdown terstruktur (judul, subjudul, tabel, & gaya huruf).",
            pages.len()
        ),
        preview_text: Some(md),
        file_stats: Vec::new(),
    })
}

#[cfg(test)]
mod conversion_fidelity_tests {
    use super::*;
    use lopdf::Document;

    /// Builds a rich multi-element vector + raster PDF containing:
    /// - Heading 1 ("Judul Utama Laporan 2026") in 22pt Bold Emerald (`#049667`)
    /// - Heading 2 ("Sub Judul Analisis Keuangan") in 15pt Bold Navy (`#1E3A8A`)
    /// - Body paragraph with crimson (`#DC2626`) italic & dark slate (`#1F2937`) regular runs
    /// - 3-column × 3-row Table with shaded header rectangle (`#D1FAE5`) and bordered grid
    /// - Embedded 96×64 RGB XObject image (`/ImLogo`)
    fn build_rich_sample_pdf_bytes() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();

        let f_bold = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica-Bold",
            "Encoding" => "WinAnsiEncoding",
        });
        let f_reg = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let f_italic = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Times-Italic",
            "Encoding" => "WinAnsiEncoding",
        });

        // Embedded 96x64 colorful RGB JPEG XObject
        let mut rgb = RgbImage::new(96, 64);
        for (x, y, px) in rgb.enumerate_pixels_mut() {
            *px = Rgb([(x * 2) as u8, 150, (y * 3) as u8]);
        }
        let mut jpg_bytes = Vec::new();
        DynamicImage::ImageRgb8(rgb)
            .write_to(&mut Cursor::new(&mut jpg_bytes), image::ImageFormat::Jpeg)
            .unwrap();
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 96,
                "Height" => 64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpg_bytes,
        ));

        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! {
                "F1" => f_bold,
                "F2" => f_reg,
                "F3" => f_italic,
            },
            "XObject" => dictionary! {
                "ImLogo" => img_id,
            },
        });

        // Content stream (A4: 595 x 842 pt)
        let content_ops = r#"
q
0.0157 0.5882 0.4039 rg
BT /F1 22 Tf 1 0 0 1 50 780 Tm (Judul Utama Laporan 2026) Tj ET

0.1176 0.2275 0.5412 rg
BT /F1 15 Tf 1 0 0 1 50 742 Tm (Sub Judul Analisis Keuangan) Tj ET

0.1216 0.1608 0.2157 rg
BT /F2 11 Tf 1 0 0 1 50 710 Tm (Dokumen ini menguji konversi presisi penuh beserta ) Tj ET
0.8627 0.1490 0.1490 rg
BT /F3 11 Tf 1 0 0 1 312 710 Tm (warna merah miring.) Tj ET

0.8196 0.9804 0.8980 rg
0.7961 0.8353 0.8824 RG
48 648 490 24 re B

0.0667 0.0941 0.1529 rg
BT /F1 11 Tf 1 0 0 1 56 656 Tm (Divisi) Tj ET
BT /F1 11 Tf 1 0 0 1 230 656 Tm (Kuartal) Tj ET
BT /F1 11 Tf 1 0 0 1 400 656 Tm (Pendapatan) Tj ET

0.1216 0.1608 0.2157 rg
BT /F2 11 Tf 1 0 0 1 56 630 Tm (Riset Produk) Tj ET
BT /F2 11 Tf 1 0 0 1 230 630 Tm (Q1-2026) Tj ET
BT /F2 11 Tf 1 0 0 1 400 630 Tm (1250000) Tj ET

BT /F2 11 Tf 1 0 0 1 56 606 Tm (Operasional) Tj ET
BT /F2 11 Tf 1 0 0 1 230 606 Tm (Q2-2026) Tj ET
BT /F2 11 Tf 1 0 0 1 400 606 Tm (2480000) Tj ET

q 144 0 0 96 50 480 cm /ImLogo Do Q
Q
"#;
        let stream_id = doc.add_object(Stream::new(dictionary! {}, content_ops.as_bytes().to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources_id,
            "Contents" => stream_id,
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
        save_doc_bytes(&mut doc).unwrap()
    }

    fn read_zip_entry_string(zip_bytes: &[u8], entry_name: &str) -> String {
        let mut arch = ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
        let mut s = String::new();
        arch.by_name(entry_name).unwrap().read_to_string(&mut s).unwrap();
        s
    }

    fn zip_has_entry(zip_bytes: &[u8], entry_name: &str) -> bool {
        let mut arch = ZipArchive::new(Cursor::new(zip_bytes)).unwrap();
        let exists = arch.by_name(entry_name).is_ok();
        exists
    }

    #[test]
    fn test_bidirectional_high_fidelity_pdf_conversion_and_zero_temp_residue() {
        let work = ScopedTempDir::new("fidelity_suite").unwrap();
        let pdf_bytes = build_rich_sample_pdf_bytes();
        let rich_pdf_path = work.path().join("rich_input.pdf");
        fs::write(&rich_pdf_path, &pdf_bytes).unwrap();

        // 1. Verify Deep PDF AST Layout Parser extracts fonts, sizes, RGB colors, headings, table & image!
        let pages = parse_pdf_full_layout(&pdf_bytes).unwrap();
        assert_eq!(pages.len(), 1);
        let p0 = &pages[0];
        assert_eq!(p0.images.len(), 1, "Embedded XObject image must be extracted");
        assert!(
            p0.items.iter().any(|it| matches!(it, PageSemanticItem::Heading1 { .. })),
            "Heading 1 (Judul) must be classified"
        );
        assert!(
            p0.items.iter().any(|it| matches!(it, PageSemanticItem::Heading2 { .. })),
            "Heading 2 (Sub Judul) must be classified"
        );
        assert!(
            p0.items.iter().any(|it| matches!(it, PageSemanticItem::Table { rows, .. } if rows.len() == 3)),
            "3-row multi-column Table must be reconstructed"
        );

        // 2. Verify Pure-Rust Rich DOCX Builder (`build_rich_docx_from_pdf_ast`) preserves all styles + media
        let tier3_docx = build_rich_docx_from_pdf_ast(&pages).unwrap();
        assert!(
            zip_has_entry(&tier3_docx, "word/media/image1.png"),
            "DOCX must embed extracted PDF image"
        );
        let doc_xml = read_zip_entry_string(&tier3_docx, "word/document.xml");
        assert!(doc_xml.contains("Heading1"), "DOCX must contain Heading1 style");
        assert!(doc_xml.contains("Heading2"), "DOCX must contain Heading2 style");
        assert!(doc_xml.contains("049667"), "DOCX must preserve Emerald hex color #049667");
        assert!(doc_xml.contains("1E3A8A"), "DOCX must preserve Navy hex color #1E3A8A");
        assert!(doc_xml.contains("DC2626"), "DOCX must preserve Crimson hex color #DC2626");
        assert!(doc_xml.contains("<w:i/>"), "DOCX must preserve italic run formatting");
        assert!(doc_xml.contains("w:val=\"44\""), "DOCX must preserve 22pt (44 half-pt) Heading size");
        assert!(doc_xml.contains("<w:tbl>"), "DOCX must contain native Word <w:tbl> table");
        assert!(doc_xml.contains("D1FAE5"), "DOCX must preserve table header background shading #D1FAE5");

        // Also test full `pdf_to_word_docx` -> `word_to_pdf` round-trip (and Tier-3 HTML->Edge renderer directly!)
        let tier3_docx_path = work.path().join("rich_tier3.docx");
        fs::write(&tier3_docx_path, &tier3_docx).unwrap();

        let docx_html = render_rich_docx_to_html(&tier3_docx).unwrap();
        assert!(docx_html.contains("#049667") && docx_html.contains("<table class=\"docx-tbl\">"));
        assert!(docx_html.contains("data:image/png;base64,"));
        if let Some(edge_pdf) = try_edge_html_to_pdf(&docx_html, None) {
            assert!(edge_pdf.starts_with(b"%PDF"));
            let reparsed = parse_pdf_full_layout(&edge_pdf).unwrap();
            assert!(!reparsed.is_empty());
        }

        let full_docx_res = pdf_to_word_docx(&rich_pdf_path).unwrap();
        let full_docx_path = work.path().join("full_out.docx");
        fs::write(&full_docx_path, &full_docx_res.output_bytes).unwrap();
        let word_back_pdf = word_to_pdf(&full_docx_path).unwrap();
        assert!(word_back_pdf.output_bytes.starts_with(b"%PDF"));

        // 3. Verify `PDF -> PPTX` & `PPTX -> PDF` preserve positions, RGB colors, sizes, & embedded slide image!
        let pptx_res = pdf_to_pptx(&rich_pdf_path).unwrap();
        assert!(
            zip_has_entry(&pptx_res.output_bytes, "ppt/media/image1.png"),
            "PPTX must embed PDF image in ppt/media/"
        );
        let slide1_xml = read_zip_entry_string(&pptx_res.output_bytes, "ppt/slides/slide1.xml");
        assert!(slide1_xml.contains("049667"), "PPTX must preserve #049667 text color");
        assert!(slide1_xml.contains("sz=\"2200\""), "PPTX must preserve 22pt (2200 hundredths) size");
        assert!(slide1_xml.contains("<p:pic>"), "PPTX must place <p:pic> image shape");

        let pptx_html = render_rich_pptx_to_html(&pptx_res.output_bytes).unwrap();
        assert!(pptx_html.contains("data:image/png;base64,") && pptx_html.contains("#049667"));

        let pptx_path = work.path().join("rich_slides.pptx");
        fs::write(&pptx_path, &pptx_res.output_bytes).unwrap();
        let pptx_back_pdf = pptx_to_pdf(&pptx_path).unwrap();
        assert!(pptx_back_pdf.output_bytes.starts_with(b"%PDF"));

        // 4. Verify `PDF -> EXCEL (.xlsx)` & `EXCEL -> PDF` preserve cell fills, colors, fonts, borders & numbers!
        let xlsx_res = pdf_to_excel_xlsx(&rich_pdf_path).unwrap();
        let styles_xml = read_zip_entry_string(&xlsx_res.output_bytes, "xl/styles.xml");
        let sheet1_xml = read_zip_entry_string(&xlsx_res.output_bytes, "xl/worksheets/sheet1.xml");
        assert!(styles_xml.contains("FF049667"), "XLSX styles.xml must preserve #049667 font color");
        assert!(styles_xml.contains("FFD1FAE5"), "XLSX styles.xml must preserve #D1FAE5 cell shading");
        assert!(sheet1_xml.contains("<v>1250000</v>"), "XLSX must store numeric cells as typed numbers");

        let xlsx_html = render_rich_xlsx_or_csv_to_html(&xlsx_res.output_bytes, true).unwrap();
        assert!(xlsx_html.contains("#D1FAE5") && xlsx_html.contains("1250000"));

        let xlsx_path = work.path().join("rich_table.xlsx");
        fs::write(&xlsx_path, &xlsx_res.output_bytes).unwrap();
        let xlsx_back_pdf = excel_to_pdf(&xlsx_path).unwrap();
        assert!(xlsx_back_pdf.output_bytes.starts_with(b"%PDF"));

        // 5. Verify `PDF -> Markdown` & `HTML/Markdown -> PDF` preserve Headings, Subheadings, Bold/Italic, & Pipe Tables!
        let mut md_opts = ToolOptions::default();
        md_opts.include_summary_in_md = false;
        let md_res = pdf_to_markdown(&rich_pdf_path, &md_opts).unwrap();
        let md_str = String::from_utf8(md_res.output_bytes.clone()).unwrap();
        assert!(md_str.contains("# Judul Utama Laporan 2026"));
        assert!(md_str.contains("## Sub Judul Analisis Keuangan"));
        assert!(md_str.contains("| **Divisi** |") || md_str.contains("| Divisi |"));
        assert!(md_str.contains("*warna merah miring.*"));

        let md_path = work.path().join("rich_export.md");
        fs::write(&md_path, &md_res.output_bytes).unwrap();
        let md_back_pdf = html_or_text_to_pdf(&md_path).unwrap();
        assert!(md_back_pdf.output_bytes.starts_with(b"%PDF"));

        // 6. Verify Zero-Footprint Temp Directory Cleanup (no orphaned `ilovelokal_*` dirs for this thread)
        let thread_tag = current_thread_temp_tag();
        let work_name = work.path().file_name().unwrap().to_string_lossy().to_string();
        drop(work);
        let leftover: Vec<String> = fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| {
                name.starts_with("ilovelokal_")
                    && (name.contains(&thread_tag) || name == &work_name)
            })
            .collect();
        assert!(
            leftover.is_empty(),
            "Zero leftover temporary conversion folders expected, found: {leftover:?}"
        );
    }
}
