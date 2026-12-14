<div align="center">
  <br />
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo_wordmark_dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo_wordmark.png" />
    <img src="assets/logo_wordmark.png" alt="iLoveLOKAL Logo" width="380" />
  </picture>
  <br /><br />
  <p>
    <strong>Suite Lengkap 37 Alat PDF &amp; Gambar — 100% Lokal &amp; Offline di Windows Tanpa Internet.</strong>
  </p>
  <p>
    <a href="https://github.com/dappahsn/iLoveLOKAL/releases/latest">
      <img src="https://img.shields.io/github/v/release/dappahsn/iLoveLOKAL?color=049667&label=Unduh%20Installer&logo=windows" alt="Latest Release" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/License-MIT-049667.svg" alt="MIT License" />
    </a>
    <img src="https://img.shields.io/badge/Built%20with-100%25%20Rust%20(egui)-049667?logo=rust" alt="100% Rust" />
    <img src="https://img.shields.io/badge/Privacy-100%25%20Offline-049667" alt="100% Offline" />
  </p>
</div>

---

## Mengapa iLoveLOKAL?

Mengunggah KTP, kontrak bisnis, laporan keuangan, ijazah, atau foto pribadi ke situs PDF/gambar online berisiko terhadap kebocoran data. **iLoveLOKAL** menggabungkan seluruh kemudahan **iLovePDF + iLoveIMG** ke dalam satu aplikasi desktop Windows yang berjalan **100% secara lokal (offline)**:

- **37 Alat PDF, Dokumen Office, & Gambar dalam 1 Aplikasi**: Gabung, pisah, kompres, konversi dua arah presisi tinggi (`PDF ↔ Word / PowerPoint / Excel / HTML / Markdown`), OCR offline, tanda tangan kanvas langsung, enkripsi password 128-bit, hingga editor & konverter gambar lengkap.
- **Konversi Dua Arah Presisi Penuh (`v2.2.0`)**: Mempertahankan **font asli, ukuran huruf, warna teks & latar RGB, judul (*Heading 1*), subjudul (*Heading 2*), tabel beserta kolom & border, serta gambar tertanam** saat mengonversi `PDF ↔ Word (.docx)`, `PDF ↔ PowerPoint (.pptx)`, `PDF ↔ Excel (.xlsx)`, dan `HTML/Markdown ↔ PDF`.
- **Mesin Kompresi Multi-Pass Generasi Terbaru (`v2.1.0+`)**: Mendukung kuantisasi perseptual PNG setara TinyPNG (`imagequant`), JPEG 4:2:0 * progressive optimized Huffman*, Zopfli Deflate, dan pemangkasan stream gambar PDF `/ICCBased` & PNG Predictor.
- **100% Native Rust (`eframe` / `egui`)**: Biner tunggal ringan (~8 MB) tanpa WebView UI, tanpa Electron, tanpa server lokal, dan tanpa telemetri.
- **Zero-Footprint & Zero-Trace Uninstaller**: Tidak menyimpan sampah di `%APPDATA%`, dan saat di-*uninstall* akan menghapus seluruh file, folder, cache, shortcut, serta entri registri hingga **100% bersih tanpa tersisa**.

---

## Cara Install (Untuk Pengguna Windows)

