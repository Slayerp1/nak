//! Folders of an app opened from the disk with the real binary of nak, judged by the picture that `--screenshot` writes.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

const NAK: &str = env!("CARGO_BIN_EXE_nak");
const GUESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests");
const GUEST_BIN_DIR: &str = "target/riscv32im-unknown-none-elf/release";
const REQUIRE_GPU_VARIABLE: &str = "NAK_REQUIRE_GPU";
const MISSING_GPU_TEXTS: [&str; 3] = ["Vulkan loader cannot be loaded", "reports a GPU", "no GPU has Vulkan"];
const PUBLISHER_SEED: [u8; 32] = [7; 32];
const SORTED_COLOR: [u8; 3] = [0xA6, 0xE3, 0xA1];

// Catches a limit of a later frame under the one of the first, which stops an app that works on data once it arrives
#[test]
fn an_app_that_sorts_a_large_list_in_its_second_frame_draws_the_sorted_list() {
    let folder = AppFolder::create("late-sort", "late_sort");
    fs::write(folder.path.join("seed.txt"), "nak").unwrap();
    let Some(picture) = folder.write_screenshot() else {
        return;
    };
    assert!(picture.pixels.iter().all(|pixel| *pixel == SORTED_COLOR));
}

// Catches missing-glyph boxes for tabs and Windows line ends, and spurious empty lines after overflowing spaces before
// `\r\n`.
#[test]
fn a_file_with_tabs_and_windows_line_ends_draws_as_one_with_spaces_and_plain_line_ends() {
    let folder = AppFolder::create("file-text", "file_text");
    let draw = |text: &str| {
        fs::write(folder.path.join("note.txt"), text).unwrap();
        folder.write_screenshot().map(|picture| picture.pixels)
    };
    let first = "if ready {".to_owned() + &" ".repeat(400);
    let Some(tabs) = draw(&(first.clone() + "\r\n\tstart()\r\n\t\twait\tnow\r\n}\r\n")) else {
        return;
    };
    let spaces = draw(&(first + "\n    start()\n        wait    now\n}\n")).unwrap();
    assert!(tabs == spaces);
    assert!(tabs != draw("").unwrap());
}

struct AppFolder {
    path: PathBuf,
}

impl AppFolder {
    /// A folder with the guest of the binary `guest` as its root app.
    fn create(name: &str, guest: &str) -> Self {
        let path = env::temp_dir().join(format!("nak-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let packed = nak_pack::pack(&build_guest(guest), &PUBLISHER_SEED).unwrap();
        fs::write(path.join("index.nak"), packed.image).unwrap();
        Self { path }
    }

    /// The picture that nak writes of the folder, or `None` on a computer without a GPU that runs nak.
    fn write_screenshot(&self) -> Option<Picture> {
        let png = self.path.join("page.png");
        let output = Command::new(NAK)
            .arg("--screenshot")
            .arg(&png)
            .args(["--size", "320x200"])
            .arg(&self.path)
            .env("NAK_DATA_DIR", self.path.join("data"))
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr);
        if !output.status.success()
            && env::var_os(REQUIRE_GPU_VARIABLE).is_none()
            && MISSING_GPU_TEXTS.iter().any(|text| errors.contains(text))
        {
            eprintln!("skipped, {errors}");
            return None;
        }
        assert!(output.status.success(), "{errors}");
        Some(Picture::read(&png))
    }
}

impl Drop for AppFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct Picture {
    pixels: Vec<[u8; 3]>,
}

impl Picture {
    fn read(path: &Path) -> Self {
        let file = std::io::BufReader::new(fs::File::open(path).unwrap());
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut bytes).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        Self {
            pixels: bytes.as_chunks::<3>().0.to_vec(),
        }
    }
}

fn build_guest(name: &str) -> Vec<u8> {
    let output = Command::new(env!("CARGO"))
        .current_dir(GUESTS_DIR)
        .args(["build", "--release", "--offline", "--bin", name])
        .env("CARGO_INCREMENTAL", "0")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "guest build failed\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(Path::new(GUESTS_DIR).join(GUEST_BIN_DIR).join(name)).unwrap()
}
