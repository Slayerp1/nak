//! The end-to-end tests of `nak-pack build`, of the `app_id` that `nak-pack pack` writes for an ELF without one, and of
//! the asset index of `pack --assets`, of the one file of `--one-file` and of the exit code of a refused `bundle`. The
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

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{NakHeader, calculate_app_id, parse_nak_envelope};
use nak_pack::asset_index::{AssetEntry, AssetIndex};

const NAK_PACK: &str = env!("CARGO_BIN_EXE_nak-pack");
const GUEST_ELF_FOLDER: &str = "target/riscv32im-unknown-none-elf/release";
const LINK_SCRIPT_FLAG: &str = "\"-C\", \"link-arg=-Tlink.x\",";
const INLINE_FLAGS: &str =
    "\"-C\", \"llvm-args=-max-store-memset=16\",\n    \"-C\", \"llvm-args=-max-store-memcpy=16\",";
const CONFIG_HEAD: &str =
    "[build]\ntarget = \"riscv32im-unknown-none-elf\"\n\n[target.riscv32im-unknown-none-elf]\nrustflags = [\n";
const CONFIG_TAIL: &str = "\n]\n";
const PICTURES: [(&str, &str, [u16; 2]); 3] = [
    ("pattern.png", "pattern.png", [6, 4]),
    ("pattern.jpg", "photos/pattern.jpg", [6, 4]),
    ("pattern.webp", "photos/deep/pattern.webp", [6, 4]),
];
const SKIPPED: [&str; 7] = [
    ".env",
    ".git/config",
    "secret.key",
    "index.sym",
    "old.nakidx",
    "HIDDEN~1",
    "with space.png",
];
const EXIF_ORIENTATION_6: [u8; 26] = [
    b'I', b'I', 0x2A, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
];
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

