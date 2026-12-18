#![warn(clippy::indexing_slicing)]

extern crate alloc;

mod build;
mod bundle;
mod json;
mod site_pack;

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::iter::Peekable;
use std::net::{Ipv4Addr, Ipv6Addr};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};
use std::vec;

use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};

use nak_abi::delegation::{DelegationSan, MAX_DELEGATION_SANS, NO_EXPIRATION_SECS, validate_dns_name};
use nak_abi::nak_file::{
    BUILD_ID_BYTES, MAX_ASSET_INDEX_BYTES, MAX_DESCRIPTION_BYTES, MAX_SYM_BYTES, MAX_TITLE_BYTES, MetadataTextError,
    NAK_FILE_SUFFIX, NakEnvelope, SYM_FILE_SUFFIX, find_symbols, validate_metadata_str,
};
use nak_abi::rotation::{has_chain_key, holds_local_viewer_key};
use nak_abi::update::{
    ENDORSEMENT_BYTES, MAX_CHANGELOG_BYTES, MAX_UPDATE_FILE_BYTES, MAX_UPDATE_TARGETS, ReleaseVersion,
    UpdateEndorsement, UpdateError,
};
use nak_pack::asset_index::{ASSET_INDEX_FILE_SUFFIX, AssetIndex, build_folder_index, verify_asset_index};
use nak_pack::one_file::{NakFile, NakFileError, read_nak_file};
use nak_pack::site::{open_regular_file, resolve_site_file};
use nak_pack::{
    PackOptions, Packed, PublisherKeyFile, UpdateBuildError, UpdateFile, VerifiedImage, VerifyError,
    build_delegation_with_chain, build_endorsement, build_rotated_key_file, build_unsigned_update, derive_pubkey,
    format_build_id, format_pubkey_hex, generate_seed, is_symbol_table_of, pack_with_options, parse_pubkey_hex,
    parse_publisher_key_file, sign_update_manifest, verify_image,
};

use crate::build::Build;
use crate::bundle::{Bundle, write_bundle};
use crate::site_pack::{is_site, write_site};

const RELEASE_DATE: Option<&str> = match option_env!("NAK_RELEASE_DATE") {
    Some(date) if !date.is_empty() => Some(date),
    _ => None,
};
const BUILD_COMMIT: Option<&str> = match option_env!("NAK_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};
const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Packs an rv32im ELF or Markdown pages into a signed .nak app.";
const ERROR_LABEL: &str = "error:";
const HEADING_STYLE: &str = "1";
const NAME_STYLE: &str = "32";
const ERROR_STYLE: &str = "1;91";
const ANSI_TERMINAL_VARIABLES: [&str; 5] = ["TERM", "WT_SESSION", "COLORTERM", "TERM_PROGRAM", "TERMINAL_EMULATOR"];
const PACK_FLAGS: [&str; 8] = [
    "--key",
    "--out",
    "--title",
    "--description",
    "--assets",
    "--one-file",
    "--name",
    "--app-version",
];
const COPY_CHUNK_BYTES: usize = 1 << 20;
const BUILD_FLAGS: [&str; 9] = [
    "--key",
    "--out",
    "--title",
    "--description",
    "--assets",
    "--one-file",
    "--manifest-path",
    "--package",
    "--bin",
];
const CARGO_ARGS_SEPARATOR: &str = "--";
const MESSAGE_FORMAT_FLAG: &str = "--message-format";
const MANIFEST_PATH_FLAG: &str = "--manifest-path";
const DELEGATE_FLAGS: [&str; 6] = ["--key", "--out", "--server-key", "--server-pubkey", "--san", "--days"];
const ROTATE_FLAGS: [&str; 2] = ["--key", "--out"];
const BUNDLE_FLAGS: [&str; 3] = ["--out", "--assets", "--runtime"];
const SIGN_UPDATE_FLAGS: [&str; 5] = ["--release", "--key", "--changelog", "--endorsement", "--out"];
const ENDORSE_FLAGS: [&str; 4] = ["--key", "--signer-pubkey", "--days", "--out"];
const VERIFY_FLAGS: [&str; 1] = ["--sym"];
const SYMBOLIZE_FLAGS: [&str; 2] = ["--build", "--sym"];
const SECS_PER_DAY: u64 = 86_400;
const UPDATE_FILE_PREFIX: &str = "nak-";
const UPDATE_FILE_SUFFIX: &str = ".zlib";

fn main() -> ExitCode {
    let result = match parse_command(env::args_os().skip(1).collect()) {
        Ok(Action::WriteKey(path)) => write_key(&path),
        Ok(Action::PrintPubkey(path)) => read_pubkey_line(&path),
        Ok(Action::WritePack(pack)) if is_site(&pack.input) => write_site(&pack),
        Ok(Action::WritePack(pack)) => write_pack(&pack),
        Ok(Action::Build(build)) => build::write_naks(&build),
        Ok(Action::WriteBundle(bundle)) => write_bundle(&bundle),
        Ok(Action::WriteDelegate(delegate)) => write_delegate(&delegate),
        Ok(Action::WriteRotate { key, out }) => write_rotate(&key, &out),
        Ok(Action::WriteSignUpdate(sign_update)) => write_sign_update(&sign_update),
        Ok(Action::WriteEndorse(endorse)) => write_endorse(&endorse),
        Ok(Action::Verify { nak, sym }) => verify_nak(&nak, sym.as_deref()),
        Ok(Action::Symbolize { nak, pcs, build, sym }) => symbolize(&nak, &pcs, build.as_deref(), sym.as_deref()),
        Ok(Action::PrintHelp) => {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(format_help(supports_colors(&stdout)).as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(Action::PrintVersion) => {
            let _ = writeln!(io::stdout(), "{}", format_version());
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let mut stderr = io::stderr();
            let report = format_usage_error(&message, supports_colors(&stderr));
            let _ = stderr.write_all(report.as_bytes());
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match result {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            let label = paint(ERROR_LABEL, ERROR_STYLE, supports_colors(&io::stderr()));
            let _ = writeln!(io::stderr(), "{label} {message}");
            ExitCode::FAILURE
        }
    }
}

fn write_key(path: &Path) -> Result<String, String> {
    let key = generate_seed();
    write_key_file(path, &key)?;
    Ok(format!(
        "wrote 32-byte key to {}, public key {}",
        path.display(),
        format_pubkey_hex(&derive_pubkey(&key))
    ))
}

fn write_rotate(key_path: &Path, out_path: &Path) -> Result<String, String> {
    let current = read_publisher_key(key_path)?;
    let new_seed = generate_seed();
    let file = build_rotated_key_file(&current, &new_seed)
        .map_err(|e| format!("cannot rotate {}: {e}", key_path.display()))?;
    write_key_file(out_path, &file)?;
    Ok(format!(
        "wrote rotated key to {}, public key {}, signing key {} (rotation {})",
        out_path.display(),
        format_pubkey_hex(&current.identity.genesis),
        format_pubkey_hex(&derive_pubkey(&new_seed)),
        current.identity.chain_len + 1
    ))
}

fn read_pubkey_line(path: &Path) -> Result<String, String> {
    Ok(format_pubkey_hex(&read_publisher_key(path)?.identity.genesis))
}

fn write_pack(pack: &Pack) -> Result<String, String> {
    let elf_path = &pack.input;
    for (flag, is_given) in [
        ("--name", pack.name.is_some()),
        ("--app-version", pack.app_version.is_some()),
    ] {
        if is_given {
            let shown = elf_path.display();
            return Err(format!(
                "{shown}: {flag} is only for Markdown pages, an ELF sets it in its manifest"
            ));
        }
    }
    let one_file_assets = pack.assets.as_deref().filter(|_| pack.is_one_file);
    check_out_path(&pack.out, one_file_assets.is_some())?;
    let elf = read_file(elf_path).map_err(|e| format!("cannot read {}: {e}", elf_path.display()))?;
    let key = read_publisher_key(&pack.key)?;
    let index = (pack.assets.as_deref())
        .map(|folder| read_asset_folder(folder, &pack.key))
        .transpose()?;
    let options = PackOptions {
        title: pack.title.as_deref(),
        description: pack.description.as_deref(),
        key_chain: key.key_chain(),
        binary_name: elf_path.file_stem().and_then(OsStr::to_str),
        asset_index: index.as_deref(),
    };
    let packed = pack_with_options(&elf, &key.seed, options).map_err(|e| format!("{}: {e}", elf_path.display()))?;
    write_packed(&packed, &pack.out, one_file_assets)
}

fn read_asset_folder(folder: &Path, key_path: &Path) -> Result<Vec<u8>, String> {
    let shown = format!("--assets {}", folder.display());
    let index = build_folder_index(folder).map_err(|e| format!("{shown}: {e}"))?;
    refuse_key_bytes(&index, key_path, &shown)?;
    Ok(index)
}

// @SECURITY A file of the folder with the bytes of the key, a link to it or a copy under a name without `.key`, would
// be indexed, copied into the one file and served with the app
fn refuse_key_bytes(index: &[u8], key_path: &Path, shown: &str) -> Result<(), String> {
    let key = read_file(key_path).map_err(|e| format!("cannot read {}: {e}", key_path.display()))?;
    let key_sha256: [u8; 32] = Sha256::digest(&key).into();
    let parsed = AssetIndex::parse(index).map_err(|e| format!("{shown}: {e}"))?;
    let found = (parsed.entries()).find(|entry| entry.len == key.len() as u64 && entry.sha256 == key_sha256);
    match found {
        Some(entry) => Err(format!(
            "{shown}: {} holds the bytes of the publisher key {}, which the app would serve",
            entry.path,
            key_path.display()
        )),
        None => Ok(()),
    }
}

fn check_out_path(out_path: &Path, is_one_file: bool) -> Result<(), String> {
    let beside = [
        (SYM_FILE_SUFFIX, "the symbol table"),
        (ASSET_INDEX_FILE_SUFFIX, "the asset index"),
    ];
    let extension = out_path.extension().unwrap_or_default();
    if let Some((suffix, file)) = beside
        .into_iter()
        .find(|(suffix, _)| extension.eq_ignore_ascii_case(suffix.trim_start_matches('.')))
    {
        return Err(format!(
            "--out {} cannot end in {suffix}, since pack writes {file} there",
            out_path.display()
        ));
    }
    if !is_one_file {
        return Ok(());
    }
    if !extension.eq_ignore_ascii_case(NAK_FILE_SUFFIX.trim_start_matches('.')) {
        return Err(format!(
            "--out {} does not end in {NAK_FILE_SUFFIX}, the suffix of the one file",
            out_path.display()
        ));
    }
    if out_path.is_dir() {
        return Err(format!("--out {} is a folder", out_path.display()));
    }
    Ok(())
}

// The one file goes first, so a failed copy of the assets leaves the `.sym` and the `.nakidx` of an earlier pack
// beside the earlier one file they belong to
fn write_packed(packed: &Packed, out_path: &Path, one_file_assets: Option<&Path>) -> Result<String, String> {
    let one_file_line = match one_file_assets {
        Some(folder) => {
            let parsed = write_one_file(packed, out_path, |path| open_asset_file(folder, path))?;
            Some(format!(
                "{}: one file, the index and {} assets of {} bytes after the image",
                out_path.display(),
                parsed.len(),
                parsed.assets_total_bytes()
            ))
        }
        None => {
            fs::write(out_path, &packed.image).map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
            None
        }
    };
    let mut report = write_symbol_table(packed, out_path)?;
    let index_beside = packed.asset_index.as_deref().filter(|_| one_file_assets.is_none());
    for line in one_file_line
        .into_iter()
        .chain(write_asset_index(index_beside, out_path)?)
    {
        report.push('\n');
        report.push_str(&line);
    }
    Ok(report)
}

fn write_symbol_table(packed: &Packed, out_path: &Path) -> Result<String, String> {
    let sym_path = build_sym_path(out_path);
    let Some(table) = &packed.symbol_table else {
        let sym_line = if remove_earlier_file(&sym_path)? {
            format!("and removed the {} of an earlier pack", sym_path.display())
        } else {
            format!("without {}", sym_path.display())
        };
        return Ok(format!(
            "wrote {} ({} bytes) {sym_line}, the ELF does not hold function symbols",
            out_path.display(),
            packed.image.len()
        ));
    };
    fs::write(&sym_path, table).map_err(|e| format!("cannot write {}: {e}", sym_path.display()))?;
    let header = packed.header().unwrap_or_else(bytemuck::Zeroable::zeroed);
    Ok(format!(
        "wrote {} ({} bytes: code {}, rodata {}, data {}, bss {}) and {} ({} symbols)",
        out_path.display(),
        packed.image.len(),
        header.code_size,
        header.rodata_size,
        header.data_size,
        header.bss_size,
        sym_path.display(),
        table.lines().count()
    ))
}

// Writes the index beside the image, or removes the index of an earlier pack when the image does not bind one
fn write_asset_index(index: Option<&[u8]>, out_path: &Path) -> Result<Option<String>, String> {
    let index_path = build_index_path(out_path);
    let Some(index) = index else {
        return Ok(remove_earlier_file(&index_path)?
            .then(|| format!("removed the {} of an earlier pack", index_path.display())));
    };
    fs::write(&index_path, index).map_err(|e| format!("cannot write {}: {e}", index_path.display()))?;
    let parsed = AssetIndex::parse(index).map_err(|e| format!("{}: {e}", index_path.display()))?;
    Ok(Some(format!(
        "wrote {} ({} assets of {} bytes)",
        index_path.display(),
        parsed.len(),
        parsed.assets_total_bytes()
    )))
}

fn remove_earlier_file(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
    }
}

// The one file is written beside `out_path` under a dotted name that a folder server skips, and renamed over it once
// whole, so a failed run leaves an earlier `out_path` as it was and a server that holds it open keeps its bytes
fn write_one_file<'a, R: Read>(
    packed: &'a Packed,
    out_path: &Path,
    open: impl Fn(&str) -> Result<(PathBuf, R), String>,
) -> Result<AssetIndex<'a>, String> {
    let Some(index) = packed.asset_index.as_deref() else {
        return Err(format!(
            "{}: the image does not bind an asset index",
            out_path.display()
        ));
    };
    let parsed = AssetIndex::parse(index).map_err(|e| format!("{}: {e}", out_path.display()))?;
    let partial_path = build_partial_path(out_path);
    let written = create_one_file(&packed.image, index, parsed, open, &partial_path).and_then(|()| {
        fs::rename(&partial_path, out_path).map_err(|e| format!("cannot write {}: {e}", out_path.display()))
    });
    if written.is_err() {
        let _ = fs::remove_file(&partial_path);
    }
    written.map(|()| parsed)
}

fn create_one_file<R: Read>(
    image: &[u8],
    index: &[u8],
    parsed: AssetIndex<'_>,
    open: impl Fn(&str) -> Result<(PathBuf, R), String>,
    out_path: &Path,
) -> Result<(), String> {
    let cannot_write = |e: io::Error| format!("cannot write {}: {e}", out_path.display());
    let created = OpenOptions::new().write(true).create_new(true).open(out_path);
    let mut out = io::BufWriter::new(created.map_err(cannot_write)?);
    write_one_file_payload(&mut out, image, index, parsed, open, out_path)?;
    out.flush().map_err(cannot_write)
}

// The image, its index and the files of the index in its order, the bytes of a one file, which `pack` writes into a file
// and `bundle` writes after the runtime. Each file is checked against its entry while it is copied, so a file changed
// after it was indexed does not reach the one file
fn write_one_file_payload<R: Read>(
    out: &mut impl Write,
    image: &[u8],
    index: &[u8],
    parsed: AssetIndex<'_>,
    open: impl Fn(&str) -> Result<(PathBuf, R), String>,
    out_path: &Path,
) -> Result<(), String> {
    let cannot_write = |e: io::Error| format!("cannot write {}: {e}", out_path.display());
    out.write_all(image).map_err(cannot_write)?;
    out.write_all(index).map_err(cannot_write)?;
    let mut chunk = vec![0; COPY_CHUNK_BYTES];
    for entry in parsed.entries() {
        let (shown_path, file) = open(entry.path)?;
        let cannot_read = |e: io::Error| format!("cannot read {}: {e}", shown_path.display());
        let mut file = file.take(entry.len.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut len = 0;
        loop {
            let read = match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(cannot_read(e)),
            };
            let bytes = chunk.get(..read).unwrap_or_default();
            hasher.update(bytes);
            out.write_all(bytes).map_err(cannot_write)?;
            len += read as u64;
        }
        if len != entry.len || hasher.finalize()[..] != entry.sha256[..] {
            return Err(format!(
                "{} changed while nak-pack read the folder, pack the app again",
                shown_path.display()
            ));
        }
    }
    Ok(())
}

// Opens a file of `folder` by the rules `nakd` serves the folder with, so a link out of the folder or a FIFO fails
fn open_asset_file(folder: &Path, entry_path: &str) -> Result<(PathBuf, File), String> {
    let AssetFile { shown_path, canon_path } = find_asset_file(folder, entry_path)?;
    let opened = open_regular_file(&canon_path);
    let (file, _) = opened.map_err(|e| format!("cannot read {}: {e}", shown_path.display()))?;
    Ok((shown_path, file))
}

struct AssetFile {
    shown_path: PathBuf,
    canon_path: PathBuf,
}

fn find_asset_file(folder: &Path, entry_path: &str) -> Result<AssetFile, String> {
    let shown_path = (entry_path.split('/').skip(1)).fold(folder.to_path_buf(), |path, segment| path.join(segment));
    match resolve_site_file(folder, "", entry_path) {
        Some(site_file) => Ok(AssetFile {
            shown_path,
            canon_path: site_file.canon_file,
        }),
        None if !shown_path.exists() => Err(format!("{} is missing, and the index names it", shown_path.display())),
        None => Err(format!(
            "{} is not a file of the folder by the rules nakd serves it with",
            shown_path.display()
        )),
    }
}

fn verify_nak(nak_path: &Path, sym_path: Option<&Path>) -> Result<String, String> {
    let NakFile { image, assets } = read_nak(nak_path)?;
    let VerifiedImage { envelope, identity } = verify_app_image(nak_path, &image)?;
    let mut report = format!(
        "{}: signed by {}",
        nak_path.display(),
        format_pubkey_hex(&identity.genesis)
    );
    if identity.chain_len > 0 {
        let _ = write!(
            report,
            ", signing key {} (rotation {})",
            format_pubkey_hex(&identity.active),
            identity.chain_len
        );
    }
    let _ = write!(report, ", build {}", format_build_id(&envelope.header));
    let is_named = sym_path.is_some();
    let sym_path = sym_path.map_or_else(|| build_sym_path(nak_path), Path::to_owned);
    let line = match read_bounded(&sym_path, MAX_SYM_BYTES) {
        Ok(table) => {
            check_symbol_table(&envelope, &table, &sym_path)?;
            format!("{}: from this build", sym_path.display())
        }
        Err(e) if is_named || e.kind() != ErrorKind::NotFound => {
            return Err(format!("cannot read {}: {e}", sym_path.display()));
        }
        Err(_) if envelope.sym_hash.is_none() => {
            format!("{}: does not hold a symbol hash", nak_path.display())
        }
        Err(_) => format!(
            "{}: not found, the crash banner shows addresses only",
            sym_path.display()
        ),
    };
    report.push('\n');
    report.push_str(&line);
    if let Some(assets) = assets {
        for (path, asset) in assets.assets() {
            let sha256 =
                (assets.calculate_sha256(&asset)).map_err(|e| format!("cannot read {}: {e}", nak_path.display()))?;
            if sha256 != asset.sha256 {
                return Err(format!(
                    "{}: the bytes of {path} differ from its entry in the index the image signs",
                    nak_path.display()
                ));
            }
        }
        let index = assets.index();
        let _ = write!(
            report,
            "\n{}: one file, {} assets of {} bytes after the image match its index",
            nak_path.display(),
            index.len(),
            index.assets_total_bytes()
        );
    } else if let Some(record) = envelope.asset_index {
        let index_path = build_index_path(nak_path);
        let index = read_bounded(&index_path, MAX_ASSET_INDEX_BYTES as u64)
            .map_err(|e| format!("cannot read {}: {e}", index_path.display()))?;
        let parsed = verify_asset_index(&record, &index).map_err(|e| format!("{}: {e}", index_path.display()))?;
        let _ = write!(
            report,
            "\n{}: from this build, {} assets of {} bytes",
            index_path.display(),
            parsed.len(),
            parsed.assets_total_bytes()
        );
    }
    Ok(report)
}

fn symbolize(nak_path: &Path, pcs: &[u32], build: Option<&str>, sym_path: Option<&Path>) -> Result<String, String> {
    let image = read_nak(nak_path)?.image;
    let envelope = verify_image(&image)
        .map_err(|e| format_verify_error(nak_path, e))?
        .envelope;
    let build_id = format_build_id(&envelope.header);
    if let Some(build) = build
        && build != build_id
    {
        return Err(format!(
            "--build {build} does not match {}, which is build {build_id}",
            nak_path.display()
        ));
    }
    let is_named = sym_path.is_some();
    let sym_path = sym_path.map_or_else(|| build_sym_path(nak_path), Path::to_owned);
    let table = match read_bounded(&sym_path, MAX_SYM_BYTES) {
        Ok(table) => table,
        Err(e) if !is_named && e.kind() == ErrorKind::NotFound && envelope.sym_hash.is_none() => {
            return Err(format!("{}: does not hold a symbol hash", nak_path.display()));
        }
        Err(e) => return Err(format!("cannot read {}: {e}", sym_path.display())),
    };
    check_symbol_table(&envelope, &table, &sym_path)?;
    let mut found = vec![None; pcs.len()];
    find_symbols(&table, pcs, &mut found);
    let lines = pcs.iter().zip(found).map(|(&pc, found)| {
        let found = found.ok_or_else(|| format!("pc 0x{pc:08x} is outside the functions of {}", sym_path.display()))?;
        Ok(format!("{}+0x{:x}", found.name, found.offset))
    });
    Ok(lines.collect::<Result<Vec<_>, String>>()?.join("\n"))
}

fn check_symbol_table(envelope: &NakEnvelope<'_>, table: &[u8], sym_path: &Path) -> Result<(), String> {
    if envelope.sym_hash.is_none() {
        Err(format!("{}: its .nak does not hold a symbol hash", sym_path.display()))
    } else if table.len() as u64 > MAX_SYM_BYTES {
        Err(format!(
            "{}: exceeds the {MAX_SYM_BYTES} B symbol table limit",
            sym_path.display()
        ))
    } else if is_symbol_table_of(envelope, table) {
        Ok(())
    } else {
        Err(format!(
            "{}: does not match this .nak, it comes from another build or is damaged",
            sym_path.display()
        ))
    }
}

fn build_sym_path(nak_path: &Path) -> PathBuf {
    nak_path.with_extension(SYM_FILE_SUFFIX.trim_start_matches('.'))
}

fn build_index_path(nak_path: &Path) -> PathBuf {
    nak_path.with_extension(ASSET_INDEX_FILE_SUFFIX.trim_start_matches('.'))
}

fn build_partial_path(out_path: &Path) -> PathBuf {
    let name = out_path.file_name().unwrap_or_default().to_string_lossy();
    out_path.with_file_name(format!(".{name}.{}.partial", process::id()))
}

fn read_nak(path: &Path) -> Result<NakFile, String> {
    refuse_folder(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    read_nak_file(path).map_err(|error| match error {
        NakFileError::Read(e) => format!("cannot read {}: {e}", path.display()),
        error => format!("{}: {error}", path.display()),
    })
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    refuse_folder(path)?;
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    refuse_folder(path)?;
    fs::read(path)
}

fn refuse_folder(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Err(io::Error::new(
            ErrorKind::IsADirectory,
            "a folder, and nak-pack reads files",
        ));
    }
    Ok(())
}

/// Verifies the image of the app at `nak_path` and refuses the public key of the viewer, which `nak` and `nakd` refuse.
fn verify_app_image<'a>(nak_path: &Path, image: &'a [u8]) -> Result<VerifiedImage<'a>, String> {
    let verified = verify_image(image).map_err(|e| format_verify_error(nak_path, e))?;
    if holds_local_viewer_key(verified.envelope.key_chain, &verified.identity.active) {
        return Err(format!(
            "{}: its key is the public key of the viewer inside nak, so create a key with 'nak-pack keygen'",
            nak_path.display()
        ));
    }
    Ok(verified)
}

