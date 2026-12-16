#![allow(dead_code)]

// The icon is defined once in `src/brand.rs` and generated here, so the
// executable resource, the window icon and the in-app mark cannot drift.
include!("src/brand.rs");

use std::path::{Path, PathBuf};

const ICON_SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];

fn png_rgba(rgba: &[u8], size: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .expect("icon PNG header could not be written");
        writer
            .write_image_data(rgba)
            .expect("icon PNG data could not be written");
    }
    bytes
}

fn write_ico(path: &Path) -> std::io::Result<()> {
    let images: Vec<Vec<u8>> = ICON_SIZES
        .iter()
        .map(|&size| png_rgba(&icon_rgba(size), size))
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(ICON_SIZES.len() as u16).to_le_bytes());
    let mut offset = (6 + 16 * ICON_SIZES.len()) as u32;
    for (&size, data) in ICON_SIZES.iter().zip(&images) {
        let dimension = if size == 256 { 0u8 } else { size as u8 };
        out.extend_from_slice(&[dimension, dimension, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in &images {
        out.extend_from_slice(data);
    }
    std::fs::write(path, out)
}

fn main() {
    println!("cargo:rerun-if-changed=src/brand.rs");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let icon = out.join("winmoos.ico");
    write_ico(&icon).expect("application icon could not be generated");
    let escaped = icon.display().to_string().replace('\\', "\\\\");
    let resource = out.join("winmoos.rc");
    std::fs::write(&resource, format!("1 ICON \"{escaped}\"\n"))
        .expect("resource script could not be written");
    let status = std::process::Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(out.join("winmoos.res"))
        .arg(&resource)
        .status()
        .expect("Windows SDK rc.exe not found; run scripts/build.ps1");
    assert!(status.success(), "Application resource compilation failed");
    println!(
        "cargo:rustc-link-arg-bin=winmoos={}",
        out.join("winmoos.res").display()
    );
    println!("cargo:rustc-link-arg-bin=winmoos=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bin=winmoos=/MANIFESTINPUT:{}",
        root.join("assets/app.manifest").display()
    );
}