// Catches an index that leaves out a file the folder serves or takes one it does not, a size before the EXIF turn, a
// hash of other bytes, an image that does not sign the index, and a verify that passes a changed index or record.
// Catches too a `build --assets` that writes another index than `pack --assets`, and a pack line without the count.
#[test]
fn pack_with_assets_writes_the_index_of_the_folder_beside_the_image_and_verify_checks_both() {
    let root = TempFolder::new("assets");
    write_key(&root.0.join("my.key"));
    let dist = root.0.join("dist");
    let images = find_workspace().join("nak-host").join("test-images");
    let mut expected = Vec::new();
    for (source, path, size) in PICTURES {
        expected.push((
            format!("/{path}"),
            write_file(&dist, path, &fs::read(images.join(source)).unwrap()),
            size,
        ));
    }
    let jpeg = fs::read(images.join("pattern.jpg")).unwrap();
    let exif = [&b"Exif\0\0"[..], &EXIF_ORIENTATION_6].concat();
    let app1 = [&[0xFF, 0xE1][..], &(exif.len() as u16 + 2).to_be_bytes(), &exif].concat();
    let turned = [&jpeg[..2], &app1, &jpeg[2..]].concat();
    expected.push((
        "/photos/turned.jpg".to_owned(),
        write_file(&dist, "photos/turned.jpg", &turned),
        [4, 6],
    ));
    expected.push((
        "/notes.txt".to_owned(),
        write_file(&dist, "notes.txt", b"plain text"),
        [0, 0],
    ));
    for path in SKIPPED {
        write_file(&dist, path, b"skipped");
    }
    expected.sort();
    build_hello_elf(&root.0);
    let pack = [
        "pack",
        "hello.elf",
        "--key",
        "my.key",
        "--out",
        "app.nak",
        "--assets",
        "dist",
    ];
    let packed = run_nak_pack(&root.0, &pack);
    assert_success(&packed);

    let index_bytes = fs::read(root.0.join("app.nakidx")).unwrap();
    let index = AssetIndex::parse(&index_bytes).unwrap();
    let line = format!("app.nakidx (5 assets of {} bytes)", index.assets_total_bytes());
    assert!(stdout_of(&packed).contains(&line), "{}", stdout_of(&packed));
    assert_eq!(fs::read(root.0.join("built.nakidx")).unwrap(), index_bytes);
    assert_success(&run_nak_pack(&root.0, &["verify", "built.nak"]));
    let found: Vec<(String, Vec<u8>, [u16; 2])> = (index.entries())
        .map(|entry: AssetEntry<'_>| {
            assert_eq!(entry.len, fs::read(dist.join(&entry.path[1..])).unwrap().len() as u64);
            (entry.path.to_owned(), entry.sha256.to_vec(), entry.size)
        })
        .collect();
    assert_eq!(found, expected);
    let image = fs::read(root.0.join("app.nak")).unwrap();
    let envelope = parse_nak_envelope(&image).unwrap();
    let record = envelope.asset_index.unwrap();
    assert_eq!(record.index_bytes as usize, index_bytes.len());
    assert_eq!(record.index_sha256[..], Sha256::digest(&index_bytes)[..]);
    assert_eq!(record.assets_total_bytes, index.assets_total_bytes());
    assert_eq!(record.tlv_total_bytes as usize, envelope.trailing_tlv.len());

    let verified = run_nak_pack(&root.0, &["verify", "app.nak"]);
    assert_success(&verified);
    assert!(
        stdout_of(&verified).contains("from this build, 5 assets"),
        "{}",
        stdout_of(&verified)
    );
    let mut changed_index = index_bytes.clone();
    *changed_index.last_mut().unwrap() ^= 1;
    fs::write(root.0.join("app.nakidx"), &changed_index).unwrap();
    let refused = run_nak_pack(&root.0, &["verify", "app.nak"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr_of(&refused).contains("does not match its .nak"),
        "{}",
        stderr_of(&refused)
    );
    fs::write(root.0.join("app.nakidx"), &index_bytes).unwrap();
    let hash_at = image.len() - envelope.trailing_tlv.len()
        + (envelope.trailing_tlv.windows(32))
            .position(|window| window == record.index_sha256)
            .unwrap();
    let mut changed_image = image.clone();
    changed_image[hash_at] ^= 1;
    fs::write(root.0.join("app.nak"), &changed_image).unwrap();
    let refused = run_nak_pack(&root.0, &["verify", "app.nak"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr_of(&refused).contains("its signature does not verify"),
        "{}",
        stderr_of(&refused)
    );

    assert_success(&run_nak_pack(&root.0, &pack));
    assert_eq!(fs::read(root.0.join("app.nak")).unwrap(), image);
    assert_eq!(fs::read(root.0.join("app.nakidx")).unwrap(), index_bytes);
    let plain = ["pack", "hello.elf", "--key", "my.key", "--out", "app.nak"];
    let repacked = run_nak_pack(&root.0, &plain);
    assert_success(&repacked);
    assert!(stdout_of(&repacked).contains("removed the"), "{}", stdout_of(&repacked));
    assert!(!root.0.join("app.nakidx").exists());
    let plain_image = fs::read(root.0.join("app.nak")).unwrap();
    assert_eq!(parse_nak_envelope(&plain_image).unwrap().asset_index, None);
    assert_success(&run_nak_pack(&root.0, &["verify", "app.nak"]));
}

// Catches a one file whose image is not the bare `.nak` byte for byte, assets out of the order of the index or with a gap,
// a `.nakidx` left beside it, a build that writes another one file than pack, a verify that reads the index and the assets
// as records of the image, a cut file, bytes after the assets, a changed signed length or a changed asset that verify
// accepts, a refused run that changes an earlier one file, and a link out of the folder that reaches the one file
#[test]
fn pack_and_build_with_one_file_write_the_image_its_index_and_its_assets_into_one_file_that_verify_checks() {
    let root = TempFolder::new("one-file");
    write_key(&root.0.join("my.key"));
    let dist = root.0.join("dist");
    let images = find_workspace().join("nak-host").join("test-images");
    for (source, path, _) in PICTURES {
        write_file(&dist, path, &fs::read(images.join(source)).unwrap());
    }
    write_file(&dist, "notes.txt", b"plain text");
    build_hello_elf(&root.0);
    let pack = [
        "pack",
        "hello.elf",
        "--key",
        "my.key",
        "--out",
        "app.nak",
        "--assets",
        "dist",
    ];
    assert_success(&run_nak_pack(&root.0, &pack));
    let one_file = [
        "pack",
        "hello.elf",
        "--key",
        "my.key",
        "--out",
        "site.nak",
        "--assets",
        "dist",
        "--one-file",
    ];
    fs::write(root.0.join("site.nakidx"), b"the index of an earlier pack").unwrap();
    let packed = run_nak_pack(&root.0, &one_file);
    assert_success(&packed);
    assert!(stdout_of(&packed).contains("4 assets"), "{}", stdout_of(&packed));
    assert!(!root.0.join("site.nakidx").exists());

    let image = fs::read(root.0.join("app.nak")).unwrap();
    let index_bytes = fs::read(root.0.join("app.nakidx")).unwrap();
    let one = fs::read(root.0.join("site.nak")).unwrap();
    let (one_image, rest) = one.split_at(image.len());
    assert_eq!(Sha256::digest(one_image), Sha256::digest(&image));
    let (one_index, mut assets) = rest.split_at(index_bytes.len());
    assert_eq!(one_index, index_bytes);
    let mut notes_at = 0;
    for entry in AssetIndex::parse(&index_bytes).unwrap().entries() {
        if entry.path == "/notes.txt" {
            notes_at = one.len() - assets.len();
        }
        let (asset, after) = assets.split_at(entry.len as usize);
        assert_eq!(asset, fs::read(dist.join(&entry.path[1..])).unwrap(), "{}", entry.path);
        assets = after;
    }
    assert!(assets.is_empty());
    assert_success(&run_hello_build(&root.0, "built.nak", true));
    assert!(!root.0.join("built.nakidx").exists());
    assert_eq!(fs::read(root.0.join("built.nak")).unwrap(), one);
    let verified = run_nak_pack(&root.0, &["verify", "site.nak"]);
    assert_success(&verified);
    assert!(
        stdout_of(&verified).contains("one file, 4 assets"),
        "{}",
        stdout_of(&verified)
    );

    let hash_at = (one_image.windows(32))
        .position(|window| window == Sha256::digest(&index_bytes).as_slice())
        .unwrap();
    let mut longer_record = one.clone();
    longer_record[hash_at - 16] += 1;
    let mut changed_asset = one.clone();
    changed_asset[notes_at] ^= 1;
    let mut endless_assets = one.clone();
    endless_assets[hash_at - 8..hash_at].copy_from_slice(&u64::MAX.to_le_bytes());
    let refusals = [
        (one[..one.len() - 1].to_vec(), "ends before byte"),
        ([&one[..], b"x"].concat(), "1 bytes follow byte"),
        (longer_record, "a record after its code is cut short"),
        (changed_asset, "the bytes of /notes.txt differ from its entry"),
        (
            endless_assets,
            "its signed lengths add up past the largest offset of a file",
        ),
    ];
    for (file, reason) in refusals {
        fs::write(root.0.join("site.nak"), file).unwrap();
        let refused = run_nak_pack(&root.0, &["verify", "site.nak"]);
        assert_eq!(refused.status.code(), Some(1), "{reason}");
        assert!(stderr_of(&refused).contains(reason), "{}", stderr_of(&refused));
    }

    fs::write(root.0.join("site.nak"), b"an earlier one file").unwrap();
    assert_success(&run_nak_pack(&root.0, &one_file));
    assert_eq!(fs::read(root.0.join("site.nak")).unwrap(), one);
    let usage_errors = [
        (
            &[
                "pack",
                "hello.elf",
                "--key",
                "my.key",
                "--out",
                "site.nak",
                "--one-file",
            ][..],
            "--one-file requires --assets <folder>",
        ),
        (
            &["verify", "site.nak", "--one-file"][..],
            "verify does not take --one-file",
        ),
    ];
    for (args, reason) in usage_errors {
        let refused = run_nak_pack(&root.0, args);
        assert_eq!(refused.status.code(), Some(2), "{reason}");
        assert!(stderr_of(&refused).contains(reason), "{}", stderr_of(&refused));
    }
    let site = run_nak_pack(
        &root.0,
        &["pack", ".", "--key", "my.key", "--out", "site.nak", "--one-file"],
    );
    assert!(
        stderr_of(&site).contains("does not take --one-file"),
        "{}",
        stderr_of(&site)
    );
    fs::create_dir(root.0.join("folder.nak")).unwrap();
    let out_refusals = [("site.bin", "does not end in .nak"), ("folder.nak", "is a folder")];
    for (out, reason) in out_refusals {
        let mut args = one_file;
        args[5] = out;
        let refused = run_nak_pack(&root.0, &args);
        assert_eq!(refused.status.code(), Some(1), "{out}");
        assert!(stderr_of(&refused).contains(reason), "{}", stderr_of(&refused));
    }
    assert!(!root.0.join("site.bin").exists());
    assert!(root.0.join("folder.nak").is_dir());

    write_file(&dist, "publisher.bin", &fs::read(root.0.join("my.key")).unwrap());
    for args in [&pack[..], &one_file[..]] {
        let with_key = run_nak_pack(&root.0, args);
        assert_eq!(with_key.status.code(), Some(1));
        let refusal = stderr_of(&with_key);
        assert!(
            refusal.contains("/publisher.bin holds the bytes of the publisher key"),
            "{refusal}"
        );
    }
    assert_eq!(fs::read(root.0.join("app.nak")).unwrap(), image);
    assert_eq!(fs::read(root.0.join("site.nak")).unwrap(), one);
    fs::remove_file(dist.join("publisher.bin")).unwrap();

    let outside = root.0.join("outside");
    copy_folder(&dist.join("photos"), &outside);
    fs::rename(dist.join("photos"), root.0.join("photos-moved")).unwrap();
    link_folder(&outside, &dist.join("photos"));
    let linked = run_nak_pack(&root.0, &one_file);
    assert_success(&linked);
    assert!(stdout_of(&linked).contains("2 assets"), "{}", stdout_of(&linked));
    assert_success(&run_nak_pack(&root.0, &["verify", "site.nak"]));
    unlink_folder(&dist.join("photos"));
    fs::rename(root.0.join("photos-moved"), dist.join("photos")).unwrap();
    let partials = (fs::read_dir(&root.0).unwrap().flatten())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".partial"))
        .count();
    assert_eq!(partials, 0);
}

