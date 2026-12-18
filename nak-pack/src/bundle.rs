use std::env;
use std::fs::{self, File, OpenOptions};
use std::hint;
use std::io::{self, BufWriter, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use editpe::constants::{
    RT_GROUP_ICON, RT_ICON, VS_FILE_DESCRIPTION, VS_INTERNAL_NAME, VS_ORIGINAL_FILENAME, VS_PRODUCT_NAME,
};
use editpe::types::SectionHeader;
use editpe::{DataDirectoryType, Image, ImageWriteError, ResourceDirectory, ResourceEntry, ResourceEntryName};
use memchr::memmem;
use sha2::{Digest, Sha256};

use nak_pack::VerifiedImage;
use nak_pack::asset_index::{ASSET_INDEX_FILE_SUFFIX, VerifiedAssetIndex, read_asset_index_file};
use nak_pack::bundle_slot::{
    BUNDLE_MAGIC_MASK, BUNDLE_SLOT_BYTES, BUNDLE_SLOT_VERSION, BundleSlot, format_exe_name, unmask_bundle_magic,
    write_payload_range,
};
use nak_pack::one_file::{NakFile, OneFileAssets};

use crate::{
    COPY_CHUNK_BYTES, build_partial_path, find_asset_file, open_asset_file, read_file, read_nak, verify_app_image,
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
const APP_ICON_GROUP: u32 = 1;
const FILE_ICON_GROUP: u32 = 2;
const ICON_GROUP_KIND: u16 = 1;
const GROUP_HEADER_BYTES: usize = 6;
const GROUP_ENTRY_BYTES: usize = 14;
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
    let pe = find_pe_fields(&runtime);
    find_slot(&mut runtime, &runtime_path, payload.abi_version, &bundle.app)?;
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
    if pe.is_some() {
        let out_name = bundle.out.file_name().unwrap_or_default().to_string_lossy();
        runtime = write_app_resources(runtime, &runtime_path, payload.title.as_deref(), &out_name)?;
        if memmem::find_iter(&runtime, &unmask_bundle_magic(hint::black_box(BUNDLE_MAGIC_MASK))).count() > 1 {
            return Err(format!(
                "the title of {} or the file name of --out {} puts the magic of the slot into the version info of the \
                 bundle, so change the one that holds it",
                bundle.app.display(),
                bundle.out.display()
            ));
        }
    }
    let pe = match (pe, find_pe_fields(&runtime)) {
        (Some(_), Ok(Some(edited))) => Some(edited),
        (None, _) => None,
        (Some(_), _) => {
            return Err(format!(
                "rewriting the resources of {} left PE headers that do not parse",
                runtime_path.display()
            ));
        }
    };
    let runtime_len = runtime.len() as u64;
    check_bundle_len(runtime_len, payload.len, pe.is_some())?;
    let slot = find_slot(&mut runtime, &runtime_path, payload.abi_version, &bundle.app)?;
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
    title: Option<String>,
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
                let open = |path: &str| open_asset_file(folder, path);
                write_one_file_payload(out, image, index.bytes(), index.index(), open, out_path)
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
    let VerifiedImage { envelope, .. } = verify_app_image(app, &image)?;
    let abi_version = envelope.header.abi_version;
    let title = envelope.title.filter(|title| !title.is_empty()).map(str::to_owned);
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
    Ok(Payload {
        kind,
        abi_version,
        len,
        title,
    })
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

fn write_app_resources(
    runtime: Vec<u8>,
    runtime_path: &Path,
    title: Option<&str>,
    out_name: &str,
) -> Result<Vec<u8>, String> {
    let damaged = || {
        format!(
            "{} holds resources that do not parse, so it is a damaged runtime",
            runtime_path.display()
        )
    };
    let not_nak = |what: &str| {
        format!(
            "{} is a PE without {what}, so it is not a nak runtime",
            runtime_path.display()
        )
    };
    let cannot_rewrite = || {
        format!(
            "{} holds resources that this nak-pack cannot rewrite safely, so pass another nak with --runtime <file>",
            runtime_path.display()
        )
    };
    let mut image = Image::parse(runtime).map_err(|_| damaged())?;
    let Some(mut resources) = image.resource_directory().cloned() else {
        return Err(not_nak("resources"));
    };
    let section = check_resource_section(&image).ok_or_else(damaged)?;
    let mut info = (resources.get_version_info().map_err(|_| damaged())?)
        .filter(|info| !info.strings.is_empty())
        .ok_or_else(|| not_nak("the version strings of nak"))?;
    let kept_icons = match read_icon_ids(&resources, APP_ICON_GROUP) {
        Ok(Some(ids)) if ids.iter().all(|&id| has_icon(&resources, id)) => ids,
        _ => return Err(not_nak("icon group 1 and its icons")),
    };
    let file_icons = read_icon_ids(&resources, FILE_ICON_GROUP).map_err(|()| damaged())?;
    if let Some(ids) = file_icons {
        let root = resources.root_mut();
        if let Some(groups) = root
            .get_mut(ResourceEntryName::ID(u32::from(RT_GROUP_ICON)))
            .and_then(ResourceEntry::as_table_mut)
        {
            groups.remove(ResourceEntryName::ID(FILE_ICON_GROUP));
        }
        if let Some(icons) = root
            .get_mut(ResourceEntryName::ID(u32::from(RT_ICON)))
            .and_then(ResourceEntry::as_table_mut)
        {
            for id in ids.iter().filter(|id| !kept_icons.contains(id)) {
                icons.remove(ResourceEntryName::ID(*id));
            }
        }
    }
    let internal_name = format_exe_name(out_name, true);
    let title = title.map_or_else(|| internal_name.clone(), str::to_owned);
    let strings = [
        (VS_FILE_DESCRIPTION, &title),
        (VS_PRODUCT_NAME, &title),
        (VS_INTERNAL_NAME, &internal_name),
        (VS_ORIGINAL_FILENAME, &format_exe_name(out_name, false)),
    ];
    for table in &mut info.strings {
        for (key, text) in strings {
            table.strings.insert(key.to_owned(), text.clone());
        }
    }
    // @WORKAROUND editpe 0.2.4 `set_version_info` adds language 1033 under the first name of the version info and keeps
    // the language 0 entry that the build script of nak writes, so Windows would find two version infos.
    // Remove once `set_version_info` replaces every language of that name
    resources.remove_version_info().map_err(|_| damaged())?;
    resources.set_version_info(&info).map_err(|_| damaged())?;
    if breaks_following_sections(&image, &section, resources.size()) {
        return Err(cannot_rewrite());
    }
    match image.set_resource_directory(resources) {
        Ok(_) => Ok(image.data().to_vec()),
        Err(ImageWriteError::NotEnoughSpaceInHeader) => Err(cannot_rewrite()),
        Err(_) => Err(damaged()),
    }
}

struct ResourceSection {
    header: SectionHeader,
    directory_size: u32,
}

// @WORKAROUND editpe 0.2.4 `set_resource_directory` cuts a new directory to the old raw size of a last `.rsrc` when
// the new size lies above the raw size and at most at the old directory size. With a zero raw pointer it reaches the
// unwrap of the last section, or drops the resource data from the new image when another section has raw data.
// Remove once `set_resource_directory` checks the resource section before it writes
fn check_resource_section(image: &Image<'_>) -> Option<ResourceSection> {
    let directory_size = image.data_directory(DataDirectoryType::ResourceTable)?.size;
    let header = *image.section_header_for_data_directory(DataDirectoryType::ResourceTable)?;
    let (raw_at, raw_len) = (header.pointer_to_raw_data, header.size_of_raw_data);
    (raw_at != 0 && directory_size <= raw_len).then_some(ResourceSection { header, directory_size })
}

// @WORKAROUND editpe 0.2.4 `set_resource_directory` reuses `.rsrc` for a new directory larger than the old one when
// its aligned size fits the raw size or `.rsrc` ends last in the file. It then sets the raw size to that aligned size,
// which shifts the bytes of the sections after a `.rsrc` that does not end last, and the virtual size to the new size,
// which Windows refuses as a bad exe once it crosses the address of a section above.
// Remove once `set_resource_directory` moves the sections after a resized `.rsrc`.
// Breaks if `set_resource_directory` changes when it reuses `.rsrc`, which can shift a later section
fn breaks_following_sections(image: &Image<'_>, section: &ResourceSection, new_size: u32) -> bool {
    if new_size <= section.directory_size {
        return false;
    }
    let end_of = |at: u32, len: u32| u64::from(at) + u64::from(len);
    let header = &section.header;
    let raw_len = u64::from(header.size_of_raw_data);
    let rsrc_end = end_of(header.pointer_to_raw_data, header.size_of_raw_data);
    let last_end = (image.section_table().iter())
        .filter(|other| other.size_of_raw_data > 0 && other.pointer_to_raw_data > 0)
        .map(|other| end_of(other.pointer_to_raw_data, other.size_of_raw_data))
        .max()
        .unwrap_or(rsrc_end);
    let ends_last = rsrc_end == last_end;
    let alignment = u64::from(image.windows_header().file_alignment()).max(1);
    let aligned = u64::from(new_size).div_ceil(alignment) * alignment;
    if !ends_last && aligned > raw_len {
        return false;
    }
    let virtual_end = end_of(header.virtual_address, new_size);
    let crosses = (image.section_table().iter())
        .any(|other| other.virtual_address > header.virtual_address && u64::from(other.virtual_address) < virtual_end);
    crosses || (!ends_last && aligned < raw_len)
}

// The icon ids of an icon group, a `GRPICONDIR` of type 1 with entries of 14 bytes that end in the id. `Ok(None)` for
// a group the runtime does not hold, and `Err` for one whose bytes do not hold its entries
fn read_icon_ids(resources: &ResourceDirectory, group: u32) -> Result<Option<Vec<u32>>, ()> {
    let Some(groups) = resources.root().get(ResourceEntryName::ID(u32::from(RT_GROUP_ICON))) else {
        return Ok(None);
    };
    let Some(languages) = groups.as_table().ok_or(())?.get(ResourceEntryName::ID(group)) else {
        return Ok(None);
    };
    let languages = languages.as_table().ok_or(())?;
    let first = languages.entries().into_iter().next().ok_or(())?;
    let bytes = languages.get(first).and_then(ResourceEntry::as_data).ok_or(())?.data();
    let [_, _, kind_low, kind_high, count_low, count_high] = *bytes.first_chunk::<GROUP_HEADER_BYTES>().ok_or(())?;
    let count = usize::from(u16::from_le_bytes([count_low, count_high]));
    if u16::from_le_bytes([kind_low, kind_high]) != ICON_GROUP_KIND || count == 0 {
        return Err(());
    }
    let entries = bytes
        .get(GROUP_HEADER_BYTES..GROUP_HEADER_BYTES + count * GROUP_ENTRY_BYTES)
        .ok_or(())?;
    let ids = (entries.as_chunks::<GROUP_ENTRY_BYTES>().0.iter())
        .map(|entry| {
            entry
                .last_chunk::<2>()
                .map_or(0, |id| u32::from(u16::from_le_bytes(*id)))
        })
        .collect();
    Ok(Some(ids))
}

fn has_icon(resources: &ResourceDirectory, id: u32) -> bool {
    (resources.root().get(ResourceEntryName::ID(u32::from(RT_ICON))))
        .and_then(ResourceEntry::as_table)
        .and_then(|icons| icons.get(ResourceEntryName::ID(id)))
        .and_then(ResourceEntry::as_table)
        .is_some_and(|languages| {
            (languages.entries().into_iter())
                .filter_map(|language| languages.get(language).and_then(ResourceEntry::as_data))
                .any(|data| !data.data().is_empty())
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
