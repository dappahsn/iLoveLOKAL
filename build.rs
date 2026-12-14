#[path = "src/icon_gen.rs"]
mod icon_gen;

use std::path::{Path, PathBuf};

fn find_windows_kit_rc_dir() -> Option<PathBuf> {
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if !kits_bin.exists() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(kits_bin)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("x64"))
        .filter(|p| p.join("rc.exe").exists())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon_gen.rs");
    println!("cargo:rerun-if-changed=assets/logo_icon.png");
    println!("cargo:rerun-if-changed=assets/logo_wordmark.png");

    let icon_path = Path::new("assets/app.ico");
    icon_gen::generate_ico_file(icon_path)
        .expect("Gagal membuat assets/app.ico dari assets/logo_icon.png pada tahap build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "iLoveLOKAL");
        res.set("ProductVersion", env!("CARGO_PKG_VERSION"));
        res.set("FileVersion", env!("CARGO_PKG_VERSION"));
        res.set(
            "FileDescription",
            "iLoveLOKAL - Kompresi PDF, Gambar & Arsip 100% Offline",
        );
        res.set("OriginalFilename", "iLoveLOKAL.exe");
        res.set("CompanyName", "iLoveLOKAL Open Source");
        res.set(
            "LegalCopyright",
            "Copyright (c) 2026 Muhammad Daffa Husen & iLoveLOKAL Contributors (MIT License)",
        );

        let rc_in_path = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).any(|p| p.join("rc.exe").exists()))
            .unwrap_or(false);
        if !rc_in_path {
            if let Some(rc_dir) = find_windows_kit_rc_dir() {
                if let Some(s) = rc_dir.to_str() {
                    res.set_toolkit_path(s);
                }
            }
        }

        res.compile()
            .expect("Gagal menyematkan ikon Windows dengan winres");
    }
}
