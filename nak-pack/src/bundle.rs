use std::env;
use std::fs::{self, File, OpenOptions};
use std::hint;
use std::io::{self, BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use memchr::memmem;
use sha2::{Digest, Sha256};

use nak_pack::asset_index::{ASSET_INDEX_FILE_SUFFIX, VerifiedAssetIndex, read_asset_index_file};
use nak_pack::bundle_slot::{
    BUNDLE_MAGIC_MASK, BUNDLE_SLOT_BYTES, BUNDLE_SLOT_VERSION, BundleSlot, unmask_bundle_magic, write_payload_range,
};
use nak_pack::one_file::{NakFile, OneFileAssets};
use nak_pack::{VerifiedImage, verify_image};

use crate::{
    COPY_CHUNK_BYTES, build_partial_path, find_asset_file, format_verify_error, read_file, read_nak,
    write_one_file_payload,
};

/// Windows starts a PE of 4,284,229,872 bytes and refuses one of 4,305,704,712, and the signatures after the app need
/// room.
pub(crate) const MAX_PE_BUNDLE_BYTES: u64 = u32::MAX as u64 - 64 * 1024;
#[cfg(windows)]
const RUNTIME_NAME: &str = "nak.exe";
#[cfg(not(windows))]
const RUNTIME_NAME: &str = "nak";
const PE_SIGNATURE: &[u8; 4] = b"PE\0\0";
const PE_HEADER_POINTER_AT: usize = 0x3C;
const COFF_HEADER_BYTES: usize = 20;
const OPTIONAL_HEADER_LEN_AT: usize = 16;
const PE32_MAGIC: u16 = 0x10B;
const PE32_PLUS_MAGIC: u16 = 0x20B;
const CHECKSUM_AT: usize = 64;
const PE32_DIRECTORIES_AT: usize = 96;
const PE32_PLUS_DIRECTORIES_AT: usize = 112;
const CERTIFICATE_DIRECTORY: usize = 4;
const DIRECTORY_BYTES: usize = 8;
#[cfg(unix)]
const PE_MODE: u32 = 0o644;
#[cfg(unix)]
const ELF_MODE: u32 = 0o755;

pub(crate) struct Bundle {
    pub(crate) app: PathBuf,
    pub(crate) out: PathBuf,
    pub(crate) assets: Option<PathBuf>,
    pub(crate) runtime: Option<PathBuf>,
}

pub(crate) fn write_bundle(bundle: &Bundle) -> Result<String, String> {
    let runtime_path = find_runtime(bundle.runtime.as_deref())?;
    if bundle.out.is_dir() {
        return Err(format!("--out {} is a folder", bundle.out.display()));
    }
    let mut runtime = read_file(&runtime_path).map_err(|e| format!("cannot read {}: {e}", runtime_path.display()))?;
    refuse_input_as_out(&bundle.out, &bundle.app, "the app")?;
    refuse_input_as_out(&bundle.out, &runtime_path, "the runtime")?;
    if let Some(folder) = &bundle.assets {
        let index = bundle
            .app
            .with_extension(ASSET_INDEX_FILE_SUFFIX.trim_start_matches('.'));
        refuse_input_as_out(&bundle.out, &index, "the asset index")?;
        refuse_out_in_assets(&bundle.out, folder)?;
    }
    let payload = read_payload(&bundle.app, bundle.assets.as_deref())?;
    let runtime_len = runtime.len() as u64;
    let pe = find_pe_fields(&runtime);
    let slot = find_slot(&mut runtime, &runtime_path, payload.abi_version, &bundle.app)?;
    let Ok(pe) = pe else {
        return Err(format!(
            "{} starts as a PE whose headers do not parse, so it is a damaged runtime",
            runtime_path.display()
        ));
    };
    if pe.is_some_and(|pe| pe.has_certificate_table) {
        return Err(format!(
            "{} carries an Authenticode signature, which a bundle cannot keep, so pass an unsigned nak with --runtime \
             <file>",
            runtime_path.display()
        ));
    }
    check_bundle_len(runtime_len, payload.len, pe.is_some())?;
    write_payload_range(slot, runtime_len, payload.len);
    if let Some(checksum) = pe.and_then(|pe| runtime.get_mut(pe.checksum_at..pe.checksum_at + 4)) {
        checksum.fill(0);
    }
    write_through_partial(&bundle.out, pe.is_some(), |out| {
        out.write_all(&runtime)
            .map_err(|e| format!("cannot write {}: {e}", bundle.out.display()))?;
        payload.write(out, &bundle.out)
    })?;
    Ok(format!(
        "wrote {} ({} bytes, {} of the runtime {} and {} of the app {})",
        bundle.out.display(),
        runtime_len + payload.len,
        runtime_len,
        runtime_path.display(),
        payload.len,
        bundle.app.display()
    ))
}

pub(crate) fn check_bundle_len(runtime_len: u64, payload_len: u64, is_pe: bool) -> Result<(), String> {
    let total = runtime_len.checked_add(payload_len);
    match total {
        Some(total) if !is_pe || total <= MAX_PE_BUNDLE_BYTES => Ok(()),
        _ => Err(format!(
            "the bundle would be {} bytes, past the {MAX_PE_BUNDLE_BYTES} bytes that a PE holds with room for its \
             signatures",
            total.map_or_else(|| "more than 2^64".to_owned(), |total| total.to_string())
        )),
    }
}

struct Payload {
    kind: PayloadKind,
    abi_version: u16,
    len: u64,
}

enum PayloadKind {
    Image(Vec<u8>),
    OneFile {
        image: Vec<u8>,
        assets: OneFileAssets,
    },
    Folder {
        image: Vec<u8>,
        index: VerifiedAssetIndex,
        folder: PathBuf,
    },
}

impl Payload {
    fn write(&self, out: &mut impl Write, out_path: &Path) -> Result<(), String> {
        let cannot_write = |e: io::Error| format!("cannot write {}: {e}", out_path.display());
        match &self.kind {
            PayloadKind::Image(image) => out.write_all(image).map_err(cannot_write),
            PayloadKind::OneFile { image, assets } => {
                out.write_all(image).map_err(cannot_write)?;
                out.write_all(assets.index_bytes()).map_err(cannot_write)?;
                copy_checked_assets(out, assets, out_path)
            }
            PayloadKind::Folder { image, index, folder } => {
                write_one_file_payload(out, image, index.bytes(), index.index(), folder, out_path)
            }
        }
    }
}

#[derive(Copy, Clone)]
struct PeFields {
    checksum_at: usize,
    has_certificate_table: bool,
}

fn find_runtime(named: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(named) = named {
        return Ok(named.to_path_buf());
    }
    let beside = env::current_exe()
        .map_err(|e| format!("cannot find the folder of nak-pack, so pass a nak with --runtime <file>: {e}"))?
        .with_file_name(RUNTIME_NAME);
    if beside.is_file() {
        Ok(beside)
    } else {
        Err(format!(
            "{} is missing beside nak-pack, so pass a nak with --runtime <file>",
            beside.display()
        ))
    }
}

fn refuse_input_as_out(out: &Path, input: &Path, what: &str) -> Result<(), String> {
    let (Ok(out_file), Ok(input_file)) = (fs::canonicalize(out), fs::canonicalize(input)) else {
        return Ok(());
    };
    if out_file == input_file {
        return Err(format!("--out {} names {what}, which bundle reads", out.display()));
    }
    Ok(())
}

fn read_payload(app: &Path, assets: Option<&Path>) -> Result<Payload, String> {
    let NakFile {
        image,
        assets: one_file,
    } = read_nak(app)?;
    let VerifiedImage { envelope, .. } = verify_image(&image).map_err(|e| format_verify_error(app, e))?;
    let abi_version = envelope.header.abi_version;
    let record = envelope.asset_index;
    let image_len = image.len() as u64;
    let (kind, len) = match (one_file, record, assets) {
        (Some(_), _, Some(folder)) => {
            return Err(format!(
                "--assets {} goes with a bare .nak, and {} is a one file that holds its assets",
                folder.display(),
                app.display()
            ));
        }
        (Some(assets), _, None) => {
            let lens = [assets.index_bytes().len() as u64, assets.index().assets_total_bytes()];
            let len = add_payload_lens(app, image_len, lens)?;
            (PayloadKind::OneFile { image, assets }, len)
        }
        (None, Some(record), Some(folder)) => {
            if !folder.is_dir() {
                return Err(format!("--assets {} is not a folder", folder.display()));
            }
            let index = read_asset_index_file(app, &record).map_err(|e| format!("{}: {e}", app.display()))?;
            let parsed = index.index();
            let lens = [index.bytes().len() as u64, parsed.assets_total_bytes()];
            let len = add_payload_lens(app, image_len, lens)?;
            for entry in parsed.entries() {
                find_asset_file(folder, entry.path)?;
            }
            let kind = PayloadKind::Folder {
                image,
                index,
                folder: folder.to_path_buf(),
            };
            (kind, len)
        }
        (None, Some(_), None) => {
            return Err(format!(
                "{} signs an asset index, so bundle needs --assets <folder> with the files it packed",
                app.display()
            ));
        }
        (None, None, Some(folder)) => {
            return Err(format!(
                "--assets {} goes with an app that signs an asset index, and {} does not sign one",
                folder.display(),
                app.display()
            ));
        }
        (None, None, None) => (PayloadKind::Image(image), image_len),
    };
    Ok(Payload { kind, abi_version, len })
}

fn add_payload_lens(app: &Path, image_len: u64, lens: [u64; 2]) -> Result<u64, String> {
    (lens.into_iter()).try_fold(image_len, u64::checked_add).ok_or_else(|| {
        format!(
            "the assets that {} signs take more bytes than a file holds",
            app.display()
        )
    })
}

// The parent folders of an `--out` that does not exist yet are compared, since the bundle is created there
fn refuse_out_in_assets(out: &Path, folder: &Path) -> Result<(), String> {
    let Ok(canon_folder) = fs::canonicalize(folder) else {
        return Ok(());
    };
    let mut existing = out;
    let mut missing = Vec::new();
    let canon_out = loop {
        if let Ok(canon) = fs::canonicalize(existing) {
            break missing.iter().rev().fold(canon, |path: PathBuf, part| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
            }
            _ => return Ok(()),
        }
    };
    if canon_out.starts_with(&canon_folder) {
        return Err(format!(
            "--out {} lies inside --assets {}, where the bundle would replace an asset or join the assets of the \
             next pack",
            out.display(),
            folder.display()
        ));
    }
    Ok(())
}

// The needle is unmasked at run time from a mask the compiler cannot see, so the file of nak-pack does not hold the
// magic
fn find_slot<'r>(
    runtime: &'r mut [u8],
    runtime_path: &Path,
    abi_version: u16,
    app: &Path,
) -> Result<&'r mut [u8; BUNDLE_SLOT_BYTES], String> {
    let magic = unmask_bundle_magic(hint::black_box(BUNDLE_MAGIC_MASK));
    let mut hits = memmem::find_iter(runtime, &magic);
    let Some(slot_at) = hits.next() else {
        return Err(format!(
            "{} does not hold the slot of a bundle, so it is a nak older than bundles or another program",
            runtime_path.display()
        ));
    };
    if hits.next().is_some() {
        return Err(format!(
            "{} holds the magic of the slot more than once",
            runtime_path.display()
        ));
    }
    let bytes = (runtime.get_mut(slot_at..))
        .and_then(<[u8]>::first_chunk_mut::<BUNDLE_SLOT_BYTES>)
        .ok_or_else(|| format!("{} ends inside its slot", runtime_path.display()))?;
    let slot = BundleSlot::parse(&*bytes);
    if slot.slot_version != BUNDLE_SLOT_VERSION {
        return Err(format!(
            "{} has a slot of version {}, and this nak-pack writes version {BUNDLE_SLOT_VERSION}",
            runtime_path.display(),
            slot.slot_version
        ));
    }
    if !slot.is_plain() {
        return Err(format!(
            "{} is a bundle already, so pass a plain nak with --runtime <file>",
            runtime_path.display()
        ));
    }
    if !(slot.min_abi_version..=slot.max_abi_version).contains(&abi_version) {
        return Err(format!(
            "{} was built for ABI version {abi_version}, and {} runs versions {} to {}",
            app.display(),
            runtime_path.display(),
            slot.min_abi_version,
            slot.max_abi_version
        ));
    }
    Ok(bytes)
}

