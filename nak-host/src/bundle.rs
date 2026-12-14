//! The runtime slot that `nak-pack bundle` fills with the range of an appended app, and startup verification of that
//! app. A plain `nak` reads its slot from memory and does not open a file.

use std::borrow::Cow;
use std::cell::UnsafeCell;
use std::fs::File;
use std::io;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_pack::bundle_slot::{BUNDLE_SLOT_BYTES, BUNDLE_SLOT_VERSION, BundleSlot, build_plain_slot};
use nak_pack::one_file::{NakFile, OneFileAssets, read_nak_from_file};

use crate::os::install::read_exe_path;
use crate::sandbox::verify_nak;

const DAMAGED_TEXT: &str = "This program is damaged and cannot start. Download it again from its publisher.";
const EXE_SUFFIX: &str = ".exe";
const FALLBACK_NAME: &str = "app";
#[cfg(not(windows))]
const OWN_FILE_LINK: &str = "/proc/self/exe";

// @INVARIANT UnsafeCell places the slot in writable data and read_slot uses read_volatile, so the compiler reads the
// bytes nak-pack wrote into the binary without constant-folding the zeros of a plain build
static BUNDLE_SLOT: Slot = Slot(UnsafeCell::new(build_plain_slot()));

/// The app of a bundle, verified at start and held for the whole run, with the assets that stay in the file of the
/// program.
pub(crate) struct BundleApp {
    pub(crate) image: Vec<u8>,
    pub(crate) assets: Option<Arc<OneFileAssets>>,
    pub(crate) title: String,
}

pub(crate) enum BundleStart {
    Plain,
    Bundle(BundleApp),
    /// The text of the failure, which every start of the program shows.
    Damaged(String),
}

pub(crate) fn read_bundle_start() -> BundleStart {
    read_bundle_start_from(read_slot(), open_own_file)
}

/// Reads the app that lies in `file` from `offset` for `len` bytes and verifies its image. A range that does not hold
/// a whole app, or that leaves out the assets its image signs, gives the damaged text, and an image that does not
/// verify gives the reason.
pub(crate) fn read_bundle_app(file: File, offset: u64, len: u64) -> Result<BundleApp, String> {
    let NakFile { image, assets } = read_nak_from_file(file, offset, len).map_err(|_| DAMAGED_TEXT.to_owned())?;
    let verified =
        verify_nak(&image).map_err(|error| format!("The app inside this program does not verify, {error}."))?;
    if verified.asset_index().is_some() && assets.is_none() {
        return Err(DAMAGED_TEXT.to_owned());
    }
    let title = match verified.title() {
        Some(title) if !title.is_empty() => title.to_owned(),
        _ => format_exe_stem().into_owned(),
    };
    Ok(BundleApp {
        image,
        assets: assets.map(Arc::new),
        title,
    })
}

pub(crate) fn format_exe_stem() -> Cow<'static, str> {
    let name = (read_exe_path().ok()).and_then(Path::file_name).unwrap_or_default();
    Cow::Owned(format_exe_name(&name.to_string_lossy()))
}

fn read_bundle_start_from(slot: BundleSlot, open_file: impl FnOnce() -> io::Result<File>) -> BundleStart {
    if slot.slot_version == BUNDLE_SLOT_VERSION && slot.is_plain() {
        return BundleStart::Plain;
    }
    if slot.slot_version != BUNDLE_SLOT_VERSION || slot.payload_len == 0 {
        return BundleStart::Damaged(DAMAGED_TEXT.to_owned());
    }
    let app = open_file()
        .map_err(|_| DAMAGED_TEXT.to_owned())
        .and_then(|file| read_bundle_app(file, slot.payload_offset, slot.payload_len));
    match app {
        Ok(app) => BundleStart::Bundle(app),
        Err(text) => BundleStart::Damaged(text),
    }
}

/// Formats an executable file name as a fallback title, stripping `.exe` on Windows regardless of letter case while
/// keeping every other dot so `infiltrator-0.1.0` keeps its version, and dropping characters forbidden in a title.
fn format_exe_name(file_name: &str) -> String {
    let at = file_name.len().saturating_sub(EXE_SUFFIX.len());
    let has_suffix = cfg!(windows)
        && file_name
            .get(at..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(EXE_SUFFIX));
    let stem = if has_suffix {
        file_name.get(..at).unwrap_or_default()
    } else {
        file_name
    };
    let name: String = stem.chars().filter(|&ch| !is_forbidden_metadata_char(ch)).collect();
    if name.is_empty() {
        FALLBACK_NAME.to_owned()
    } else {
        name
    }
}

struct Slot(UnsafeCell<[u8; BUNDLE_SLOT_BYTES]>);

// @SAFETY The program does not write the slot while it runs, so every thread reads the bytes the file brought
unsafe impl Sync for Slot {}

fn read_slot() -> BundleSlot {
    // @SAFETY BUNDLE_SLOT is a static aligned and valid for 40 bytes, and the process does not write to it at run time
    let bytes = unsafe { ptr::read_volatile(BUNDLE_SLOT.0.get()) };
    BundleSlot::parse(&bytes)
}

