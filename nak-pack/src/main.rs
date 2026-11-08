use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;

use nak_pack::{Symbol, generate_key, pack};

const USAGE: &str = "usage:
  nak-pack keygen <file>
  nak-pack pack <elf> --key <file> --out <nak>";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["keygen", file] => write_key(Path::new(file)),
        ["pack", elf, "--key", key, "--out", out] => {
            write_pack(Path::new(elf), Path::new(key), Path::new(out))
        }
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nak-pack: {message}");
            ExitCode::FAILURE
        }
    }
}

fn write_key(path: &Path) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(&generate_key())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    println!("wrote a new 32 byte key to {}", path.display());
    Ok(())
}

fn write_pack(elf_path: &Path, key_path: &Path, out_path: &Path) -> Result<(), String> {
    let elf = fs::read(elf_path).map_err(|e| format!("cannot read {}: {e}", elf_path.display()))?;
    let key = fs::read(key_path).map_err(|e| format!("cannot read {}: {e}", key_path.display()))?;
    let key: [u8; 32] = key.as_slice().try_into().map_err(|_| {
        format!(
            "{} holds {} bytes and a key is 32 bytes",
            key_path.display(),
            key.len()
        )
    })?;
    let packed = pack(&elf, &key).map_err(|e| format!("{}: {e:?}", elf_path.display()))?;
    fs::write(out_path, &packed.image)
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    let sym_path = out_path.with_extension("sym");
    fs::write(&sym_path, format_symbols(&packed.symbols))
        .map_err(|e| format!("cannot write {}: {e}", sym_path.display()))?;
    println!(
        "wrote {} ({} bytes) and {} ({} symbols)",
        out_path.display(),
        packed.image.len(),
        sym_path.display(),
        packed.symbols.len()
    );
    Ok(())
}

fn format_symbols(symbols: &[Symbol]) -> String {
    let mut text = String::new();
    for s in symbols {
        writeln!(text, "{:08x} {} {}", s.addr, s.size, s.name).expect("writing to a String");
    }
    text
}
