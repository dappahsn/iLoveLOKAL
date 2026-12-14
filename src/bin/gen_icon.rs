#[path = "../icon_gen.rs"]
mod icon_gen;

use std::path::Path;

fn main() {
    let out = Path::new("assets/app.ico");
    match icon_gen::generate_ico_file(out) {
        Ok(()) => println!("Berhasil membuat ikon iLoveLOKAL: {}", out.display()),
        Err(e) => {
            eprintln!("Gagal membuat ikon iLoveLOKAL: {e}");
            std::process::exit(1);
        }
    }
}
