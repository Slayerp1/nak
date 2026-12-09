//! The end-to-end tests of `nak-pack build`, and of the `app_id` that `nak-pack pack` writes for an ELF without one. The
//! real binary runs cargo on temporary crates in the form of the Rust template and on the guests workspace, and signs
//! what cargo builds.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the harness fails the test with its message"
)]

use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::{env, fs};

use nak_abi::nak_file::{NakHeader, calculate_app_id};

const NAK_PACK: &str = env!("CARGO_BIN_EXE_nak-pack");
const GUEST_ELF_FOLDER: &str = "target/riscv32im-unknown-none-elf/release";
const LINK_SCRIPT_FLAG: &str = "\"-C\", \"link-arg=-Tlink.x\",";
const INLINE_FLAGS: &str =
    "\"-C\", \"llvm-args=-max-store-memset=16\",\n    \"-C\", \"llvm-args=-max-store-memcpy=16\",";
const CONFIG_HEAD: &str =
    "[build]\ntarget = \"riscv32im-unknown-none-elf\"\n\n[target.riscv32im-unknown-none-elf]\nrustflags = [\n";
const CONFIG_TAIL: &str = "\n]\n";
const PROFILE: &str = "[profile.release]\nopt-level = 3\nlto = \"fat\"\ncodegen-units = 1\npanic = \"abort\"\ndebug = \"line-tables-only\"\n";

struct TempFolder(PathBuf);

impl TempFolder {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("nak-pack-build-{}-{name}", process::id()));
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

#[test]
fn build_packs_the_app_beside_its_manifest_with_paths_from_the_start_folder() {
    let root = TempFolder::new("template");
    let app = root.0.join("app");
    write_app(&app, &[("src/main.rs", read_hello_source())], true);
    write_key(&root.0.join("my.key"));
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            "app/Cargo.toml",
            "--key",
            "my.key",
            "--",
            "--offline",
        ],
    );
    assert_success(&output);
    assert!(app.join("my-app.nak").is_file());
    assert!(app.join("my-app.sym").is_file());
    assert_success(&run_nak_pack(&root.0, &["verify", "app/my-app.nak"]));
}

#[test]
fn build_without_the_link_script_names_the_config_line_and_builds_once_it_is_added() {
    let root = TempFolder::new("no-link-script");
    let app = root.0.join("app");
    write_app(&app, &[("src/main.rs", read_hello_source())], false);
    let key_path = root.0.join("my.key");
    write_key(&key_path);
    let key = key_path.to_str().unwrap();
    let output = run_nak_pack(&app, &["build", "--key", key, "--", "--offline"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("add \"-C\", \"link-arg=-Tlink.x\" to the rustflags of [target.riscv32im-unknown-none-elf] in .cargo/config.toml"),
        "{stderr}"
    );
    assert!(!app.join("my-app.nak").exists());
    assert!(!app.join("my-app.sym").exists());
    write_config(&app, true);
    assert_success(&run_nak_pack(&app, &["build", "--key", key, "--", "--offline"]));
    assert!(app.join("my-app.nak").is_file());
}

#[test]
fn build_refuses_out_for_two_binaries_before_writing_and_packs_both_without_it() {
    let root = TempFolder::new("two-binaries");
    let app = root.0.join("app");
    let source = read_hello_source();
    write_app(
        &app,
        &[("src/bin/first.rs", source.clone()), ("src/bin/second.rs", source)],
        true,
    );
    write_key(&root.0.join("my.key"));
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            "app/Cargo.toml",
            "--key",
            "my.key",
            "--out",
            "one.nak",
            "--",
            "--offline",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("--out applies to one binary, and cargo built 2: first, second"),
        "{stderr}"
    );
    for path in [root.0.join("one.nak"), app.join("first.nak"), app.join("second.nak")] {
        assert!(!path.exists(), "{}", path.display());
    }
    assert_success(&run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            "app/Cargo.toml",
            "--key",
            "my.key",
            "--",
            "--offline",
        ],
    ));
    assert!(app.join("first.nak").is_file());
    assert!(app.join("second.nak").is_file());
}

#[test]
fn a_failed_write_of_the_second_binary_lists_the_first_one_already_written() {
    let root = TempFolder::new("failed-write");
    let app = root.0.join("app");
    let source = read_hello_source();
    write_app(
        &app,
        &[("src/bin/first.rs", source.clone()), ("src/bin/second.rs", source)],
        true,
    );
    fs::create_dir_all(app.join("second.nak")).unwrap();
    write_key(&root.0.join("my.key"));
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            "app/Cargo.toml",
            "--key",
            "my.key",
            "--",
            "--offline",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("second.nak") && stderr.contains("first.nak"),
        "{stderr}"
    );
    assert!(app.join("first.nak").is_file());
}

#[test]
fn the_help_of_cargo_reaches_the_person_who_asks_for_it_after_the_separator() {
    let root = TempFolder::new("cargo-help");
    write_key(&root.0.join("my.key"));
    let output = run_nak_pack(&root.0, &["build", "--key", "my.key", "--", "--help"]);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("--release"),
        "{}",
        stderr_of(&output)
    );
}

