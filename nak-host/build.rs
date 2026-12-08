#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "a panic of a build script fails the build with its message"
)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use miniz_oxide::deflate::compress_to_vec_zlib;

const FONTS_DIR: &str = "fonts";
const FONT_FILES: [&str; 6] = [
    "Inter-Regular.ttf",
    "Inter-Bold.ttf",
    "Inter-Italic.ttf",
    "Inter-BoldItalic.ttf",
    "CascadiaMono.ttf",
    "CascadiaMonoItalic.ttf",
];
const ZLIB_LEVEL: u8 = 10;
const ICON_FILE_PATHS: [&str; 2] = ["assets/nak.ico", "assets/nak-file.ico"];
const ICO_HEADER_BYTES: usize = 6;
const ICO_ENTRY_BYTES: usize = 16;
const GROUP_ENTRY_SHARED_BYTES: usize = 12;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RESOURCE_HEADER_BYTES: u32 = 32;
const RESOURCE_ORDINAL_MARK: u16 = 0xFFFF;
const RESOURCE_HEADER_TAIL_BYTES: usize = 16;
const RESOURCE_ALIGN_BYTES: usize = 4;

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR for build scripts"));
    for name in FONT_FILES {
        let path = Path::new(FONTS_DIR).join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let ttf = fs::read(&path).expect("read the font file");
        let compressed = compress_to_vec_zlib(&ttf, ZLIB_LEVEL);
        fs::write(out.join(format!("{name}.zlib")), compressed).expect("write the compressed font");
    }
    // link.exe and lld-link take a .res file as a linker input, and GNU ld needs it compiled to COFF first
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        write_icon_resources(&out);
    }
}

// Explorer numbers the icon groups of an exe in resource id order, so nak.ico is index 0 and nak-file.ico index 1
fn write_icon_resources(out: &Path) {
    let mut resources = Vec::new();
    append_resource(&mut resources, 0, 0, &[]);
    let mut next_icon_id = 1u16;
    for (group_id, path) in (1u16..).zip(ICON_FILE_PATHS) {
        println!("cargo:rerun-if-changed={path}");
        let ico = fs::read(path).expect("read the icon file");
        let image_count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
        let mut group = ico[..ICO_HEADER_BYTES].to_vec();
        let (entries, _) = ico[ICO_HEADER_BYTES..].as_chunks::<ICO_ENTRY_BYTES>();
        for entry in &entries[..image_count] {
            let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            append_resource(&mut resources, RT_ICON, next_icon_id, &ico[offset..offset + size]);
            group.extend_from_slice(&entry[..GROUP_ENTRY_SHARED_BYTES]);
            group.extend_from_slice(&next_icon_id.to_le_bytes());
            next_icon_id += 1;
        }
        append_resource(&mut resources, RT_GROUP_ICON, group_id, &group);
    }
    let path = out.join("nak.res");
    fs::write(&path, resources).expect("write nak.res");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

fn append_resource(resources: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    resources.extend_from_slice(&(data.len() as u32).to_le_bytes());
    resources.extend_from_slice(&RESOURCE_HEADER_BYTES.to_le_bytes());
    for ordinal in [kind, id] {
        resources.extend_from_slice(&RESOURCE_ORDINAL_MARK.to_le_bytes());
        resources.extend_from_slice(&ordinal.to_le_bytes());
    }
    resources.extend_from_slice(&[0; RESOURCE_HEADER_TAIL_BYTES]);
    resources.extend_from_slice(data);
    resources.resize(resources.len().next_multiple_of(RESOURCE_ALIGN_BYTES), 0);
}
