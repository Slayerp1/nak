#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "a test reports a broken index by panicking"
)]

use super::*;
use crate::site::tests::link_folder;

const PHOTO: AssetEntry<'static> = AssetEntry {
    path: "/photos/1.webp",
    len: 2048,
    sha256: [0x11; 32],
    size: [640, 480],
};
const NOTES: AssetEntry<'static> = AssetEntry {
    path: "/notes.txt",
    len: 12,
    sha256: [0x22; 32],
    size: [0; 2],
};
const GREEK: AssetEntry<'static> = AssetEntry {
    path: "/φωτογραφίες/α.png",
    len: 1,
    sha256: [0x33; 32],
    size: [1, 1],
};
const ENTRIES: [AssetEntry<'static>; 3] = [PHOTO, NOTES, GREEK];

// Catches an index written out of the order of its paths, an entry read from the wrong offset or with the end of the
// path before it, a binary search that misses the first or the last entry, and a total that leaves out an entry.
#[test]
fn an_index_lists_its_entries_in_path_order_and_finds_each_path_by_binary_search() {
    let bytes = encode_asset_index(&ENTRIES).unwrap();
    let index = AssetIndex::parse(&bytes).unwrap();
    let mut sorted = ENTRIES;
    sorted.sort_by_key(|entry| entry.path);
    assert_eq!(index.entries().collect::<Vec<_>>(), sorted);
    for entry in ENTRIES {
        assert_eq!(index.find(entry.path), Some(entry));
    }
    for absent in [
        "/",
        "/notes",
        "/notes.txt/",
        "/photos/0.webp",
        "/zz",
        "/φωτογραφίες/β.png",
    ] {
        assert_eq!(index.find(absent), None, "{absent}");
    }
    assert_eq!(index.assets_total_bytes(), 2048 + 12 + 1);
    let empty = encode_asset_index(&[]).unwrap();
    let empty_index = AssetIndex::parse(&empty).unwrap();
    assert!(empty_index.is_empty());
    assert_eq!(empty_index.find("/notes.txt"), None);
}

// Catches a parse that reads past an entry or a path it did not check, takes a path a server does not serve, a second
// entry of one path, a size a picture cannot have, or a total past a u64, and a writer that emits such an index.
#[test]
fn an_index_with_a_length_a_path_an_order_or_a_size_out_of_its_rules_is_refused() {
    let valid = write_raw_index(&[NOTES, PHOTO]);
    assert!(AssetIndex::parse(&valid).is_ok());
    let patched = |at: usize, bytes: &[u8]| {
        let mut index = valid.clone();
        index[at..at + bytes.len()].copy_from_slice(bytes);
        index
    };
    let first_path_end = NOTES.path.len() as u32;
    let entry = |at: usize| INDEX_HEAD_BYTES + at * ASSET_ENTRY_BYTES;
    let mut inside_character = write_raw_index(&[AssetEntry { path: "/α", ..NOTES }]);
    inside_character[entry(0)..entry(0) + 4].copy_from_slice(&2u32.to_le_bytes());
    let rows = [
        (valid[..INDEX_HEAD_BYTES - 1].to_vec(), AssetIndexError::Truncated),
        (patched(0, b"NAKI"), AssetIndexError::BadMagic),
        (
            patched(4, &(MAX_ASSET_ENTRIES as u32 + 1).to_le_bytes()),
            AssetIndexError::TooManyEntries(MAX_ASSET_ENTRIES + 1),
        ),
        (valid[..entry(2) - 1].to_vec(), AssetIndexError::Truncated),
        (
            patched(entry(1), &(first_path_end - 1).to_le_bytes()),
            AssetIndexError::BadPathEnd(1),
        ),
        (
            patched(entry(1), &u32::MAX.to_le_bytes()),
            AssetIndexError::BadPathEnd(1),
        ),
        (patched(entry(0), &0u32.to_le_bytes()), AssetIndexError::RefusedPath(0)),
        (patched(entry(1) + 4, &[0, 0, 1, 0]), AssetIndexError::OneSidedSize(1)),
        ([&valid[..], b"x"].concat(), AssetIndexError::TrailingBytes(1)),
        (write_raw_index(&[PHOTO, NOTES]), AssetIndexError::Unsorted(1)),
        (write_raw_index(&[NOTES, NOTES]), AssetIndexError::Unsorted(1)),
        (
            write_raw_index(&[AssetEntry { len: u64::MAX, ..NOTES }, PHOTO]),
            AssetIndexError::TotalOverflow,
        ),
        (inside_character, AssetIndexError::BadPathEnd(0)),
    ];
    for (at, (index, error)) in rows.into_iter().enumerate() {
        assert_eq!(AssetIndex::parse(&index).map(|_| ()), Err(error), "row {at}");
    }
    for path in [
        "notes.txt",
        "/",
        "/.env",
        "/sub/.git/config",
        "/a//b.png",
        "/a/../b.png",
        "/a/./b.png",
        "/secret.key",
        "/app.nak",
        "/app.sym",
        "/app.nakidx",
        "/with space.png",
        "/q.png?v=2",
        "/f.png#top",
        "/HIDDEN~1",
        "/con.txt",
        "/a%2fb.png",
    ] {
        let refused = write_raw_index(&[AssetEntry { path, ..NOTES }]);
        assert_eq!(
            AssetIndex::parse(&refused).map(|_| ()),
            Err(AssetIndexError::RefusedPath(0)),
            "{path}"
        );
        assert_eq!(
            encode_asset_index(&[AssetEntry { path, ..NOTES }]),
            Err(AssetIndexError::RefusedPath(0)),
            "{path}"
        );
    }
    assert_eq!(encode_asset_index(&[PHOTO, PHOTO]), Err(AssetIndexError::Unsorted(1)));
    let past_cap = vec![0; MAX_INDEX_BYTES + 1];
    assert_eq!(
        AssetIndex::parse(&past_cap).map(|_| ()),
        Err(AssetIndexError::TooLarge(MAX_INDEX_BYTES + 1))
    );
}

// Catches a parse that panics on a cut or a changed byte of a hostile index, or accepts one whose entries break the
// order, the path rules or the total that `find` and a reader of the one file rely on.
#[test]
fn every_cut_and_three_changes_of_each_byte_of_an_index_parse_within_its_rules() {
    let valid = encode_asset_index(&ENTRIES).unwrap();
    let mut accepted = 0;
    let mut check = |bytes: &[u8]| {
        let Ok(index) = AssetIndex::parse(bytes) else {
            return;
        };
        accepted += 1;
        let entries: Vec<_> = index.entries().collect();
        assert_eq!(entries.len(), index.len());
        assert!(entries.windows(2).all(|pair| pair[0].path < pair[1].path));
        assert!(entries.iter().all(|entry| is_static_path(entry.path)));
        assert!(entries.iter().all(|entry| index.find(entry.path) == Some(*entry)));
        let total = entries.iter().map(|entry| entry.len).sum::<u64>();
        assert_eq!(index.assets_total_bytes(), total);
    };
    for len in 0..valid.len() {
        check(&valid[..len]);
    }
    for at in 0..valid.len() {
        for flip in [0x01, 0x80, 0xFF] {
            let mut changed = valid.clone();
            changed[at] ^= flip;
            check(&changed);
        }
    }
    assert!(accepted > 0);
}

// Catches a count of files that only the encoder checks, after every file of the folder was read and hashed.
#[test]
fn a_folder_with_more_files_than_the_cap_is_refused_before_a_file_is_read() {
    let folder = std::env::temp_dir().join(format!("nak-pack-asset-count-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(folder.join(name), name).unwrap();
    }
    assert_eq!(AssetIndex::parse(&index_folder(&folder, 3).unwrap()).unwrap().len(), 3);
    let refused = index_folder(&folder, 2);
    assert!(
        matches!(
            refused,
            Err(AssetFolderError::Index(AssetIndexError::TooManyEntries(3)))
        ),
        "{refused:?}"
    );
    let _ = fs::remove_dir_all(&folder);
}

// Catches a prefix that stops short of the end of a file under its cap, where 32 MiB of metadata ahead of the scan
// pass the last doubling of the prefix and only the walk at the end of the file reaches the frame.
#[test]
fn a_jpeg_with_32_mib_of_metadata_ahead_of_its_scan_gets_its_size_from_the_walk_at_the_end_of_the_file() {
    let folder = std::env::temp_dir().join(format!("nak-pack-asset-prefix-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let segment = [&[0xFF, 0xEF, 0xFF, 0xFF][..], &[0x5A; 0xFFFD]].concat();
    let metadata = segment.repeat(512);
    let frame = [0xFF, 0xC0, 0, 11, 8, 0, 4, 0, 6, 1, 1, 0x11, 0];
    let scan = [0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0];
    let jpeg = [&[0xFF, 0xD8][..], &metadata, &frame, &scan, &[0xFF, 0xD9]].concat();
    fs::write(folder.join("deep.jpg"), &jpeg).unwrap();
    let mut chunk = vec![0; 4096];
    let summary = summarize_file(&folder.join("deep.jpg"), &mut chunk).unwrap();
    assert_eq!(summary.size, [6, 4]);
    assert_eq!(summary.len, jpeg.len() as u64);
    let _ = fs::remove_dir_all(&folder);
}

// Catches a walk that follows a link of a folder out of `root` or into a dot folder, skips a linked folder inside `root`,
// or runs without end through links that lead back up or to each other
#[test]
fn the_walk_lists_a_folder_behind_a_link_and_ends_at_links_that_leave_the_root_or_come_back() {
    let base = std::env::temp_dir().join(format!("nak-pack-asset-folder-links-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let folder = base.join("dist");
    for path in ["dist/a/b", "dist/.private", "outside"] {
        fs::create_dir_all(base.join(path)).unwrap();
        fs::write(base.join(path).join("note.txt"), path).unwrap();
    }
    link_folder(&base.join("outside"), &folder.join("away"));
    link_folder(&folder.join(".private"), &folder.join("hidden"));
    link_folder(&folder, &folder.join("a/root"));
    link_folder(&folder.join("a/b"), &folder.join("linked"));
    link_folder(&folder.join("a"), &folder.join("a/b/up"));
    let bytes = build_folder_index(&folder).unwrap();
    let index = AssetIndex::parse(&bytes).unwrap();
    let paths: Vec<_> = index.entries().map(|entry| entry.path).collect();
    assert_eq!(paths, ["/a/b/note.txt", "/linked/note.txt"]);
    let _ = fs::remove_dir_all(&base);
}

// Catches a walk that follows a link of a file out of `root` or into a dot folder, or skips one inside `root`
#[cfg(unix)]
#[test]
fn the_walk_follows_a_link_of_a_file_inside_the_folder_and_leaves_out_the_others() {
    use std::os::unix::fs::symlink;

    let base = std::env::temp_dir().join(format!("nak-pack-asset-links-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let folder = base.join("dist");
    fs::create_dir_all(folder.join("photos")).unwrap();
    fs::create_dir_all(folder.join(".private")).unwrap();
    fs::write(folder.join("photos/1.txt"), b"one").unwrap();
    fs::write(folder.join(".private/secret.txt"), b"secret").unwrap();
    fs::write(base.join("outside.txt"), b"outside").unwrap();
    symlink(folder.join("photos/1.txt"), folder.join("linked.txt")).unwrap();
    symlink(base.join("outside.txt"), folder.join("escape.txt")).unwrap();
    symlink(folder.join(".private/secret.txt"), folder.join("hidden.txt")).unwrap();
    let bytes = build_folder_index(&folder).unwrap();
    let index = AssetIndex::parse(&bytes).unwrap();
    let paths: Vec<_> = index.entries().map(|entry| entry.path).collect();
    assert_eq!(paths, ["/linked.txt", "/photos/1.txt"]);
    let _ = fs::remove_dir_all(&base);
}

// Writes the entries as they come, so a test reaches the checks of the parse that `encode_asset_index` keeps it from
fn write_raw_index(entries: &[AssetEntry<'_>]) -> Vec<u8> {
    let mut index = ASSET_INDEX_MAGIC.to_vec();
    index.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    let mut path_end = 0;
    for entry in entries {
        path_end += entry.path.len() as u32;
        index.extend_from_slice(&path_end.to_le_bytes());
        index.extend_from_slice(&entry.size[0].to_le_bytes());
        index.extend_from_slice(&entry.size[1].to_le_bytes());
        index.extend_from_slice(&entry.len.to_le_bytes());
        index.extend_from_slice(&entry.sha256);
    }
    for entry in entries {
        index.extend_from_slice(entry.path.as_bytes());
    }
    index
}