#[test]
fn build_with_a_missing_manifest_names_the_path_and_runs_no_cargo() {
    let root = TempFolder::new("missing-manifest");
    write_key(&root.0.join("my.key"));
    let output = run_nak_pack(
        &root.0,
        &["build", "--manifest-path", "missing/Cargo.toml", "--key", "my.key"],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("missing") && stderr.contains("is not a file"),
        "{stderr}"
    );
    assert!(!stderr.contains("cannot run"), "{stderr}");
}

#[test]
fn build_packs_one_guest_of_the_guests_workspace_to_out() {
    let root = TempFolder::new("guests");
    write_key(&root.0.join("my.key"));
    let guests = find_workspace().join("guests");
    let manifest = guests.join("Cargo.toml");
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "-p",
            "hello",
            "--key",
            "my.key",
            "--out",
            "hello.nak",
            "--",
            "--offline",
        ],
    );
    assert_success(&output);
    assert!(root.0.join("hello.nak").is_file());
    assert_success(&run_nak_pack(&root.0, &["verify", "hello.nak"]));
}

#[test]
fn build_accepts_a_package_folder_as_a_positional_path() {
    let root = TempFolder::new("positional-folder");
    write_key(&root.0.join("my.key"));
    let hello = find_workspace().join("guests").join("hello");
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            hello.to_str().unwrap(),
            "--key",
            "my.key",
            "--out",
            "hello.nak",
            "--",
            "--offline",
        ],
    );
    assert_success(&output);
    assert!(root.0.join("hello.nak").is_file());
    assert_success(&run_nak_pack(&root.0, &["verify", "hello.nak"]));
}

#[test]
fn pack_gives_a_manifest_without_an_app_id_the_id_of_the_elf_name_and_keeps_any_other_id() {
    let root = TempFolder::new("app-id");
    write_key(&root.0.join("my.key"));
    let guests = find_workspace().join("guests");
    let manifest = guests.join("Cargo.toml");
    let output = run_nak_pack(
        &root.0,
        &[
            "build",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "-p",
            "hello",
            "--key",
            "my.key",
            "--out",
            "hello.nak",
            "--",
            "--offline",
        ],
    );
    assert_success(&output);
    let hello_id = calculate_app_id("hello");
    assert_eq!(read_app_id(&root.0.join("hello.nak")), hello_id);
    let mut elf = fs::read(guests.join(GUEST_ELF_FOLDER).join("hello")).unwrap();
    let id_at = elf.windows(hello_id.len()).position(|bytes| bytes == hello_id).unwrap();
    assert_eq!(
        elf.windows(hello_id.len()).rposition(|bytes| bytes == hello_id),
        Some(id_at)
    );
    elf[id_at..id_at + hello_id.len()].fill(0);
    fs::write(root.0.join("hello-c.elf"), &elf).unwrap();
    let output = run_nak_pack(
        &root.0,
        &["pack", "hello-c.elf", "--key", "my.key", "--out", "renamed.nak"],
    );
    assert_success(&output);
    assert_eq!(read_app_id(&root.0.join("renamed.nak")), calculate_app_id("hello-c"));
    assert_success(&run_nak_pack(&root.0, &["verify", "renamed.nak"]));
}

fn write_app(app: &Path, sources: &[(&str, String)], has_link_script: bool) {
    let sdk = find_workspace().join("nak-sdk");
    let manifest = format!(
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\nnak-sdk = {{ path = '{}' }}\n\n{PROFILE}",
        sdk.display()
    );
    fs::create_dir_all(app).unwrap();
    fs::write(app.join("Cargo.toml"), manifest).unwrap();
    fs::copy(
        find_workspace().join("guests").join("Cargo.lock"),
        app.join("Cargo.lock"),
    )
    .unwrap();
    for (path, text) in sources {
        let path = app.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    write_config(app, has_link_script);
}

fn write_config(app: &Path, has_link_script: bool) {
    let flags = if has_link_script {
        format!("    {LINK_SCRIPT_FLAG}\n    {INLINE_FLAGS}")
    } else {
        format!("    {INLINE_FLAGS}")
    };
    fs::create_dir_all(app.join(".cargo")).unwrap();
    fs::write(
        app.join(".cargo").join("config.toml"),
        format!("{CONFIG_HEAD}{flags}{CONFIG_TAIL}"),
    )
    .unwrap();
}

fn write_key(path: &Path) {
    assert_success(&run_nak_pack(
        path.parent().unwrap(),
        &["keygen", path.to_str().unwrap()],
    ));
}

fn read_hello_source() -> String {
    fs::read_to_string(
        find_workspace()
            .join("guests")
            .join("hello")
            .join("src")
            .join("main.rs"),
    )
    .unwrap()
}

fn read_app_id(nak: &Path) -> [u8; 16] {
    let image = fs::read(nak).unwrap();
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
    header.app_id
}

fn find_workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

fn run_nak_pack(folder: &Path, args: &[&str]) -> Output {
    Command::new(NAK_PACK)
        .current_dir(folder)
        .args(args)
        .env("CARGO", env!("CARGO"))
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(output.status.success(), "{}", stderr_of(output));
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
