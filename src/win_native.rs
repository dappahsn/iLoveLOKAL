//! Native 100% offline Windows 10/11 PDF page rasterizer (`Windows.Data.Pdf`)
//! and optical character recognition engine (`Windows.Media.Ocr`).
//! Operates entirely in memory (`InMemoryRandomAccessStream`) with zero temp files on disk.

#[cfg(not(windows))]
use image::DynamicImage;

#[cfg(windows)]
mod imp {
    use image::DynamicImage;
    use windows::{
        core::HSTRING,
        Data::Pdf::{PdfDocument, PdfPageRenderOptions},
        Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat, SoftwareBitmap},
        Media::Ocr::OcrEngine,
        Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
        Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED},
    };

    fn init_com_thread() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
    }

    fn bytes_to_stream(data: &[u8]) -> Result<InMemoryRandomAccessStream, String> {
        let stream = InMemoryRandomAccessStream::new()
            .map_err(|e| format!("Gagal membuat stream memori: {e}"))?;
        let writer = DataWriter::CreateDataWriter(&stream)
            .map_err(|e| format!("Gagal menyiapkan DataWriter: {e}"))?;
        writer
            .WriteBytes(data)
            .map_err(|e| format!("Gagal menulis byte ke stream: {e}"))?;
        writer
            .StoreAsync()
            .map_err(|e| format!("Gagal StoreAsync: {e}"))?
            .get()
            .map_err(|e| format!("Gagal menyelesaikan StoreAsync: {e}"))?;
        writer
            .FlushAsync()
            .map_err(|e| format!("Gagal FlushAsync: {e}"))?
            .get()
            .map_err(|e| format!("Gagal menyelesaikan FlushAsync: {e}"))?;
        let _ = writer.DetachStream();
        stream
            .Seek(0)
            .map_err(|e| format!("Gagal Seek(0) stream: {e}"))?;
        Ok(stream)
    }

    fn stream_to_bytes(stream: &InMemoryRandomAccessStream) -> Result<Vec<u8>, String> {
        let size = stream
            .Size()
            .map_err(|e| format!("Gagal membaca ukuran stream: {e}"))? as usize;
        if size == 0 {
            return Err("Hasil render halaman PDF kosong.".to_string());
        }
        let input = stream
            .GetInputStreamAt(0)
            .map_err(|e| format!("Gagal membuka InputStream: {e}"))?;
        let reader = DataReader::CreateDataReader(&input)
            .map_err(|e| format!("Gagal membuat DataReader: {e}"))?;
        reader
            .LoadAsync(size as u32)
            .map_err(|e| format!("Gagal LoadAsync: {e}"))?
            .get()
            .map_err(|e| format!("Gagal menunggu LoadAsync: {e}"))?;
        let mut buf = vec![0u8; size];
        reader
            .ReadBytes(&mut buf)
            .map_err(|e| format!("Gagal membaca byte hasil render: {e}"))?;
        Ok(buf)
    }

    /// Returns total page count of a PDF using Windows' built-in PDF engine.
    #[allow(dead_code)]
    pub fn pdf_page_count(pdf_bytes: &[u8], password: Option<&str>) -> Result<u32, String> {
        init_com_thread();
        let stream = bytes_to_stream(pdf_bytes)?;
        let doc = load_doc(&stream, password)?;
        doc.PageCount()
            .map_err(|e| format!("Gagal membaca jumlah halaman PDF: {e}"))
    }

    fn load_doc(
        stream: &InMemoryRandomAccessStream,
        password: Option<&str>,
    ) -> Result<PdfDocument, String> {
        match password {
            Some(pw) if !pw.is_empty() => {
                let hpw = HSTRING::from(pw);
                PdfDocument::LoadFromStreamWithPasswordAsync(stream, &hpw)
                    .map_err(|e| format!("Gagal membuka PDF berpassword: {e}"))?
                    .get()
                    .map_err(|e| format!("Kata sandi salah atau struktur PDF tidak didukung: {e}"))
            }
            _ => PdfDocument::LoadFromStreamAsync(stream)
                .map_err(|e| format!("Gagal membuka stream PDF: {e}"))?
                .get()
                .map_err(|e| format!("PDF terkunci kata sandi atau rusak: {e}")),
        }
    }

    /// Renders all (or selected 0-based) pages of a PDF to `DynamicImage` at `dpi` (e.g. 150.0 or 300.0).
    pub fn render_pdf_pages(
        pdf_bytes: &[u8],
        page_indices: Option<&[u32]>,
        dpi: f32,
        password: Option<&str>,
    ) -> Result<Vec<(u32, DynamicImage)>, String> {
        init_com_thread();
        let stream = bytes_to_stream(pdf_bytes)?;
        let doc = load_doc(&stream, password)?;
        let count = doc
            .PageCount()
            .map_err(|e| format!("Gagal membaca jumlah halaman: {e}"))?;
        if count == 0 {
            return Err("Dokumen PDF tidak memiliki halaman.".to_string());
        }

        let indices: Vec<u32> = match page_indices {
            Some(list) => list.iter().copied().filter(|&i| i < count).collect(),
            None => (0..count).collect(),
        };

        let scale = (dpi / 96.0).clamp(0.5, 4.5);
        let mut out = Vec::with_capacity(indices.len());

        for idx in indices {
            let page = doc
                .GetPage(idx)
                .map_err(|e| format!("Gagal membuka halaman {}: {e}", idx + 1))?;
            let sz = page
                .Size()
                .map_err(|e| format!("Gagal membaca dimensi halaman {}: {e}", idx + 1))?;
            let dst_w = ((sz.Width * scale).round() as u32).max(64);
            let dst_h = ((sz.Height * scale).round() as u32).max(64);

            let opts = PdfPageRenderOptions::new()
                .map_err(|e| format!("Gagal membuat PdfPageRenderOptions: {e}"))?;
            opts.SetDestinationWidth(dst_w)
                .map_err(|e| format!("Gagal mengatur lebar render: {e}"))?;
            opts.SetDestinationHeight(dst_h)
                .map_err(|e| format!("Gagal mengatur tinggi render: {e}"))?;

            let out_stream = InMemoryRandomAccessStream::new()
                .map_err(|e| format!("Gagal membuat output stream: {e}"))?;
            page.RenderWithOptionsToStreamAsync(&out_stream, &opts)
                .map_err(|e| format!("Gagal merender halaman {}: {e}", idx + 1))?
                .get()
                .map_err(|e| format!("Render halaman {} gagal: {e}", idx + 1))?;

            let png_bytes = stream_to_bytes(&out_stream)?;
            let decoded = image::load_from_memory(&png_bytes)
                .map_err(|e| format!("Gagal mendekode hasil render halaman {}: {e}", idx + 1))?;
            out.push((idx, decoded));
        }

        Ok(out)
    }

    /// Runs Windows 10/11 built-in offline OCR on an in-memory image (PNG/JPEG/BMP bytes or DynamicImage).
    pub fn ocr_image_offline(img: &DynamicImage) -> Result<String, String> {
        init_com_thread();
        let mut png_buf = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut png_buf),
            image::ImageFormat::Png,
        )
        .map_err(|e| format!("Gagal menyiapkan bitmap OCR: {e}"))?;

        let stream = bytes_to_stream(&png_buf)?;
        let decoder = BitmapDecoder::CreateAsync(&stream)
            .map_err(|e| format!("Gagal membuat BitmapDecoder: {e}"))?
            .get()
            .map_err(|e| format!("Gagal mendekode bitmap OCR: {e}"))?;

        let bitmap = decoder
            .GetSoftwareBitmapAsync()
            .map_err(|e| format!("Gagal mengambil SoftwareBitmap: {e}"))?
            .get()
            .map_err(|e| format!("Gagal konversi SoftwareBitmap: {e}"))?;

        let ocr_bitmap = if bitmap.BitmapPixelFormat().ok() != Some(BitmapPixelFormat::Bgra8) {
            SoftwareBitmap::Convert(&bitmap, BitmapPixelFormat::Bgra8)
                .map_err(|e| format!("Gagal konversi piksel Bgra8 untuk OCR: {e}"))?
        } else {
            bitmap
        };

        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| {
                let lang = windows::Globalization::Language::CreateLanguage(&HSTRING::from("en-US"))?;
                OcrEngine::TryCreateFromLanguage(&lang)
            })
            .map_err(|e| {
                format!(
                    "Mesin OCR offline Windows belum memiliki paket bahasa aktif di perangkat ini: {e}"
                )
            })?;

        let result = engine
            .RecognizeAsync(&ocr_bitmap)
            .map_err(|e| format!("Gagal menjalankan OCR offline: {e}"))?
            .get()
            .map_err(|e| format!("Proses OCR offline gagal: {e}"))?;

        let lines = result
            .Lines()
            .map_err(|e| format!("Gagal membaca baris hasil OCR: {e}"))?;
        let mut text_lines = Vec::new();
        for line in lines {
            if let Ok(t) = line.Text() {
                let s = t.to_string();
                if !s.trim().is_empty() {
                    text_lines.push(s);
                }
            }
        }

        if text_lines.is_empty() {
            Ok(result.Text().map(|s| s.to_string()).unwrap_or_default())
        } else {
            Ok(text_lines.join("\n"))
        }
    }
}

#[cfg(windows)]
pub use imp::{ocr_image_offline, render_pdf_pages};

#[cfg(not(windows))]
pub fn render_pdf_pages(
    _pdf_bytes: &[u8],
    _page_indices: Option<&[u32]>,
    _dpi: f32,
    _password: Option<&str>,
) -> Result<Vec<(u32, DynamicImage)>, String> {
    Err("Fitur rasterisasi PDF native hanya tersedia di Windows.".to_string())
}

#[cfg(not(windows))]
pub fn ocr_image_offline(_img: &DynamicImage) -> Result<String, String> {
    Err("Fitur OCR offline native hanya tersedia di Windows.".to_string())
}
