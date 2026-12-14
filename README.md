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

Mengunggah dokumen pribadi, KTP, kontrak kerja, laporan keuangan, atau foto pribadi ke layanan kompresi online berisiko terhadap privasi data. **iLoveLOKAL** menghadirkan pengalaman kompresi semudah iLovePDF yang berjalan **100% secara lokal (offline)** di Windows:

- **Privasi Mutlak**: Tidak ada server, tidak ada internet, tidak ada telemetri. Semua file diproses langsung di RAM/CPU komputer Anda.
- **100% Native Rust (`eframe` / `egui`)**: Tanpa WebView, tanpa Electron, tanpa runtime Python. Biner tunggal ringan (~7 MB) yang langsung terbuka dalam hitungan milidetik.
- **Pemrosesan Multi-Core Paralel (`rayon`)**: Kompres puluhan foto, PDF, dan dokumen sekaligus secara non-blocking.

---

## Cara Install (Untuk Pengguna Windows)

### Opsi 1: Installer Resmi Windows (Disarankan)
1. Klik untuk langsung mengunduh installer: **[⬇ Unduh `Setup_iLoveLOKAL.exe` (Windows 64-bit)](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/Setup_iLoveLOKAL.exe)** *(atau lihat halaman [Releases Terbaru](https://github.com/dappahsn/iLoveLOKAL/releases/latest))*.
2. Jalankan **`Setup_iLoveLOKAL.exe`** hingga selesai.
   - Shortcut **iLoveLOKAL** akan otomatis muncul di **Desktop** dan **Start Menu / Windows Search** lengkap dengan ikon resminya.
   - Tidak memerlukan hak Administrator (mendukung instalasi *Current User* maupun *All Users*).

### Opsi 2: Versi Portable (Tanpa Install)
Unduh **[`iLoveLOKAL-Portable-win64.zip`](https://github.com/dappahsn/iLoveLOKAL/releases/latest/download/iLoveLOKAL-Portable-win64.zip)**, ekstrak, lalu jalankan `iLoveLOKAL.exe` secara langsung.

---

## Fitur Utama

### 1. Antarmuka 3 Tahap Bergaya Modern
- **Dropzone Awal**: Filter cepat (`KOMPRES SEMUA FILE`, `KOMPRES PDF`, `KOMPRES GAMBAR`, `KOMPRES ARSIP`), dialog file native Windows Explorer, serta dukungan *drag-and-drop* langsung ke jendela aplikasi.
- **Workspace & Pengaturan**: Grid kartu pratinjau file dengan thumbnail gambar otomatis, badge ekstensi dokumen, tombol tambah file (`+`) dengan penghitung jumlah file, serta 3 pilihan tingkat kompresi:
  - **Kompresi ekstrem** — *Kualitas kurang, kompresi tinggi*
  - **Kompresi yang disarankan** — *Kualitas bagus, kompresi bagus* *(default)*
  - **Kompresi rendah** — *Kualitas tinggi, kompresi kurang*
- **Hasil & Statistik**: Cincin progres persentase penghematan (`XX% TERSIMPAN`), perbandingan ukuran asli vs hasil kompresi (beserta rincian per file), dan penyimpanan satu klik.

### 2. Mesin Kompresi Multi-Format
| Format | Kompresi Ekstrem | Kompresi Disarankan | Kompresi Rendah |
| :--- | :--- | :--- | :--- |
| **JPG / JPEG** | Maks. `1280px` (Lanczos3), kualitas `45%` | Maks. `2048px` (Lanczos3), kualitas `75%` | Resolusi asli, kualitas `90%`, hapus EXIF |
| **PNG** | Maks. `1280px`, kuantisasi palet 96 warna + Deflate terbaik | Maks. `2048px`, kuantisasi palet 256 warna + Deflate terbaik | Optimasi lossless / palet presisi tinggi |
| **WebP** | Maks. `1280px`, kualitas `45%` | Maks. `2048px`, kualitas `75%` | Resolusi asli, kualitas `90%` |
| **PDF** | Kompres ulang gambar tertanam (maks. `1000px`, JPEG `45%`) + `prune` & `compress` stream | Kompres ulang gambar tertanam (maks. `1600px`, JPEG `72%`) + `prune` & `compress` stream | Optimasi struktur & stream PDF tanpa menurunkan resolusi gambar |
| **File Umum / Arsip** | Lossless `.zip` (`Zstandard` level 19) | Lossless `.zip` (`Zstandard` level 9) | Lossless `.zip` (`Deflate` level 6) |

> Apabila Anda memilih **lebih dari 1 file** sekaligus, seluruh hasil kompresi akan digabungkan secara rapi ke dalam satu arsip `iLoveLOKAL_Hasil.zip`.

---

## Membangun dari Kode Sumber (Build from Source)

Pastikan Anda telah memasang [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`) dan Visual Studio C++ Build Tools di Windows:

```powershell
# 1. Clone repositori
git clone https://github.com/dappahsn/iLoveLOKAL.git
cd iLoveLOKAL

# 2. Jalankan pengujian unit
cargo test --bin iLoveLOKAL

# 3. Bangun executable rilis (target\release\iLoveLOKAL.exe)
cargo build --release --bin iLoveLOKAL

# 4. (Opsional) Bangun installer Windows menggunakan Inno Setup 6
ISCC.exe setup.iss
```

Hasil installer akan tersedia di `installer_output\Setup_iLoveLOKAL.exe`.

---

## Kontribusi & Lisensi

Kontribusi sangat terbuka! Silakan baca [CONTRIBUTING.md](CONTRIBUTING.md) untuk panduan pengembangan.

Didistribusikan di bawah **[MIT License](LICENSE)**. Bebas digunakan, dipelajari, dimodifikasi, dan dibagikan.
