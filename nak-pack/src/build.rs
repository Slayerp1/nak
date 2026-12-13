use std::env;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{self, Path, PathBuf};
use std::process::{Command, Stdio};

use nak_pack::{PackError, PackOptions, Packed, pack_with_options};

use crate::json::{JsonValue, parse_json};
use crate::{check_out_path, read_asset_folder, read_file, read_publisher_key, write_packed};

const GUEST_TARGET: &str = "riscv32im-unknown-none-elf";
const MANIFEST_FILE: &str = "Cargo.toml";
const NAK_EXTENSION: &str = "nak";

#[rustfmt::skip]
pub(crate) struct Build {
    pub(crate) manifest_path : Option<PathBuf>,
    pub(crate) packages      : Vec<String>,
    pub(crate) bins          : Vec<String>,
    pub(crate) key           : PathBuf,
    pub(crate) out           : Option<PathBuf>,
    pub(crate) title         : Option<String>,
    pub(crate) description   : Option<String>,
    pub(crate) assets        : Option<PathBuf>,
    pub(crate) is_one_file   : bool,
    pub(crate) cargo_args    : Vec<OsString>,
}

pub(crate) fn write_naks(build: &Build) -> Result<String, String> {
    let one_file_assets = build.assets.as_deref().filter(|_| build.is_one_file);
    if let Some(out) = &build.out {
        check_out_path(out, one_file_assets.is_some())?;
    }
    let key = read_publisher_key(&build.key)?;
    let manifest_path = build.manifest_path.as_deref().map(resolve_manifest_path).transpose()?;
    let mut artifacts = run_cargo(build, manifest_path.as_deref())?;
    artifacts.sort_by(|first, second| first.name.cmp(&second.name));
    check_artifact_count(build, &artifacts)?;
    let index = (build.assets.as_deref())
        .map(|folder| read_asset_folder(folder, &build.key))
        .transpose()?;
    let mut packs = Vec::with_capacity(artifacts.len());
    for artifact in &artifacts {
        let elf = read_file(&artifact.executable)
            .map_err(|e| format!("cannot read {}: {e}", artifact.executable.display()))?;
        let options = PackOptions {
            title: build.title.as_deref(),
            description: build.description.as_deref(),
            key_chain: key.key_chain(),
            binary_name: Some(&artifact.name),
            asset_index: index.as_deref(),
        };
        let packed =
            pack_with_options(&elf, &key.seed, options).map_err(|e| format_pack_error(&artifact.executable, &e))?;
        let out = build.out.clone().unwrap_or_else(|| {
            artifact
                .manifest_folder
                .join(format!("{}.{NAK_EXTENSION}", artifact.name))
        });
        packs.push(Pack { packed, out });
    }
    let mut lines = Vec::with_capacity(packs.len());
    for pack in &packs {
        match write_packed(&pack.packed, &pack.out, one_file_assets) {
            Ok(line) => lines.push(line),
            Err(error) if lines.is_empty() => return Err(error),
            Err(error) => return Err(format!("{error}\n{}", lines.join("\n"))),
        }
    }
    Ok(lines.join("\n"))
}

struct Artifact {
    name: String,
    executable: PathBuf,
    manifest_folder: PathBuf,
}

struct Pack {
    packed: Packed,
    out: PathBuf,
}

fn resolve_manifest_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = path::absolute(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let manifest = if absolute.is_dir() {
        absolute.join(MANIFEST_FILE)
    } else {
        absolute
    };
    if !manifest.is_file() {
        return Err(format!("{} is not a file", manifest.display()));
    }
    Ok(manifest)
}

