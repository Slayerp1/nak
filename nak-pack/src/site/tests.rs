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

// Catches an escape that puts a separator, a parent folder or a drive past the checks of a segment, one decoded twice, and
// a broken escape that names a file by its raw text
#[test]
fn an_escaped_path_decodes_once_and_every_check_runs_on_the_decoded_names() {
    let find = |raw: &str| decode_file_path(raw).and_then(|path| find_relative_path(&path));
    assert_eq!(find("/docs/my%20notes.md"), Some(Path::new("docs").join("my notes.md")));
    assert_eq!(find("/100%2525.md"), Some(Path::new("100%25.md").to_path_buf()));
    for raw in ["/a%2Fb.md", "/a%5cb.md", "/100%.md", "/%4.md", "/%zz.md", "/%FF.md"] {
        assert_eq!(decode_file_path(raw), None, "{raw}");
    }
    for raw in [
        "/%2e%2e/a.md",
        "/%2E./a.md",
        "/C%3A/a.md",
        "/%2Egit/a.md",
        "/a%00.md",
        "/app%2Enak",
        "//a.md",
    ] {
        assert!(decode_file_path(raw).is_some() && find(raw).is_none(), "{raw}");
    }
}

#[cfg(unix)]
pub(crate) fn link_folder(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

// A junction does not need a privilege on Windows, where a symbolic link does. `components` writes the paths with
// backslashes, since `mklink` reads a name after a `/` as a switch
#[cfg(windows)]
pub(crate) fn link_folder(target: &Path, link: &Path) {
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link.components().collect::<PathBuf>())
        .arg(target.components().collect::<PathBuf>())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
