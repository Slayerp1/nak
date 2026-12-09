//! Resources of a Windows exe written as a `.res` file without `rc.exe`. `nak-pack` is published, so its package holds
//! this file, and the build scripts of `nak-host` and `nakd` include it by path.

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_VERSION: u16 = 16;
const VERSION_RESOURCE_ID: u16 = 1;
const RESOURCE_HEADER_BYTES: u32 = 32;
const RESOURCE_ORDINAL_MARK: u16 = 0xFFFF;
const RESOURCE_HEADER_TAIL_BYTES: usize = 16;
const RESOURCE_ALIGN_BYTES: usize = 4;
const BLOCK_HEADER_BYTES: usize = 6;
const FIXED_FILE_INFO_SIGNATURE: u32 = 0xFEEF_04BD;
const FIXED_FILE_INFO_VERSION: u32 = 0x0001_0000;
const FIXED_FILE_INFO_BYTES: u16 = 52;
const FILE_FLAGS_MASK: u32 = 0x3F;
const VOS_NT_WINDOWS32: u32 = 0x0004_0004;
const VFT_APP: u32 = 1;
const STRING_TABLE_KEY: &str = "040904B0";
const TRANSLATION: u32 = 0x04B0_0409;
const TRANSLATION_BYTES: u16 = 4;
const PRODUCT_NAME: &str = "NAK";

pub struct Resource {
    pub kind: u16,
    pub id: u16,
    pub data: Vec<u8>,
}

/// Explorer, Task Manager and the firewall prompt show `description` as the name of `file_name`.
pub fn write_resources(file_name: &str, description: &str, resources: &[Resource]) {
    let version = Resource {
        kind: RT_VERSION,
        id: VERSION_RESOURCE_ID,
        data: build_version_info(file_name, description),
    };
    let mut file = Vec::new();
    append_resource(&mut file, 0, 0, &[]);
    for resource in resources.iter().chain([&version]) {
        append_resource(&mut file, resource.kind, resource.id, &resource.data);
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR for build scripts"));
    let path = out.join("resources.res");
    fs::write(&path, file).expect("write the resource file");
    // link.exe and lld-link take a .res file as a linker input, and GNU ld needs it compiled to COFF first
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

fn append_resource(file: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend_from_slice(&RESOURCE_HEADER_BYTES.to_le_bytes());
    for ordinal in [kind, id] {
        file.extend_from_slice(&RESOURCE_ORDINAL_MARK.to_le_bytes());
        file.extend_from_slice(&ordinal.to_le_bytes());
    }
    file.extend_from_slice(&[0; RESOURCE_HEADER_TAIL_BYTES]);
    file.extend_from_slice(data);
    file.resize(file.len().next_multiple_of(RESOURCE_ALIGN_BYTES), 0);
}

fn build_version_info(file_name: &str, description: &str) -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION for build scripts");
    let [major, minor, patch] = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        let value = env::var(format!("CARGO_PKG_VERSION_{part}")).expect("cargo sets the parts of the package version");
        u32::from(
            value
                .parse::<u16>()
                .expect("a part of the package version fits in 16 bits"),
        )
    });
    let packed_high = (major << 16) | minor;
    let packed_low = patch << 16;
    let fixed: Vec<u8> = [
        FIXED_FILE_INFO_SIGNATURE,
        FIXED_FILE_INFO_VERSION,
        packed_high,
        packed_low,
        packed_high,
        packed_low,
        FILE_FLAGS_MASK,
        0,
        VOS_NT_WINDOWS32,
        VFT_APP,
        0,
        0,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let strings = [
        ("FileDescription", description),
        ("FileVersion", version.as_str()),
        ("InternalName", file_name.trim_end_matches(".exe")),
        ("OriginalFilename", file_name),
        ("ProductName", PRODUCT_NAME),
        ("ProductVersion", version.as_str()),
    ]
    .map(|(key, text)| build_text_block(key, text));
    let table = build_block(STRING_TABLE_KEY, true, 0, &[], &strings);
    let string_info = build_block("StringFileInfo", true, 0, &[], &[table]);
    let translation = build_block("Translation", false, TRANSLATION_BYTES, &TRANSLATION.to_le_bytes(), &[]);
    let var_info = build_block("VarFileInfo", true, 0, &[], &[translation]);
    let children = [string_info, var_info];
    build_block("VS_VERSION_INFO", false, FIXED_FILE_INFO_BYTES, &fixed, &children)
}

fn build_text_block(key: &str, text: &str) -> Vec<u8> {
    let value = encode_utf16_with_null(text);
    let value_words = u16::try_from(value.len() / 2).expect("a version string fits in a block");
    build_block(key, true, value_words, &value, &[])
}

// A block is its length, the length of its value, its type and its key, then the value and the child blocks, each
// started on a 4-byte boundary
fn build_block(key: &str, is_text: bool, value_len: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut block = vec![0; BLOCK_HEADER_BYTES];
    block.extend_from_slice(&encode_utf16_with_null(key));
    block.resize(block.len().next_multiple_of(RESOURCE_ALIGN_BYTES), 0);
    block.extend_from_slice(value);
    for child in children {
        block.resize(block.len().next_multiple_of(RESOURCE_ALIGN_BYTES), 0);
        block.extend_from_slice(child);
    }
    let len = u16::try_from(block.len()).expect("a version block fits in 64 KiB");
    block[0..2].copy_from_slice(&len.to_le_bytes());
    block[2..4].copy_from_slice(&value_len.to_le_bytes());
    block[4..6].copy_from_slice(&u16::from(is_text).to_le_bytes());
    block
}

fn encode_utf16_with_null(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}