fn run_cargo(build: &Build, manifest_path: Option<&Path>) -> Result<Vec<Artifact>, String> {
    let cargo = env::var_os("CARGO")
        .filter(|cargo| !cargo.is_empty())
        .map_or_else(|| PathBuf::from("cargo"), PathBuf::from);
    let manifest_folder = manifest_path.and_then(Path::parent);
    let mut command = Command::new(&cargo);
    command.args([
        "build",
        "--release",
        "--target",
        GUEST_TARGET,
        "--message-format=json-render-diagnostics",
    ]);
    if let Some(path) = manifest_path {
        command.arg("--manifest-path").arg(path);
    }
    for package in &build.packages {
        command.args(["--package", package]);
    }
    for bin in &build.bins {
        command.args(["--bin", bin]);
    }
    command.args(&build.cargo_args);
    if let Some(folder) = manifest_folder {
        command.current_dir(folder);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", cargo.display()))?;
    let mut artifacts = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).split(b'\n') {
            let line = line.map_err(|e| format!("cannot read the output of cargo: {e}"))?;
            let line = String::from_utf8_lossy(&line);
            match parse_json(&line) {
                Some(message) => artifacts.extend(read_artifact(&message)),
                None => println!("{}", line.trim_end()),
            }
        }
    }
    let status = child.wait().map_err(|e| format!("cannot wait for cargo: {e}"))?;
    if status.success() {
        return Ok(artifacts);
    }
    let rustc = cargo.with_file_name(format!("rustc{}", env::consts::EXE_SUFFIX));
    match find_sysroot(&rustc, manifest_folder) {
        Some(sysroot) if !has_guest_target(&sysroot) => Err(format!(
            "the toolchain at {} lacks the target {GUEST_TARGET}, and 'rustup target add {GUEST_TARGET}' installs it",
            sysroot.display()
        )),
        _ => Err(format!("cargo build ended with {status}")),
    }
}

fn read_artifact(message: &JsonValue) -> Option<Artifact> {
    if message.get("reason")?.as_str()? != "compiler-artifact" {
        return None;
    }
    let target = message.get("target")?;
    let kinds = target.get("kind")?.as_array()?;
    if !kinds.iter().any(|kind| kind.as_str() == Some("bin")) {
        return None;
    }
    Some(Artifact {
        name: target.get("name")?.as_str()?.to_owned(),
        executable: PathBuf::from(message.get("executable")?.as_str()?),
        manifest_folder: Path::new(message.get("manifest_path")?.as_str()?).parent()?.to_owned(),
    })
}

fn has_guest_target(sysroot: &Path) -> bool {
    sysroot
        .join("lib")
        .join("rustlib")
        .join(GUEST_TARGET)
        .join("lib")
        .is_dir()
}

fn find_sysroot(rustc: &Path, folder: Option<&Path>) -> Option<PathBuf> {
    let mut command = Command::new(rustc);
    command.args(["--print", "sysroot"]);
    if let Some(folder) = folder {
        command.current_dir(folder);
    }
    let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(PathBuf::from(text.trim_end()))
}

fn check_artifact_count(build: &Build, artifacts: &[Artifact]) -> Result<(), String> {
    if artifacts.is_empty() {
        return Err("cargo built no binary to pack".to_owned());
    }
    if artifacts.len() == 1 {
        return Ok(());
    }
    let single_flags = [
        ("--out", build.out.is_some()),
        ("--title", build.title.is_some()),
        ("--description", build.description.is_some()),
        ("--assets", build.assets.is_some()),
    ];
    match single_flags.into_iter().find(|(_, is_given)| *is_given) {
        Some((flag, _)) => {
            let names: Vec<&str> = artifacts.iter().map(|artifact| artifact.name.as_str()).collect();
            Err(format!(
                "{flag} applies to one binary, and cargo built {}: {}",
                artifacts.len(),
                names.join(", ")
            ))
        }
        None => Ok(()),
    }
}

