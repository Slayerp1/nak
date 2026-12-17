#![allow(clippy::unwrap_used, reason = "a panic fails the test")]

use std::env;
use std::fs;
use std::io::Read;
use std::process::{self, Command, Stdio};

const VIEWER_SEED: &[u8; 32] = include_bytes!("../../nak-pack/viewer/viewer.seed");

// Catches a server that starts with the key whose seed is in the repository, whose apps no client opens
#[test]
fn nakd_does_not_start_with_the_public_key_of_the_viewer() {
    let folder = env::temp_dir().join(format!("nakd-viewer-key-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    let site = folder.join("site");
    fs::create_dir_all(&site).unwrap();
    let key = folder.join("viewer.key");
    fs::write(&key, VIEWER_SEED).unwrap();
    let mut nakd = Command::new(env!("CARGO_BIN_EXE_nakd"))
        .arg(&site)
        .arg("--key")
        .arg(&key)
        .args(["--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A server that starts writes its address and runs on, and one that does not closes its output
    let written = nakd.stdout.as_mut().unwrap().read(&mut [0; 1]).unwrap();
    if written > 0 {
        nakd.kill().unwrap();
    }
    let output = nakd.wait_with_output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(written == 0 && !output.status.success(), "the server starts");
    assert!(
        errors.contains("is signed with the public key of the viewer inside nak"),
        "{errors}"
    );
    let _ = fs::remove_dir_all(&folder);
}