fn format_verify_error(nak_path: &Path, error: VerifyError) -> String {
    format!("{}: {error}", nak_path.display())
}

fn write_delegate(delegate: &Delegate) -> Result<String, String> {
    let (not_after, lifetime) = calculate_not_after(delegate.days)?;
    let cert = build_delegate(delegate, not_after)?;
    fs::write(&delegate.out, &cert).map_err(|e| format!("cannot write {}: {e}", delegate.out.display()))?;
    Ok(format!(
        "wrote {}-byte delegation to {} ({lifetime})",
        cert.len(),
        delegate.out.display()
    ))
}

fn build_delegate(delegate: &Delegate, not_after: u64) -> Result<Vec<u8>, String> {
    let publisher = read_publisher_key(&delegate.key)?;
    let server_pubkey = match &delegate.server_key {
        ServerKey::File(path) => derive_pubkey(&read_key(path)?),
        ServerKey::Pubkey(pubkey) => *pubkey,
    };
    if !VerifyingKey::from_bytes(&server_pubkey).is_ok_and(|key| !key.is_weak()) {
        return Err("--server-pubkey is not a valid non-weak Ed25519 public key".to_owned());
    }
    let is_publisher_key = match publisher.key_chain() {
        Some(chain) => has_chain_key(chain, &server_pubkey),
        None => server_pubkey == publisher.identity.active,
    };
    if is_publisher_key {
        return Err("server key must differ from the publisher key so the publisher key stays offline".to_owned());
    }
    let sans = delegate
        .sans
        .iter()
        .map(|san| parse_san(san))
        .collect::<Result<Vec<_>, _>>()?;
    build_delegation_with_chain(
        &publisher.seed,
        generate_serial(),
        0,
        not_after,
        server_pubkey,
        &sans,
        publisher.key_chain(),
    )
    .map_err(|e| format!("failed to build delegation, {e}"))
}

fn write_sign_update(sign_update: &SignUpdate) -> Result<String, String> {
    let target_count = sign_update.files.len();
    if target_count > MAX_UPDATE_TARGETS {
        return Err(UpdateBuildError::Format(UpdateError::TargetCount(target_count)).to_string());
    }
    let changelog_path = &sign_update.changelog;
    let changelog = read_bounded(changelog_path, MAX_CHANGELOG_BYTES as u64)
        .map_err(|e| format!("cannot read {}: {e}", changelog_path.display()))?;
    if changelog.len() > MAX_CHANGELOG_BYTES {
        return Err(format!(
            "{}: is larger than {MAX_CHANGELOG_BYTES} bytes",
            changelog_path.display()
        ));
    }
    let changelog = String::from_utf8(changelog).map_err(|_| format!("{}: is not UTF-8", changelog_path.display()))?;
    let endorsement = sign_update.endorsement.as_deref().map(read_endorsement).transpose()?;
    let mut contents = Vec::new();
    for path in &sign_update.files {
        let triple = find_update_triple(path)?;
        let zlib = read_bounded(path, u64::from(MAX_UPDATE_FILE_BYTES))
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        contents.push((triple, zlib));
    }
    let files: Vec<UpdateFile<'_>> = contents
        .iter()
        .map(|(triple, zlib)| UpdateFile { triple, zlib })
        .collect();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|since_epoch| since_epoch.as_secs());
    let unsigned =
        build_unsigned_update(sign_update.release, &files, &changelog, endorsement, now).map_err(|e| e.to_string())?;
    let key = read_key(&sign_update.key)?;
    let manifest = sign_update_manifest(&unsigned, &key).map_err(|e| e.to_string())?;
    let out = &sign_update.out;
    fs::write(out, &manifest).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    let unit = if files.len() == 1 { "target" } else { "targets" };
    let mut line = format!(
        "wrote {} ({} bytes) for v{} ({} {unit}), signed by {}",
        out.display(),
        manifest.len(),
        sign_update.release,
        files.len(),
        format_pubkey_hex(&derive_pubkey(&key))
    );
    if let Some(endorsement) = endorsement {
        let end = match endorsement.not_after {
            NO_EXPIRATION_SECS => "(no expiry)".to_owned(),
            not_after => format!("(expires {})", format_utc_date(not_after)),
        };
        let _ = write!(line, ", endorsed by {} {end}", format_pubkey_hex(&endorsement.endorser));
    }
    Ok(line)
}

fn read_endorsement(path: &Path) -> Result<UpdateEndorsement, String> {
    let bytes = read_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let bytes = <&[u8; ENDORSEMENT_BYTES]>::try_from(bytes.as_slice()).map_err(|_| {
        format!(
            "invalid endorsement {}: expected {ENDORSEMENT_BYTES} bytes, got {}",
            path.display(),
            bytes.len()
        )
    })?;
    UpdateEndorsement::from_bytes(bytes).map_err(|e| format!("invalid endorsement {}: {e}", path.display()))
}

fn find_update_triple(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix(UPDATE_FILE_PREFIX))
        .and_then(|name| name.strip_suffix(UPDATE_FILE_SUFFIX))
        .ok_or_else(|| {
            format!(
                "{} is not named {UPDATE_FILE_PREFIX}<target>{UPDATE_FILE_SUFFIX}",
                path.display()
            )
        })
}

fn write_endorse(endorse: &Endorse) -> Result<String, String> {
    if !VerifyingKey::from_bytes(&endorse.signer).is_ok_and(|key| !key.is_weak()) {
        return Err("--signer-pubkey is not a valid non-weak Ed25519 public key".to_owned());
    }
    let (not_after, lifetime) = calculate_not_after(endorse.days)?;
    let key = read_key(&endorse.key)?;
    let endorsement = build_endorsement(&key, &endorse.signer, not_after);
    fs::write(&endorse.out, endorsement.to_bytes())
        .map_err(|e| format!("cannot write {}: {e}", endorse.out.display()))?;
    Ok(format!(
        "wrote endorsement of {} to {} ({lifetime})",
        format_pubkey_hex(&endorse.signer),
        endorse.out.display()
    ))
}

fn format_utc_date(unix_secs: u64) -> String {
    let days = unix_secs / SECS_PER_DAY + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn calculate_not_after(days: Option<u32>) -> Result<(u64, String), String> {
    let Some(days) = days else {
        return Ok((NO_EXPIRATION_SECS, "does not expire".to_owned()));
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock is set before 1970".to_owned())?
        .as_secs();
    let not_after = now + u64::from(days) * SECS_PER_DAY;
    if not_after > NO_EXPIRATION_SECS {
        return Err(format!("--days {days} exceeds the maximum validity year (9999)"));
    }
    let unit = if days == 1 { "day" } else { "days" };
    Ok((not_after, format!("valid for {days} {unit}")))
}

fn write_key_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn read_publisher_key(path: &Path) -> Result<PublisherKeyFile, String> {
    let bytes = read_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_publisher_key_file(&bytes).map_err(|e| format!("invalid key {}: {e}", path.display()))
}

fn read_key(path: &Path) -> Result<[u8; 32], String> {
    let key = read_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    key.as_slice()
        .try_into()
        .map_err(|_| format!("invalid key {}: expected 32 bytes, got {}", path.display(), key.len()))
}

fn parse_san(text: &str) -> Result<DelegationSan<'_>, String> {
    let unbracketed = text
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(text);
    if let Ok(address) = text.parse::<Ipv4Addr>() {
        return Ok(DelegationSan::Ipv4(address.octets()));
    }
    if let Ok(address) = unbracketed.parse::<Ipv6Addr>() {
        return Ok(DelegationSan::Ipv6(address.octets()));
    }
    validate_dns_name(text)
        .map(|()| DelegationSan::Dns(text))
        .map_err(|_| format!("invalid --san '{text}': expected an IP address or a lowercase DNS name"))
}

#[expect(
    clippy::expect_used,
    reason = "a certificate cannot come from a system without a random number generator"
)]
fn generate_serial() -> u64 {
    loop {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).expect("the operating system random number generator failed");
        let serial = u64::from_le_bytes(bytes);
        if serial != 0 {
            return serial;
        }
    }
}

enum Action {
    WriteKey(PathBuf),
    PrintPubkey(PathBuf),
    WritePack(Pack),
    Build(Build),
    WriteBundle(Bundle),
    WriteDelegate(Delegate),
    WriteRotate {
        key: PathBuf,
        out: PathBuf,
    },
    WriteSignUpdate(SignUpdate),
    WriteEndorse(Endorse),
    Verify {
        nak: PathBuf,
        sym: Option<PathBuf>,
    },
    Symbolize {
        nak: PathBuf,
        pcs: Vec<u32>,
        build: Option<String>,
        sym: Option<PathBuf>,
    },
    PrintHelp,
    PrintVersion,
}

#[rustfmt::skip]
struct Pack {
    /// An ELF, a Markdown file or a folder of pages.
    input       : PathBuf,
    key         : PathBuf,
    out         : PathBuf,
    title       : Option<String>,
    description : Option<String>,
    assets      : Option<PathBuf>,
    is_one_file : bool,
    name        : Option<String>,
    app_version : Option<u32>,
}

#[rustfmt::skip]
struct Delegate {
    key        : PathBuf,
    server_key : ServerKey,
    sans       : Vec<String>,
    days       : Option<u32>,
    out        : PathBuf,
}

#[rustfmt::skip]
struct SignUpdate {
    files       : Vec<PathBuf>,
    release     : ReleaseVersion,
    key         : PathBuf,
    changelog   : PathBuf,
    endorsement : Option<PathBuf>,
    out         : PathBuf,
}

struct Endorse {
    key: PathBuf,
    signer: [u8; 32],
    days: Option<u32>,
    out: PathBuf,
}

enum ServerKey {
    File(PathBuf),
    Pubkey([u8; 32]),
}

#[rustfmt::skip]
#[derive(Default)]
struct Options {
    key           : Option<PathBuf>,
    out           : Option<PathBuf>,
    title         : Option<String>,
    description   : Option<String>,
    assets        : Option<PathBuf>,
    is_one_file   : bool,
    name          : Option<String>,
    app_version   : Option<String>,
    runtime       : Option<PathBuf>,

    manifest_path : Option<PathBuf>,
    packages      : Vec<String>,
    bins          : Vec<String>,

    sym           : Option<PathBuf>,
    build         : Option<String>,

    server_key    : Option<PathBuf>,
    server_pubkey : Option<String>,
    sans          : Vec<String>,
    days          : Option<String>,

    release       : Option<String>,
    changelog     : Option<PathBuf>,
    endorsement   : Option<PathBuf>,
    signer_pubkey : Option<String>,
}

impl Options {
    fn find_flag_outside(&self, allowed: &[&str]) -> Option<&'static str> {
        let given = [
            ("--key", self.key.is_some()),
            ("--out", self.out.is_some()),
            ("--title", self.title.is_some()),
            ("--description", self.description.is_some()),
            ("--assets", self.assets.is_some()),
            ("--one-file", self.is_one_file),
            ("--name", self.name.is_some()),
            ("--app-version", self.app_version.is_some()),
            ("--runtime", self.runtime.is_some()),
            ("--server-key", self.server_key.is_some()),
            ("--server-pubkey", self.server_pubkey.is_some()),
            ("--san", !self.sans.is_empty()),
            ("--days", self.days.is_some()),
            ("--sym", self.sym.is_some()),
            ("--build", self.build.is_some()),
            ("--changelog", self.changelog.is_some()),
            ("--endorsement", self.endorsement.is_some()),
            ("--signer-pubkey", self.signer_pubkey.is_some()),
            ("--release", self.release.is_some()),
            ("--manifest-path", self.manifest_path.is_some()),
            ("--package", !self.packages.is_empty()),
            ("--bin", !self.bins.is_empty()),
        ];
        given
            .into_iter()
            .find_map(|(flag, is_given)| (is_given && !allowed.contains(&flag)).then_some(flag))
    }
}