fn format_pack_error(elf: &Path, error: &PackError) -> String {
    match error {
        PackError::UnknownAllocSection(_) | PackError::MissingSection(_) | PackError::LayoutMismatch { .. } => format!(
            "{}: {error}\nadd \"-C\", \"link-arg=-Tlink.x\" to the rustflags of [target.{GUEST_TARGET}] in .cargo/config.toml",
            elf.display()
        ),
        _ => format!("{}: {error}", elf.display()),
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process};

    use super::{Artifact, GUEST_TARGET, has_guest_target, read_artifact};
    use crate::json::parse_json;

    const BIN_ARTIFACT: &str = concat!(
        "{\"reason\":\"compiler-artifact\",\"package_id\":\"path+file:///C:/work/my-app#my-app@0.1.0\",",
        "\"manifest_path\":\"C:\\\\work\\\\my-app\\\\Cargo.toml\",",
        "\"target\":{\"kind\":[\"bin\"],\"crate_types\":[\"bin\"],\"name\":\"my-app\",",
        "\"src_path\":\"C:\\\\work\\\\my-app\\\\src\\\\main.rs\",\"edition\":\"2024\",\"doc\":true,\"doctest\":false,\"test\":true},",
        "\"profile\":{\"opt_level\":\"3\",\"debuginfo\":\"line-tables-only\",\"debug_assertions\":false,",
        "\"overflow_checks\":false,\"test\":false},\"features\":[],",
        "\"filenames\":[\"C:\\\\work\\\\my-app\\\\target\\\\riscv32im-unknown-none-elf\\\\release\\\\my-app\"],",
        "\"executable\":\"C:\\\\work\\\\my-app\\\\target\\\\riscv32im-unknown-none-elf\\\\release\\\\my-app\",",
        "\"fresh\":false}",
    );
    const LIB_ARTIFACT: &str = concat!(
        "{\"reason\":\"compiler-artifact\",\"package_id\":\"path+file:///C:/work/nak/nak-sdk#0.1.0\",",
        "\"manifest_path\":\"C:\\\\work\\\\nak\\\\nak-sdk\\\\Cargo.toml\",",
        "\"target\":{\"kind\":[\"lib\"],\"crate_types\":[\"lib\"],\"name\":\"nak_sdk\"},",
        "\"filenames\":[\"C:\\\\work\\\\my-app\\\\target\\\\libnak_sdk.rlib\"],\"executable\":null,\"fresh\":true}",
    );
    const BUILD_FINISHED: &str = "{\"reason\":\"build-finished\",\"success\":true}";

    #[test]
    fn a_bin_artifact_gives_its_name_executable_and_package_folder() {
        let artifact = parse_artifact(BIN_ARTIFACT).unwrap();
        assert_eq!(artifact.name, "my-app");
        assert_eq!(
            artifact.executable.as_os_str(),
            "C:\\work\\my-app\\target\\riscv32im-unknown-none-elf\\release\\my-app"
        );
        if cfg!(windows) {
            assert_eq!(artifact.manifest_folder.as_os_str(), "C:\\work\\my-app");
        }
    }

    #[test]
    fn libraries_other_messages_and_text_lines_are_skipped() {
        for line in [LIB_ARTIFACT, BUILD_FINISHED, "", "   Compiling my-app v0.1.0"] {
            assert!(parse_artifact(line).is_none(), "{line}");
        }
    }

    fn parse_artifact(line: &str) -> Option<Artifact> {
        read_artifact(&parse_json(line)?)
    }

    #[test]
    fn the_guest_target_is_found_by_its_library_folder_in_the_sysroot() {
        let sysroot = env::temp_dir().join(format!("nak-pack-{}-sysroot", process::id()));
        let _ = fs::remove_dir_all(&sysroot);
        fs::create_dir_all(
            sysroot
                .join("lib")
                .join("rustlib")
                .join("x86_64-pc-windows-msvc")
                .join("lib"),
        )
        .unwrap();
        assert!(!has_guest_target(&sysroot));
        fs::create_dir_all(sysroot.join("lib").join("rustlib").join(GUEST_TARGET).join("lib")).unwrap();
        assert!(has_guest_target(&sysroot));
        fs::remove_dir_all(&sysroot).unwrap();
    }
}
