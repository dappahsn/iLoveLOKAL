# Panduan Kontribusi ke iLoveLOKAL

Terima kasih telah tertarik berkontribusi pada **iLoveLOKAL**! Proyek ini bersifat open source di bawah lisensi MIT agar semua orang dapat mengompresi dokumen dan gambar secara aman, cepat, dan 100% lokal (offline) tanpa mengunggah data sensitif ke internet.

## Prasyarat Pengembangan

1. **Rust Toolchain** (`stable-x86_64-pc-windows-msvc`) melalui [rustup.rs](https://rustup.rs/)
2. **Visual Studio C++ Build Tools** beserta Windows 10/11 SDK (`rc.exe` digunakan oleh `winres` untuk menyematkan ikon aplikasi)
3. *(Opsional)* **Inno Setup 6** untuk membangun installer `Setup_iLoveLOKAL.exe`

## Menjalankan & Menguji secara Lokal

```powershell
# Menjalankan aplikasi dalam mode pengembangan
cargo run --bin iLoveLOKAL

# Menjalankan seluruh unit test mesin kompresi
cargo test --bin iLoveLOKAL

# Membuat ulang assets/app.ico dari assets/logo_icon.png
cargo run --bin gen_icon

# Membangun executable rilis optimal
cargo build --release --bin iLoveLOKAL
```

## Cara Mengajukan Perubahan (Pull Request)

1. *Fork* repositori ini dan buat branch fitur/perbaikan baru (`git checkout -b fitur/nama-fitur`).
2. Pastikan kode terkompilasi tanpa peringatan (`0 warnings`) dan seluruh `cargo test --bin iLoveLOKAL` lulus.
3. Jaga prinsip utama **iLoveLOKAL**: **100% offline** (tanpa telemetri, tanpa koneksi jaringan/API eksternal, tanpa WebView).
4. Kirimkan *Pull Request* dengan deskripsi singkat mengenai perubahan yang dilakukan.