fn parse_command(mut args: Vec<OsString>) -> Result<Action, String> {
    let cargo_args = match args.iter().position(|arg| arg == CARGO_ARGS_SEPARATOR) {
        Some(separator) => {
            let cargo_args = args.split_off(separator + 1);
            args.pop();
            cargo_args
        }
        None => Vec::new(),
    };
    let mut args = args.into_iter().peekable();
    let mut words = Vec::new();
    let mut options = Options::default();
    let mut action = None;
    let mut first_error = None;
    while let Some(arg) = args.next() {
        let result = match arg.to_str() {
            Some("-h" | "--help") => {
                action.get_or_insert(Action::PrintHelp);
                Ok(())
            }
            Some("-V" | "--version") => {
                action.get_or_insert(Action::PrintVersion);
                Ok(())
            }
            Some(flag @ "--key") => parse_path(flag, &mut args, &mut options.key),
            Some(flag @ "--out") => parse_path(flag, &mut args, &mut options.out),
            Some(flag @ "--title") => parse_text(flag, &mut args, &mut options.title),
            Some(flag @ "--description") => parse_text(flag, &mut args, &mut options.description),
            Some(flag @ "--assets") => parse_path(flag, &mut args, &mut options.assets),
            Some(flag @ "--one-file") if options.is_one_file => Err(format!("cannot pass {flag} more than once")),
            Some("--one-file") => {
                options.is_one_file = true;
                Ok(())
            }
            Some(flag @ "--name") => parse_text(flag, &mut args, &mut options.name),
            Some(flag @ "--app-version") => parse_text(flag, &mut args, &mut options.app_version),
            Some(flag @ "--runtime") => parse_path(flag, &mut args, &mut options.runtime),
            Some(flag @ "--server-key") => parse_path(flag, &mut args, &mut options.server_key),
            Some(flag @ "--server-pubkey") => parse_text(flag, &mut args, &mut options.server_pubkey),
            Some(flag @ "--days") => parse_text(flag, &mut args, &mut options.days),
            Some(flag @ "--sym") => parse_path(flag, &mut args, &mut options.sym),
            Some(flag @ "--build") => parse_text(flag, &mut args, &mut options.build),
            Some(flag @ "--changelog") => parse_path(flag, &mut args, &mut options.changelog),
            Some(flag @ "--endorsement") => parse_path(flag, &mut args, &mut options.endorsement),
            Some(flag @ "--signer-pubkey") => parse_text(flag, &mut args, &mut options.signer_pubkey),
            Some(flag @ "--release") => parse_text(flag, &mut args, &mut options.release),
            Some(flag @ "--san") => parse_repeated_text(flag, &mut args, &mut options.sans),
            Some(flag @ "--manifest-path") => parse_path(flag, &mut args, &mut options.manifest_path),
            Some("-p" | "--package") => parse_repeated_text("--package", &mut args, &mut options.packages),
            Some(flag @ "--bin") => parse_repeated_text(flag, &mut args, &mut options.bins),
            _ if is_flag(&arg) => Err(format!("unknown option '{}'", arg.display())),
            _ => {
                words.push(PathBuf::from(arg));
                Ok(())
            }
        };
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    if let Some(action) = action {
        return Ok(action);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let mut words = words.into_iter();
    let command = words.next().ok_or(
        "missing command (expected keygen, pubkey, rotate, pack, build, bundle, delegate, sign-update, endorse, verify, or symbolize)",
    )?;
    let allowed: &[&str] = match command.to_str() {
        Some("keygen" | "pubkey") => &[],
        Some("rotate") => &ROTATE_FLAGS,
        Some("pack") => &PACK_FLAGS,
        Some("build") => &BUILD_FLAGS,
        Some("bundle") => &BUNDLE_FLAGS,
        Some("delegate") => &DELEGATE_FLAGS,
        Some("sign-update") => &SIGN_UPDATE_FLAGS,
        Some("endorse") => &ENDORSE_FLAGS,
        Some("verify") => &VERIFY_FLAGS,
        Some("symbolize") => &SYMBOLIZE_FLAGS,
        _ => return Err(format!("unknown command '{}'", command.display())),
    };
    if let Some(flag) = options.find_flag_outside(allowed) {
        return Err(format!("{} does not take {flag}", command.display()));
    }
    if !cargo_args.is_empty() && command.as_os_str() != "build" {
        return Err(format!(
            "{} does not take arguments after {CARGO_ARGS_SEPARATOR}",
            command.display()
        ));
    }
    let packs_site = command.as_os_str() == "pack" && words.as_slice().first().is_some_and(|input| is_site(input));
    if options.is_one_file && options.assets.is_none() && !packs_site {
        return Err("--one-file requires --assets <folder>".to_owned());
    }
    let action = match command.to_str() {
        Some("keygen") => Action::WriteKey(words.next().ok_or("keygen requires an output key file path")?),
        Some("pubkey") => Action::PrintPubkey(words.next().ok_or("pubkey requires a key file path")?),
        Some("rotate") => Action::WriteRotate {
            key: options.key.ok_or("rotate requires --key <file>")?,
            out: options.out.ok_or("rotate requires --out <file>")?,
        },
        Some("pack") => {
            validate_metadata_flag("--title", options.title.as_deref(), MAX_TITLE_BYTES)?;
            validate_metadata_flag("--description", options.description.as_deref(), MAX_DESCRIPTION_BYTES)?;
            Action::WritePack(Pack {
                input: words.next().ok_or("pack requires an ELF, a .md file, or a folder")?,
                key: options.key.ok_or("pack requires --key <file>")?,
                out: options.out.ok_or("pack requires --out <nak>")?,
                title: options.title,
                description: options.description,
                assets: options.assets,
                is_one_file: options.is_one_file,
                name: options.name,
                app_version: parse_app_version(options.app_version)?,
            })
        }
        Some("build") => {
            validate_metadata_flag("--title", options.title.as_deref(), MAX_TITLE_BYTES)?;
            validate_metadata_flag("--description", options.description.as_deref(), MAX_DESCRIPTION_BYTES)?;
            if let Some(arg) = cargo_args.iter().find(|arg| is_cargo_flag(arg, MESSAGE_FORMAT_FLAG)) {
                return Err(format!(
                    "build sets the message format of cargo itself and does not take {}",
                    arg.display()
                ));
            }
            if cargo_args.iter().any(|arg| is_cargo_flag(arg, MANIFEST_PATH_FLAG)) {
                return Err(format!(
                    "build takes {MANIFEST_PATH_FLAG} before {CARGO_ARGS_SEPARATOR}, since cargo runs in the folder of the manifest"
                ));
            }
            let manifest_path = match (words.next(), options.manifest_path) {
                (Some(_), Some(_)) => {
                    return Err(format!("cannot combine a project path with {MANIFEST_PATH_FLAG}"));
                }
                (Some(path), None) | (None, Some(path)) => Some(path),
                (None, None) => None,
            };
            Action::Build(Build {
                manifest_path,
                packages: options.packages,
                bins: options.bins,
                key: options.key.ok_or("build requires --key <file>")?,
                out: options.out,
                title: options.title,
                description: options.description,
                assets: options.assets,
                is_one_file: options.is_one_file,
                cargo_args,
            })
        }
        Some("bundle") => Action::WriteBundle(Bundle {
            app: words.next().ok_or("bundle requires a .nak path")?,
            out: options.out.ok_or("bundle requires --out <file>")?,
            assets: options.assets,
            runtime: options.runtime,
        }),
        Some("sign-update") => {
            let files: Vec<PathBuf> = words.by_ref().collect();
            if files.is_empty() {
                return Err("sign-update requires a nak-<target>.zlib file".to_owned());
            }
            let release = options.release.ok_or("sign-update requires --release <X.Y.Z>")?;
            Action::WriteSignUpdate(SignUpdate {
                files,
                release: ReleaseVersion::parse(&release)
                    .ok_or_else(|| format!("--release expects a version X.Y.Z, got '{release}'"))?,
                key: options.key.ok_or("sign-update requires --key <file>")?,
                changelog: options.changelog.ok_or("sign-update requires --changelog <file>")?,
                endorsement: options.endorsement,
                out: options.out.ok_or("sign-update requires --out <file>")?,
            })
        }
        Some("endorse") => {
            let signer = options.signer_pubkey.ok_or("endorse requires --signer-pubkey <hex>")?;
            Action::WriteEndorse(Endorse {
                key: options.key.ok_or("endorse requires --key <file>")?,
                signer: parse_pubkey_hex(&signer).map_err(|e| format!("--signer-pubkey {e}"))?,
                days: parse_day_count(options.days)?,
                out: options.out.ok_or("endorse requires --out <file>")?,
            })
        }
        Some("verify") => Action::Verify {
            nak: words.next().ok_or("verify requires a .nak path")?,
            sym: options.sym,
        },
        Some("symbolize") => {
            let nak = words.next().ok_or("symbolize requires a .nak path")?;
            let mut pcs = Vec::new();
            for word in words.by_ref() {
                parse_pcs(&word, &mut pcs)?;
            }
            if pcs.is_empty() {
                return Err("symbolize requires a pc".to_owned());
            }
            Action::Symbolize {
                nak,
                pcs,
                build: options.build.map(|text| parse_build_id(&text)).transpose()?,
                sym: options.sym,
            }
        }
        _ => Action::WriteDelegate(parse_delegate(options)?),
    };
    match words.next() {
        Some(word) => Err(format!("unexpected extra argument '{}'", word.display())),
        None => Ok(action),
    }
}

fn parse_delegate(options: Options) -> Result<Delegate, String> {
    let key = options.key.ok_or("delegate requires --key <file>")?;
    let server_key = match (options.server_key, options.server_pubkey) {
        (Some(path), None) => ServerKey::File(path),
        (None, Some(hex)) => ServerKey::Pubkey(parse_pubkey_hex(&hex).map_err(|e| format!("--server-pubkey {e}"))?),
        (Some(_), Some(_)) => {
            return Err("cannot combine --server-key and --server-pubkey".to_owned());
        }
        (None, None) => {
            return Err("delegate requires --server-key <file> or --server-pubkey <hex>".to_owned());
        }
    };
    if !(1..=MAX_DELEGATION_SANS).contains(&options.sans.len()) {
        return Err(format!(
            "delegate requires 1 to {MAX_DELEGATION_SANS} --san entries, got {}",
            options.sans.len()
        ));
    }
    Ok(Delegate {
        key,
        server_key,
        sans: options.sans,
        days: parse_day_count(options.days)?,
        out: options.out.ok_or("delegate requires --out <cert>")?,
    })
}

fn parse_day_count(text: Option<String>) -> Result<Option<u32>, String> {
    text.map(|text| {
        text.parse::<u32>()
            .ok()
            .filter(|&days| days > 0)
            .ok_or_else(|| format!("--days expects an integer from 1 to {}", u32::MAX))
    })
    .transpose()
}

fn parse_app_version(text: Option<String>) -> Result<Option<u32>, String> {
    let Some(text) = text else {
        return Ok(None);
    };
    match text.parse() {
        Ok(version) if version < u32::MAX => Ok(Some(version)),
        _ => Err(format!(
            "--app-version expects a number from 0 to {}, got '{text}'",
            u32::MAX - 1
        )),
    }
}

fn parse_pcs(word: &Path, pcs: &mut Vec<u32>) -> Result<(), String> {
    let text = word.to_string_lossy();
    for token in text
        .split(|c: char| c.is_whitespace() || c == '<')
        .filter(|token| !token.is_empty())
    {
        let digits = (token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"))).unwrap_or(token);
        let pc = u32::from_str_radix(digits, 16)
            .ok()
            .filter(|_| !digits.starts_with('+'))
            .ok_or_else(|| format!("expected a hex pc such as 0x0001a2c4, got '{token}'"))?;
        pcs.push(pc);
    }
    Ok(())
}

fn parse_build_id(text: &str) -> Result<String, String> {
    let is_build_id = text.len() == 2 * BUILD_ID_BYTES && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if is_build_id {
        Ok(text.to_ascii_lowercase())
    } else {
        Err(format!(
            "--build expects the {} hex digits of the crash banner, got '{text}'",
            2 * BUILD_ID_BYTES
        ))
    }
}

fn parse_path(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    path: &mut Option<PathBuf>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .filter(|arg| !arg.is_empty())
        .ok_or_else(|| format!("{flag} requires a path"))?;
    match path.replace(PathBuf::from(arg)) {
        Some(_) => Err(format!("cannot pass {flag} more than once")),
        None => Ok(()),
    }
}

fn parse_text(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    text: &mut Option<String>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .filter(|arg| !arg.is_empty())
        .ok_or_else(|| format!("{flag} requires a value"))?;
    let arg = arg.into_string().map_err(|_| format!("{flag} requires valid UTF-8"))?;
    match text.replace(arg) {
        Some(_) => Err(format!("cannot pass {flag} more than once")),
        None => Ok(()),
    }
}

fn parse_repeated_text(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    texts: &mut Vec<String>,
) -> Result<(), String> {
    let mut text = None;
    let result = parse_text(flag, args, &mut text);
    texts.extend(text);
    result
}

fn validate_metadata_flag(flag: &str, text: Option<&str>, max_bytes: usize) -> Result<(), String> {
    match text.map(|text| validate_metadata_str(text.as_bytes(), max_bytes)) {
        Some(Err(MetadataTextError::TooLong(len))) => Err(format!("{flag} is {len} bytes long, above {max_bytes}")),
        Some(Err(error)) => Err(format!("{flag} {error}")),
        _ => Ok(()),
    }
}

fn is_flag(arg: &OsStr) -> bool {
    arg.as_encoded_bytes().starts_with(b"-")
}

fn is_cargo_flag(arg: &OsStr, flag: &str) -> bool {
    arg.as_encoded_bytes()
        .strip_prefix(flag.as_bytes())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"="))
}

fn supports_colors(stream: &impl IsTerminal) -> bool {
    stream.is_terminal()
        && !is_set("NO_COLOR")
        && env::var_os("TERM").is_none_or(|term| term != "dumb")
        && (cfg!(not(windows)) || ANSI_TERMINAL_VARIABLES.into_iter().any(is_set))
}

fn is_set(variable: &str) -> bool {
    env::var_os(variable).is_some_and(|value| !value.is_empty())
}

fn format_help(has_colors: bool) -> String {
    let heading = |text: &str| paint(text, HEADING_STYLE, has_colors);
    let name = |text: &str| paint(text, NAME_STYLE, has_colors);
    let mut help = format!("{}\n{DESCRIPTION}\n\n{}\n", format_version(), format_usage(has_colors));
    let _ = writeln!(help, "{}", heading("COMMANDS"));
    let _ = writeln!(
        help,
        "  {}                 Generate a new 32-byte signing key at <file> and print its public key",
        name("keygen")
    );
    let _ = writeln!(
        help,
        "  {}                 Print the 64-digit hex public key of the publisher in <file>, the same after every rotation",
        name("pubkey")
    );
    let _ = writeln!(
        help,
        "  {}                 Generate the next signing key of the publisher in --key and write it with its key chain to --out",
        name("rotate")
    );
    let _ = writeln!(
        help,
        "  {}                   Package and sign <elf> into <nak> and write its .sym symbol table",
        name("pack")
    );
    let _ = writeln!(
        help,
        "                         With a .md file or a folder, pack its pages and the files they link to into one <nak>"
    );
    let _ = writeln!(
        help,
        "  {}                  Run cargo build for the guest target and pack each binary into a .nak beside its Cargo.toml",
        name("build")
    );
    let _ = writeln!(
        help,
        "  {}                 Append the verified <nak> to the nak of --runtime and write a standalone program to --out",
        name("bundle")
    );
    let _ = writeln!(
        help,
        "                         A Linux bundle written on Windows needs chmod +x before it runs, or an executable mode in tar"
    );
    let _ = writeln!(
        help,
        "  {}               Sign an X.509v3 server delegation certificate into <cert>",
        name("delegate")
    );
    let _ = writeln!(
        help,
        "  {}            Build and sign an update-v1 manifest from nak-<target>.zlib files and CHANGELOG.md into --out",
        name("sign-update")
    );
    let _ = writeln!(
        help,
        "  {}                Sign a one-level endorsement authorizing --signer-pubkey to sign updates, written to --out",
        name("endorse")
    );
    let _ = writeln!(
        help,
        "  {}                 Check the signature of <nak> and that its .sym and .nakidx are of the same build",
        name("verify")
    );
    let _ = writeln!(
        help,
        "  {}              Print the function and offset of each <pc> from the .sym of <nak>, one line each",
        name("symbolize")
    );
    let _ = writeln!(
        help,
        "                         Quote a chain from the crash banner as one argument, such as \"0x00010010 < 0x00010044\""
    );
    let _ = writeln!(help);
    let _ = writeln!(help, "{}", heading("OPTIONS"));
    let _ = writeln!(
        help,
        "  {} <text>         Override the app title from the ELF manifest or the first heading of the home page",
        name("--title")
    );
    let _ = writeln!(
        help,
        "  {} <text>   Override the app description from the ELF manifest",
        name("--description")
    );
    let _ = writeln!(
        help,
        "  {} <folder>      Asset folder whose index the signed image binds, written to <nak>.nakidx or into <nak> with --one-file",
        name("--assets")
    );
    let _ = writeln!(
        help,
        "                         With bundle, the asset folder of a bare <nak> whose .nakidx sits beside it"
    );
    let _ = writeln!(
        help,
        "  {} <file>       The nak that bundle appends the app to, by default the nak beside nak-pack",
        name("--runtime")
    );
    let _ = writeln!(
        help,
        "  {}             Write <nak> as one file of the image, its index and the files of --assets",
        name("--one-file")
    );
    let _ = writeln!(
        help,
        "  {} <name>          Site name for packed pages (defaults to the --out stem, distinct per site under one key)",
        name("--name")
    );
    let _ = writeln!(
        help,
        "  {} <n>      Version of packed pages (defaults to the current Unix time in seconds)",
        name("--app-version")
    );
    let _ = writeln!(
        help,
        "  {} <file> Cargo.toml of the project that build compiles (or pass a folder or Cargo.toml as <path>)",
        name("--manifest-path")
    );
    let _ = writeln!(
        help,
        "  {}, {} <name>   Package that build compiles, repeatable",
        name("-p"),
        name("--package")
    );
    let _ = writeln!(
        help,
        "  {} <name>           Binary that build compiles and packs, repeatable",
        name("--bin")
    );
    let _ = writeln!(
        help,
        "  {} <args>...           Arguments that build passes to cargo build, such as --locked or --features",
        name("--")
    );
    let _ = writeln!(
        help,
        "                         Cargo runs in the folder of --manifest-path, so relative paths after -- start from that folder"
    );
    let _ = writeln!(
        help,
        "  {} <file>    Server TLS private key file (reads its public key)",
        name("--server-key")
    );
    let _ = writeln!(
        help,
        "  {} <hex>  Server TLS public key (64 hex digits, keeps the server key on the server)",
        name("--server-pubkey")
    );
    let _ = writeln!(
        help,
        "  {} <name>           Server DNS name or IP address, repeatable (1 to 8 entries)",
        name("--san")
    );
    let _ = writeln!(
        help,
        "  {} <n>             Validity period in days for delegate or endorse (no expiry if omitted)",
        name("--days")
    );
    let _ = writeln!(
        help,
        "  {} <file>           Symbol table that verify and symbolize read, by default the .sym beside <nak>",
        name("--sym")
    );
    let _ = writeln!(
        help,
        "  {} <id>           Build id of the crash banner that <nak> must match",
        name("--build")
    );
    let _ = writeln!(
        help,
        "  {} <X.Y.Z>      Release version to sign (must match the top heading of --changelog)",
        name("--release")
    );
    let _ = writeln!(
        help,
        "  {} <file>     Path to CHANGELOG.md embedded in the manifest",
        name("--changelog")
    );
    let _ = writeln!(
        help,
        "  {} <file>   Endorsement file written by endorse for the --key signing key",
        name("--endorsement")
    );
    let _ = writeln!(
        help,
        "  {} <hex>  Public key to authorize in endorse (64 hex digits)",
        name("--signer-pubkey")
    );
    let _ = writeln!(help, "  {}, {}             Print help", name("-h"), name("--help"));
    let _ = writeln!(help, "  {}, {}          Print version", name("-V"), name("--version"));
    help
}

fn format_usage(has_colors: bool) -> String {
    let name = |text: &str| paint(text, NAME_STYLE, has_colors);
    format!(
        "{heading}\n  nak-pack {keygen} <file>\n  nak-pack {pubkey} <file>\n  nak-pack {rotate} {key} <file> {out} <file>\n  nak-pack {pack} <elf> {key} <file> {out} <nak> [{title} <text>] [{description} <text>] [{assets} <folder> [{one_file}]]\n  nak-pack {pack} (<md> | <folder>) {key} <file> {out} <nak> [{title} <text>] [{description} <text>] [{site_name} <name>] [{app_version} <n>]\n  nak-pack {build_command} [<path>] {key} <file> [{out} <nak>] [{manifest_path} <file>] [{package} <name>]... [{bin} <name>]... [{title} <text>] [{description} <text>] [{assets} <folder> [{one_file}]] [{separator} <args>...]\n  nak-pack {bundle} <nak> {out} <file> [{assets} <folder>] [{runtime} <file>]\n  nak-pack {delegate} {key} <file> ({server_key} <file> | {server_pubkey} <hex>) {san} <name>... [{days} <n>] {out} <cert>\n  nak-pack {sign_update} <zlib>... {release} <X.Y.Z> {key} <file> {changelog} <file> [{endorsement} <file>] {out} <file>\n  nak-pack {endorse} {key} <file> {signer_pubkey} <hex> [{days} <n>] {out} <file>\n  nak-pack {verify} <nak> [{sym} <file>]\n  nak-pack {symbolize} <nak> <pc>... [{build} <id>] [{sym} <file>]\n",
        heading = paint("USAGE", HEADING_STYLE, has_colors),
        keygen = name("keygen"),
        pubkey = name("pubkey"),
        rotate = name("rotate"),
        pack = name("pack"),
        build_command = name("build"),
        bundle = name("bundle"),
        runtime = name("--runtime"),
        delegate = name("delegate"),
        sign_update = name("sign-update"),
        endorse = name("endorse"),
        verify = name("verify"),
        symbolize = name("symbolize"),
        key = name("--key"),
        out = name("--out"),
        title = name("--title"),
        description = name("--description"),
        assets = name("--assets"),
        one_file = name("--one-file"),
        site_name = name("--name"),
        app_version = name("--app-version"),
        server_key = name("--server-key"),
        server_pubkey = name("--server-pubkey"),
        san = name("--san"),
        days = name("--days"),
        sym = name("--sym"),
        build = name("--build"),
        changelog = name("--changelog"),
        endorsement = name("--endorsement"),
        signer_pubkey = name("--signer-pubkey"),
        release = name("--release"),
        manifest_path = name("--manifest-path"),
        package = name("-p"),
        bin = name("--bin"),
        separator = name("--"),
    )
}

fn format_usage_error(message: &str, has_colors: bool) -> String {
    format!(
        "{label} {message}\n\n{usage}\nRun 'nak-pack --help' for all options.\n",
        label = paint(ERROR_LABEL, ERROR_STYLE, has_colors),
        usage = format_usage(has_colors),
    )
}

fn format_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match (RELEASE_DATE, BUILD_COMMIT) {
        (Some(date), _) => format!("nak-pack {version} ({date})"),
        (None, Some(commit)) => format!("nak-pack {version} (dev {commit})"),
        (None, None) => format!("nak-pack {version}"),
    }
}