#[cfg(windows)]
fn open_own_file() -> io::Result<File> {
    let path = read_exe_path().map_err(io::Error::other)?;
    File::open(path)
}

// After a replacement of the file the path of `current_exe` ends in ` (deleted)`, while the link of the process still
// opens the file that runs
#[cfg(not(windows))]
fn open_own_file() -> io::Result<File> {
    let file = File::open(OWN_FILE_LINK)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("the program does not run from a regular file"))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};

    use sha2::{Digest, Sha256};

    use nak_pack::asset_index::{AssetEntry, encode_asset_index};
    use nak_pack::bundle_slot::{BUNDLE_SLOT_VERSION, BundleSlot, build_plain_slot};

    use super::{BundleStart, DAMAGED_TEXT, format_exe_name, format_exe_stem, read_bundle_start_from};
    use crate::data_dir::tests::TempDir;
    use crate::sandbox::test_support::{add_asset_index_record, counted_loop_image};

    const FILLER_BYTES: usize = 300;
    const NOTE: &[u8] = b"a note of the bundled app";

    // Catches a slot of another version or with an offset and a zero length that starts as a plain nak, a plain slot
    // that opens the file of the program, a range of other bytes reported as an app that does not verify, an app whose
    // signed assets are cut off that opens without them, and an app without a title named other than its exe
    #[test]
    fn a_slot_starts_plain_only_as_nak_builds_it_and_every_other_slot_is_damaged() {
        let dir = TempDir::create("bundle-slot-start");
        let plain = BundleSlot::parse(&build_plain_slot());
        let unopened = || -> std::io::Result<File> { panic!("a plain or damaged slot does not open a file") };
        assert!(matches!(read_bundle_start_from(plain, unopened), BundleStart::Plain));
        let slot = |slot_version: u32, payload_offset: u64, payload_len: u64| BundleSlot {
            slot_version,
            payload_offset,
            payload_len,
            ..plain
        };
        for damaged in [slot(BUNDLE_SLOT_VERSION + 1, 0, 0), slot(BUNDLE_SLOT_VERSION, 5, 0)] {
            assert!(matches!(
                read_bundle_start_from(damaged, unopened),
                BundleStart::Damaged(text) if text == DAMAGED_TEXT
            ));
        }

        let index = encode_asset_index(&[AssetEntry {
            path: "/notes.txt",
            len: NOTE.len() as u64,
            sha256: Sha256::digest(NOTE).into(),
            size: [0, 0],
        }])
        .unwrap();
        let image = add_asset_index_record(&counted_loop_image(1), &index);
        let exe = dir.path.join("app.exe");
        fs::write(&exe, [&[0x90; FILLER_BYTES][..], &image].concat()).unwrap();
        let open = || File::open(&exe);
        let offset = FILLER_BYTES as u64;
        let cut = read_bundle_start_from(slot(BUNDLE_SLOT_VERSION, offset, image.len() as u64), open);
        assert!(matches!(cut, BundleStart::Damaged(text) if text == DAMAGED_TEXT));
        let other_bytes = read_bundle_start_from(slot(BUNDLE_SLOT_VERSION, 1, image.len() as u64), open);
        assert!(matches!(other_bytes, BundleStart::Damaged(text) if text == DAMAGED_TEXT));
        let plain_image = counted_loop_image(1);
        fs::write(&exe, [&[0x90; FILLER_BYTES][..], &plain_image].concat()).unwrap();
        let whole = read_bundle_start_from(slot(BUNDLE_SLOT_VERSION, offset, plain_image.len() as u64), open);
        let BundleStart::Bundle(app) = whole else {
            panic!("a whole app in the range starts as a bundle");
        };
        assert!(app.image == plain_image && app.assets.is_none());
        assert_eq!(app.title, format_exe_stem());
    }

    // Catches a title that cuts the version of a Linux bundle at its last dot, keeps `.exe` on Windows or cuts it on
    // Linux, carries a BiDi override into the title bar, or comes out empty
    #[test]
    fn the_title_of_a_bundle_from_its_file_name_keeps_its_dots_and_has_a_word() {
        assert_eq!(format_exe_name("infiltrator-0.1.0"), "infiltrator-0.1.0");
        assert_eq!(format_exe_name("Hello\u{202E}.txt"), "Hello.txt");
        assert_eq!(format_exe_name(""), "app");
        let [named, bare] = if cfg!(windows) {
            ["Hello", "app"]
        } else {
            ["Hello.EXE", ".exe"]
        };
        assert_eq!(format_exe_name("Hello.EXE"), named);
        assert_eq!(format_exe_name(".exe"), bare);
        assert_eq!(format_exe_name("é.ex"), "é.ex");
        let several_bytes = if cfg!(windows) {
            ["Ωμέγα", "日本語", "🙂"]
        } else {
            ["Ωμέγα.exe", "日本語.Exe", "🙂.EXE"]
        };
        for (name, title) in ["Ωμέγα.exe", "日本語.Exe", "🙂.EXE"].into_iter().zip(several_bytes) {
            assert_eq!(format_exe_name(name), title);
        }
    }
}
