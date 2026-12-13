#![allow(clippy::unwrap_used, reason = "a test reports a broken folder by panicking")]

use std::fs;
use std::path::Path;

use super::*;

// Catches a link to a folder inside the site that is not followed, a file below that link that opens under a name in
// another case, a folder that opens under a name in another case, and a link out of the site that is followed
#[test]
fn a_link_inside_the_folder_is_followed_and_the_names_below_it_keep_their_case() {
    let base = std::env::temp_dir().join(format!("nak-pack-site-links-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let folder = base.join("site");
    fs::create_dir_all(folder.join("real")).unwrap();
    fs::create_dir_all(base.join("outside")).unwrap();
    fs::write(folder.join("real/note.txt"), b"note").unwrap();
    fs::write(base.join("outside/note.txt"), b"out").unwrap();
    link_folder(&folder.join("real"), &folder.join("alias"));
    link_folder(&base.join("outside"), &folder.join("away"));
    let served = resolve_site_file(&folder, "", "/alias/note.txt").expect("a link inside the folder is followed");
    assert_eq!(
        served.canon_file,
        fs::canonicalize(folder.join("real/note.txt")).unwrap()
    );
    for path in ["/alias/NOTE.TXT", "/REAL/note.txt", "/away/note.txt"] {
        assert_eq!(resolve_site_file(&folder, "", path), None, "{path}");
    }
    let _ = fs::remove_dir_all(&base);
}

#[cfg(unix)]
fn link_folder(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

// A junction needs no privilege, where a symbolic link on Windows needs one
#[cfg(windows)]
fn link_folder(target: &Path, link: &Path) {
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
