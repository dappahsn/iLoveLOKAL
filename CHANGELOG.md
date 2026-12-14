# Changelog

Semua perubahan penting pada proyek **iLoveLOKAL** didokumentasikan di berkas ini.

## [1.0.0] - 2026-12-14

### Ditambahkan
- Aplikasi desktop native Windows 100% lokal (offline) menggunakan **Rust murni (`eframe` / `egui`)** tanpa WebView dan tanpa server lokal.
- Antarmuka 3 tahap: **Dropzone Awal**, **Workspace & Pengaturan Tingkat Kompresi** (*Ekstrem*, *Disarankan*, *Rendah*), serta **Hasil & Statistik** dengan indikator cincin progres.
- Mesin kompresi multi-core paralel (`rayon`) untuk:
  - **Gambar (`JPG`, `JPEG`, `PNG`, `WebP`)** dengan downscaling `Lanczos3`, kuantisasi palet PNG, dan kompresi WebP.
  - **Dokumen PDF (`lopdf` + `image`)** dengan kompresi ulang stream objek gambar tertanam (`Subtype == Image`) serta optimasi stream PDF.
  - **File Umum & Arsip (`zip`)** menggunakan algoritma `Zstandard` (`Zstd`) dan `Deflate`, termasuk penggabungan multi-file otomatis ke satu arsip `.zip`.
- Installer resmi Windows (`Setup_iLoveLOKAL.exe`) berbasis Inno Setup 6 lengkap dengan integrasi shortcut Desktop dan Start Menu / Windows Search.
