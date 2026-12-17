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

fn release_metadata(root: &Path) -> (String, String) {
    let manifest =
        std::fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml could not be read");
    let manifest: toml::Value = toml::from_str(&manifest).expect("Cargo.toml is not valid TOML");
    let repository = manifest["package"]
        .get("metadata")
        .and_then(|m| m.get("winmoos"))
        .and_then(|m| m.get("github-repository"))
        .map(|v| v.as_str().expect("github-repository must be a string"))
        .unwrap_or("");
    if !repository.is_empty() {
        let parts: Vec<_> = repository.split('/').collect();
        assert!(
            parts.len() == 2
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && *part != "."
                        && *part != ".."
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                })
                && parts[0].len() <= 39
                && !parts[0].starts_with('-')
                && !parts[0].ends_with('-')
                && parts[1].len() <= 100
                && parts[0]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "github-repository must be empty or a GitHub owner/repo, not a URL"
        );
    }
    println!("cargo:rustc-env=WINMOOS_GITHUB_REPOSITORY={repository}");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numbers: Vec<u16> = ["MAJOR", "MINOR", "PATCH"]
        .iter()
        .map(|part| {
            std::env::var(format!("CARGO_PKG_VERSION_{part}"))
                .unwrap()
                .parse()
                .expect("Windows version components must fit in u16")
        })
        .collect();
    let numeric = format!("{}.{}.{}.0", numbers[0], numbers[1], numbers[2]);
    (version, numeric)
}

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src/brand.rs");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let (version, numeric) = release_metadata(&root);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let manifest = out.join("winmoos.manifest");
    let template = std::fs::read_to_string(root.join("assets/app.manifest"))
        .expect("application manifest could not be read");
    assert!(
        template.contains("@VERSION@"),
        "manifest version placeholder is missing"
    );
    std::fs::write(&manifest, template.replace("@VERSION@", &numeric))
        .expect("application manifest could not be generated");
    let icon = out.join("winmoos.ico");
    write_ico(&icon).expect("application icon could not be generated");
    let escaped = icon.display().to_string().replace('\\', "\\\\");
    let resource = out.join("winmoos.rc");
    let resource_version = numeric.replace('.', ",");
    let prerelease = if std::env::var("CARGO_PKG_VERSION_PRE").unwrap().is_empty() {
        "0x0L"
    } else {
        "0x2L"
    };
    let rc = format!(
        r#"1 ICON "{escaped}"
1 VERSIONINFO
 FILEVERSION {resource_version}
 PRODUCTVERSION {resource_version}
 FILEFLAGSMASK 0x3fL
 FILEFLAGS {prerelease}
 FILEOS 0x40004L
 FILETYPE 0x1L
 FILESUBTYPE 0x0L
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904b0"
  BEGIN
   VALUE "CompanyName", "winMoos contributors\0"
   VALUE "FileDescription", "winMoos smooth mouse scrolling\0"
   VALUE "FileVersion", "{version}\0"
   VALUE "InternalName", "winmoos\0"
   VALUE "OriginalFilename", "winMoos.exe\0"
   VALUE "ProductName", "winMoos\0"
   VALUE "ProductVersion", "{version}\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x0409, 1200
 END
END
"#
    );
    std::fs::write(&resource, rc).expect("resource script could not be written");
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
        manifest.display()
    );
}
