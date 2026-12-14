use image::{
    codecs::ico::{IcoEncoder, IcoFrame},
    imageops::FilterType,
    ExtendedColorType, RgbaImage,
};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

const EMBEDDED_LOGO_ICON_PNG: &[u8] = include_bytes!("../assets/logo_icon.png");

/// Loads the official `iLoveLOKAL` emblem at 256x256 RGBA.
#[allow(dead_code)]
pub fn render_icon_256() -> RgbaImage {
    let decoded = image::load_from_memory(EMBEDDED_LOGO_ICON_PNG)
        .expect("assets/logo_icon.png harus berupa file PNG yang valid");
    let rgba = decoded.to_rgba8();
    if rgba.dimensions() == (256, 256) {
        rgba
    } else {
        image::imageops::resize(&rgba, 256, 256, FilterType::Lanczos3)
    }
}

/// Generates multi-resolution `assets/app.ico` (16x16 up to 256x256) from the official iLoveLOKAL icon.
#[allow(dead_code)]
pub fn generate_ico_file(output_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let source_img = image::load_from_memory(EMBEDDED_LOGO_ICON_PNG)?.to_rgba8();
    let sizes: [u32; 6] = [16, 32, 48, 64, 128, 256];
    let mut resized_buffers: Vec<(u32, RgbaImage)> = Vec::with_capacity(sizes.len());

    for &sz in &sizes {
        let img = if source_img.dimensions() == (sz, sz) {
            source_img.clone()
        } else {
            image::imageops::resize(&source_img, sz, sz, FilterType::Lanczos3)
        };
        resized_buffers.push((sz, img));
    }

    let mut frames = Vec::with_capacity(resized_buffers.len());
    for (sz, img) in &resized_buffers {
        let frame = IcoFrame::as_png(img.as_raw(), *sz, *sz, ExtendedColorType::Rgba8)?;
        frames.push(frame);
    }

    let file = File::create(output_path)?;
    let writer = BufWriter::new(file);
    let encoder = IcoEncoder::new(writer);
    encoder.encode_images(&frames)?;

    Ok(())
}
