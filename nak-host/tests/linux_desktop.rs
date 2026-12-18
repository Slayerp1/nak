//! The desktop integration of nak on Linux, run through the real binary in a temporary home folder with a PATH that
//! does not hold the database tools of a desktop.
#![cfg(target_os = "linux")]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

const NAK: &str = env!("CARGO_BIN_EXE_nak");

#[test]
fn register_and_install_finish_on_a_desktop_without_its_database_tools() {
    let home = TempHome::new("install");
    let nak = Path::new(NAK);
    let applications = home.path.join(".local/share/applications");
    let entries = [
        applications.join("nak.desktop"),
        applications.join("nak-link.desktop"),
        home.path.join(".local/share/mime/packages/nak.xml"),
    ];
    expect_success(&home.run(nak, &["--register"]), "--register");
    assert!(
        entries.iter().all(|entry| entry.is_file()),
        "--register wrote every entry"
    );
    expect_success(&home.run(nak, &["--unregister"]), "--unregister");
    assert!(
        entries.iter().all(|entry| !entry.exists()),
        "--unregister removed every entry"
    );
    let installed = home.path.join(".local/bin/nak");
    let menu_entry = applications.join("nak-menu.desktop");
    expect_success(&home.run(nak, &["--install"]), "--install");
    assert!(
        installed.is_file() && menu_entry.is_file(),
        "--install wrote the copy and the menu entry"
    );
    let menu_text = fs::read_to_string(&menu_entry).unwrap();
    assert!(
        menu_text.contains(" -- %f\n") && !menu_text.contains("MimeType="),
        "{menu_text}"
    );
    expect_success(&home.run(&installed, &["--uninstall"]), "--uninstall");
    assert!(
        !installed.exists() && !menu_entry.exists(),
        "--uninstall removed the copy and the menu entry"
    );
}

fn expect_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A home folder for one test, with an empty folder as the whole PATH, removed when the test ends.
struct TempHome {
    path: PathBuf,
}

impl TempHome {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("nak-linux-desktop-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("empty-path")).unwrap();
        Self { path }
    }

    fn run(&self, exe: &Path, args: &[&str]) -> Output {
        Command::new(exe)
            .args(args)
            .env_clear()
            .env("HOME", &self.path)
            .env("PATH", self.path.join("empty-path"))
            .env("NAK_DATA_DIR", self.path.join("data"))
            .output()
            .expect("start nak")
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
