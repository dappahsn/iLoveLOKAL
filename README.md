<div align="center">
  <br />
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo_wordmark_dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo_wordmark.png" />
    <img src="assets/logo_wordmark.png" alt="iLoveLOKAL Logo" width="380" />
  </picture>
  <br /><br />
  <p>
    <strong>Kompres PDF, Gambar (JPG, PNG, WebP), dan File Apa Pun — 100% Lokal &amp; Offline di Komputer Anda.</strong>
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

Mengunggah dokumen sensitif seperti KTP, kontrak kerja, laporan keuangan, atau foto pribadi ke situs kompresi online berisiko terhadap privasi data. **iLoveLOKAL** menghadirkan antarmuka kompresi semudah iLovePDF yang berjalan **100% secara lokal (offline)** di Windows:

- **Privasi Mutlak**: Tanpa server, tanpa internet, tanpa telemetri. Semua file diproses langsung di memori/CPU perangkat Anda.
- **100% Native Rust (`eframe` / `egui`)**: Biner tunggal ringan (~7 MB) tanpa WebView, tanpa Electron, dan tanpa runtime tambahan.
- **Zero-Footprint & Zero-Trace Uninstaller**: Tidak meninggalkan sampah di `%APPDATA%`, dan saat di-*uninstall* akan menghapus seluruh file, folder, cache, shortcut, serta entri registri hingga **100% bersih tanpa tersisa**.

---

## Cara Install (Untuk Pengguna Windows)

### Opsi 1: Installer Resmi Windows (Disarankan)
1. Klik untuk mengunduh langsung: **[⬇ Unduh `Setup_iLoveLOKAL.exe` (Windows 64-bit)](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/Setup_iLoveLOKAL.exe)** *(atau kunjungi halaman [Releases Terbaru](https://github.com/dappahsn/iLoveLOKAL/releases/latest))*.
2. Jalankan **`Setup_iLoveLOKAL.exe`** hingga selesai.
   - Shortcut **iLoveLOKAL** otomatis dibuat di **Desktop** serta **Start Menu / Windows Search**.
   - Dapat di-uninstall kapan saja melalui **Windows Settings → Installed Apps** tanpa menyisakan satu pun file atau data.

### Opsi 2: Versi Portable (Tanpa Install)
Unduh **[`iLoveLOKAL-Portable-win64.zip`](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/iLoveLOKAL-Portable-win64.zip)**, ekstrak, lalu jalankan `iLoveLOKAL.exe`.

---

## Kemampuan Kompresi Multi-Format

| Format | Kompresi Ekstrem | Kompresi Disarankan *(Default)* | Kompresi Rendah |
| :--- | :--- | :--- | :--- |
| **JPG / JPEG** | Maks. `1280px` (Lanczos3), kualitas `45%` | Maks. `2048px` (Lanczos3), kualitas `75%` | Resolusi asli, kualitas `90%`, hapus EXIF |
| **PNG** | Maks. `1280px`, kuantisasi palet 96 warna + Deflate terbaik | Maks. `2048px`, kuantisasi palet 256 warna + Deflate terbaik | Optimasi lossless / palet presisi tinggi |
| **WebP** | Maks. `1280px`, kualitas `45%` | Maks. `2048px`, kualitas `75%` | Resolusi asli, kualitas `90%` |
| **PDF** | Kompres ulang gambar tertanam (maks. `1000px`, JPEG `45%`) + `prune` & `compress` stream | Kompres ulang gambar tertanam (maks. `1600px`, JPEG `72%`) + `prune` & `compress` stream | Optimasi struktur & stream PDF tanpa menurunkan resolusi gambar |
| **File Umum / Arsip** | Lossless `.zip` (`Zstandard` level 19) | Lossless `.zip` (`Zstandard` level 9) | Lossless `.zip` (`Deflate` level 6) |

> Apabila Anda memilih **lebih dari 1 file** sekaligus, seluruh hasil kompresi akan digabungkan secara otomatis ke dalam satu arsip `iLoveLOKAL_Hasil.zip`.

---

## Membangun dari Kode Sumber (Build from Source)

Memerlukan [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`) dan Visual Studio C++ Build Tools di Windows:

```powershell
git clone https://github.com/dappahsn/iLoveLOKAL.git
cd iLoveLOKAL

# Uji mesin kompresi & bangun biner rilis (target\release\iLoveLOKAL.exe)
cargo test --bin iLoveLOKAL
cargo build --release --bin iLoveLOKAL

# (Opsional) Bangun installer Windows dengan Inno Setup 6
ISCC.exe setup.iss
```

---

## Lisensi

Didistribusikan secara open source di bawah **[MIT License](LICENSE)**.