// Catches a walk of the asset folder and a reader of `.nak` files that open a FIFO and wait on it for a writer
#[cfg(unix)]
#[test]
fn pack_with_one_file_leaves_a_fifo_out_and_verify_refuses_one_without_waiting_on_it() {
    let root = TempFolder::new("one-file-fifo");
    write_key(&root.0.join("my.key"));
    let dist = root.0.join("dist");
    write_file(&dist, "notes.txt", b"plain text");
    build_hello_elf(&root.0);
    make_fifo(&dist.join("pipe.txt"));
    let one_file = [
        "pack",
        "hello.elf",
        "--key",
        "my.key",
        "--out",
        "site.nak",
        "--assets",
        "dist",
        "--one-file",
    ];
    let packed = run_nak_pack(&root.0, &one_file);
    assert_success(&packed);
    assert!(stdout_of(&packed).contains("1 assets"), "{}", stdout_of(&packed));
    make_fifo(&root.0.join("pipe.nak"));
    let verified = run_nak_pack(&root.0, &["verify", "pipe.nak"]);
    assert_eq!(verified.status.code(), Some(1));
    assert!(
        stderr_of(&verified).contains("not a regular file"),
        "{}",
        stderr_of(&verified)
    );
}

// Catches a refused `bundle` that exits with success or with the code of a usage error, or that leaves an output
#[test]
fn a_refused_bundle_exits_with_code_1_and_names_its_reason() {
    let root = TempFolder::new("bundle-refused");
    let output = run_nak_pack(&root.0, &["bundle", "app.nak", "--out", "app.exe", "--runtime", "."]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    assert!(
        stderr_of(&output).contains("a folder, and nak-pack reads files"),
        "{}",
        stderr_of(&output)
    );
    assert!(!root.0.join("app.exe").exists());
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

// A junction on Windows, which needs no privilege, and a symbolic link elsewhere
fn link_folder(target: &Path, link: &Path) {
    #[cfg(windows)]
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap()
        .status;
    #[cfg(windows)]
    assert!(status.success());
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn unlink_folder(link: &Path) {
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
}

#[cfg(unix)]
fn make_fifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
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

// Builds the hello guest of the guests workspace into `built.nak` with the assets of `dist`, and copies its ELF into
// `folder` as `hello.elf`
fn build_hello_elf(folder: &Path) {
    assert_success(&run_hello_build(folder, "built.nak", false));
    let guests = find_workspace().join("guests");
    fs::copy(guests.join(GUEST_ELF_FOLDER).join("hello"), folder.join("hello.elf")).unwrap();
}

// Runs `build` of the hello guest of the guests workspace into `out` with the assets of `dist`
fn run_hello_build(folder: &Path, out: &str, is_one_file: bool) -> Output {
    let manifest = find_workspace().join("guests").join("Cargo.toml");
    let mut args = vec![
        "build",
        "--manifest-path",
        manifest.to_str().unwrap(),
        "-p",
        "hello",
        "--key",
        "my.key",
        "--out",
        out,
        "--assets",
        "dist",
    ];
    if is_one_file {
        args.push("--one-file");
    }
    args.extend(["--", "--offline"]);
    run_nak_pack(folder, &args)
}

// Writes `bytes` to `path` under `folder` and gives their SHA-256
fn write_file(folder: &Path, path: &str, bytes: &[u8]) -> Vec<u8> {
    let path = folder.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    Sha256::digest(bytes).to_vec()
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

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
