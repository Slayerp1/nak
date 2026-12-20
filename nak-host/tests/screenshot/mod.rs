//! Runs `nak --screenshot` of the real binary in a temporary folder and reads the picture and the texts of the page.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};

pub const PUBLISHER_SEED: [u8; 32] = [7; 32];
const NAK: &str = env!("CARGO_BIN_EXE_nak");
const GUESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests");
const GUEST_BIN_DIR: &str = "target/riscv32im-unknown-none-elf/release";
const REQUIRE_GPU_VARIABLE: &str = "NAK_REQUIRE_GPU";
const MISSING_GPU_TEXTS: [&str; 3] = ["Vulkan loader cannot be loaded", "reports a GPU", "no GPU has Vulkan"];

pub struct Page {
    pub pixels: Vec<[u8; 3]>,
    pub text: String,
}

pub struct TestFolder {
    pub path: PathBuf,
}

impl TestFolder {
    pub fn create(name: &str) -> Self {
        let path = env::temp_dir().join(format!("nak-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    /// The data folder that every draw of this folder shares.
    pub fn data_path(&self) -> PathBuf {
        format!("{}-data", self.path.display()).into()
    }

    /// The page that nak draws for `address` with this folder as its working folder, or the error it ends with. A computer
    /// without a GPU that runs nak gives `None`.
    pub fn draw(&self, address: &str) -> Option<Result<Page, String>> {
        self.draw_with(address, &["--size", "320x200"])
    }

    pub fn draw_with(&self, address: &str, args: &[&str]) -> Option<Result<Page, String>> {
        let out = PathBuf::from(format!("{}-out", self.path.display()));
        fs::create_dir_all(&out).unwrap();
        let [png, text] = ["page.png", "page.txt"].map(|name| out.join(name));
        let output = Command::new(NAK)
            .current_dir(&self.path)
            .arg("--screenshot")
            .arg(&png)
            .args(args)
            .arg(address)
            .env("NAK_DATA_DIR", self.data_path())
            .env("NAK_E2E_PAGE_TEXT", &text)
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        let page = output.status.success().then(|| Page {
            pixels: read_png(&png),
            text: fs::read_to_string(&text).unwrap(),
        });
        let _ = fs::remove_dir_all(&out);
        if page.is_none()
            && env::var_os(REQUIRE_GPU_VARIABLE).is_none()
            && MISSING_GPU_TEXTS.iter().any(|text| errors.contains(text))
        {
            eprintln!("skipped, {errors}");
            return None;
        }
        Some(page.ok_or(errors))
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
        let _ = fs::remove_dir_all(self.data_path());
    }
}

pub fn pack_guest(name: &str, seed: &[u8; 32]) -> Vec<u8> {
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
    let elf = fs::read(Path::new(GUESTS_DIR).join(GUEST_BIN_DIR).join(name)).unwrap();
    nak_pack::pack(&elf, seed).unwrap().image
}

fn read_png(path: &Path) -> Vec<[u8; 3]> {
    let file = std::io::BufReader::new(fs::File::open(path).unwrap());
    let mut reader = png::Decoder::new(file).read_info().unwrap();
    let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut bytes).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    bytes.as_chunks::<3>().0.to_vec()
}