fn paint(text: &str, style: &str, has_colors: bool) -> String {
    if has_colors {
        format!("\x1b[{style}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::mem::offset_of;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{env, fs, process};

    use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
    use editpe::{
        Image, ResourceData, ResourceDirectory, ResourceEntry, ResourceEntryName, ResourceTable, VersionInfo,
        VersionStringTable,
    };
    use miniz_oxide::deflate::compress_to_vec_zlib;
    use sha2::{Digest, Sha256};

    use nak_abi::ABI_VERSION;
    use nak_abi::delegation::{DelegationSan, NO_EXPIRATION_SECS, parse_delegation_cert};
    use nak_abi::nak_file::{
        ARENA_CODE_OFFSET, ASSET_INDEX_RECORD_BYTES, AssetIndexRecord, KNOWN_MANIFEST_FLAGS, MANIFEST_PREFETCH_ROUTE,
        MAX_SYM_BYTES, MAX_TRAILING_TLV_BYTES, MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES,
        SIGNED_PREFIX_BYTES, SYM_HASH_BYTES, TLV_HEADER_BYTES, TLV_TAG_ASSET_INDEX, TLV_TAG_KEY_CHAIN,
        TLV_TAG_SYM_HASH, TLV_TAG_TITLE, parse_nak_envelope, write_signed_message,
    };
    use nak_abi::update::{MAX_CHANGELOG_BYTES, MAX_UPDATE_TARGETS, ReleaseVersion, UpdateEndorsement, UpdateError};
    use nak_pack::asset_index::{AssetEntry, AssetIndex, build_folder_index, encode_asset_index};
    use nak_pack::bundle_slot::{
        BUNDLE_MAGIC_MASK, BUNDLE_SLOT_BYTES, BundleSlot, build_plain_slot, unmask_bundle_magic, write_payload_range,
    };
    use nak_pack::{
        PackError, Packed, PublisherKeyFile, UpdateBuildError, UpdateFile, build_endorsement, build_rotated_key_file,
        build_unsigned_update, derive_pubkey, format_build_id, format_pubkey_hex, parse_publisher_key_file,
        sign_update_manifest,
    };

    use super::bundle::{Bundle, MAX_PE_BUNDLE_BYTES, check_bundle_len, write_bundle};
    use super::{
        Action, Delegate, Endorse, Pack, ServerKey, SignUpdate, build_delegate, parse_command, read_pubkey_line,
        read_publisher_key, symbolize, verify_nak, write_delegate, write_endorse, write_key, write_pack, write_packed,
        write_rotate, write_sign_update,
    };

    const DAMAGED_PE: &str = "starts as a PE whose headers do not parse, so it is a damaged runtime";
    const DAMAGED_RESOURCES: &str = "holds resources that do not parse, so it is a damaged runtime";
    const CANNOT_REWRITE: &str = "holds resources that this nak-pack cannot rewrite safely";
    const NAK_ICON_GROUPS: &[(u32, &[u32])] = &[(1, &[1, 2]), (2, &[3, 4])];
    const NOT_AFTER: u64 = 1_795_737_600;
    const PE_HEADER_AT: usize = 0x40;
    const PE_OPTIONAL_AT: usize = PE_HEADER_AT + 4 + 20;
    const PE_FILE_ALIGNMENT: u32 = 0x200;
    const PE_SECTION_ALIGNMENT: u32 = 0x1000;
    const PE_HEADERS_BYTES: usize = 0x400;
    const RT_ICON: u32 = 3;
    const RT_GROUP_ICON: u32 = 14;
    const RT_VERSION: u32 = 16;
    const RT_RCDATA: u32 = 10;
    const PUBLISHER_KEY: [u8; 32] = [0x15; 32];
    const SYMBOL_TABLE: &str = "00010000 4 nak_render\n";
    const RFC_8032_TEST_1_SECRET: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c, 0xc4, 0x44, 0x49,
        0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae, 0x7f, 0x60,
    ];

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("nak-pack-{}-{name}", process::id()));
            let _ = fs::remove_file(&path);
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("nak-pack-{}-{name}", process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn parse(args: &[&str]) -> Result<Action, String> {
        parse_command(args.iter().map(OsString::from).collect())
    }

    fn build_image(sym_table: Option<&str>) -> Vec<u8> {
        build_image_signed_by(&parse_publisher_key_file(&PUBLISHER_KEY).unwrap(), sym_table)
    }

    fn build_image_signed_by(key: &PublisherKeyFile, sym_table: Option<&str>) -> Vec<u8> {
        let mut tlv = Vec::new();
        if let Some(table) = sym_table {
            tlv.extend_from_slice(&TLV_TAG_SYM_HASH.to_le_bytes());
            tlv.extend_from_slice(&(SYM_HASH_BYTES as u32).to_le_bytes());
            tlv.extend_from_slice(&Sha256::digest(table));
        }
        if let Some(chain) = key.key_chain() {
            tlv.extend_from_slice(&TLV_TAG_KEY_CHAIN.to_le_bytes());
            tlv.extend_from_slice(&(chain.len() as u32).to_le_bytes());
            tlv.extend_from_slice(chain);
        }
        sign_records(key, &tlv)
    }

    fn sign_records(key: &PublisherKeyFile, tlv: &[u8]) -> Vec<u8> {
        let signing_key = SigningKey::from_bytes(&key.seed);
        let code = [0x13, 0, 0, 0];
        let mut header = NakHeader {
            magic: NAK_MAGIC,
            abi_version: ABI_VERSION,
            code_size: code.len() as u32,
            stack_size: OS_PAGE_BYTES,
            frame_arena_size: MIN_FRAME_ARENA_BYTES,
            pubkey: signing_key.verifying_key().to_bytes(),
            ..bytemuck::Zeroable::zeroed()
        };
        let mut message = vec![0; SIGNED_PREFIX_BYTES + tlv.len()];
        write_signed_message(&header, &Sha256::digest(code).into(), tlv, &mut message);
        header.signature = signing_key.sign(&message).to_bytes();
        [bytemuck::bytes_of(&header), &code, tlv].concat()
    }

    fn link_folder(target: &Path, link: &Path) {
        #[cfg(windows)]
        let output = process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        #[cfg(windows)]
        assert!(output.status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    pub(crate) fn build_pack(input: &Path, key: &Path, out: &Path) -> Pack {
        Pack {
            input: input.to_owned(),
            key: key.to_owned(),
            out: out.to_owned(),
            title: None,
            description: None,
            assets: None,
            is_one_file: false,
            name: None,
            app_version: None,
        }
    }

    fn unlink_folder(link: &Path) {
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
        #[cfg(unix)]
        fs::remove_file(link).unwrap();
    }

    #[test]
    fn the_key_and_the_out_go_in_any_order_and_only_once() {
        assert!(matches!(
            parse(&["pack", "a.elf", "--out", "a.nak", "--key", "dev.key"]),
            Ok(Action::WritePack(Pack { input, key, out, title: None, description: None, assets: None, is_one_file: false, name: None, app_version: None }))
                if input.as_os_str() == "a.elf" && key.as_os_str() == "dev.key" && out.as_os_str() == "a.nak"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "dev.key", "--out", "a.nak", "--key", "other.key"]),
            Err(message) if message == "cannot pass --key more than once"
        ));
    }

    #[test]
    fn build_repeats_packages_and_bins_and_passes_the_arguments_after_the_separator_to_cargo() {
        let args = [
            "build",
            "-p",
            "clock",
            "--package",
            "hello",
            "--bin",
            "clock",
            "--manifest-path",
            "guests/Cargo.toml",
            "--key",
            "k",
            "--",
            "--offline",
            "--features",
            "--key",
        ];
        assert!(matches!(
            parse(&args),
            Ok(Action::Build(build))
                if build.packages == ["clock", "hello"]
                    && build.bins == ["clock"]
                    && build.manifest_path.as_deref() == Some(Path::new("guests/Cargo.toml"))
                    && build.key.as_os_str() == "k"
                    && build.out.is_none()
                    && build.cargo_args == ["--offline", "--features", "--key"]
        ));
        assert!(matches!(parse(&["build"]), Err(message) if message == "build requires --key <file>"));
        assert!(matches!(
            parse(&["build", "guests/animation", "--key", "k"]),
            Ok(Action::Build(build))
                if build.manifest_path.as_deref() == Some(Path::new("guests/animation"))
        ));
        assert!(matches!(
            parse(&["build", "guests/animation", "--manifest-path", "guests/Cargo.toml", "--key", "k"]),
            Err(message) if message == "cannot combine a project path with --manifest-path"
        ));
        assert!(matches!(
            parse(&["build", "guests/animation", "extra", "--key", "k"]),
            Err(message) if message == "unexpected extra argument 'extra'"
        ));
    }

    #[test]
    fn build_refuses_a_message_format_for_cargo_and_other_commands_refuse_cargo_arguments() {
        for format in ["--message-format", "--message-format=short"] {
            assert!(matches!(
                parse(&["build", "--key", "k", "--", format]),
                Err(message) if message == format!("build sets the message format of cargo itself and does not take {format}")
            ));
        }
        assert!(matches!(
            parse(&["build", "--key", "k", "--", "--message-formats"]),
            Ok(Action::Build(_))
        ));
        for manifest in [
            ["--manifest-path", "app/Cargo.toml"].as_slice(),
            &["--manifest-path=app/Cargo.toml"],
        ] {
            assert!(matches!(
                parse(&[["build", "--key", "k", "--"].as_slice(), manifest].concat()),
                Err(message) if message == "build takes --manifest-path before --, since cargo runs in the folder of the manifest"
            ));
        }
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "k", "--out", "a.nak", "--", "--offline"]),
            Err(message) if message == "pack does not take arguments after --"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "k", "--out", "a.nak", "-p", "hello"]),
            Err(message) if message == "pack does not take --package"
        ));
    }

    #[test]
    fn dash_prefixed_arguments_are_parsed_as_flags() {
        assert!(matches!(parse(&["keygen", "-o"]), Err(message) if message == "unknown option '-o'"));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "-k", "--out", "a.nak"]),
            Err(message) if message == "--key requires a path"
        ));
        assert!(matches!(parse(&["keygen", "./-o"]), Ok(Action::WriteKey(path)) if path.as_os_str() == "./-o"));
    }

    #[test]
    fn title_and_description_apply_once_to_pack_and_are_rejected_by_keygen() {
        let args = [
            "pack",
            "a.elf",
            "--key",
            "k",
            "--out",
            "a.nak",
            "--title",
            "Ναι",
            "--description",
            "Δύο λέξεις",
        ];
        assert!(matches!(
            parse(&args),
            Ok(Action::WritePack(Pack { title: Some(title), description: Some(description), .. }))
                if title == "Ναι" && description == "Δύο λέξεις"
        ));
        assert!(matches!(
            parse(&["keygen", "k", "--title", "Ναι"]),
            Err(message) if message == "keygen does not take --title"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "k", "--out", "a.nak", "--title", "A", "--title", "B"]),
            Err(message) if message == "cannot pass --title more than once"
        ));
    }

    #[test]
    fn verify_passes_a_missing_sym_beside_and_fails_another_build_or_a_missing_named_file() {
        let nak = TempFile::new("verify.nak");
        let sym = TempFile::new("verify.sym");
        let image = build_image(Some(SYMBOL_TABLE));
        fs::write(&nak.0, &image).unwrap();
        let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
        let signed_by = format!(
            "{}: signed by {}, build {}",
            nak.0.display(),
            format_pubkey_hex(&derive_pubkey(&PUBLISHER_KEY)),
            format_build_id(&header)
        );
        let missing = format!(
            "{signed_by}\n{}: not found, the crash banner shows addresses only",
            sym.0.display()
        );
        assert_eq!(verify_nak(&nak.0, None), Ok(missing));
        fs::write(&sym.0, SYMBOL_TABLE).unwrap();
        let matched = format!("{signed_by}\n{}: from this build", sym.0.display());
        assert_eq!(verify_nak(&nak.0, None), Ok(matched.clone()));
        assert_eq!(verify_nak(&nak.0, Some(&sym.0)), Ok(matched));

        let another_build = Err(format!(
            "{}: does not match this .nak, it comes from another build or is damaged",
            sym.0.display()
        ));
        fs::write(&sym.0, SYMBOL_TABLE.replace("nak_render", "nak_paint")).unwrap();
        assert_eq!(verify_nak(&nak.0, None), another_build);
        let absent = TempFile::new("absent.sym");
        let named_missing = verify_nak(&nak.0, Some(&absent.0)).unwrap_err();
        let cannot_read = format!("cannot read {}", absent.0.display());
        assert!(named_missing.starts_with(&cannot_read), "{named_missing}");

        fs::write(&nak.0, build_image(None)).unwrap();
        fs::write(&sym.0, SYMBOL_TABLE).unwrap();
        let without_record = format!("{}: its .nak does not hold a symbol hash", sym.0.display());
        assert_eq!(verify_nak(&nak.0, None), Err(without_record.clone()));
        assert_eq!(symbolize(&nak.0, &[ARENA_CODE_OFFSET], None, None), Err(without_record));
        fs::remove_file(&sym.0).unwrap();
        let line = verify_nak(&nak.0, None).unwrap();
        let without_hash = format!("{}: does not hold a symbol hash", nak.0.display());
        assert!(line.ends_with(&without_hash), "{line}");
        assert_eq!(symbolize(&nak.0, &[ARENA_CODE_OFFSET], None, None), Err(without_hash));
    }

    #[test]
    fn verify_names_the_genesis_key_of_a_rotated_publisher_and_refuses_a_forged_key_chain() {
        let nak = TempFile::new("rotated.nak");
        let genesis = parse_publisher_key_file(&PUBLISHER_KEY).unwrap();
        let rotated = parse_publisher_key_file(&build_rotated_key_file(&genesis, &[0x40; 32]).unwrap()).unwrap();
        let image = build_image_signed_by(&rotated, None);
        fs::write(&nak.0, &image).unwrap();
        let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
        let line = verify_nak(&nak.0, None).unwrap();
        let signed_by = format!(
            "{}: signed by {}, signing key {} (rotation 1), build {}",
            nak.0.display(),
            format_pubkey_hex(&genesis.identity.genesis),
            format_pubkey_hex(&rotated.identity.active),
            format_build_id(&header)
        );
        assert_eq!(line.lines().next(), Some(signed_by.as_str()));

        let mut forged = rotated.clone();
        *forged.chain.last_mut().unwrap() ^= 1;
        fs::write(&nak.0, build_image_signed_by(&forged, None)).unwrap();
        assert_eq!(
            verify_nak(&nak.0, None),
            Err(format!(
                "{}: its key chain has a link whose signature does not verify",
                nak.0.display()
            ))
        );
    }

    // Catches `verify` that names a publisher for an app that no nak opens, and one that misses the key after a rotation
    #[test]
    fn verify_refuses_the_public_key_of_the_viewer_with_the_command_that_creates_a_key() {
        let nak = TempFile::new("viewer_key.nak");
        let viewer = parse_publisher_key_file(include_bytes!("../viewer/viewer.seed")).unwrap();
        let rotated = parse_publisher_key_file(&build_rotated_key_file(&viewer, &[0x40; 32]).unwrap()).unwrap();
        for key in [viewer, rotated] {
            fs::write(&nak.0, build_image_signed_by(&key, None)).unwrap();
            let refusal = verify_nak(&nak.0, None).unwrap_err();
            assert!(refusal.contains("the public key of the viewer"), "{refusal}");
            assert!(refusal.contains("nak-pack keygen"), "{refusal}");
        }
    }

    #[test]
    fn verify_refuses_an_app_of_a_newer_abi() {
        let nak = TempFile::new("newer_abi.nak");
        let mut image = build_image(None);
        let abi_at = offset_of!(NakHeader, abi_version);
        image[abi_at..abi_at + 2].copy_from_slice(&(ABI_VERSION + 1).to_le_bytes());
        fs::write(&nak.0, image).unwrap();
        let refusal = verify_nak(&nak.0, None).unwrap_err();
        assert!(
            refusal.contains(&format!("ABI version {}", ABI_VERSION + 1)),
            "{refusal}"
        );
    }

    #[test]
    fn verify_refuses_a_table_and_an_image_past_their_limits() {
        let nak = TempFile::new("limits.nak");
        let sym = TempFile::new("limits.sym");
        fs::write(&nak.0, build_image(Some(SYMBOL_TABLE))).unwrap();
        fs::write(&sym.0, vec![b'\n'; MAX_SYM_BYTES as usize + 1]).unwrap();
        assert_eq!(
            verify_nak(&nak.0, None),
            Err(format!(
                "{}: exceeds the {MAX_SYM_BYTES} B symbol table limit",
                sym.0.display()
            ))
        );
        let image = build_image(Some(SYMBOL_TABLE));
        let records = parse_nak_envelope(&image).unwrap().trailing_tlv.len() + MAX_TRAILING_TLV_BYTES + 1;
        fs::write(&nak.0, [&image[..], &vec![0; MAX_TRAILING_TLV_BYTES + 1]].concat()).unwrap();
        assert_eq!(
            verify_nak(&nak.0, None),
            Err(format!(
                "{}: its records after the code take {records} bytes, above {MAX_TRAILING_TLV_BYTES}",
                nak.0.display()
            ))
        );
    }

    #[test]
    fn a_pack_without_functions_removes_the_sym_of_an_earlier_pack_and_says_so() {
        let nak = TempFile::new("repack.nak");
        let sym = TempFile::new("repack.sym");
        let with_symbols = Packed {
            image: build_image(Some(SYMBOL_TABLE)),
            symbol_table: Some(SYMBOL_TABLE.to_owned()),
            asset_index: None,
        };
        let line = write_packed(&with_symbols, &nak.0, None).unwrap();
        assert!(
            line.ends_with(&format!("and {} (1 symbols)", sym.0.display())),
            "{line}"
        );
        assert_eq!(fs::read_to_string(&sym.0).unwrap(), SYMBOL_TABLE);
        let without_symbols = Packed {
            image: build_image(None),
            symbol_table: None,
            asset_index: None,
        };
        let size = without_symbols.image.len();
        let removed = format!(
            "wrote {} ({size} bytes) and removed the {} of an earlier pack, the ELF does not hold function symbols",
            nak.0.display(),
            sym.0.display()
        );
        assert_eq!(write_packed(&without_symbols, &nak.0, None), Ok(removed));
        assert!(!sym.0.exists());
        assert!(verify_nak(&nak.0, None).is_ok());
        let without = format!(
            "wrote {} ({size} bytes) without {}, the ELF does not hold function symbols",
            nak.0.display(),
            sym.0.display()
        );
        assert_eq!(write_packed(&without_symbols, &nak.0, None), Ok(without));
    }

    // Catches a copy into the one file that takes a file changed, swapped for a link out of the folder or for a FIFO
    // after the walk of the folder, and a failed copy that leaves a partial file, a new `.sym` or a changed earlier one file
    #[test]
    fn a_one_file_refuses_a_file_swapped_after_the_walk_and_keeps_the_earlier_one_file() {
        let root = TempFolder::new("one-file-swapped");
        let dist = root.0.join("dist");
        fs::create_dir_all(dist.join("photos")).unwrap();
        fs::write(dist.join("notes.txt"), b"plain text").unwrap();
        fs::write(dist.join("photos").join("a.txt"), b"a photo").unwrap();
        let packed = Packed {
            image: build_image(Some(SYMBOL_TABLE)),
            symbol_table: Some(SYMBOL_TABLE.to_owned()),
            asset_index: Some(build_folder_index(&dist).unwrap()),
        };
        let out = root.0.join("site.nak");
        let sym = root.0.join("site.sym");
        fs::write(&out, b"an earlier one file").unwrap();
        let assert_refused = |reason: &str| {
            let refused = write_packed(&packed, &out, Some(&dist)).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            assert_eq!(fs::read(&out).unwrap(), b"an earlier one file");
            assert!(!sym.exists());
            let names: Vec<_> = (fs::read_dir(&root.0).unwrap().flatten())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(names.iter().all(|name| !name.ends_with(".partial")), "{names:?}");
        };

        fs::write(dist.join("notes.txt"), b"plain text, changed").unwrap();
        assert_refused("notes.txt changed while nak-pack read the folder");
        fs::write(dist.join("notes.txt"), b"plain text").unwrap();

        let outside = root.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("a.txt"), b"a photo").unwrap();
        fs::rename(dist.join("photos"), root.0.join("photos-moved")).unwrap();
        link_folder(&outside, &dist.join("photos"));
        assert_refused("is not a file of the folder by the rules nakd serves it with");
        unlink_folder(&dist.join("photos"));
        fs::rename(root.0.join("photos-moved"), dist.join("photos")).unwrap();

        #[cfg(unix)]
        {
            fs::remove_file(dist.join("notes.txt")).unwrap();
            let status = process::Command::new("mkfifo")
                .arg(dist.join("notes.txt"))
                .status()
                .unwrap();
            assert!(status.success());
            assert_refused("not a regular file");
            fs::remove_file(dist.join("notes.txt")).unwrap();
            fs::write(dist.join("notes.txt"), b"plain text").unwrap();
        }

        let line = write_packed(&packed, &out, Some(&dist)).unwrap();
        assert!(line.contains("one file, the index and 2 assets"), "{line}");
        assert_eq!(fs::read_to_string(&sym).unwrap(), SYMBOL_TABLE);
        let one = fs::read(&out).unwrap();
        assert!(one.ends_with(b"plain texta photo"));
    }

    // Catches a reader that takes an index length a Host would refuse to fetch, below the head of an index or past its
    // cap, from a record the publisher signed
    #[test]
    fn verify_refuses_a_signed_asset_index_record_whose_index_length_is_out_of_range() {
        let key = parse_publisher_key_file(&PUBLISHER_KEY).unwrap();
        let nak = TempFile::new("index-range.nak");
        let tlv_total_bytes = (TLV_HEADER_BYTES + ASSET_INDEX_RECORD_BYTES) as u32;
        for index_bytes in [3, u32::MAX] {
            let record = AssetIndexRecord {
                tlv_total_bytes,
                index_bytes,
                assets_total_bytes: 0,
                index_sha256: [0; 32],
            };
            let mut tlv = TLV_TAG_ASSET_INDEX.to_le_bytes().to_vec();
            tlv.extend_from_slice(&(ASSET_INDEX_RECORD_BYTES as u32).to_le_bytes());
            tlv.extend_from_slice(bytemuck::bytes_of(&record));
            fs::write(&nak.0, sign_records(&key, &tlv)).unwrap();
            let refused = verify_nak(&nak.0, None).unwrap_err();
            assert!(
                refused.contains(&format!("names an index of {index_bytes} bytes")),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_pack_whose_out_ends_in_sym_is_refused_before_it_writes() {
        let key = TempFile::new("out-sym.key");
        fs::write(&key.0, PUBLISHER_KEY).unwrap();
        for name in ["out-sym.sym", "out-sym.SyM"] {
            let out = TempFile::new(name);
            let refused = write_pack(&build_pack(Path::new("absent.elf"), &key.0, &out.0));
            let expected = format!(
                "--out {} cannot end in .sym, since pack writes the symbol table there",
                out.0.display()
            );
            assert_eq!(refused, Err(expected));
            assert!(!out.0.exists(), "{name}");
        }
    }

    #[test]
    fn symbolize_names_the_function_of_each_pc_only_for_the_build_and_the_table_of_the_nak() {
        let nak = TempFile::new("symbolize.nak");
        let sym = TempFile::new("symbolize.sym");
        let kept = TempFile::new("kept-elsewhere.sym");
        let image = build_image(Some(SYMBOL_TABLE));
        fs::write(&nak.0, &image).unwrap();
        fs::write(&sym.0, SYMBOL_TABLE).unwrap();
        let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
        let build_id = format_build_id(&header);
        let pc = ARENA_CODE_OFFSET + 2;
        assert_eq!(
            symbolize(&nak.0, &[pc, ARENA_CODE_OFFSET], Some(&build_id), None).as_deref(),
            Ok("nak_render+0x2\nnak_render+0x0")
        );
        let other_id = format!("{:08x}", u32::from_str_radix(&build_id, 16).unwrap() ^ 1);
        assert_eq!(
            symbolize(&nak.0, &[pc], Some(&other_id), None),
            Err(format!(
                "--build {other_id} does not match {}, which is build {build_id}",
                nak.0.display()
            ))
        );
        assert_eq!(
            symbolize(&nak.0, &[pc, pc + 0x100], None, None),
            Err(format!(
                "pc 0x{:08x} is outside the functions of {}",
                pc + 0x100,
                sym.0.display()
            ))
        );
        fs::write(&sym.0, SYMBOL_TABLE.replace("nak_render", "nak_paint")).unwrap();
        assert_eq!(
            symbolize(&nak.0, &[pc], None, None),
            Err(format!(
                "{}: does not match this .nak, it comes from another build or is damaged",
                sym.0.display()
            ))
        );
        fs::remove_file(&sym.0).unwrap();
        fs::write(&kept.0, SYMBOL_TABLE).unwrap();
        assert_eq!(
            symbolize(&nak.0, &[pc], None, Some(&kept.0)).as_deref(),
            Ok("nak_render+0x2")
        );
        let absent = TempFile::new("absent-symbolize.sym");
        let named_missing = symbolize(&nak.0, &[pc], None, Some(&absent.0)).unwrap_err();
        let cannot_read = format!("cannot read {}", absent.0.display());
        assert!(named_missing.starts_with(&cannot_read), "{named_missing}");

        assert!(matches!(
            parse(&["symbolize", "a.nak", "0x0001A2C4", "--build", "3F9A12C0", "--sym", "kept.sym"]),
            Ok(Action::Symbolize { pcs, build: Some(build), sym: Some(sym), .. })
                if pcs == [0x1a2c4] && build == "3f9a12c0" && sym.as_os_str() == "kept.sym"
        ));
        assert!(matches!(
            parse(&["symbolize", "a.nak", "1a2c4", "0x00010010 < 0x0001000c<0x00010044"]),
            Ok(Action::Symbolize {
                pcs,
                build: None,
                sym: None,
                ..
            }) if pcs == [0x1a2c4, 0x10010, 0x1000c, 0x10044]
        ));
        assert!(matches!(
            parse(&["symbolize", "a.nak"]),
            Err(message) if message == "symbolize requires a pc"
        ));
        assert!(matches!(
            parse(&["symbolize", "a.nak", "0x1a2c4", "--build", "3f9a"]),
            Err(message) if message == "--build expects the 8 hex digits of the crash banner, got '3f9a'"
        ));
    }

    #[test]
    fn keygen_prints_the_public_key_of_the_key_it_writes_and_pubkey_prints_it_again() {
        let file = TempFile::new("keygen.key");
        let line = write_key(&file.0).unwrap();
        let key: [u8; 32] = fs::read(&file.0).unwrap().try_into().unwrap();
        let pubkey = format_pubkey_hex(&derive_pubkey(&key));
        assert!(line.ends_with(&format!("public key {pubkey}")), "{line}");
        assert_eq!(read_pubkey_line(&file.0).unwrap(), pubkey);
        let rfc_8032_test_1 = TempFile::new("rfc8032.key");
        fs::write(&rfc_8032_test_1.0, RFC_8032_TEST_1_SECRET).unwrap();
        assert_eq!(
            read_pubkey_line(&rfc_8032_test_1.0).unwrap(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        assert!(matches!(
            parse(&["pubkey", "dev.key", "--key", "k"]),
            Err(message) if message == "pubkey does not take --key"
        ));
    }

    #[test]
    fn delegate_takes_one_server_key_one_to_eight_names_and_a_positive_day_count() {
        let pubkey = "AB".repeat(32);
        let base = ["delegate", "--key", "p.key", "--san", "localhost", "--out", "c.der"];
        let with = |extra: &[&str]| parse(&[base.as_slice(), extra].concat());
        assert!(matches!(
            with(&["--server-pubkey", &pubkey]),
            Ok(Action::WriteDelegate(Delegate { server_key: ServerKey::Pubkey(key), days: None, sans, .. }))
                if key == [0xAB; 32] && sans == ["localhost"]
        ));
        assert!(matches!(
            with(&["--server-key", "s.key", "--days", "7"]),
            Ok(Action::WriteDelegate(Delegate {
                server_key: ServerKey::File(_),
                days: Some(7),
                ..
            }))
        ));
        let nine_names: Vec<&str> = ["--san", "a.example"].repeat(8);
        let short_pubkey = "AB".repeat(31) + "A";
        let short_pubkey_error =
            format!("--server-pubkey expected 64 hex digits for public key, got 63 in '{short_pubkey}'");
        let rows: [(&[&str], &str); 7] = [
            (
                &["--server-key", "s.key", "--server-pubkey", &pubkey],
                "cannot combine --server-key and --server-pubkey",
            ),
            (&[], "delegate requires --server-key <file> or --server-pubkey <hex>"),
            (
                &["--server-key", "s.key", "--days", "0"],
                "--days expects an integer from 1 to 4294967295",
            ),
            (
                &["--server-key", "s.key", "--days", "4294967296"],
                "--days expects an integer from 1 to 4294967295",
            ),
            (
                &[["--server-key", "s.key"].as_slice(), &nine_names].concat(),
                "delegate requires 1 to 8 --san entries, got 9",
            ),
            (
                &["--server-key", "s.key", "--title", "T"],
                "delegate does not take --title",
            ),
            (&["--server-pubkey", &short_pubkey], &short_pubkey_error),
        ];
        for (extra, expected) in rows {
            assert!(matches!(with(extra), Err(message) if message == expected), "{expected}");
        }
        assert!(matches!(
            parse(&["delegate", "--key", "p.key", "--server-key", "s.key", "--out", "c.der"]),
            Err(message) if message == "delegate requires 1 to 8 --san entries, got 0"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "k", "--out", "a.nak", "--san", "localhost"]),
            Err(message) if message == "pack does not take --san"
        ));
    }

    #[test]
    fn a_delegation_is_signed_by_the_publisher_for_the_server_key_and_starts_at_the_epoch() {
        let publisher = TempFile::new("publisher.key");
        let server = TempFile::new("server.key");
        fs::write(&publisher.0, [0x11; 32]).unwrap();
        fs::write(&server.0, [0x22; 32]).unwrap();
        let from_file = Delegate {
            key: publisher.0.clone(),
            server_key: ServerKey::File(server.0.clone()),
            sans: vec!["[::1]".into(), "127.0.0.1".into(), "nak-labs.org".into()],
            days: None,
            out: PathBuf::from("unused.der"),
        };
        let from_pubkey = Delegate {
            key: publisher.0.clone(),
            server_key: ServerKey::Pubkey(derive_pubkey(&[0x22; 32])),
            sans: vec!["::1".into(), "nak-labs.org".into()],
            days: None,
            out: PathBuf::from("unused.der"),
        };
        let loopback = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        for (delegate, sans) in [
            (
                &from_file,
                vec![
                    DelegationSan::Ipv6(loopback),
                    DelegationSan::Ipv4([127, 0, 0, 1]),
                    DelegationSan::Dns("nak-labs.org"),
                ],
            ),
            (
                &from_pubkey,
                vec![DelegationSan::Ipv6(loopback), DelegationSan::Dns("nak-labs.org")],
            ),
        ] {
            let der = build_delegate(delegate, NOT_AFTER).unwrap();
            let parsed = parse_delegation_cert(&der).unwrap();
            assert_eq!((parsed.not_before, parsed.not_after), (0, NOT_AFTER));
            assert_eq!(parsed.sans(), sans.as_slice());
            assert_eq!(parsed.server_pubkey, derive_pubkey(&[0x22; 32]));
            assert_eq!(parsed.publisher_pubkey, derive_pubkey(&[0x11; 32]));
            let publisher = VerifyingKey::from_bytes(&parsed.publisher_pubkey).unwrap();
            let signature = Signature::from_bytes(&parsed.publisher_sig);
            assert!(publisher.verify_strict(parsed.tbs_der, &signature).is_ok());
        }
        let own = Delegate {
            server_key: ServerKey::File(publisher.0.clone()),
            ..from_file
        };
        assert_eq!(
            build_delegate(&own, NOT_AFTER).err().as_deref(),
            Some("server key must differ from the publisher key so the publisher key stays offline")
        );
        let mut off_curve = [0; 32];
        off_curve[0] = 2;
        for pubkey in [off_curve, [0; 32]] {
            let weak = Delegate {
                key: publisher.0.clone(),
                server_key: ServerKey::Pubkey(pubkey),
                sans: vec!["nak-labs.org".into()],
                days: None,
                out: PathBuf::from("unused.der"),
            };
            assert_eq!(
                build_delegate(&weak, NOT_AFTER).err().as_deref(),
                Some("--server-pubkey is not a valid non-weak Ed25519 public key")
            );
        }
        let upper = Delegate {
            sans: vec!["Nak-labs.org".into()],
            ..from_pubkey
        };
        assert_eq!(
            build_delegate(&upper, NOT_AFTER).err().as_deref(),
            Some("invalid --san 'Nak-labs.org': expected an IP address or a lowercase DNS name")
        );
    }

    #[test]
    fn a_delegation_without_days_does_not_expire_and_with_days_ends_that_many_days_after_the_run() {
        let publisher = TempFile::new("lifetime-publisher.key");
        let out = TempFile::new("lifetime.der");
        fs::write(&publisher.0, [0x11; 32]).unwrap();
        let delegate = |days| Delegate {
            key: publisher.0.clone(),
            server_key: ServerKey::Pubkey(derive_pubkey(&[0x22; 32])),
            sans: vec!["nak-labs.org".into()],
            days,
            out: out.0.clone(),
        };
        let read_clock = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();

        let printed = write_delegate(&delegate(None)).unwrap();
        assert!(printed.ends_with("(does not expire)"), "{printed}");
        let der = fs::read(&out.0).unwrap();
        let parsed = parse_delegation_cert(&der).unwrap();
        assert_eq!((parsed.not_before, parsed.not_after), (0, NO_EXPIRATION_SECS));

        let before = read_clock();
        let printed = write_delegate(&delegate(Some(7))).unwrap();
        let after = read_clock();
        assert!(printed.ends_with("(valid for 7 days)"), "{printed}");
        let der = fs::read(&out.0).unwrap();
        let parsed = parse_delegation_cert(&der).unwrap();
        assert_eq!(parsed.not_before, 0);
        assert!(
            (before + 7 * 86_400..=after + 7 * 86_400).contains(&parsed.not_after),
            "{}",
            parsed.not_after
        );

        let printed = write_delegate(&delegate(Some(1))).unwrap();
        assert!(printed.ends_with("(valid for 1 day)"), "{printed}");
    }

    #[test]
    fn rotate_takes_one_key_and_one_out_and_no_other_flag() {
        assert!(matches!(
            parse(&["rotate", "--out", "new.key", "--key", "old.key"]),
            Ok(Action::WriteRotate { key, out })
                if key.as_os_str() == "old.key" && out.as_os_str() == "new.key"
        ));
        let rows: [(&[&str], &str); 3] = [
            (&["rotate", "--key", "old.key"], "rotate requires --out <file>"),
            (&["rotate", "--out", "new.key"], "rotate requires --key <file>"),
            (
                &[
                    "rotate",
                    "--key",
                    "old.key",
                    "--out",
                    "new.key",
                    "--san",
                    "nak-labs.org",
                ],
                "rotate does not take --san",
            ),
        ];
        for (args, expected) in rows {
            assert!(matches!(parse(args), Err(message) if message == expected), "{expected}");
        }
    }

    // Catches a folder read with the text of the OS, a key file whose seed and chain come from two rotations, and a
    // known manifest flag named among the unknown ones
    #[test]
    fn a_folder_a_key_of_two_rotations_and_a_known_manifest_flag_read_as_their_causes() {
        let error = read_publisher_key(&env::temp_dir()).unwrap_err();
        assert!(error.ends_with(": a folder, and nak-pack reads files"), "{error}");
        let genesis = TempFile::new("mixed-genesis.key");
        let once = TempFile::new("mixed-once.key");
        fs::write(&genesis.0, [0x11; 32]).unwrap();
        write_rotate(&genesis.0, &once.0).unwrap();
        let mut mixed = fs::read(&once.0).unwrap();
        mixed[..32].copy_from_slice(&[0x11; 32]);
        assert_eq!(
            parse_publisher_key_file(&mixed).err(),
            Some("its key chain ends at another key than the key of its seed".to_owned())
        );
        let unknown = 1 << KNOWN_MANIFEST_FLAGS.trailing_ones();
        let flags = PackError::ManifestFlags(MANIFEST_PREFETCH_ROUTE | unknown).to_string();
        assert_eq!(flags, format!("sets the unknown manifest flags 0x{unknown:08x}"));
    }

    #[test]
    fn a_rotated_key_prints_its_genesis_key_delegates_with_its_chain_and_a_cut_one_is_refused() {
        let genesis = TempFile::new("rotate-genesis.key");
        let once = TempFile::new("rotate-once.key");
        let twice = TempFile::new("rotate-twice.key");
        fs::write(&genesis.0, [0x11; 32]).unwrap();
        let genesis_hex = format_pubkey_hex(&derive_pubkey(&[0x11; 32]));
        let line = write_rotate(&genesis.0, &once.0).unwrap();
        assert!(line.contains(&format!("public key {genesis_hex}")), "{line}");
        assert!(line.ends_with("(rotation 1)"), "{line}");
        write_rotate(&once.0, &twice.0).unwrap();
        assert!(
            write_rotate(&once.0, &twice.0)
                .unwrap_err()
                .starts_with("cannot create")
        );
        let bytes = fs::read(&twice.0).unwrap();
        let rotated = parse_publisher_key_file(&bytes).unwrap();
        assert_eq!(rotated.identity.chain_len, 2);
        for key in [&genesis, &once, &twice] {
            assert_eq!(read_pubkey_line(&key.0).unwrap(), genesis_hex);
        }

        let delegate = |key: &TempFile, server_key| Delegate {
            key: key.0.clone(),
            server_key,
            sans: vec!["nak-labs.org".into()],
            days: None,
            out: PathBuf::from("unused.der"),
        };
        let der = build_delegate(
            &delegate(&twice, ServerKey::Pubkey(derive_pubkey(&[0x22; 32]))),
            NOT_AFTER,
        )
        .unwrap();
        let parsed = parse_delegation_cert(&der).unwrap();
        assert_eq!(parsed.key_chain, rotated.key_chain());
        assert_eq!(parsed.publisher_pubkey, rotated.identity.active);
        assert_eq!(
            build_delegate(
                &delegate(&twice, ServerKey::Pubkey(derive_pubkey(&[0x11; 32]))),
                NOT_AFTER
            )
            .err()
            .as_deref(),
            Some("server key must differ from the publisher key so the publisher key stays offline"),
            "the genesis key of the chain as the server key"
        );
        let as_server_key =
            build_delegate(&delegate(&genesis, ServerKey::File(twice.0.clone())), NOT_AFTER).unwrap_err();
        assert!(
            as_server_key.ends_with(&format!("expected 32 bytes, got {}", bytes.len())),
            "{as_server_key}"
        );

        let cut = TempFile::new("rotate-cut.key");
        let elf = TempFile::new("rotate-cut.elf");
        let out = TempFile::new("rotate-cut-out.key");
        fs::write(&cut.0, &bytes[..bytes.len() - 1]).unwrap();
        fs::write(&elf.0, b"an ELF is read before the key").unwrap();
        let refusals = [
            ("pubkey", read_pubkey_line(&cut.0).err()),
            ("rotate", write_rotate(&cut.0, &out.0).err()),
            ("pack", write_pack(&build_pack(&elf.0, &cut.0, &out.0)).err()),
            (
                "delegate",
                build_delegate(
                    &delegate(&cut, ServerKey::Pubkey(derive_pubkey(&[0x22; 32]))),
                    NOT_AFTER,
                )
                .err(),
            ),
        ];
        for (command, error) in refusals {
            let error = error.unwrap_or_else(|| panic!("{command} takes a cut key file"));
            assert!(error.starts_with("invalid key"), "{command}: {error}");
        }
        assert!(!out.0.exists());
    }

    #[test]
    fn a_day_count_that_ends_past_the_year_9999_is_refused() {
        let delegate = Delegate {
            key: PathBuf::from("unused.key"),
            server_key: ServerKey::Pubkey(derive_pubkey(&[0x22; 32])),
            sans: vec!["nak-labs.org".into()],
            days: Some(u32::MAX),
            out: PathBuf::from("unused.der"),
        };
        assert_eq!(
            write_delegate(&delegate).err().as_deref(),
            Some("--days 4294967295 exceeds the maximum validity year (9999)")
        );
    }

    #[test]
    fn sign_update_takes_its_files_and_flags_and_endorse_refuses_a_flag_of_another_command() {
        let sign_update = ["sign-update", "--key", "k", "--changelog", "c", "--out", "u"];
        let with = |extra: &[&'static str]| parse(&[sign_update.as_slice(), extra].concat());
        assert!(matches!(
            with(&["nak-a.zlib", "nak-b.zlib", "--release", "0.2.0"]),
            Ok(Action::WriteSignUpdate(SignUpdate { files, release, endorsement: None, .. }))
                if files.len() == 2 && release == ReleaseVersion::parse("0.2.0").unwrap()
        ));
        for (extra, error) in [
            (
                &["--release", "0.2.0"][..],
                "sign-update requires a nak-<target>.zlib file",
            ),
            (&["nak-a.zlib"][..], "sign-update requires --release <X.Y.Z>"),
            (
                &["nak-a.zlib", "--release", "v0.2.0"][..],
                "--release expects a version X.Y.Z, got 'v0.2.0'",
            ),
        ] {
            assert!(matches!(with(extra), Err(message) if message == error), "{error}");
        }
        let signer = format_pubkey_hex(&derive_pubkey(&[0x31; 32]));
        let endorse = [
            "endorse",
            "--key",
            "k",
            "--signer-pubkey",
            signer.as_str(),
            "--out",
            "e",
        ];
        assert!(matches!(
            parse(&[endorse.as_slice(), &["--days", "7"]].concat()),
            Ok(Action::WriteEndorse(Endorse { days: Some(7), .. }))
        ));
        assert!(matches!(
            parse(&[endorse.as_slice(), &["--san", "localhost"]].concat()),
            Err(message) if message == "endorse does not take --san"
        ));
    }

    #[test]
    fn sign_update_writes_the_manifest_the_library_builds_and_refuses_every_input_a_client_would_refuse() {
        let folder = TempFolder::new("sign-update");
        let at = |name: &str| folder.0.join(name);
        let (daily, cold) = ([0x31; 32], [0x33; 32]);
        let (daily_key, cold_key) = (derive_pubkey(&daily), derive_pubkey(&cold));
        fs::write(at("daily.key"), daily).unwrap();
        fs::write(at("cold.key"), cold).unwrap();
        let triple = "x86_64-pc-windows-msvc";
        let zlib_path = at(&format!("nak-{triple}.zlib"));
        let zlib = compress_to_vec_zlib(b"nak release binary", 6);
        fs::write(&zlib_path, &zlib).unwrap();
        let changelog = "## v0.2.0 (2026-12-08)\n\n### Added\n\n- In-app updates\n";
        fs::write(at("CHANGELOG.md"), changelog).unwrap();
        let line = write_endorse(&Endorse {
            key: at("cold.key"),
            signer: daily_key,
            days: None,
            out: at("daily.endorsement"),
        })
        .unwrap();
        assert!(line.ends_with("(does not expire)"), "{line}");
        let write_endorsement = |name: &str, endorsement: UpdateEndorsement| {
            fs::write(at(name), endorsement.to_bytes()).unwrap();
        };
        write_endorsement(
            "other.endorsement",
            build_endorsement(&cold, &derive_pubkey(&[0x34; 32]), NO_EXPIRATION_SECS),
        );
        write_endorsement("grant.endorsement", build_endorsement(&cold, &daily_key, 4_102_444_800));
        write_endorsement("ended.endorsement", build_endorsement(&cold, &daily_key, 86_400));
        let sign_update = |files: Vec<PathBuf>, release: &str, endorsement: Option<&str>, key: &str| {
            write_sign_update(&SignUpdate {
                files,
                release: ReleaseVersion::parse(release).unwrap(),
                key: at(key),
                changelog: at("CHANGELOG.md"),
                endorsement: endorsement.map(at),
                out: at("update-v1"),
            })
        };
        let release = ReleaseVersion::parse("0.2.0").unwrap();
        let files = [UpdateFile { triple, zlib: &zlib }];
        let key_change = build_endorsement(&cold, &daily_key, NO_EXPIRATION_SECS);
        let signed_by = format!("signed by {}", format_pubkey_hex(&daily_key));
        let endorsed_by = format!("{signed_by}, endorsed by {}", format_pubkey_hex(&cold_key));
        for (endorsement_file, endorsement, line_end) in [
            (None, None, signed_by.clone()),
            (
                Some("daily.endorsement"),
                Some(key_change),
                format!("{endorsed_by} (no expiry)"),
            ),
        ] {
            let line = sign_update(vec![zlib_path.clone()], "0.2.0", endorsement_file, "daily.key").unwrap();
            assert!(line.ends_with(&format!("for v0.2.0 (1 target), {line_end}")), "{line}");
            let unsigned = build_unsigned_update(release, &files, changelog, endorsement, None).unwrap();
            let built = sign_update_manifest(&unsigned, &daily).unwrap();
            assert_eq!(fs::read(at("update-v1")).unwrap(), built);
        }
        let line = sign_update(vec![zlib_path.clone()], "0.2.0", Some("grant.endorsement"), "daily.key").unwrap();
        assert!(line.ends_with(&format!("{endorsed_by} (expires 2100-01-01)")), "{line}");

        let refusals = [
            (
                sign_update(vec![zlib_path.clone()], "0.2.1", None, "daily.key"),
                "the first release of the changelog is 0.2.0, and the release to sign is 0.2.1",
            ),
            (
                sign_update(vec![zlib_path.clone(), zlib_path.clone()], "0.2.0", None, "daily.key"),
                "the file of x86_64-pc-windows-msvc is given twice",
            ),
            (
                sign_update(vec![zlib_path.clone()], "0.2.0", Some("ended.endorsement"), "daily.key"),
                "the endorsement ended at 86400",
            ),
            (
                sign_update(vec![zlib_path.clone()], "0.2.0", Some("other.endorsement"), "daily.key"),
                "the endorsement is signed for another signing key",
            ),
        ];
        for (outcome, error) in refusals {
            assert_eq!(outcome, Err(error.to_owned()));
        }
        let unnamed = sign_update(vec![at("CHANGELOG.md")], "0.2.0", None, "daily.key").unwrap_err();
        assert!(unnamed.ends_with("is not named nak-<target>.zlib"), "{unnamed}");
        fs::write(
            at("CHANGELOG.md"),
            "## v0.2.0 (2026-12-08)\n- An item outside a section\n",
        )
        .unwrap();
        assert_eq!(
            sign_update(vec![zlib_path.clone()], "0.2.0", None, "missing.key"),
            Err("the changelog has an item outside a section, line 2".to_owned())
        );
        fs::write(at("CHANGELOG.md"), "é".repeat(MAX_CHANGELOG_BYTES / 2 + 1)).unwrap();
        assert_eq!(
            sign_update(vec![zlib_path], "0.2.0", None, "daily.key"),
            Err(format!(
                "{}: is larger than {MAX_CHANGELOG_BYTES} bytes",
                at("CHANGELOG.md").display()
            ))
        );
        let unread: Vec<PathBuf> = (0..=MAX_UPDATE_TARGETS)
            .map(|index| at(&format!("nak-target-{index}.zlib")))
            .collect();
        assert_eq!(
            sign_update(unread, "0.2.0", None, "daily.key"),
            Err(UpdateBuildError::Format(UpdateError::TargetCount(MAX_UPDATE_TARGETS + 1)).to_string())
        );
    }

    // Catches a bundle of a bare `.nak` with `--assets` whose app differs from the one file of the same pack, a slot
    // left without the place of the app or with another one, a payload that does not end the bundle, and a CheckSum of
    // the runtime that stays and no longer matches the file
    #[test]
    fn a_bare_nak_with_its_assets_and_its_one_file_bundle_into_the_same_bytes() {
        let root = TempFolder::new("bundle-same-bytes");
        let app = AssetApp::write(&root.0);
        let runtime = root.0.join("nak.exe");
        fs::write(&runtime, build_runtime(Some(16), false, build_plain_slot())).unwrap();
        let [from_bare, from_one_file] = ["from-bare", "from-one-file"].map(|folder| {
            fs::create_dir(root.0.join(folder)).unwrap();
            root.0.join(folder).join("app.exe")
        });
        write_bundle(&bundle_of(&app.bare, &from_bare, Some(&app.dist), &runtime)).unwrap();
        let line = write_bundle(&bundle_of(&app.one_file, &from_one_file, None, &runtime)).unwrap();
        let one_file = fs::read(&app.one_file).unwrap();
        let bundle = fs::read(&from_bare).unwrap();
        assert!(bundle == fs::read(&from_one_file).unwrap());
        let slot = read_runtime_slot(&bundle);
        let payload_at = slot.payload_offset as usize;
        assert!(line.contains(&format!("{payload_at} of the runtime")), "{line}");
        assert!(bundle[payload_at..] == one_file[..]);
        assert_eq!(slot.payload_len, one_file.len() as u64);
        let checksum_at = PE_OPTIONAL_AT + 64;
        assert_eq!(&bundle[checksum_at..checksum_at + 4], &[0; 4]);
    }

    // Catches a runtime or an app that becomes a bundle that a nak would not start or that would carry a signature it
    // breaks, an input that `--out` overwrites, a refusal that leaves a partial file or an output behind, a PE whose
    // headers do not parse taken as an ELF, and the section headers of a PE with 4 directories read as its Certificate
    // Table
    #[test]
    fn bundle_refuses_each_runtime_and_app_it_cannot_join_with_its_reason() {
        let root = TempFolder::new("bundle-refusals");
        let app = AssetApp::write(&root.0);
        let bare_image = root.0.join("plain.nak");
        fs::write(&bare_image, build_image(None)).unwrap();
        let viewer_key = parse_publisher_key_file(include_bytes!("../viewer/viewer.seed")).unwrap();
        let viewer_image = root.0.join("viewer.nak");
        fs::write(&viewer_image, build_image_signed_by(&viewer_key, None)).unwrap();
        let out = root.0.join("app.exe");
        let mut filled = build_plain_slot();
        write_payload_range(&mut filled, 1, 1);
        let mut offset_only = build_plain_slot();
        write_payload_range(&mut offset_only, 7, 0);
        let mut newer_slot = build_plain_slot();
        newer_slot[16..20].copy_from_slice(&2u32.to_le_bytes());
        let slot_of_range = |min: u16, max: u16| {
            let mut slot = build_plain_slot();
            slot[20..22].copy_from_slice(&min.to_le_bytes());
            slot[22..24].copy_from_slice(&max.to_le_bytes());
            slot
        };
        let damaged = |directories: u32, at: usize, bytes: &[u8]| {
            let mut runtime = build_runtime(Some(directories), false, build_plain_slot());
            runtime[at..at + bytes.len()].copy_from_slice(bytes);
            runtime
        };
        let without_slot = build_runtime(Some(16), false, [0; BUNDLE_SLOT_BYTES]);
        let twice = [
            build_runtime(Some(16), false, build_plain_slot()),
            build_plain_slot().to_vec(),
        ]
        .concat();
        let newer_abi = format!("runs versions {0} to {0}", ABI_VERSION + 1);
        let older_abi = format!("runs versions 0 to {}", ABI_VERSION - 1);
        let runtimes = [
            ("without-slot", without_slot, "does not hold the slot of a bundle"),
            ("twice", twice, "holds the magic of the slot more than once"),
            ("filled", build_runtime(Some(16), false, filled), "is a bundle already"),
            (
                "offset-only",
                build_runtime(Some(16), false, offset_only),
                "is a bundle already",
            ),
            (
                "newer-slot",
                build_runtime(Some(16), false, newer_slot),
                "has a slot of version 2",
            ),
            (
                "newer-abi",
                build_runtime(Some(16), false, slot_of_range(ABI_VERSION + 1, ABI_VERSION + 1)),
                &newer_abi,
            ),
            (
                "older-abi",
                build_runtime(Some(16), false, slot_of_range(0, ABI_VERSION - 1)),
                &older_abi,
            ),
            (
                "signed",
                build_runtime(Some(16), true, build_plain_slot()),
                "carries an Authenticode signature",
            ),
            ("pe-far", damaged(16, 0x3C, &u32::MAX.to_le_bytes()), DAMAGED_PE),
            ("pe-signature", damaged(16, PE_HEADER_AT, b"NE\0\0"), DAMAGED_PE),
            (
                "optional-past-end",
                damaged(16, PE_HEADER_AT + 20, &u16::MAX.to_le_bytes()),
                DAMAGED_PE,
            ),
            (
                "optional-magic",
                damaged(16, PE_OPTIONAL_AT, &0x107u16.to_le_bytes()),
                DAMAGED_PE,
            ),
            (
                "entry-past-optional",
                damaged(4, PE_OPTIONAL_AT + 108, &16u32.to_le_bytes()),
                DAMAGED_PE,
            ),
        ];
        let assert_refused = |bundle: &Bundle, reason: &str| {
            let refused = write_bundle(bundle).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            assert!(!out.exists(), "{reason}");
            let names: Vec<_> = (fs::read_dir(&root.0).unwrap().flatten())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(names.iter().all(|name| !name.ends_with(".partial")), "{names:?}");
        };
        for (name, bytes, reason) in runtimes {
            let runtime = root.0.join(format!("{name}.exe"));
            fs::write(&runtime, bytes).unwrap();
            assert_refused(&bundle_of(&app.one_file, &out, None, &runtime), reason);
        }

        let runtime = root.0.join("nak.exe");
        fs::write(&runtime, build_runtime(None, false, build_plain_slot())).unwrap();
        let apps = [
            (
                &app.bare,
                None,
                "signs an asset index, so bundle needs --assets <folder>",
            ),
            (&app.one_file, Some(&app.dist), "is a one file that holds its assets"),
            (&bare_image, Some(&app.dist), "does not sign one"),
            (&viewer_image, None, "the public key of the viewer inside nak"),
        ];
        for (nak, assets, reason) in apps {
            assert_refused(&bundle_of(nak, &out, assets.map(PathBuf::as_path), &runtime), reason);
        }
        let as_app = bundle_of(&app.one_file, &app.one_file, None, &runtime);
        let one_file = fs::read(&app.one_file).unwrap();
        assert!(
            write_bundle(&as_app)
                .unwrap_err()
                .contains("names the app, which bundle reads")
        );
        assert_eq!(fs::read(&app.one_file).unwrap(), one_file);
        let as_runtime = bundle_of(&app.one_file, &runtime, None, &runtime);
        assert!(
            write_bundle(&as_runtime)
                .unwrap_err()
                .contains("names the runtime, which bundle reads")
        );
        let index = app.bare.with_extension("nakidx");
        let index_bytes = fs::read(&index).unwrap();
        let as_index = bundle_of(&app.bare, &index, Some(&app.dist), &runtime);
        assert!(
            write_bundle(&as_index)
                .unwrap_err()
                .contains("names the asset index, which bundle reads")
        );
        assert_eq!(fs::read(&index).unwrap(), index_bytes);
        let default_runtime = Bundle {
            runtime: None,
            ..bundle_of(&app.one_file, &out, None, &runtime)
        };
        assert_refused(
            &default_runtime,
            "is missing beside nak-pack, so pass a nak with --runtime <file>",
        );

        let out_folder = root.0.join("out-folder");
        fs::create_dir(&out_folder).unwrap();
        let into_folder = write_bundle(&bundle_of(&app.one_file, &out_folder, None, &runtime)).unwrap_err();
        assert!(into_folder.contains("is a folder"), "{into_folder}");
        assert_eq!(fs::read_dir(&out_folder).unwrap().count(), 0);
        assert_refused(
            &bundle_of(&app.one_file, &out, None, &out_folder),
            "a folder, and nak-pack reads files",
        );

        let line = write_bundle(&bundle_of(&app.one_file, &out, None, &runtime)).unwrap();
        assert!(line.starts_with(&format!("wrote {}", out.display())), "{line}");
        for (min, max) in [(ABI_VERSION, ABI_VERSION + 5), (0, ABI_VERSION)] {
            let edge = root.0.join(format!("abi-{min}-{max}.exe"));
            fs::write(&edge, build_runtime(Some(16), false, slot_of_range(min, max))).unwrap();
            write_bundle(&bundle_of(&app.one_file, &root.0.join("edge.exe"), None, &edge)).unwrap();
        }

        // Four directories end before the Certificate Table, and the `.data` header stands where directory 4 would be
        let few_directories = root.0.join("four-directories.exe");
        fs::write(&few_directories, build_runtime(Some(4), false, build_plain_slot())).unwrap();
        let from_few = root.0.join("from-four-directories.exe");
        write_bundle(&bundle_of(&app.one_file, &from_few, None, &few_directories)).unwrap();
        let checksum_at = PE_OPTIONAL_AT + 64;
        assert_eq!(&fs::read(&from_few).unwrap()[checksum_at..checksum_at + 4], &[0; 4]);
    }

    // Catches a cap that lets a PE pass the size Windows starts and its signatures fit in, one that holds back a PE
    // below it or an ELF of any size, and a sum of lengths that wraps
    #[test]
    fn a_pe_bundle_stops_at_the_cap_and_an_elf_bundle_at_the_largest_length() {
        assert!(check_bundle_len(MAX_PE_BUNDLE_BYTES - 10, 10, true).is_ok());
        let refused = check_bundle_len(MAX_PE_BUNDLE_BYTES - 10, 11, true).unwrap_err();
        assert!(
            refused.contains(&format!("{} bytes", MAX_PE_BUNDLE_BYTES + 1)),
            "{refused}"
        );
        assert!(check_bundle_len(MAX_PE_BUNDLE_BYTES, 1 << 40, false).is_ok());
        assert!(check_bundle_len(u64::MAX, 1, false).is_err());
    }

    // Catches a bundle that fails once its partial file exists and leaves that file behind, writes an output, or
    // changes the output of an earlier bundle
    #[test]
    fn a_bundle_whose_asset_copy_fails_removes_its_partial_and_keeps_the_earlier_out() {
        let root = TempFolder::new("bundle-copy-fails");
        let app = AssetApp::write(&root.0);
        let runtime = root.0.join("nak.exe");
        fs::write(&runtime, build_runtime(Some(16), false, build_plain_slot())).unwrap();
        let out = root.0.join("app.exe");
        write_bundle(&bundle_of(&app.one_file, &out, None, &runtime)).unwrap();
        let earlier = fs::read(&out).unwrap();
        let mut one_file = fs::read(&app.one_file).unwrap();
        *one_file.last_mut().unwrap() ^= 1;
        let changed = root.0.join("changed.nak");
        fs::write(&changed, one_file).unwrap();
        fs::write(app.dist.join("notes.txt"), b"plain text, changed").unwrap();
        let failures = [
            (
                bundle_of(&changed, &out, None, &runtime),
                "differ from its entry in the index the image signs",
            ),
            (
                bundle_of(&app.bare, &out, Some(&app.dist), &runtime),
                "notes.txt changed while nak-pack read the folder",
            ),
        ];
        for (bundle, reason) in failures {
            let refused = write_bundle(&bundle).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            assert_eq!(fs::read(&out).unwrap(), earlier, "{reason}");
            let names: Vec<_> = (fs::read_dir(&root.0).unwrap().flatten())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(names.iter().all(|name| !name.ends_with(".partial")), "{names:?}");
        }
    }

    // Catches an `--out` inside the folder of the assets, which replaces an asset or joins the next pack, an `--assets`
    // that is not a folder or misses a file of the index and fails only after the runtime is written, and lengths of a
    // signed index that wrap past the cap of a bundle
    #[test]
    fn bundle_refuses_an_out_among_the_assets_a_wrong_folder_and_assets_past_a_file() {
        let root = TempFolder::new("bundle-assets-refusals");
        let app = AssetApp::write(&root.0);
        let runtime = root.0.join("nak.exe");
        fs::write(&runtime, build_runtime(None, false, build_plain_slot())).unwrap();
        let out = root.0.join("app.exe");
        let empty = root.0.join("empty");
        fs::create_dir(&empty).unwrap();
        let assets_before = list_names(&app.dist);
        let huge_index = encode_asset_index(&[AssetEntry {
            path: "/huge.bin",
            len: u64::MAX - 8,
            sha256: [0; 32],
            size: [0, 0],
        }])
        .unwrap();
        let huge = root.0.join("huge.nak");
        write_packed(&build_asset_packed(huge_index), &huge, None).unwrap();
        let refusals = [
            (
                app.dist.join("app.exe"),
                &app.bare,
                app.dist.clone(),
                "lies inside --assets",
            ),
            (
                app.dist.join("photos").join("new").join("app.exe"),
                &app.bare,
                app.dist.clone(),
                "lies inside --assets",
            ),
            (out.clone(), &app.bare, app.one_file.clone(), "is not a folder"),
            (out.clone(), &app.bare, root.0.join("missing"), "is not a folder"),
            (
                out.clone(),
                &app.bare,
                empty.clone(),
                "is missing, and the index names it",
            ),
            (out.clone(), &huge, empty.clone(), "take more bytes than a file holds"),
        ];
        for (out_path, nak, assets, reason) in refusals {
            let refused = write_bundle(&bundle_of(nak, &out_path, Some(&assets), &runtime)).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            assert!(!out_path.exists(), "{reason}");
            assert_eq!(list_names(&app.dist), assets_before, "{reason}");
            assert!(list_names(&root.0).iter().all(|name| !name.ends_with(".partial")));
        }
        let missing = write_bundle(&bundle_of(&app.bare, &out, Some(&empty), &runtime)).unwrap_err();
        assert!(missing.contains(&empty.display().to_string()), "{missing}");
    }

    // Catches a PE bundle that keeps the version info of nak beside the new one, a title, an internal name or an
    // original file name that does not follow the app and `--out`, `.exe` kept in the internal name, a file icon of nak
    // left in the bundle, an icon of group 1 lost or changed, and a payload that does not start at the end of the
    // edited runtime
    #[test]
    fn a_pe_bundle_takes_the_title_of_its_app_and_drops_the_file_icon_of_nak() {
        let root = TempFolder::new("bundle-resources");
        let runtime = root.0.join("nak.exe");
        let runtime_bytes = build_runtime(Some(16), false, build_plain_slot());
        fs::write(&runtime, &runtime_bytes).unwrap();
        let titled = root.0.join("notes.nak");
        write_titled_app(&titled, "Notes Ωmega");
        let untitled = root.0.join("plain.nak");
        fs::write(&untitled, build_image(None)).unwrap();
        let apps = [
            (&titled, "notes.exe", "Notes Ωmega", "notes"),
            (&untitled, "Plain App.EXE", "Plain App", "Plain App"),
        ];
        for (app, out_name, title, internal_name) in apps {
            let out = root.0.join(out_name);
            write_bundle(&bundle_of(app, &out, None, &runtime)).unwrap();
            let bundle = fs::read(&out).unwrap();
            let resources = read_resources(&bundle);
            assert_eq!(resources.icons, [1, 2], "{out_name}");
            assert_eq!(resources.groups, [1], "{out_name}");
            assert_eq!(resources.languages, [1033], "{out_name}");
            let read_string = |key: &str| {
                (resources.strings.iter())
                    .find(|(name, _)| name == key)
                    .map(|(_, text)| text.as_str())
            };
            assert_eq!(read_string("FileDescription"), Some(title));
            assert_eq!(read_string("ProductName"), Some(title));
            assert_eq!(read_string("InternalName"), Some(internal_name));
            assert_eq!(read_string("OriginalFilename"), Some(out_name));
            assert_eq!(read_string("FileVersion"), Some("0.1.0"));
            for id in [1, 2] {
                assert_eq!(read_icon_bytes(&bundle, id), read_icon_bytes(&runtime_bytes, id));
            }
            let slot = read_runtime_slot(&bundle);
            let payload_at = slot.payload_offset as usize;
            assert_eq!(&bundle[payload_at..], &fs::read(app).unwrap()[..]);
            assert_eq!(payload_at + slot.payload_len as usize, bundle.len());
        }

        let shared_runtime = root.0.join("shared-icon.exe");
        let shared = build_nak_resources(&[(1, &[1, 2]), (2, &[2, 3])], true);
        let shared_bytes = build_pe_runtime(16, false, build_plain_slot(), PeLayout::new(Some(&shared)));
        fs::write(&shared_runtime, &shared_bytes).unwrap();
        let out = root.0.join("shared.exe");
        write_bundle(&bundle_of(&titled, &out, None, &shared_runtime)).unwrap();
        let bundle = fs::read(&out).unwrap();
        let resources = read_resources(&bundle);
        assert_eq!((resources.icons, resources.groups), (vec![1, 2], vec![1]));
        assert_eq!(read_icon_bytes(&bundle, 2), read_icon_bytes(&shared_bytes, 2));
    }

    // Catches a PE without the resources of nak written as a bundle that cannot start or that keeps the file icon of
    // nak, a malformed icon group taken as one, a damaged resource section handed to `editpe`, which panics or shifts
    // the sections after `.rsrc`, a `.rsrc` whose new size crosses the address of a section above it, an icon kept as an
    // empty table, a refusal that touches an earlier `--out`, a `.rsrc` at the end whose directory grows inside its
    // spare bytes refused, a title or a file name whose UTF-16 form is the magic of the slot, and a runtime whose only
    // magic sits in a version string the edit replaces reported as such a title
    #[test]
    fn bundle_refuses_a_pe_without_the_resources_of_nak_and_a_title_that_writes_the_magic() {
        let root = TempFolder::new("bundle-resource-refusals");
        let plain = root.0.join("plain.nak");
        fs::write(&plain, build_image(None)).unwrap();
        let out = root.0.join("app.exe");
        let pe_of = |layout: PeLayout| build_pe_runtime(16, false, build_plain_slot(), layout);
        let nak_with = |groups: &[(u32, &[u32])], has_strings: bool| build_nak_resources(groups, has_strings);
        let mut missing_icon = nak_with(&[(1, &[1, 2])], true);
        (missing_icon.root_mut().get_mut(ResourceEntryName::ID(RT_ICON)))
            .and_then(ResourceEntry::as_table_mut)
            .unwrap()
            .remove(ResourceEntryName::ID(2));
        let mut cursor_group = nak_with(NAK_ICON_GROUPS, true);
        edit_group(&mut cursor_group, 1, |bytes| bytes[2] = 2);
        let mut cut_group = nak_with(NAK_ICON_GROUPS, true);
        edit_group(&mut cut_group, 2, |bytes| bytes.truncate(bytes.len() - 1));
        let mut without_raw = build_runtime(Some(16), false, build_plain_slot());
        let rsrc_header = PE_OPTIONAL_AT + 112 + 16 * 8 + 40;
        without_raw[rsrc_header + 20..rsrc_header + 24].fill(0);
        let mut past_raw = build_runtime(Some(16), false, build_plain_slot());
        let raw_len = u32::from_le_bytes(past_raw[rsrc_header + 16..rsrc_header + 20].try_into().unwrap());
        let size_at = PE_OPTIONAL_AT + 112 + 2 * 8 + 4;
        past_raw[size_at..size_at + 4].copy_from_slice(&(raw_len + 1).to_le_bytes());
        let without_file_icon = nak_with(&[(1, &[1, 2])], true);
        let mut empty_icon = nak_with(&[(1, &[1, 2])], true);
        (empty_icon.root_mut().get_mut(ResourceEntryName::ID(RT_ICON)))
            .and_then(ResourceEntry::as_table_mut)
            .unwrap()
            .insert(ResourceEntryName::ID(2), ResourceEntry::Table(ResourceTable::default()));
        let mut slot_in_strings = nak_with(NAK_ICON_GROUPS, true);
        let mut info = slot_in_strings.get_version_info().unwrap().unwrap();
        let slot_text: String = (build_plain_slot().as_chunks::<2>().0.iter())
            .map(|pair| char::from_u32(u32::from(u16::from_le_bytes(*pair))).unwrap())
            .collect();
        info.strings[0].strings.insert("FileDescription".to_owned(), slot_text);
        slot_in_strings.remove_version_info().unwrap();
        slot_in_strings.set_version_info(&info).unwrap();
        let long_title = root.0.join("long.nak");
        write_titled_app(&long_title, &"Long title ".repeat(11));
        let near_page = build_resources_of_size(&without_file_icon, PE_SECTION_ALIGNMENT - 0x40);
        let measure = root.0.join("measure");
        fs::create_dir(&measure).unwrap();
        let measure_runtime = measure.join("rsrc-last.exe");
        let last_layout = PeLayout {
            has_reloc: false,
            ..PeLayout::new(Some(&near_page))
        };
        fs::write(&measure_runtime, pe_of(last_layout)).unwrap();
        write_bundle(&bundle_of(
            &long_title,
            &measure.join("app.exe"),
            None,
            &measure_runtime,
        ))
        .unwrap();
        let read_raw_len =
            |bytes: &[u8]| u32::from_le_bytes(bytes[rsrc_header + 16..rsrc_header + 20].try_into().unwrap());
        let grown_raw = read_raw_len(&fs::read(measure.join("app.exe")).unwrap());
        let near_raw = read_raw_len(&pe_of(PeLayout::new(Some(&near_page))));
        assert!(near_raw == PE_SECTION_ALIGNMENT && grown_raw > near_raw);
        let runtimes = [
            (
                "without-resources",
                pe_of(PeLayout::new(None)),
                "is a PE without resources",
            ),
            (
                "without-strings",
                pe_of(PeLayout::new(Some(&nak_with(NAK_ICON_GROUPS, false)))),
                "without the version strings of nak",
            ),
            (
                "without-group-1",
                pe_of(PeLayout::new(Some(&nak_with(&[(2, &[3, 4])], true)))),
                "without icon group 1 and its icons",
            ),
            (
                "missing-icon",
                pe_of(PeLayout::new(Some(&missing_icon))),
                "without icon group 1 and its icons",
            ),
            (
                "empty-group-1",
                pe_of(PeLayout::new(Some(&nak_with(&[(1, &[])], true)))),
                "without icon group 1 and its icons",
            ),
            (
                "cursor-group-1",
                pe_of(PeLayout::new(Some(&cursor_group))),
                "without icon group 1 and its icons",
            ),
            (
                "empty-group-2",
                pe_of(PeLayout::new(Some(&nak_with(&[(1, &[1, 2]), (2, &[])], true)))),
                DAMAGED_RESOURCES,
            ),
            ("cut-group-2", pe_of(PeLayout::new(Some(&cut_group))), DAMAGED_RESOURCES),
            ("without-raw", without_raw, DAMAGED_RESOURCES),
            ("past-raw", past_raw, DAMAGED_RESOURCES),
            (
                "shrinks",
                pe_of(PeLayout {
                    rsrc_spare: 0x800,
                    ..PeLayout::new(Some(&without_file_icon))
                }),
                CANNOT_REWRITE,
            ),
            (
                "full-headers",
                pe_of(PeLayout {
                    headers_bytes: PE_OPTIONAL_AT + 112 + 16 * 8 + 3 * 40,
                    ..PeLayout::new(Some(&without_file_icon))
                }),
                CANNOT_REWRITE,
            ),
            (
                "crosses-next",
                pe_of(PeLayout {
                    rsrc_spare: grown_raw - near_raw,
                    ..PeLayout::new(Some(&near_page))
                }),
                CANNOT_REWRITE,
            ),
            (
                "crosses-bss",
                pe_of(PeLayout {
                    has_bss: true,
                    ..last_layout
                }),
                CANNOT_REWRITE,
            ),
            (
                "empty-icon",
                pe_of(PeLayout::new(Some(&empty_icon))),
                "without icon group 1 and its icons",
            ),
            (
                "slot-in-strings",
                build_pe_runtime(
                    16,
                    false,
                    [0x90; BUNDLE_SLOT_BYTES],
                    PeLayout::new(Some(&slot_in_strings)),
                ),
                "does not hold the slot of a bundle",
            ),
        ];
        let earlier = b"an earlier bundle".as_slice();
        fs::write(&out, earlier).unwrap();
        let assert_refused = |runtime: &Path, nak: &Path, out: &Path, reason: &str| {
            let refused = write_bundle(&bundle_of(nak, out, None, runtime)).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
            let names = list_names(&root.0);
            assert!(names.iter().all(|name| !name.ends_with(".partial")), "{names:?}");
        };
        for (name, bytes, reason) in runtimes {
            let runtime = root.0.join(format!("{name}.exe"));
            fs::write(&runtime, bytes).unwrap();
            assert_refused(&runtime, &long_title, &out, reason);
            assert!(fs::read(&out).unwrap() == earlier, "{name}");
        }

        let last = root.0.join("rsrc-last.exe");
        let last_bytes = pe_of(PeLayout {
            rsrc_spare: 0x800,
            has_reloc: false,
            ..PeLayout::new(Some(&without_file_icon))
        });
        fs::write(&last, &last_bytes).unwrap();
        write_bundle(&bundle_of(&long_title, &out, None, &last)).unwrap();
        let bundle = fs::read(&out).unwrap();
        let slot = read_runtime_slot(&bundle);
        assert!(slot.payload_offset <= last_bytes.len() as u64);
        assert_eq!(slot.payload_offset + slot.payload_len, bundle.len() as u64);
        let resources = read_resources(&bundle[..slot.payload_offset as usize]);
        assert!(
            resources
                .strings
                .contains(&("ProductName".to_owned(), "Long title ".repeat(11)))
        );

        let grows = root.0.join("grows.exe");
        let grows_bytes = pe_of(PeLayout::new(Some(&without_file_icon)));
        fs::write(&grows, &grows_bytes).unwrap();
        write_bundle(&bundle_of(&long_title, &out, None, &grows)).unwrap();
        let bundle = fs::read(&out).unwrap();
        let slot = read_runtime_slot(&bundle);
        assert!(slot.payload_offset > grows_bytes.len() as u64);
        assert_eq!(read_resources(&bundle[..slot.payload_offset as usize]).groups, [1]);

        let magic = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
        let magic_name: String = (magic.as_chunks::<2>().0.iter())
            .map(|pair| char::from_u32(u32::from(u16::from_le_bytes(*pair))).unwrap())
            .collect();
        let magic_app = root.0.join("magic.nak");
        write_titled_app(&magic_app, &magic_name);
        let runtime = root.0.join("nak.exe");
        fs::write(&runtime, build_runtime(Some(16), false, build_plain_slot())).unwrap();
        let magic_out = root.0.join(format!("{magic_name}.exe"));
        let magic_text = "the title of";
        assert_refused(&runtime, &magic_app, &out, magic_text);
        assert_refused(&runtime, &plain, &magic_out, magic_text);
        assert!(!magic_out.exists());
    }

    // The PE64 of `build_pe_runtime` holds `.data` with the slot, `.rsrc` with `resources` and `rsrc_spare` raw bytes
    // after them, then `.reloc` when `has_reloc` is set, and its section data starts at `headers_bytes`
    #[rustfmt::skip]
    #[derive(Clone, Copy)]
    struct PeLayout<'a> {
        resources     : Option<&'a ResourceDirectory>,
        rsrc_spare    : u32,
        has_reloc     : bool,
        has_bss       : bool,
        headers_bytes : usize,
    }

    impl<'a> PeLayout<'a> {
        fn new(resources: Option<&'a ResourceDirectory>) -> Self {
            PeLayout {
                resources,
                rsrc_spare: 0,
                has_reloc: true,
                has_bss: false,
                headers_bytes: PE_HEADERS_BYTES,
            }
        }
    }

    struct BundleResources {
        icons: Vec<u32>,
        groups: Vec<u32>,
        strings: Vec<(String, String)>,
        languages: Vec<u32>,
    }

    struct AssetApp {
        dist: PathBuf,
        bare: PathBuf,
        one_file: PathBuf,
    }

    impl AssetApp {
        fn write(root: &Path) -> Self {
            let dist = root.join("dist");
            fs::create_dir_all(dist.join("photos")).unwrap();
            fs::write(dist.join("notes.txt"), b"plain text").unwrap();
            fs::write(dist.join("photos").join("a.txt"), b"a photo").unwrap();
            let packed = build_asset_packed(build_folder_index(&dist).unwrap());
            let bare = root.join("app.nak");
            let one_file = root.join("site.nak");
            write_packed(&packed, &bare, None).unwrap();
            write_packed(&packed, &one_file, Some(&dist)).unwrap();
            Self { dist, bare, one_file }
        }
    }

    fn build_asset_packed(index: Vec<u8>) -> Packed {
        let assets_total_bytes = AssetIndex::parse(&index).unwrap().assets_total_bytes();
        let record = AssetIndexRecord {
            tlv_total_bytes: (TLV_HEADER_BYTES + ASSET_INDEX_RECORD_BYTES) as u32,
            index_bytes: index.len() as u32,
            assets_total_bytes,
            index_sha256: Sha256::digest(&index).into(),
        };
        let mut tlv = TLV_TAG_ASSET_INDEX.to_le_bytes().to_vec();
        tlv.extend_from_slice(&(ASSET_INDEX_RECORD_BYTES as u32).to_le_bytes());
        tlv.extend_from_slice(bytemuck::bytes_of(&record));
        let key = parse_publisher_key_file(&PUBLISHER_KEY).unwrap();
        Packed {
            image: sign_records(&key, &tlv),
            symbol_table: None,
            asset_index: Some(index),
        }
    }

    fn list_names(folder: &Path) -> Vec<String> {
        let mut names = Vec::new();
        let mut waiting = vec![folder.to_path_buf()];
        while let Some(next) = waiting.pop() {
            for entry in fs::read_dir(&next).unwrap().flatten() {
                let path = entry.path();
                names.push(path.strip_prefix(folder).unwrap().to_string_lossy().into_owned());
                if path.is_dir() {
                    waiting.push(path);
                }
            }
        }
        names.sort();
        names
    }

    fn bundle_of(app: &Path, out: &Path, assets: Option<&Path>, runtime: &Path) -> Bundle {
        Bundle {
            app: app.to_path_buf(),
            out: out.to_path_buf(),
            assets: assets.map(Path::to_path_buf),
            runtime: Some(runtime.to_path_buf()),
        }
    }

    fn build_runtime(directories: Option<u32>, is_signed: bool, slot: [u8; BUNDLE_SLOT_BYTES]) -> Vec<u8> {
        match directories {
            Some(directories) => {
                let resources = build_nak_resources(NAK_ICON_GROUPS, true);
                build_pe_runtime(directories, is_signed, slot, PeLayout::new(Some(&resources)))
            }
            None => [&[0x90; 0x200][..], &slot, &[0x90; 0x100]].concat(),
        }
    }

    fn build_pe_runtime(directories: u32, is_signed: bool, slot: [u8; BUNDLE_SLOT_BYTES], layout: PeLayout) -> Vec<u8> {
        let rsrc_va = 2 * PE_SECTION_ALIGNMENT;
        let rsrc = layout.resources.map(|resources| {
            let mut bytes = resources.build(rsrc_va);
            let raw_len = (bytes.len() as u32).next_multiple_of(PE_FILE_ALIGNMENT) + layout.rsrc_spare;
            bytes.resize(raw_len as usize, 0);
            (resources.size(), bytes)
        });
        let mut data = slot.to_vec();
        data.resize(PE_FILE_ALIGNMENT as usize, 0x90);
        let mut sections = vec![(*b".data\0\0\0", data.len() as u32, data)];
        if let Some((size, bytes)) = &rsrc {
            sections.push((*b".rsrc\0\0\0", *size, bytes.clone()));
        }
        if layout.has_reloc {
            sections.push((
                *b".reloc\0\0",
                PE_FILE_ALIGNMENT,
                vec![0x11; PE_FILE_ALIGNMENT as usize],
            ));
        }
        if layout.has_bss {
            sections.push((*b".bss\0\0\0\0", PE_SECTION_ALIGNMENT, Vec::new()));
        }
        let optional_len = 112 + 8 * directories as usize;
        let mut bytes = vec![0; layout.headers_bytes];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3C..0x40].copy_from_slice(&(PE_HEADER_AT as u32).to_le_bytes());
        bytes[PE_HEADER_AT..PE_HEADER_AT + 4].copy_from_slice(b"PE\0\0");
        bytes[PE_HEADER_AT + 4..PE_HEADER_AT + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        bytes[PE_HEADER_AT + 6..PE_HEADER_AT + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        bytes[PE_HEADER_AT + 20..PE_HEADER_AT + 22].copy_from_slice(&(optional_len as u16).to_le_bytes());
        write_u32_at(&mut bytes, PE_OPTIONAL_AT, 0x20B);
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 32, PE_SECTION_ALIGNMENT);
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 36, PE_FILE_ALIGNMENT);
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 60, layout.headers_bytes as u32);
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 64, 0x1234_5678);
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 108, directories);
        if let Some((size, _)) = rsrc.as_ref().filter(|_| directories > 2) {
            write_u32_at(&mut bytes, PE_OPTIONAL_AT + 112 + 2 * 8, rsrc_va);
            write_u32_at(&mut bytes, PE_OPTIONAL_AT + 112 + 2 * 8 + 4, *size);
        }
        if is_signed && directories > 4 {
            write_u32_at(&mut bytes, PE_OPTIONAL_AT + 112 + 4 * 8, 0x1000);
            write_u32_at(&mut bytes, PE_OPTIONAL_AT + 112 + 4 * 8 + 4, 8);
        }
        let mut raw_at = layout.headers_bytes as u32;
        let mut virtual_at = PE_SECTION_ALIGNMENT;
        for (index, (name, virtual_len, data)) in sections.iter().enumerate() {
            let at = PE_OPTIONAL_AT + optional_len + index * 40;
            bytes[at..at + 8].copy_from_slice(name);
            write_u32_at(&mut bytes, at + 8, *virtual_len);
            write_u32_at(&mut bytes, at + 12, virtual_at);
            write_u32_at(&mut bytes, at + 16, data.len() as u32);
            write_u32_at(&mut bytes, at + 20, if data.is_empty() { 0 } else { raw_at });
            write_u32_at(&mut bytes, at + 36, 0x4000_0040);
            raw_at += data.len() as u32;
            virtual_at += virtual_len.next_multiple_of(PE_SECTION_ALIGNMENT);
        }
        write_u32_at(&mut bytes, PE_OPTIONAL_AT + 56, virtual_at);
        for (_, _, data) in &sections {
            bytes.extend_from_slice(data);
        }
        bytes
    }

    fn build_resources_of_size(resources: &ResourceDirectory, size: u32) -> ResourceDirectory {
        let mut filler_len = 0;
        loop {
            let mut data = ResourceData::default();
            data.set_data(vec![0x5A; filler_len]);
            let mut languages = ResourceTable::default();
            languages.insert(ResourceEntryName::ID(0), ResourceEntry::Data(data));
            let mut names = ResourceTable::default();
            names.insert(ResourceEntryName::ID(1), ResourceEntry::Table(languages));
            let mut sized = resources.clone();
            sized
                .root_mut()
                .insert(ResourceEntryName::ID(RT_RCDATA), ResourceEntry::Table(names));
            if sized.size() >= size {
                return sized;
            }
            filler_len += (size - sized.size()) as usize;
        }
    }

    fn edit_group(resources: &mut ResourceDirectory, group: u32, edit: impl FnOnce(&mut Vec<u8>)) {
        let data = (resources.root_mut().get_mut(ResourceEntryName::ID(RT_GROUP_ICON)))
            .and_then(ResourceEntry::as_table_mut)
            .and_then(|groups| groups.get_mut(ResourceEntryName::ID(group)))
            .and_then(ResourceEntry::as_table_mut)
            .and_then(|languages| languages.get_mut(ResourceEntryName::ID(0)))
            .and_then(ResourceEntry::as_data_mut)
            .unwrap();
        let mut bytes = data.data().to_vec();
        edit(&mut bytes);
        data.set_data(bytes);
    }

    fn write_u32_at(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn build_nak_resources(groups: &[(u32, &[u32])], has_strings: bool) -> ResourceDirectory {
        let in_language = |bytes: Vec<u8>| {
            let mut data = ResourceData::default();
            data.set_data(bytes);
            let mut languages = ResourceTable::default();
            languages.insert(ResourceEntryName::ID(0), ResourceEntry::Data(data));
            ResourceEntry::Table(languages)
        };
        let mut icons = ResourceTable::default();
        let mut group_table = ResourceTable::default();
        for &(group, ids) in groups {
            let mut entries = [0, 0, 1, 0].to_vec();
            entries.extend_from_slice(&(ids.len() as u16).to_le_bytes());
            for &id in ids {
                icons.insert(ResourceEntryName::ID(id), in_language(vec![id as u8; 40]));
                entries.extend_from_slice(&[0x10; 12]);
                entries.extend_from_slice(&(id as u16).to_le_bytes());
            }
            group_table.insert(ResourceEntryName::ID(group), in_language(entries));
        }
        let mut info = VersionInfo::default();
        if has_strings {
            let strings = [
                ("FileDescription", "NAK"),
                ("ProductName", "NAK"),
                ("FileVersion", "0.1.0"),
            ];
            info.strings.push(VersionStringTable {
                key: "040904B0".to_owned(),
                strings: (strings.into_iter())
                    .map(|(key, text)| (key.to_owned(), text.to_owned()))
                    .collect(),
            });
        }
        let mut names = ResourceTable::default();
        names.insert(ResourceEntryName::ID(1), in_language(info.build()));
        let mut resources = ResourceDirectory::default();
        let root = resources.root_mut();
        root.insert(ResourceEntryName::ID(RT_ICON), ResourceEntry::Table(icons));
        root.insert(ResourceEntryName::ID(RT_GROUP_ICON), ResourceEntry::Table(group_table));
        root.insert(ResourceEntryName::ID(RT_VERSION), ResourceEntry::Table(names));
        resources
    }

    fn read_resources(bundle: &[u8]) -> BundleResources {
        let image = Image::parse(bundle).unwrap();
        let resources = image.resource_directory().unwrap();
        let ids_of = |kind: u32| -> Vec<u32> {
            let table = resources
                .root()
                .get(ResourceEntryName::ID(kind))
                .and_then(ResourceEntry::as_table);
            (table.map(ResourceTable::entries).unwrap_or_default().into_iter())
                .filter_map(|name| match name {
                    ResourceEntryName::ID(id) => Some(*id),
                    ResourceEntryName::Name(_) => None,
                })
                .collect()
        };
        let names = resources
            .root()
            .get(ResourceEntryName::ID(RT_VERSION))
            .and_then(ResourceEntry::as_table);
        let languages = names
            .and_then(|names| names.get(ResourceEntryName::ID(1)))
            .and_then(ResourceEntry::as_table)
            .map(|languages| {
                (languages.entries().into_iter())
                    .filter_map(|name| match name {
                        ResourceEntryName::ID(id) => Some(*id),
                        ResourceEntryName::Name(_) => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let info = resources.get_version_info().unwrap().unwrap();
        let strings = (info.strings.iter())
            .flat_map(|table| table.strings.iter())
            .map(|(key, text)| (key.clone(), text.clone()))
            .collect();
        BundleResources {
            icons: ids_of(RT_ICON),
            groups: ids_of(RT_GROUP_ICON),
            strings,
            languages,
        }
    }

    fn read_icon_bytes(bundle: &[u8], id: u32) -> Vec<u8> {
        let image = Image::parse(bundle).unwrap();
        let resources = image.resource_directory().unwrap();
        let languages = (resources.root().get(ResourceEntryName::ID(RT_ICON)))
            .and_then(ResourceEntry::as_table)
            .and_then(|icons| icons.get(ResourceEntryName::ID(id)))
            .and_then(ResourceEntry::as_table)
            .unwrap();
        let first = languages.entries()[0];
        languages
            .get(first)
            .and_then(ResourceEntry::as_data)
            .unwrap()
            .data()
            .to_vec()
    }

    fn write_titled_app(path: &Path, title: &str) {
        let mut tlv = TLV_TAG_TITLE.to_le_bytes().to_vec();
        tlv.extend_from_slice(&(title.len() as u32).to_le_bytes());
        tlv.extend_from_slice(title.as_bytes());
        let key = parse_publisher_key_file(&PUBLISHER_KEY).unwrap();
        fs::write(path, sign_records(&key, &tlv)).unwrap();
    }

    fn read_runtime_slot(bundle: &[u8]) -> BundleSlot {
        let magic = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
        let at = (bundle.windows(magic.len()))
            .position(|window| window == magic)
            .unwrap();
        BundleSlot::parse(bundle[at..at + BUNDLE_SLOT_BYTES].try_into().unwrap())
    }
}
