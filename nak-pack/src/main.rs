#![warn(clippy::indexing_slicing)]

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
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use std::vec;

use ed25519_dalek::VerifyingKey;

use nak_abi::delegation::{DelegationSan, MAX_DELEGATION_SANS, NO_EXPIRATION_SECS, validate_dns_name};
use nak_abi::nak_file::{
    BUILD_ID_BYTES, MAX_DESCRIPTION_BYTES, MAX_IMAGE_BYTES, MAX_SYM_BYTES, MAX_TITLE_BYTES, MetadataTextError,
    NakEnvelope, SYM_FILE_SUFFIX, find_symbols, validate_metadata_str,
};
use nak_abi::rotation::has_chain_key;
use nak_pack::{
    PackOptions, Packed, PublisherKeyFile, VerifiedImage, VerifyError, build_delegation_with_chain,
    build_rotated_key_file, derive_pubkey, format_build_id, format_pubkey_hex, generate_seed, is_symbol_table_of,
    pack_with_options, parse_pubkey_hex, parse_publisher_key_file, verify_image,
};

const RELEASE_DATE: Option<&str> = match option_env!("NAK_RELEASE_DATE") {
    Some(date) if !date.is_empty() => Some(date),
    _ => None,
};
const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Packs an rv32im ELF into a signed .nak app.";
const ERROR_LABEL: &str = "error:";
const HEADING_STYLE: &str = "1";
const NAME_STYLE: &str = "32";
const ERROR_STYLE: &str = "1;91";
const ANSI_TERMINAL_VARIABLES: [&str; 5] = ["TERM", "WT_SESSION", "COLORTERM", "TERM_PROGRAM", "TERMINAL_EMULATOR"];
const PACK_FLAGS: [&str; 4] = ["--key", "--out", "--title", "--description"];
const DELEGATE_FLAGS: [&str; 6] = ["--key", "--out", "--server-key", "--server-pubkey", "--san", "--days"];
const ROTATE_FLAGS: [&str; 2] = ["--key", "--out"];
const VERIFY_FLAGS: [&str; 1] = ["--sym"];
const SYMBOLIZE_FLAGS: [&str; 2] = ["--build", "--sym"];
const SECS_PER_DAY: u64 = 86_400;