// A file that starts with MZ is a PE to Windows, so one whose headers do not parse is a damaged runtime
fn find_pe_fields(bytes: &[u8]) -> Result<Option<PeFields>, ()> {
    if !bytes.starts_with(b"MZ") {
        return Ok(None);
    }
    parse_pe_fields(bytes).map(Some).ok_or(())
}

fn parse_pe_fields(bytes: &[u8]) -> Option<PeFields> {
    let pe_at = u32::from_le_bytes(*bytes.get(PE_HEADER_POINTER_AT..)?.first_chunk()?) as usize;
    if bytes.get(pe_at..)?.first_chunk::<4>()? != PE_SIGNATURE {
        return None;
    }
    let coff_at = pe_at.checked_add(PE_SIGNATURE.len())?;
    let optional_len_at = coff_at.checked_add(OPTIONAL_HEADER_LEN_AT)?;
    let optional_len = u16::from_le_bytes(*bytes.get(optional_len_at..)?.first_chunk()?) as usize;
    let optional_at = coff_at.checked_add(COFF_HEADER_BYTES)?;
    // @SECURITY A PE with fewer data directories puts its section headers where directory 4 would be, so the reads stop
    // at the length of the optional header
    let optional = bytes.get(optional_at..optional_at.checked_add(optional_len)?)?;
    let directories_at = match u16::from_le_bytes(*optional.first_chunk()?) {
        PE32_MAGIC => PE32_DIRECTORIES_AT,
        PE32_PLUS_MAGIC => PE32_PLUS_DIRECTORIES_AT,
        _ => return None,
    };
    let count_at = directories_at - 4;
    let directory_count = u32::from_le_bytes(*optional.get(count_at..)?.first_chunk()?) as usize;
    let has_certificate_table = if directory_count > CERTIFICATE_DIRECTORY {
        let entry_at = directories_at + CERTIFICATE_DIRECTORY * DIRECTORY_BYTES;
        let entry = optional.get(entry_at..)?.first_chunk::<DIRECTORY_BYTES>()?;
        entry.iter().any(|&byte| byte != 0)
    } else {
        false
    };
    optional.get(CHECKSUM_AT..CHECKSUM_AT + 4)?;
    Some(PeFields {
        checksum_at: optional_at + CHECKSUM_AT,
        has_certificate_table,
    })
}