### Opsi 1: Installer Resmi Windows (Disarankan)
1. Klik untuk mengunduh langsung: **[⬇ Unduh `Setup_iLoveLOKAL.exe` (Windows 64-bit)](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/Setup_iLoveLOKAL.exe)** *(atau kunjungi halaman [Releases Terbaru](https://github.com/dappahsn/iLoveLOKAL/releases/latest))*.
2. Jalankan **`Setup_iLoveLOKAL.exe`** hingga selesai.
   - Shortcut **iLoveLOKAL** otomatis dibuat di **Desktop** serta **Start Menu / Windows Search**.
   - Dapat di-uninstall kapan saja melalui **Windows Settings → Installed Apps** hingga bersih tanpa menyisakan data apa pun.

### Opsi 2: Versi Portable (Tanpa Install)
Unduh **[`iLoveLOKAL-Portable-win64.zip`](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/iLoveLOKAL-Portable-win64.zip)**, ekstrak, lalu jalankan `iLoveLOKAL.exe`.

---

## Daftar Lengkap 37 Fitur iLoveLOKAL

| Kategori | Fitur yang Tersedia (100% Offline) |
| :--- | :--- |
| **Atur PDF** | **Gabungkan PDF** (atur urutan kartu `◀` `▶`), **Pisahkan PDF** (semua halaman / rentang kustom / setiap *N* halaman), **Hapus Halaman**, **Ekstrak Halaman**, **Atur Urutan PDF**, **Pindai ke PDF** (filter scanner hitam-putih tajam / abu-abu / warna) |
| **Optimalkan PDF** | **Kompres PDF** (*Ekstrem*, *Disarankan*, *Rendah*), **Perbaiki PDF** (pemulihan xref & stream), **OCR PDF** (pengenalan teks offline Windows + lapisan *searchable PDF*) |
| **Konversi ke PDF** | **JPG / Gambar ke PDF** (A4 / Letter / Sesuai Gambar + Margin), **WORD ke PDF** (`.docx`), **POWERPOINT ke PDF** (`.pptx`), **EXCEL ke PDF** (`.xlsx` & `.csv`), **HTML / Markdown / Teks ke PDF** |
| **Konversi dari PDF** | **PDF ke JPG / PNG / WebP** (150 / 300 DPI), **PDF ke WORD** (`.docx`), **PDF ke POWERPOINT** (`.pptx`), **PDF ke EXCEL** (`.xlsx`), **PDF ke PDF/A** (ISO 19005-1 PDF/A-1b), **PDF ke Markdown** (`.md` + ringkasan poin utama lokal) |
| **Edit PDF** | **Putar PDF** (`90°` / `180°` / `270°`), **Tambahkan Nomor Halaman**, **Tambahkan Tanda Air (Watermark)** diagonal/horizontal, **Potong Margin PDF (Crop)** |
| **Keamanan PDF** | **Proteksi PDF** (enkripsi password 128-bit standar), **Buka PDF Terkunci**, **Tanda Tangani PDF** (gores tanda tangan langsung di kanvas mouse atau unggah PNG), **Samarkan PDF** (redaksi forensik permanen), **Bandingkan 2 PDF** (laporan teks + *visual diff*) |
| **Semua Alat Gambar & Arsip** | **Kompres Gambar** (JPG, PNG, WebP), **Ubah Ukuran Gambar (Resize)** (% / piksel), **Potong Gambar (Crop)** (`1:1`, `16:9`, `4:3`, `3:2`, `9:16`), **Konversi Format Gambar** (`JPG`, `PNG`, `WebP`, `BMP`, `ICO` multi-resolusi), **Putar & Cerminkan Gambar**, **Filter Foto & Watermark** (*Grayscale, Sepia, Sharpen, Brighten, Blur, Invert* + hapus EXIF), **OCR Gambar ke Teks**, **Kompres Semua File / Arsip ZIP** (`Zstandard` & `Deflate`) |

---

## Membangun dari Kode Sumber (Build from Source)

Memerlukan [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`) dan Visual Studio C++ Build Tools di Windows 10/11:

```powershell
git clone https://github.com/dappahsn/iLoveLOKAL.git
cd iLoveLOKAL

# Jalankan seluruh pengujian unit & bangun biner rilis (target\release\iLoveLOKAL.exe)
cargo test --release --bin iLoveLOKAL
cargo build --release --bin iLoveLOKAL

# (Opsional) Bangun installer Windows dengan Inno Setup 6
ISCC.exe setup.iss
```

---

## Lisensi

Didistribusikan secara open source di bawah **[MIT License](LICENSE)**.