fn main() -> ExitCode {
    let result = match parse_command(env::args_os().skip(1).collect()) {
        Ok(Action::WriteKey(path)) => write_key(&path),
        Ok(Action::PrintPubkey(path)) => read_pubkey_line(&path),
        Ok(Action::WritePack {
            elf,
            key,
            out,
            title,
            description,
        }) => {
            let options = PackOptions {
                title: title.as_deref(),
                description: description.as_deref(),
                key_chain: None,
            };
            write_pack(&elf, &key, &out, options)
        }
        Ok(Action::WriteDelegate(delegate)) => write_delegate(&delegate),
        Ok(Action::WriteRotate { key, out }) => write_rotate(&key, &out),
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

fn write_pack(elf_path: &Path, key_path: &Path, out_path: &Path, options: PackOptions<'_>) -> Result<String, String> {
    let sym_extension = SYM_FILE_SUFFIX.trim_start_matches('.');
    if out_path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(sym_extension))
    {
        return Err(format!(
            "--out {} cannot end in {SYM_FILE_SUFFIX}, since pack writes the symbol table there",
            out_path.display()
        ));
    }
    let elf = read_file(elf_path).map_err(|e| format!("cannot read {}: {e}", elf_path.display()))?;
    let key = read_publisher_key(key_path)?;
    let options = PackOptions {
        key_chain: key.key_chain(),
        ..options
    };
    let packed = pack_with_options(&elf, &key.seed, options).map_err(|e| format!("{}: {e}", elf_path.display()))?;
    write_packed(&packed, out_path)
}

fn write_packed(packed: &Packed, out_path: &Path) -> Result<String, String> {
    fs::write(out_path, &packed.image).map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    let sym_path = build_sym_path(out_path);
    let Some(table) = &packed.symbol_table else {
        let sym_line = match fs::remove_file(&sym_path) {
            Ok(()) => format!("and removed the {} of an earlier pack", sym_path.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => format!("without {}", sym_path.display()),
            Err(e) => return Err(format!("cannot remove {}: {e}", sym_path.display())),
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

fn verify_nak(nak_path: &Path, sym_path: Option<&Path>) -> Result<String, String> {
    let image = read_nak(nak_path)?;
    let VerifiedImage { envelope, identity } = verify_image(&image).map_err(|e| format_verify_error(nak_path, e))?;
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
    Ok(report)
}

fn symbolize(nak_path: &Path, pcs: &[u32], build: Option<&str>, sym_path: Option<&Path>) -> Result<String, String> {
    let image = read_nak(nak_path)?;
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

fn read_nak(path: &Path) -> Result<Vec<u8>, String> {
    let image = read_bounded(path, MAX_IMAGE_BYTES).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if image.len() as u64 > MAX_IMAGE_BYTES {
        return Err(format!(
            "{}: exceeds the {MAX_IMAGE_BYTES} B image limit",
            path.display()
        ));
    }
    Ok(image)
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

fn format_verify_error(nak_path: &Path, error: VerifyError) -> String {
    format!("{}: {error}", nak_path.display())
}

fn write_delegate(delegate: &Delegate) -> Result<String, String> {
    let (not_after, lifetime) = match delegate.days {
        Some(days) => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| "system clock is set before 1970".to_owned())?
                .as_secs();
            let not_after = now + u64::from(days) * SECS_PER_DAY;
            if not_after > NO_EXPIRATION_SECS {
                return Err(format!("--days {days} exceeds the maximum validity year (9999)"));
            }
            let unit = if days == 1 { "day" } else { "days" };
            (not_after, format!("valid for {days} {unit}"))
        }
        None => (NO_EXPIRATION_SECS, "does not expire".to_owned()),
    };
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
    WritePack {
        elf: PathBuf,
        key: PathBuf,
        out: PathBuf,
        title: Option<String>,
        description: Option<String>,
    },
    WriteDelegate(Delegate),
    WriteRotate {
        key: PathBuf,
        out: PathBuf,
    },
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
struct Delegate {
    key        : PathBuf,
    server_key : ServerKey,
    sans       : Vec<String>,
    days       : Option<u32>,
    out        : PathBuf,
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
    server_key    : Option<PathBuf>,
    server_pubkey : Option<String>,
    sans          : Vec<String>,
    days          : Option<String>,
    sym           : Option<PathBuf>,
    build         : Option<String>,
}

impl Options {
    fn find_flag_outside(&self, allowed: &[&str]) -> Option<&'static str> {
        let given = [
            ("--key", self.key.is_some()),
            ("--out", self.out.is_some()),
            ("--title", self.title.is_some()),
            ("--description", self.description.is_some()),
            ("--server-key", self.server_key.is_some()),
            ("--server-pubkey", self.server_pubkey.is_some()),
            ("--san", !self.sans.is_empty()),
            ("--days", self.days.is_some()),
            ("--sym", self.sym.is_some()),
            ("--build", self.build.is_some()),
        ];
        given
            .into_iter()
            .find_map(|(flag, is_given)| (is_given && !allowed.contains(&flag)).then_some(flag))
    }
}

fn parse_command(args: Vec<OsString>) -> Result<Action, String> {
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
            Some(flag @ "--server-key") => parse_path(flag, &mut args, &mut options.server_key),
            Some(flag @ "--server-pubkey") => parse_text(flag, &mut args, &mut options.server_pubkey),
            Some(flag @ "--days") => parse_text(flag, &mut args, &mut options.days),
            Some(flag @ "--sym") => parse_path(flag, &mut args, &mut options.sym),
            Some(flag @ "--build") => parse_text(flag, &mut args, &mut options.build),
            Some(flag @ "--san") => {
                let mut san = None;
                let result = parse_text(flag, &mut args, &mut san);
                options.sans.extend(san);
                result
            }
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
    let command = words
        .next()
        .ok_or("missing command (expected keygen, pubkey, rotate, pack, delegate, verify, or symbolize)")?;
    let allowed: &[&str] = match command.to_str() {
        Some("keygen" | "pubkey") => &[],
        Some("rotate") => &ROTATE_FLAGS,
        Some("pack") => &PACK_FLAGS,
        Some("delegate") => &DELEGATE_FLAGS,
        Some("verify") => &VERIFY_FLAGS,
        Some("symbolize") => &SYMBOLIZE_FLAGS,
        _ => return Err(format!("unknown command '{}'", command.display())),
    };
    if let Some(flag) = options.find_flag_outside(allowed) {
        return Err(format!("{} does not take {flag}", command.display()));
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
            Action::WritePack {
                elf: words.next().ok_or("pack requires an input ELF path")?,
                key: options.key.ok_or("pack requires --key <file>")?,
                out: options.out.ok_or("pack requires --out <nak>")?,
                title: options.title,
                description: options.description,
            }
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
    let days = options
        .days
        .map(|text| {
            text.parse::<u32>()
                .ok()
                .filter(|&days| days > 0)
                .ok_or_else(|| format!("--days expects an integer from 1 to {}", u32::MAX))
        })
        .transpose()?;
    Ok(Delegate {
        key,
        server_key,
        sans: options.sans,
        days,
        out: options.out.ok_or("delegate requires --out <cert>")?,
    })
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
        "  {}               Sign an X.509v3 server delegation certificate into <cert>",
        name("delegate")
    );
    let _ = writeln!(
        help,
        "  {}                 Check the signature of <nak> and that its .sym is of the same build",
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
        "  {} <text>         Override the app title from the ELF manifest",
        name("--title")
    );
    let _ = writeln!(
        help,
        "  {} <text>   Override the app description from the ELF manifest",
        name("--description")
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
        "  {} <n>             Delegation validity in days (without it the delegation does not expire)",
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
    let _ = writeln!(help, "  {}, {}             Print help", name("-h"), name("--help"));
    let _ = writeln!(help, "  {}, {}          Print version", name("-V"), name("--version"));
    help
}

fn format_usage(has_colors: bool) -> String {
    let name = |text: &str| paint(text, NAME_STYLE, has_colors);
    format!(
        "{heading}\n  nak-pack {keygen} <file>\n  nak-pack {pubkey} <file>\n  nak-pack {rotate} {key} <file> {out} <file>\n  nak-pack {pack} <elf> {key} <file> {out} <nak> [{title} <text>] [{description} <text>]\n  nak-pack {delegate} {key} <file> ({server_key} <file> | {server_pubkey} <hex>) {san} <name>... [{days} <n>] {out} <cert>\n  nak-pack {verify} <nak> [{sym} <file>]\n  nak-pack {symbolize} <nak> <pc>... [{build} <id>] [{sym} <file>]\n",
        heading = paint("USAGE", HEADING_STYLE, has_colors),
        keygen = name("keygen"),
        pubkey = name("pubkey"),
        rotate = name("rotate"),
        pack = name("pack"),
        delegate = name("delegate"),
        verify = name("verify"),
        symbolize = name("symbolize"),
        key = name("--key"),
        out = name("--out"),
        title = name("--title"),
        description = name("--description"),
        server_key = name("--server-key"),
        server_pubkey = name("--server-pubkey"),
        san = name("--san"),
        days = name("--days"),
        sym = name("--sym"),
        build = name("--build"),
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
    match RELEASE_DATE {
        Some(date) => format!("nak-pack {version} ({date})"),
        None => format!("nak-pack {version}"),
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
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{env, fs, process};

    use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
    use sha2::{Digest, Sha256};

    use nak_abi::ABI_VERSION;
    use nak_abi::delegation::{DelegationSan, NO_EXPIRATION_SECS, parse_delegation_cert};
    use nak_abi::nak_file::{
        ARENA_CODE_OFFSET, MANIFEST_PREFETCH_ROUTE, MAX_IMAGE_BYTES, MAX_SYM_BYTES, MIN_FRAME_ARENA_BYTES, NAK_MAGIC,
        NakHeader, OS_PAGE_BYTES, SIGNED_PREFIX_BYTES, SYM_HASH_BYTES, TLV_TAG_KEY_CHAIN, TLV_TAG_SYM_HASH,
        write_signed_message,
    };
    use nak_pack::{
        PackError, PackOptions, Packed, PublisherKeyFile, build_rotated_key_file, derive_pubkey, format_build_id,
        format_pubkey_hex, parse_publisher_key_file,
    };

    use super::{
        Action, Delegate, ServerKey, build_delegate, parse_command, read_pubkey_line, read_publisher_key, symbolize,
        verify_nak, write_delegate, write_key, write_pack, write_packed, write_rotate,
    };

    const NOT_AFTER: u64 = 1_795_737_600;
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

    fn parse(args: &[&str]) -> Result<Action, String> {
        parse_command(args.iter().map(OsString::from).collect())
    }

    fn build_image(sym_table: Option<&str>) -> Vec<u8> {
        build_image_signed_by(&parse_publisher_key_file(&PUBLISHER_KEY).unwrap(), sym_table)
    }

    fn build_image_signed_by(key: &PublisherKeyFile, sym_table: Option<&str>) -> Vec<u8> {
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
        let mut message = vec![0; SIGNED_PREFIX_BYTES + tlv.len()];
        write_signed_message(&header, &Sha256::digest(code).into(), &tlv, &mut message);
        header.signature = signing_key.sign(&message).to_bytes();
        [bytemuck::bytes_of(&header), &code, &tlv].concat()
    }

    #[test]
    fn the_key_and_the_out_go_in_any_order_and_only_once() {
        assert!(matches!(
            parse(&["pack", "a.elf", "--out", "a.nak", "--key", "dev.key"]),
            Ok(Action::WritePack { elf, key, out, title: None, description: None })
                if elf.as_os_str() == "a.elf" && key.as_os_str() == "dev.key" && out.as_os_str() == "a.nak"
        ));
        assert!(matches!(
            parse(&["pack", "a.elf", "--key", "dev.key", "--out", "a.nak", "--key", "other.key"]),
            Err(message) if message == "cannot pass --key more than once"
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
            Ok(Action::WritePack { title: Some(title), description: Some(description), .. })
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
        fs::write(&nak.0, vec![0; MAX_IMAGE_BYTES as usize + 1]).unwrap();
        assert_eq!(
            verify_nak(&nak.0, None),
            Err(format!(
                "{}: exceeds the {MAX_IMAGE_BYTES} B image limit",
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
        };
        let line = write_packed(&with_symbols, &nak.0).unwrap();
        assert!(
            line.ends_with(&format!("and {} (1 symbols)", sym.0.display())),
            "{line}"
        );
        assert_eq!(fs::read_to_string(&sym.0).unwrap(), SYMBOL_TABLE);
        let without_symbols = Packed {
            image: build_image(None),
            symbol_table: None,
        };
        let size = without_symbols.image.len();
        let removed = format!(
            "wrote {} ({size} bytes) and removed the {} of an earlier pack, the ELF does not hold function symbols",
            nak.0.display(),
            sym.0.display()
        );
        assert_eq!(write_packed(&without_symbols, &nak.0), Ok(removed));
        assert!(!sym.0.exists());
        assert!(verify_nak(&nak.0, None).is_ok());
        let without = format!(
            "wrote {} ({size} bytes) without {}, the ELF does not hold function symbols",
            nak.0.display(),
            sym.0.display()
        );
        assert_eq!(write_packed(&without_symbols, &nak.0), Ok(without));
    }

    #[test]
    fn a_pack_whose_out_ends_in_sym_is_refused_before_it_writes() {
        let key = TempFile::new("out-sym.key");
        fs::write(&key.0, PUBLISHER_KEY).unwrap();
        for name in ["out-sym.sym", "out-sym.SyM"] {
            let out = TempFile::new(name);
            let refused = write_pack(Path::new("absent.elf"), &key.0, &out.0, PackOptions::default());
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
        let flags = PackError::ManifestFlags(MANIFEST_PREFETCH_ROUTE | 2).to_string();
        assert_eq!(flags, "sets the unknown manifest flags 0x00000002");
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
            ("pack", write_pack(&elf.0, &cut.0, &out.0, PackOptions::default()).err()),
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
}