fn copy_checked_assets(out: &mut impl Write, assets: &OneFileAssets, out_path: &Path) -> Result<(), String> {
    let mut chunk = vec![0; COPY_CHUNK_BYTES];
    for (path, asset) in assets.assets() {
        let mut hasher = Sha256::new();
        let mut done = 0;
        while done < asset.len {
            let len = (asset.len - done).min(chunk.len() as u64) as usize;
            let bytes = chunk.get_mut(..len).unwrap_or_default();
            (assets.read_exact_at(asset.offset + done, bytes)).map_err(|e| format!("cannot read {path}: {e}"))?;
            hasher.update(&*bytes);
            out.write_all(bytes)
                .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
            done += len as u64;
        }
        if hasher.finalize()[..] != asset.sha256[..] {
            return Err(format!(
                "the bytes of {path} differ from its entry in the index the image signs"
            ));
        }
    }
    Ok(())
}

// A PE is opened by its loader without an exec bit, while an ELF needs one to run
fn write_through_partial(
    out_path: &Path,
    is_pe: bool,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<(), String>,
) -> Result<(), String> {
    let partial_path = build_partial_path(out_path);
    let cannot_write = |e: io::Error| format!("cannot write {}: {e}", out_path.display());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(if is_pe { PE_MODE } else { ELF_MODE });
    #[cfg(not(unix))]
    let _ = is_pe;
    let written = options.open(&partial_path).map_err(cannot_write).and_then(|file| {
        let mut out = BufWriter::new(file);
        write(&mut out)?;
        out.into_inner()
            .map_err(|e| cannot_write(e.into_error()))?
            .sync_all()
            .map_err(cannot_write)?;
        fs::rename(&partial_path, out_path).map_err(cannot_write)
    });
    if written.is_err() {
        let _ = fs::remove_file(&partial_path);
    }
    written
}
