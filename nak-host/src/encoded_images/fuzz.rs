#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;

use nak_pack::header_walk::parse_prefix_size;

use super::*;

const MAX_FUZZ_DECODED_BYTES: u64 = 16 << 20;

pub(crate) fn decode_image(data: &[u8]) {
    let Some((&level, bytes)) = data.split_first() else {
        return;
    };
    let _ = parse_prefix_size(bytes);
    let header = parse_header(bytes);
    assert!(!matches!(header, Err(BrokenImage::Panic(_))), "{header:?}");
    let Ok(header) = header else {
        return;
    };
    if header.calculate_decoded_bytes() < MAX_FUZZ_DECODED_BYTES {
        let decoded = decode_levels(bytes, header, level);
        assert!(!matches!(decoded, Err(BrokenImage::Panic(_))), "{:?}", decoded.err());
    }
}

#[cfg(test)]
pub(crate) fn build_image_seeds() -> Vec<(String, Vec<u8>)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-images");
    (fs::read_dir(folder).unwrap())
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, [&[0][..], &fs::read(&path).unwrap()].concat())
        })
        .collect()
}
