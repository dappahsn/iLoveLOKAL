use crate::compressor::{CompressionLevel, PerFileStat};
use eframe::egui::Color32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolCategory {
    OrganizePdf,
    OptimizePdf,
    ConvertToPdf,
    ConvertFromPdf,
    EditPdf,
    SecurityPdf,
    ImageSuite,
}

impl ToolCategory {
    pub const PDF_MEGA_COLUMNS: [ToolCategory; 6] = [
        ToolCategory::OrganizePdf,
        ToolCategory::OptimizePdf,
        ToolCategory::ConvertToPdf,
        ToolCategory::ConvertFromPdf,
        ToolCategory::EditPdf,
        ToolCategory::SecurityPdf,
    ];

    pub const ALL: [ToolCategory; 7] = [
        ToolCategory::OrganizePdf,
        ToolCategory::OptimizePdf,
        ToolCategory::ConvertToPdf,
        ToolCategory::ConvertFromPdf,
        ToolCategory::EditPdf,
        ToolCategory::SecurityPdf,
        ToolCategory::ImageSuite,
    ];

    pub fn header_label(self) -> &'static str {
        match self {
            Self::OrganizePdf => "ATUR PDF",
            Self::OptimizePdf => "OPTIMALKAN PDF",
            Self::ConvertToPdf => "KONVERSI KE PDF",
            Self::ConvertFromPdf => "KONVERSI DARI PDF",
            Self::EditPdf => "EDIT PDF",
            Self::SecurityPdf => "KEAMANAN PDF",
            Self::ImageSuite => "ALAT GAMBAR & ARSIP",
        }
    }

    pub fn badge_color(self) -> Color32 {
        match self {
            Self::OrganizePdf => Color32::from_rgb(0xF2, 0x63, 0x3A),
            Self::OptimizePdf => Color32::from_rgb(0x04, 0x96, 0x67),
            Self::ConvertToPdf => Color32::from_rgb(0xE5, 0x9A, 0x0C),
            Self::ConvertFromPdf => Color32::from_rgb(0x2F, 0x6F, 0xEB),
            Self::EditPdf => Color32::from_rgb(0x8E, 0x44, 0xAD),
            Self::SecurityPdf => Color32::from_rgb(0x25, 0x58, 0x8A),
            Self::ImageSuite => Color32::from_rgb(0x0D, 0x94, 0x88),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    // ATUR PDF
    MergePdf,
    SplitPdf,
    RemovePages,
    ExtractPages,
    OrganizePdf,
    ScanToPdf,

    // OPTIMALKAN PDF
    CompressPdf,
    RepairPdf,
    OcrPdf,

    // KONVERSI KE PDF
    ImageToPdf,
    WordToPdf,
    PptxToPdf,
    ExcelToPdf,
    HtmlToPdf,

    // KONVERSI DARI PDF
    PdfToJpg,
    PdfToWord,
    PdfToPptx,
    PdfToExcel,
    PdfToPdfA,
    PdfToMarkdown,

    // EDIT PDF
    RotatePdf,
    PageNumbersPdf,
    WatermarkPdf,
    CropPdf,

    // KEAMANAN PDF
    UnlockPdf,
    ProtectPdf,
    SignPdf,
    RedactPdf,
    ComparePdf,

    // ALAT GAMBAR & ARSIP
    CompressImage,
    ResizeImage,
    CropImage,
    ConvertImage,
    RotateFlipImage,
    WatermarkFilterImage,
    OcrImage,
    CompressAllFiles,
}

impl ToolId {
    pub const ALL: [ToolId; 37] = [
        // ATUR PDF
        ToolId::MergePdf,
        ToolId::SplitPdf,
        ToolId::RemovePages,
        ToolId::ExtractPages,
        ToolId::OrganizePdf,
        ToolId::ScanToPdf,
        // OPTIMALKAN PDF
        ToolId::CompressPdf,
        ToolId::RepairPdf,
        ToolId::OcrPdf,
        // KONVERSI KE PDF
        ToolId::ImageToPdf,
        ToolId::WordToPdf,
        ToolId::PptxToPdf,
        ToolId::ExcelToPdf,
        ToolId::HtmlToPdf,
        // KONVERSI DARI PDF
        ToolId::PdfToJpg,
        ToolId::PdfToWord,
        ToolId::PdfToPptx,
        ToolId::PdfToExcel,
        ToolId::PdfToPdfA,
        ToolId::PdfToMarkdown,
        // EDIT PDF
        ToolId::RotatePdf,
        ToolId::PageNumbersPdf,
        ToolId::WatermarkPdf,
        ToolId::CropPdf,
        // KEAMANAN PDF
        ToolId::UnlockPdf,
        ToolId::ProtectPdf,
        ToolId::SignPdf,
        ToolId::RedactPdf,
        ToolId::ComparePdf,
        // ALAT GAMBAR & ARSIP
        ToolId::CompressImage,
        ToolId::ResizeImage,
        ToolId::CropImage,
        ToolId::ConvertImage,
        ToolId::RotateFlipImage,
        ToolId::WatermarkFilterImage,
        ToolId::OcrImage,
        ToolId::CompressAllFiles,
    ];

    pub fn by_category(cat: ToolCategory) -> Vec<ToolId> {
        Self::ALL
            .iter()
            .copied()
            .filter(|t| t.category() == cat)
            .collect()
    }

    pub fn category(self) -> ToolCategory {
        match self {
            Self::MergePdf
            | Self::SplitPdf
            | Self::RemovePages
            | Self::ExtractPages
            | Self::OrganizePdf
            | Self::ScanToPdf => ToolCategory::OrganizePdf,

            Self::CompressPdf | Self::RepairPdf | Self::OcrPdf => ToolCategory::OptimizePdf,

            Self::ImageToPdf
            | Self::WordToPdf
            | Self::PptxToPdf
            | Self::ExcelToPdf
            | Self::HtmlToPdf => ToolCategory::ConvertToPdf,

            Self::PdfToJpg
            | Self::PdfToWord
            | Self::PdfToPptx
            | Self::PdfToExcel
            | Self::PdfToPdfA
            | Self::PdfToMarkdown => ToolCategory::ConvertFromPdf,

            Self::RotatePdf
            | Self::PageNumbersPdf
            | Self::WatermarkPdf
            | Self::CropPdf => ToolCategory::EditPdf,

            Self::UnlockPdf
            | Self::ProtectPdf
            | Self::SignPdf
            | Self::RedactPdf
            | Self::ComparePdf => ToolCategory::SecurityPdf,

            Self::CompressImage
            | Self::ResizeImage
            | Self::CropImage
            | Self::ConvertImage
            | Self::RotateFlipImage
            | Self::WatermarkFilterImage
            | Self::OcrImage
            | Self::CompressAllFiles => ToolCategory::ImageSuite,
        }
    }

    pub fn menu_title(self) -> &'static str {
        match self {
            Self::MergePdf => "Gabungkan PDF",
            Self::SplitPdf => "Pisahkan PDF",
            Self::RemovePages => "Hapus halaman",
            Self::ExtractPages => "Ekstrak halaman",
            Self::OrganizePdf => "Atur PDF",
            Self::ScanToPdf => "Pindai ke PDF",

            Self::CompressPdf => "Kompres PDF",
            Self::RepairPdf => "Perbaiki PDF",
            Self::OcrPdf => "OCR PDF",

            Self::ImageToPdf => "JPG ke PDF",
            Self::WordToPdf => "WORD ke PDF",
            Self::PptxToPdf => "POWERPOINT ke PDF",
            Self::ExcelToPdf => "EXCEL ke PDF",
            Self::HtmlToPdf => "HTML ke PDF",

            Self::PdfToJpg => "PDF ke JPG",
            Self::PdfToWord => "PDF ke WORD",
            Self::PdfToPptx => "PDF ke POWERPOINT",
            Self::PdfToExcel => "PDF ke EXCEL",
            Self::PdfToPdfA => "PDF ke PDF/A",
            Self::PdfToMarkdown => "PDF ke Markdown",

            Self::RotatePdf => "Putar PDF",
            Self::PageNumbersPdf => "Tambahkan nomor halaman",
            Self::WatermarkPdf => "Tambahkan tanda air",
            Self::CropPdf => "Potong PDF",

            Self::UnlockPdf => "Buka PDF Terkunci",
            Self::ProtectPdf => "Proteksi PDF",
            Self::SignPdf => "Tanda tangani PDF",
            Self::RedactPdf => "Samarkan PDF",
            Self::ComparePdf => "Bandingkan PDF",

            Self::CompressImage => "Kompres Gambar",
            Self::ResizeImage => "Ubah Ukuran Gambar",
            Self::CropImage => "Potong Gambar",
            Self::ConvertImage => "Konversi Gambar",
            Self::RotateFlipImage => "Putar & Balik Gambar",
            Self::WatermarkFilterImage => "Filter & Tanda Air Foto",
            Self::OcrImage => "OCR Gambar ke Teks",
            Self::CompressAllFiles => "Kompres Semua File",
        }
    }

    pub fn icon_glyph(self) -> &'static str {
        match self {
            Self::MergePdf => "⇄",
            Self::SplitPdf => "✂",
            Self::RemovePages => "✕",
            Self::ExtractPages => "↗",
            Self::OrganizePdf => "☷",
            Self::ScanToPdf => "📷",

            Self::CompressPdf => "⤡",
            Self::RepairPdf => "🛠",
            Self::OcrPdf => "🔍",

            Self::ImageToPdf => "JPG",
            Self::WordToPdf => "W",
            Self::PptxToPdf => "P",
            Self::ExcelToPdf => "X",
            Self::HtmlToPdf => "</>",

            Self::PdfToJpg => "IMG",
            Self::PdfToWord => "W",
            Self::PdfToPptx => "P",
            Self::PdfToExcel => "X",
            Self::PdfToPdfA => "/A",
            Self::PdfToMarkdown => "MD",

            Self::RotatePdf => "↻",
            Self::PageNumbersPdf => "123",
            Self::WatermarkPdf => "💧",
            Self::CropPdf => "crop",

            Self::UnlockPdf => "🔓",
            Self::ProtectPdf => "🔒",
            Self::SignPdf => "✒",
            Self::RedactPdf => "▮",
            Self::ComparePdf => "◫",

            Self::CompressImage => "⤡",
            Self::ResizeImage => "⤢",
            Self::CropImage => "⊞",
            Self::ConvertImage => "⇄",
            Self::RotateFlipImage => "↻",
            Self::WatermarkFilterImage => "✦",
            Self::OcrImage => "Aa",
            Self::CompressAllFiles => "ZIP",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::MergePdf => "Gabungkan beberapa file PDF menjadi satu dokumen utuh sesuai urutan yang Anda inginkan.",
            Self::SplitPdf => "Pisahkan rentang halaman tertentu atau pecah setiap halaman PDF menjadi file mandiri.",
            Self::RemovePages => "Hapus satu atau beberapa halaman yang tidak diperlukan dari dokumen PDF Anda.",
            Self::ExtractPages => "Ambil halaman pilihan dari dokumen PDF menjadi file PDF baru yang bersih.",
            Self::OrganizePdf => "Susun ulang urutan halaman PDF, gandakan, atau balik urutan halaman dengan mudah.",
            Self::ScanToPdf => "Ubah foto dokumen hasil kamera menjadi PDF tajam bersih selayaknya pemindai (scanner).",

            Self::CompressPdf => "Perkecil ukuran file PDF sambil menjaga ketajaman teks dan gambar secara offline.",
            Self::RepairPdf => "Pulihkan struktur objek PDF yang rusak, bersihkan stream yatim, dan bangun ulang xref.",
            Self::OcrPdf => "Kenali teks dari PDF hasil scan secara offline agar dapat dicari dan disalin.",

            Self::ImageToPdf => "Ubah JPG, PNG, WebP, dan BMP menjadi dokumen PDF rapi dengan pengaturan kertas & margin.",
            Self::WordToPdf => "Konversi dokumen Word (.docx) menjadi file PDF siap cetak 100% secara lokal.",
            Self::PptxToPdf => "Ubah slide presentasi PowerPoint (.pptx) menjadi dokumen PDF lanskap.",
            Self::ExcelToPdf => "Konversi tabel spreadsheet Excel (.xlsx) dan CSV menjadi tabel PDF bergaris rapi.",
            Self::HtmlToPdf => "Ubah halaman HTML, Markdown (.md), atau teks (.txt) menjadi dokumen PDF A4.",

            Self::PdfToJpg => "Render setiap halaman PDF menjadi gambar JPG, PNG, atau WebP beresolusi tinggi.",
            Self::PdfToWord => "Konversi dokumen PDF menjadi file Word (.docx) yang mudah diedit.",
            Self::PdfToPptx => "Ubah halaman PDF menjadi slide presentasi PowerPoint (.pptx) siap tayang.",
            Self::PdfToExcel => "Ekstrak baris dan data tabel dari PDF menjadi buku kerja Excel (.xlsx).",
            Self::PdfToPdfA => "Ubah PDF menjadi format standar arsip jangka panjang ISO PDF/A-1b.",
            Self::PdfToMarkdown => "Ekstrak isi PDF menjadi format Markdown (.md) bersih beserta ringkasan poin utama.",

            Self::RotatePdf => "Putar orientasi halaman PDF 90° atau 180° sekaligus untuk semua atau halaman tertentu.",
            Self::PageNumbersPdf => "Sisipkan penomoran halaman otomatis pada posisi dan format yang Anda pilih.",
            Self::WatermarkPdf => "Tambahkan teks tanda air (watermark) diagonal atau horizontal ke seluruh halaman PDF.",
            Self::CropPdf => "Pangkas margin tepi atas, bawah, kiri, dan kanan pada halaman dokumen PDF.",

            Self::UnlockPdf => "Hapus kata sandi pembuka dari file PDF terkunci agar dokumen bebas diakses.",
            Self::ProtectPdf => "Enkripsi file PDF dengan kata sandi 128-bit untuk mencegah akses tanpa izin.",
            Self::SignPdf => "Gambar tanda tangan langsung di layar atau unggah PNG tanda tangan ke halaman PDF.",
            Self::RedactPdf => "Tutup dan hancurkan teks/area rahasia pada halaman PDF secara permanen.",
            Self::ComparePdf => "Bandingkan isi teks dan perbedaan visual halaman di antara dua file PDF.",

            Self::CompressImage => "Perkecil ukuran JPG, PNG, dan WebP dengan efisiensi tinggi tanpa keluar jaringan.",
            Self::ResizeImage => "Ubah dimensi piksel atau persentase ukuran banyak gambar sekaligus.",
            Self::CropImage => "Pangkas gambar sesuai rasio aspek (1:1, 16:9, 4:3, 3:2) atau margin tepi.",
            Self::ConvertImage => "Konversi format gambar massal ke JPG, PNG, WebP, BMP, atau ikon Windows (.ico).",
            Self::RotateFlipImage => "Putar orientasi gambar atau cerminkan secara horizontal dan vertikal.",
            Self::WatermarkFilterImage => "Beri watermark teks, terapkan filter foto (Hitam-Putih, Sepia, Tajam), & hapus EXIF.",
            Self::OcrImage => "Ekstrak teks dari foto atau tangkapan layar secara offline menjadi teks (.txt).",
            Self::CompressAllFiles => "Kompres dokumen, gambar, atau file jenis apa pun ke arsip Zstandard/Deflate.",
        }
    }

    pub fn action_button_label(self) -> &'static str {
        match self {
            Self::MergePdf => "Gabungkan PDF ➔",
            Self::SplitPdf => "Pisahkan PDF ➔",
            Self::RemovePages => "Hapus halaman ➔",
            Self::ExtractPages => "Ekstrak halaman ➔",
            Self::OrganizePdf => "Simpan urutan PDF ➔",
            Self::ScanToPdf => "Buat PDF pindaian ➔",
            Self::CompressPdf => "Kompres PDF ➔",
            Self::RepairPdf => "Perbaiki PDF ➔",
            Self::OcrPdf => "Jalankan OCR PDF ➔",
            Self::ImageToPdf
            | Self::WordToPdf
            | Self::PptxToPdf
            | Self::ExcelToPdf
            | Self::HtmlToPdf => "Konversi ke PDF ➔",
            Self::PdfToJpg => "Konversi PDF ke Gambar ➔",
            Self::PdfToWord => "Konversi ke WORD ➔",
            Self::PdfToPptx => "Konversi ke POWERPOINT ➔",
            Self::PdfToExcel => "Konversi ke EXCEL ➔",
            Self::PdfToPdfA => "Konversi ke PDF/A ➔",
            Self::PdfToMarkdown => "Konversi ke Markdown ➔",
            Self::RotatePdf => "Putar PDF ➔",
            Self::PageNumbersPdf => "Tambah nomor halaman ➔",
            Self::WatermarkPdf => "Pasang tanda air ➔",
            Self::CropPdf => "Potong PDF ➔",
            Self::UnlockPdf => "Buka kunci PDF ➔",
            Self::ProtectPdf => "Proteksi PDF ➔",
            Self::SignPdf => "Tanda tangani PDF ➔",
            Self::RedactPdf => "Samarkan PDF ➔",
            Self::ComparePdf => "Bandingkan 2 PDF ➔",
            Self::CompressImage => "Kompres gambar ➔",
            Self::ResizeImage => "Ubah ukuran gambar ➔",
            Self::CropImage => "Potong gambar ➔",
            Self::ConvertImage => "Konversi gambar ➔",
            Self::RotateFlipImage => "Putar / balik gambar ➔",
            Self::WatermarkFilterImage => "Terapkan ke gambar ➔",
            Self::OcrImage => "Ekstrak teks gambar ➔",
            Self::CompressAllFiles => "Kompres file ➔",
        }
    }

    pub fn result_headline(self) -> &'static str {
        match self {
            Self::CompressPdf | Self::CompressImage | Self::CompressAllFiles => {
                "File sudah dikompres!"
            }
            Self::MergePdf => "PDF berhasil digabungkan!",
            Self::SplitPdf => "PDF berhasil dipisahkan!",
            Self::ComparePdf => "Perbandingan PDF selesai!",
            _ => "Pemrosesan selesai!",
        }
    }

    pub fn is_compression_tool(self) -> bool {
        matches!(
            self,
            Self::CompressPdf | Self::CompressImage | Self::CompressAllFiles
        )
    }

    pub fn supports_file_reorder(self) -> bool {
        matches!(
            self,
            Self::MergePdf | Self::ImageToPdf | Self::ScanToPdf | Self::ComparePdf
        )
    }

    pub fn configure_file_dialog(self, dialog: rfd::FileDialog) -> rfd::FileDialog {
        match self {
            Self::MergePdf
            | Self::SplitPdf
            | Self::RemovePages
            | Self::ExtractPages
            | Self::OrganizePdf
            | Self::CompressPdf
            | Self::RepairPdf
            | Self::OcrPdf
            | Self::PdfToJpg
            | Self::PdfToWord
            | Self::PdfToPptx
            | Self::PdfToExcel
            | Self::PdfToPdfA
            | Self::PdfToMarkdown
            | Self::RotatePdf
            | Self::PageNumbersPdf
            | Self::WatermarkPdf
            | Self::CropPdf
            | Self::UnlockPdf
            | Self::ProtectPdf
            | Self::SignPdf
            | Self::RedactPdf
            | Self::ComparePdf => dialog.add_filter("Dokumen PDF (*.pdf)", &["pdf"]),

            Self::ImageToPdf
            | Self::ScanToPdf
            | Self::CompressImage
            | Self::ResizeImage
            | Self::CropImage
            | Self::ConvertImage
            | Self::RotateFlipImage
            | Self::WatermarkFilterImage
            | Self::OcrImage => dialog.add_filter(
                "Gambar (*.jpg, *.jpeg, *.png, *.webp, *.bmp)",
                &["jpg", "jpeg", "png", "webp", "bmp"],
            ),

            Self::WordToPdf => {
                dialog.add_filter("Dokumen Word (*.docx, *.doc, *.rtf)", &["docx", "doc", "rtf"])
            }
            Self::PptxToPdf => {
                dialog.add_filter("Presentasi PowerPoint (*.pptx)", &["pptx"])
            }
            Self::ExcelToPdf => {
                dialog.add_filter("Spreadsheet Excel & CSV (*.xlsx, *.csv)", &["xlsx", "csv"])
            }
            Self::HtmlToPdf => dialog.add_filter(
                "HTML, Markdown & Teks (*.html, *.htm, *.md, *.txt)",
                &["html", "htm", "md", "txt"],
            ),
            Self::CompressAllFiles => dialog
                .add_filter("Semua File (*.*)", &["*"])
                .add_filter("Dokumen PDF", &["pdf"])
                .add_filter("Gambar", &["jpg", "jpeg", "png", "webp", "bmp"]),
        }
    }

    pub fn accepts_extension(self, ext: &str) -> bool {
        match self {
            Self::CompressAllFiles => true,
            Self::ImageToPdf
            | Self::ScanToPdf
            | Self::CompressImage
            | Self::ResizeImage
            | Self::CropImage
            | Self::ConvertImage
            | Self::RotateFlipImage
            | Self::WatermarkFilterImage
            | Self::OcrImage => matches!(ext, "jpg" | "jpeg" | "png" | "webp" | "bmp"),
            Self::WordToPdf => matches!(ext, "docx" | "doc" | "rtf"),
            Self::PptxToPdf => matches!(ext, "pptx"),
            Self::ExcelToPdf => matches!(ext, "xlsx" | "csv" | "tsv"),
            Self::HtmlToPdf => matches!(ext, "html" | "htm" | "md" | "txt"),
            _ => ext == "pdf",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    AllSinglePages,
    ByRanges,
    FixedStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOrientation {
    Auto,
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfPaperSize {
    A4,
    Letter,
    FitImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanFilterMode {
    CrispBlackWhite,
    CleanGrayscale,
    EnhancedColor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOutputFormat {
    Jpg,
    Png,
    Webp,
    Bmp,
    Ico,
}

impl ImageOutputFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Jpg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Jpg => "JPG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Bmp => "BMP",
            Self::Ico => "ICO (Ikon Windows)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationChoice {
    Cw90,
    Cw180,
    Ccw90,
    FlipHorizontal,
    FlipVertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampPosition {
    BottomCenter,
    BottomRight,
    BottomLeft,
    TopRight,
    TopCenter,
    Center,
}

impl StampPosition {
    pub const ALL: [StampPosition; 6] = [
        Self::BottomCenter,
        Self::BottomRight,
        Self::BottomLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::Center,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::BottomCenter => "Bawah Tengah",
            Self::BottomRight => "Bawah Kanan",
            Self::BottomLeft => "Bawah Kiri",
            Self::TopCenter => "Atas Tengah",
            Self::TopRight => "Atas Kanan",
            Self::Center => "Tengah Halaman",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeMode {
    ByPercentage,
    ByMaxPixels,
    ByExactPixels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropAspectPreset {
    Square1x1,
    Wide16x9,
    Standard4x3,
    Photo3x2,
    Story9x16,
    CustomMarginsPct,
}

impl CropAspectPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Square1x1 => "1:1 (Persegi)",
            Self::Wide16x9 => "16:9 (Layar Lebar)",
            Self::Standard4x3 => "4:3 (Standar)",
            Self::Photo3x2 => "3:2 (Fotografi)",
            Self::Story9x16 => "9:16 (Potret / Vertikal)",
            Self::CustomMarginsPct => "Margin Kustom (%)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoFilterPreset {
    None,
    Grayscale,
    Sepia,
    Sharpen,
    Brighten,
    HighContrast,
    Blur,
    Invert,
}

impl PhotoFilterPreset {
    pub const ALL: [PhotoFilterPreset; 8] = [
        Self::None,
        Self::Grayscale,
        Self::Sepia,
        Self::Sharpen,
        Self::Brighten,
        Self::HighContrast,
        Self::Blur,
        Self::Invert,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Tanpa Filter (Hapus EXIF / Watermark saja)",
            Self::Grayscale => "Hitam Putih (Grayscale)",
            Self::Sepia => "Klasik Sepia",
            Self::Sharpen => "Pertajam Detail (Sharpen)",
            Self::Brighten => "Cerahkan (+20%)",
            Self::HighContrast => "Kontras Tinggi",
            Self::Blur => "Blur Lembut",
            Self::Invert => "Negatif (Invert)",
        }
    }
}

/// Complete settings payload configurable in the right sidebar for all 37 tools.
#[derive(Debug, Clone)]
pub struct ToolOptions {
    // Compression
    pub compression_level: CompressionLevel,

    // Page selection / ranges (Split, Remove, Extract, Organize, Rotate, Sign, Redact)
    pub split_mode: SplitMode,
    pub page_ranges_input: String,
    pub fixed_split_every: u32,
    pub reverse_order: bool,

    // Convert to PDF / Scan
    pub paper_size: PdfPaperSize,
    pub orientation: PageOrientation,
    pub margin_mm: f32,
    pub scan_filter: ScanFilterMode,

    // Convert from PDF (PDF -> Image / OCR)
    pub image_format: ImageOutputFormat,
    pub render_dpi: u32,
    pub jpeg_quality: u8,
    pub include_summary_in_md: bool,

    // Edit PDF (Rotate, Page Numbers, Watermark, Crop)
    pub rotation: RotationChoice,
    pub stamp_position: StampPosition,
    pub page_number_format_full: bool,
    pub start_number: u32,
    pub watermark_text: String,
    pub watermark_font_size: f32,
    pub watermark_diagonal: bool,
    pub watermark_opacity_pct: u8,
    pub crop_top_mm: f32,
    pub crop_bottom_mm: f32,
    pub crop_left_mm: f32,
    pub crop_right_mm: f32,

    // Security PDF (Protect, Unlock, Sign, Redact)
    pub password: String,
    pub owner_password: String,
    pub signature_strokes: Vec<Vec<[f32; 2]>>,
    pub signature_image_path: Option<std::path::PathBuf>,
    pub signature_signer_name: String,
    pub signature_scale_pct: f32,
    pub redact_x_pct: f32,
    pub redact_y_pct: f32,
    pub redact_w_pct: f32,
    pub redact_h_pct: f32,

    // Image Tools (Resize, Crop, Filter)
    pub resize_mode: ResizeMode,
    pub resize_percent: u32,
    pub resize_width: u32,
    pub resize_height: u32,
    pub crop_preset: CropAspectPreset,
    pub photo_filter: PhotoFilterPreset,
}

impl Default for ToolOptions {
    fn default() -> Self {
        Self {
            compression_level: CompressionLevel::Recommended,
            split_mode: SplitMode::AllSinglePages,
            page_ranges_input: "1-2".to_string(),
            fixed_split_every: 1,
            reverse_order: false,
            paper_size: PdfPaperSize::A4,
            orientation: PageOrientation::Auto,
            margin_mm: 10.0,
            scan_filter: ScanFilterMode::CrispBlackWhite,
            image_format: ImageOutputFormat::Jpg,
            render_dpi: 150,
            jpeg_quality: 88,
            include_summary_in_md: true,
            rotation: RotationChoice::Cw90,
            stamp_position: StampPosition::BottomCenter,
            page_number_format_full: true,
            start_number: 1,
            watermark_text: "RAHASIA - iLoveLOKAL".to_string(),
            watermark_font_size: 42.0,
            watermark_diagonal: true,
            watermark_opacity_pct: 30,
            crop_top_mm: 10.0,
            crop_bottom_mm: 10.0,
            crop_left_mm: 10.0,
            crop_right_mm: 10.0,
            password: String::new(),
            owner_password: String::new(),
            signature_strokes: Vec::new(),
            signature_image_path: None,
            signature_signer_name: String::new(),
            signature_scale_pct: 25.0,
            redact_x_pct: 10.0,
            redact_y_pct: 15.0,
            redact_w_pct: 80.0,
            redact_h_pct: 12.0,
            resize_mode: ResizeMode::ByPercentage,
            resize_percent: 50,
            resize_width: 1280,
            resize_height: 720,
            crop_preset: CropAspectPreset::Square1x1,
            photo_filter: PhotoFilterPreset::Grayscale,
        }
    }
}

/// Unified output produced by any of the 37 tools in iLoveLOKAL.
#[derive(Debug, Clone)]
pub struct ToolExecutionResult {
    pub tool: ToolId,
    pub output_bytes: Vec<u8>,
    pub suggested_filename: String,
    pub suggested_filter_name: &'static str,
    pub suggested_extension: String,
    pub total_original_bytes: u64,
    pub total_output_bytes: u64,
    pub summary_line: String,
    pub preview_text: Option<String>,
    pub file_stats: Vec<PerFileStat>,
}

impl ToolExecutionResult {
    pub fn saved_percentage(&self) -> f32 {
        if self.total_original_bytes == 0 || self.total_output_bytes >= self.total_original_bytes {
            return 0.0;
        }
        let saved = (self.total_original_bytes - self.total_output_bytes) as f64;
        ((saved / self.total_original_bytes as f64) * 100.0) as f32
    }
}
