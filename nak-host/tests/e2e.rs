//! The end-to-end tests of the updater, of a copy beside the installed one, of the banners of a server that needs a
//! newer nak and of app mode. Two debug builds of nak with the `e2e-test` feature, an install of the first with
//! `--install`, windows of the installed copy and of the builds, a server on the loopback address with releases that
//! `nak-pack` signs, and a debug build of nakd with the `e2e-test` feature.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the harness fails the test with its message"
)]

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use miniz_oxide::deflate::compress_to_vec_zlib;

const V1: &str = "0.98.1";
const V2: &str = "0.98.2";
const TEST_SEED: [u8; 32] = [0x45; 32];
const STRANGER_SEED: [u8; 32] = [0x46; 32];
const MANIFEST_PATH: &str = "/nak-labs/nak/releases/latest/download/update-v1";
const MANIFEST_ASSET_PATH: &str = "/assets/update-v1";
const BINARY_ASSET_PATH: &str = "/assets/nak.zlib";
const WAIT_LIMIT: Duration = Duration::from_secs(180);
const POLL_WAIT: Duration = Duration::from_millis(50);
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;
const CHECK_ONLY: &str = "|install_button=0|release_page=0|check_button=1";
const INSTALL_AND_CHECK: &str = "|install_button=1|release_page=0|check_button=1";
const RELEASE_PAGE_AND_CHECK: &str = "|install_button=0|release_page=1|check_button=1";
const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
#[cfg(target_os = "linux")]
const FOCUS_ATTEMPTS: usize = 5;
#[cfg(target_os = "linux")]
const FOCUS_WAIT: Duration = Duration::from_secs(10);
#[cfg(windows)]
const EXE_NAME: &str = "nak.exe";
#[cfg(not(windows))]
const EXE_NAME: &str = "nak";
#[cfg(windows)]
const PACK_NAME: &str = "nak-pack.exe";
#[cfg(not(windows))]
const PACK_NAME: &str = "nak-pack";
#[cfg(windows)]
const SERVER_NAME: &str = "nakd.exe";
#[cfg(not(windows))]
const SERVER_NAME: &str = "nakd";
#[cfg(windows)]
const LOCK_NAME: &str = "nak.exe.lock";
#[cfg(not(windows))]
const LOCK_NAME: &str = ".nak.lock";
#[cfg(windows)]
const VERSION_NAME: &str = "nak.version";
#[cfg(not(windows))]
const VERSION_NAME: &str = ".nak.version";
#[cfg(windows)]
const SYSTEM_ENTRIES_VARIABLE: &str = "APPDATA";
#[cfg(windows)]
const SYSTEM_ENTRY_FILES: [&str; 1] = ["Microsoft/Windows/Start Menu/Programs/NAK.lnk"];
#[cfg(windows)]
const REGISTRATION_KEYS: [&str; 3] = [
    "HKCU\\Software\\Classes\\.nak",
    "HKCU\\Software\\Classes\\nak.file\\shell\\open\\command",
    "HKCU\\Software\\Classes\\nak\\shell\\open\\command",
];
#[cfg(not(windows))]
const SYSTEM_ENTRIES_VARIABLE: &str = "XDG_DATA_HOME";
#[cfg(not(windows))]
const SYSTEM_ENTRY_FILES: [&str; 4] = [
    "applications/nak-menu.desktop",
    "applications/nak.desktop",
    "applications/nak-link.desktop",
    "mime/packages/nak.xml",
];

static SERIAL: Mutex<()> = Mutex::new(());

// Catches an update that does not reach a real install, a swap that fails while two windows run the exe, a second
// window that keeps offering the install after the swap, a new start that runs the old version, a failure that
// replaces the exe, a failed download that leaves Install on where a retry downloads the same bytes, a failure a retry
// can pass that turns Install off, and a manifest of an unknown key that offers an install
#[test]
#[ignore = "builds nak twice and opens windows, run by hand"]
fn nak_updates_itself_from_v1_to_v2_and_each_failure_leaves_the_controls_a_retry_can_use() {
    let root = Root::create("update");
    let builds = Builds::create(&root.path);
    let triple = format!("{}-{}", env::consts::ARCH, TARGET_SUFFIX);
    let release = root.path.join("release");
    fs::create_dir_all(&release).unwrap();
    let v2_bytes = fs::read(&builds.v2).unwrap();
    let zlib_path = release.join(format!("nak-{triple}.zlib"));
    fs::write(&zlib_path, compress_to_vec_zlib(&v2_bytes, 6)).unwrap();
    let manifest = builds.sign(&release, &zlib_path, &TEST_SEED, "trusted");
    let stranger_manifest = builds.sign(&release, &zlib_path, &STRANGER_SEED, "stranger");
    let zlib = fs::read(&zlib_path).unwrap();
    let server = Server::start(manifest.clone(), zlib.clone(), &triple);

    eprintln!("stage 1, an update from {V1} to {V2} with two windows");
    let place = Place::install(&root, &builds, "update", server.port);
    server.hold_binary();
    let mut first = place.open_updates_window(&root, "first", true);
    first.wait_for_line("card=available 0.98.2|dot=1|install=running");
    server.wait_for_request(BINARY_ASSET_PATH);
    let mut second = place.open_updates_window(&root, "second", false);
    second.wait_for_line("card=available 0.98.2|dot=1|install=idle");
    server.release_binary();
    first.wait_for_line("card=installed 0.98.2|dot=0|install=idle");
    assert_eq!(fs::read(&place.exe).unwrap(), v2_bytes);
    assert_eq!(place.read_version(), V2);
    first.assert_running();
    second.assert_running();
    focus_second_window(&place, &root, &first, &mut second);
    drop(first);
    drop(second);
    let version = place.run(&["--version"]);
    assert!(version.contains(V2), "{version}");
    let mut third = place.open_updates_window(&root, "third", false);
    third.wait_for_line("card=current|dot=0");
    wait_until("the start removes the leftovers of the swap", || !place.has_leftovers());
    drop(third);

    eprintln!("stage 2, downloads that differ from the signed target");
    let mut wrong = zlib.clone();
    let last = wrong.len() - 5;
    wrong[last] ^= 0xFF;
    server.set_release(manifest.clone(), wrong);
    let place = Place::install(&root, &builds, "hash", server.port);
    let line = place.open_failed_window(&root, &builds, "hash", "|install=failed ", RELEASE_PAGE_AND_CHECK);
    assert!(line.contains("SHA-256"), "{line}");
    server.set_release(manifest.clone(), zlib[..zlib.len() - 1].to_vec());
    let place = Place::install(&root, &builds, "size", server.port);
    let line = place.open_failed_window(&root, &builds, "size", "|install=failed ", RELEASE_PAGE_AND_CHECK);
    assert!(line.contains("size"), "{line}");

    eprintln!("stage 3, failures that a retry can pass");
    server.set_release(manifest, zlib.clone());
    server.set_unavailable(&[BINARY_ASSET_PATH]);
    let place = Place::install(&root, &builds, "unavailable", server.port);
    let line = place.open_failed_window(&root, &builds, "unavailable", "|install=failed ", INSTALL_AND_CHECK);
    assert!(line.contains("HTTP 503"), "{line}");
    server.set_unavailable(&[]);
    let place = Place::install(&root, &builds, "held", server.port);
    let lock = place.hold_lock();
    place.open_failed_window(&root, &builds, "held", "|install=held|", INSTALL_AND_CHECK);
    drop(lock);
    server.set_unavailable(&[MANIFEST_ASSET_PATH]);
    let place = Place::install(&root, &builds, "check", server.port);
    let failed_check = "card=current|dot=0|install=idle|checking=0|error=server returned HTTP 503";
    place.open_failed_window(&root, &builds, "check", failed_check, CHECK_ONLY);
    server.set_unavailable(&[]);

    eprintln!("stage 4, a manifest of a key this nak does not trust");
    server.set_release(stranger_manifest, zlib);
    server.take_requests();
    let place = Place::install(&root, &builds, "stranger", server.port);
    let stranger = "card=current|dot=0|install=idle|checking=0|error=update manifest";
    place.open_failed_window(&root, &builds, "stranger", stranger, CHECK_ONLY);
    assert!(
        !server
            .take_requests()
            .iter()
            .any(|path| path.ends_with(".zlib") || path == BINARY_ASSET_PATH)
    );
}

// Catches a copy beside an older install whose home page shows no banner or no Replace button, a Replace that leaves the
// old exe or the old version in the file, a Replace that removes the shortcut or changes the registration, a banner
// that stays after the Replace, a failed Replace that changes the exe or shows no error, and an older copy beside a
// newer install that offers itself in place of it
#[test]
#[ignore = "builds nak twice and opens windows, run by hand"]
fn a_copy_beside_another_version_of_the_installed_one_shows_a_banner_and_replaces_it() {
    let root = Root::create("copy");
    let builds = Builds::create(&root.path);
    let place = Place::install(&root, &builds, "copy", find_closed_port());
    let entries = place.read_system_entries();
    assert!(
        !entries[0].is_empty(),
        "the install wrote no shortcut into the folder of the test"
    );

    eprintln!("stage 1, a Replace while another nak holds the lock of the installed copy");
    let lock = place.hold_lock();
    let mut held = place.open_home_window(&root, "held", &builds.v2);
    held.wait_for_line("home_banner=1|replace_button=0|replacing=1|replace_error=none");
    held.wait_for_line("home_banner=1|replace_button=1|replacing=0|replace_error=another nak process");
    held.assert_running();
    drop(held);
    drop(lock);
    assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v1).unwrap());
    assert_eq!(place.read_version(), V1);

    eprintln!("stage 2, a newer copy replaces the installed one from the banner of the home page");
    let mut newer = place.open_home_window(&root, "newer", &builds.v2);
    newer.wait_for_line("home_banner=1|replace_button=0|replacing=1|replace_error=none");
    newer.wait_for_line("home_banner=0|replace_button=0|replacing=0|replace_error=none");
    assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v2).unwrap());
    assert_eq!(place.read_version(), V2);
    assert_eq!(place.read_system_entries(), entries);
    newer.assert_running();
    drop(newer);
    let version = place.run(&["--version"]);
    assert!(version.contains(V2), "{version}");

    eprintln!("stage 3, an older copy beside the installed one");
    let mut older = place.open_home_window(&root, "older", &builds.v1);
    older.wait_for_line("home_banner=1|replace_button=0|replacing=0|replace_error=none");
    drop(older);
    assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v2).unwrap());
}

// Catches a server of a newer or an older wire version, or without the ALPN nak/1, whose banner shows a bare protocol or
// TLS error, an Updates button missing where a newer nak passes the failure or shown where it does not, an Updates
// button that opens another page than about:updates, and a Reload that does not load again or ends in another banner,
// over QUIC and over TCP
#[test]
#[ignore = "builds nak and nakd and opens windows, run by hand"]
fn a_server_that_needs_another_nak_shows_its_banner_and_updates_opens_about_updates_on_both_transports() {
    let root = Root::create("wire");
    let builds = WireBuilds::create(&root.path);
    let key = root.path.join("publisher.key");
    fs::write(&key, TEST_SEED).unwrap();
    let apps = root.path.join("apps");
    fs::create_dir_all(&apps).unwrap();
    let rows = [
        WireRow {
            name: "newer",
            variable: "NAK_E2E_WIRE_VERSION",
            value: "2",
            text: "this server requires a newer version of nak".to_owned(),
            offers_updates: true,
        },
        WireRow {
            name: "older",
            variable: "NAK_E2E_WIRE_VERSION",
            value: "0",
            text: "this server uses an older protocol and needs an update".to_owned(),
            offers_updates: false,
        },
        WireRow {
            name: "alpn",
            variable: "NAK_E2E_ALPN",
            value: "nak/2",
            text: "either this is not a nak server or it requires a newer version of nak".to_owned(),
            offers_updates: false,
        },
    ];
    for transport in ["quic", "tcp"] {
        for row in &rows {
            let name = format!("{}-{transport}", row.name);
            eprintln!("{name}");
            let server = WireServer::start(&root, &builds.nakd, &name, &key, &apps, &[(row.variable, row.value)]);
            let mut command = Command::new(&builds.nak);
            command
                .arg(format!("nak://127.0.0.1:{}/", server.port))
                .env("NAK_DATA_DIR", root.path.join(format!("data-{name}")))
                .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string())
                .env("NAK_E2E_TRANSPORT", transport)
                .env("NAK_E2E_AUTO_BANNER", "1")
                .env_remove("NAK_E2E_AUTO_INSTALL")
                .env_remove("NAK_E2E_AUTO_REPLACE");
            let mut window = open_window(&root, &name, command);
            let failed_page = format!("page=nak://127.0.0.1:{}/|", server.port);
            let banner = format!("|banner=nak://127.0.0.1:{}/ did not load, {}|", server.port, row.text);
            let button = format!("updates_button={}", u8::from(row.offers_updates));
            let first = window.wait_for_line_where(|line| line.starts_with(&failed_page) && line.contains(&banner));
            assert!(first.ends_with(&button), "{first}");
            if row.offers_updates {
                window.wait_for_line_where(|line| {
                    line.starts_with("page=about:updates|") && line.contains("|banner=none|")
                });
                let retry = window
                    .wait_for_line_where(|line| line.starts_with("page=about:updates|") && line.contains(&banner));
                assert!(retry.ends_with(&button), "{retry}");
            }
            let first_view = find_field(&first, "view");
            let again = window.wait_for_line_where(|line| {
                line.starts_with(&failed_page) && line.contains(&banner) && find_field(line, "view") != first_view
            });
            assert!(again.ends_with(&button), "{again}");
            drop(window);
            drop(server);
        }
    }
}

// Catches an app mode that keeps the window bar or the View bar, a View that leaves part of the window, a title with the
// name of nak, a file that declares app mode and opens in a tab, a link to that app that opens without the bars, and on
// Windows a taskbar id that two apps share or that the app from a server does not share with the same app from its file
#[test]
#[ignore = "builds nak, nakd and two guests and opens windows, run by hand"]
fn an_app_opens_without_the_bars_by_the_flag_and_by_its_file_and_a_link_to_it_opens_in_a_tab() {
    let root = Root::create("app-mode");
    let builds = WireBuilds::create(&root.path);
    let pack = build_binary("nak-pack", None, &[]);
    let key = root.path.join("publisher.key");
    fs::write(&key, TEST_SEED).unwrap();
    let apps = root.path.join("apps");
    fs::create_dir_all(&apps).unwrap();
    let hello = pack_guest(&pack, &key, "hello", &apps);
    let declared = pack_guest(&pack, &key, "app_mode", &apps);

    let opened = [
        ("flag", vec![OsStr::new("--app"), hello.as_os_str()]),
        ("file", vec![OsStr::new("--"), declared.as_os_str()]),
    ];
    let mut taskbar_ids = Vec::new();
    for (name, args) in opened {
        let mut command = Command::new(&builds.nak);
        command
            .args(args)
            .env("NAK_DATA_DIR", root.path.join(format!("data-{name}")))
            .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
        let mut window = open_window(&root, name, command);
        let line = window.wait_for_line_where(|line| line.starts_with("title="));
        let title = find_field(&line, "title");
        assert!(!title.is_empty() && !title.ends_with(" - NAK"), "{line}");
        assert!(line.contains("|tabs=1|views=1|"), "{line}");
        let [width, height] = parse_client_size(&line);
        assert_eq!(parse_view_rect(&line), [0, 0, width, height], "{line}");
        taskbar_ids.push(find_field(&line, "taskbar").to_owned());
        window.assert_running();
    }
    if cfg!(windows) {
        assert!(
            taskbar_ids.iter().all(|id| id.starts_with("nak.app.")),
            "{taskbar_ids:?}"
        );
        assert_ne!(taskbar_ids[0], taskbar_ids[1]);
    }

    let server = WireServer::start(&root, &builds.nakd, "link", &key, &apps, &[]);
    let address = format!("nak://127.0.0.1:{}/app_mode", server.port);
    let mut command = Command::new(&builds.nak);
    command
        .args(["--app", "--", &address])
        .env("NAK_DATA_DIR", root.path.join("data-server"))
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "server", command);
    let line = window.wait_for_line_where(|line| line.starts_with("title=App mode|"));
    if cfg!(windows) {
        let line = window.wait_for_line_where(|line| find_field(line, "taskbar") == taskbar_ids[1]);
        assert!(line.contains("|tabs=1|views=1|"), "{line}");
    }
    let [width, height] = parse_client_size(&line);
    assert_eq!(parse_view_rect(&line), [0, 0, width, height], "{line}");
    window.assert_running();

    let mut command = Command::new(&builds.nak);
    command
        .arg(&address)
        .env("NAK_DATA_DIR", root.path.join("data-link"))
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "link", command);
    let line = window.wait_for_line_where(|line| line.starts_with("title=App mode - NAK|"));
    let [_, top, _, _] = parse_view_rect(&line);
    assert!(top > 0, "{line}");
    assert_eq!(find_field(&line, "taskbar"), "", "{line}");
    window.assert_running();
}

#[cfg(windows)]
const TARGET_SUFFIX: &str = "pc-windows-msvc";
#[cfg(not(windows))]
const TARGET_SUFFIX: &str = "unknown-linux-gnu";

// The tests build into one target folder and copy the exe out after each build, so they run one at a time
struct Root {
    path: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl Root {
    fn create(name: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let path = env::temp_dir().join(format!("nak-{name}-e2e-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path, _serial: serial }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if env::var_os("NAK_E2E_KEEP").is_none() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct Builds {
    v1: PathBuf,
    v2: PathBuf,
    pack: PathBuf,
}

impl Builds {
    // The two builds share the target folder update-e2e, so only nak-host builds twice
    // NAK_E2E_BUILDS names a folder with both builds and nak-pack made elsewhere, for a machine without Rust
    fn create(root: &Path) -> Self {
        let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
        let [v1, v2] = [V1, V2].map(|version| find_nak(root, made.as_deref(), version));
        let pack = match &made {
            Some(made) => made.join(PACK_NAME),
            None => build_binary("nak-pack", None, &[]),
        };
        Self { v1, v2, pack }
    }

    fn sign(&self, release: &Path, zlib: &Path, seed: &[u8; 32], name: &str) -> Vec<u8> {
        let key = release.join(format!("{name}.key"));
        fs::write(&key, seed).unwrap();
        let changelog = release.join("CHANGELOG.md");
        let text = format!("## v{V2} (2026-12-09)\n\n### Added\n\n- The second build of the end-to-end test\n");
        fs::write(&changelog, text).unwrap();
        let out = release.join(format!("update-v1-{name}"));
        let output = Command::new(&self.pack)
            .arg("sign-update")
            .args(["--release", V2])
            .arg("--key")
            .arg(&key)
            .arg("--changelog")
            .arg(&changelog)
            .arg("--out")
            .arg(&out)
            .arg(zlib)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        fs::read(&out).unwrap()
    }
}

#[rustfmt::skip]
struct Place {
    install        : PathBuf,
    data           : PathBuf,
    exe            : PathBuf,
    /// The folder that takes the shortcut, and on Linux the registration, of every run of the place.
    system_entries : PathBuf,
    port           : u16,
}

impl Place {
    fn install(root: &Root, builds: &Builds, name: &str, port: u16) -> Self {
        let place = Self {
            install: root.path.join(format!("install-{name}")),
            data: root.path.join(format!("data-{name}")),
            exe: root.path.join(format!("install-{name}")).join(EXE_NAME),
            system_entries: root.path.join(format!("system-entries-{name}")),
            port,
        };
        let output = place.command(&builds.v1).arg("--install").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v1).unwrap());
        assert_eq!(place.read_version(), V1);
        place
    }

    fn command(&self, exe: &Path) -> Command {
        let mut command = Command::new(exe);
        command
            .env("NAK_E2E_INSTALL_DIR", &self.install)
            .env("NAK_DATA_DIR", &self.data)
            .env("NAK_E2E_RELEASES_PORT", self.port.to_string())
            .env(SYSTEM_ENTRIES_VARIABLE, &self.system_entries)
            .env_remove("NAK_E2E_AUTO_INSTALL")
            .env_remove("NAK_E2E_AUTO_REPLACE")
            .env_remove("NAK_E2E_STATUS_LOG");
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.command(&self.exe).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn read_version(&self) -> String {
        fs::read_to_string(self.install.join(VERSION_NAME))
            .unwrap()
            .trim()
            .to_owned()
    }

    // The registry is only read, since an e2e build writes no registration on Windows
    fn read_system_entries(&self) -> Vec<Vec<u8>> {
        let files = SYSTEM_ENTRY_FILES.map(|name| fs::read(self.system_entries.join(name)).unwrap_or_default());
        #[cfg(windows)]
        let files = files.into_iter().chain(REGISTRATION_KEYS.map(|key| {
            let output = Command::new("reg").args(["query", key, "/ve"]).output().unwrap();
            [format!("{:?}", output.status.code()).into_bytes(), output.stdout].concat()
        }));
        files.into_iter().collect()
    }

    fn open_updates_window(&self, root: &Root, name: &str, installs: bool) -> Window {
        let mut command = self.command(&self.exe);
        command.arg("about:updates");
        if installs {
            command.env("NAK_E2E_AUTO_INSTALL", "1");
        }
        open_window(root, name, command)
    }

    fn open_home_window(&self, root: &Root, name: &str, exe: &Path) -> Window {
        let mut command = self.command(exe);
        command.arg("about:home").env("NAK_E2E_AUTO_REPLACE", "1");
        open_window(root, name, command)
    }

    fn open_failed_window(&self, root: &Root, builds: &Builds, name: &str, part: &str, controls: &str) -> String {
        let mut window = self.open_updates_window(root, name, true);
        let line = window.wait_for_line(part);
        assert!(line.ends_with(controls), "{line}");
        drop(window);
        assert_eq!(fs::read(&self.exe).unwrap(), fs::read(&builds.v1).unwrap());
        assert!(!self.has_leftovers());
        line
    }

    fn hold_lock(&self) -> fs::File {
        let lock = (fs::OpenOptions::new().create(true).truncate(false).write(true))
            .open(self.install.join(LOCK_NAME))
            .unwrap();
        lock.try_lock().unwrap();
        lock
    }

    fn has_leftovers(&self) -> bool {
        fs::read_dir(&self.install)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.ends_with(".old") || name.ends_with(".new")
            })
    }
}

struct Window {
    name: String,
    child: Child,
    log: PathBuf,
}

impl Window {
    fn read_log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn wait_for_line(&mut self, part: &str) -> String {
        self.wait_for_line_where(|line| line.contains(part))
    }

    fn wait_for_line_where(&mut self, is_wanted: impl Fn(&str) -> bool) -> String {
        let line = self.wait_for_line_within(is_wanted, WAIT_LIMIT);
        line.unwrap_or_else(|| panic!("{} did not reach the line\n{}", self.name, self.read_log()))
    }

    fn wait_for_line_within(&mut self, is_wanted: impl Fn(&str) -> bool, limit: Duration) -> Option<String> {
        let started = Instant::now();
        while started.elapsed() < limit {
            if let Some(line) = self.read_log().lines().find(|line| is_wanted(line)) {
                eprintln!("{}: {line}", self.name);
                return Some(line.to_owned());
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!("{} ended with {status}\n{}", self.name, self.read_log());
            }
            thread::sleep(POLL_WAIT);
        }
        None
    }

    fn assert_running(&mut self) {
        assert!(self.child.try_wait().unwrap().is_none(), "{} ended", self.name);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct WireServer {
    port: u16,
    child: Child,
}

impl WireServer {
    fn start(root: &Root, nakd: &Path, name: &str, key: &Path, apps: &Path, envs: &[(&str, &str)]) -> Self {
        let port = find_free_port();
        let error_log = root.path.join(format!("{name}.nakd.error.log"));
        let output_log = root.path.join(format!("{name}.nakd.output.log"));
        let mut child = Command::new(nakd)
            .arg("--key")
            .arg(key)
            .args(["--bind", "127.0.0.1", "--port", &port.to_string()])
            .arg(apps)
            .env_remove("NAK_E2E_WIRE_VERSION")
            .env_remove("NAK_E2E_ALPN")
            .envs(envs.iter().copied())
            .stdout(Stdio::from(fs::File::create(output_log).unwrap()))
            .stderr(Stdio::from(fs::File::create(&error_log).unwrap()))
            .spawn()
            .unwrap();
        let started = Instant::now();
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            if let Ok(Some(status)) = child.try_wait() {
                panic!(
                    "nakd ended with {status}\n{}",
                    fs::read_to_string(&error_log).unwrap_or_default()
                );
            }
            assert!(started.elapsed() < WAIT_LIMIT, "nakd did not listen on {port}");
            thread::sleep(POLL_WAIT);
        }
        Self { port, child }
    }
}

impl Drop for WireServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct WireBuilds {
    nak: PathBuf,
    nakd: PathBuf,
}

impl WireBuilds {
    // NAK_E2E_BUILDS names a folder with the first build of nak and nakd made elsewhere, for a machine without Rust
    fn create(root: &Path) -> Self {
        let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
        let nak = find_nak(root, made.as_deref(), V1);
        let nakd = match &made {
            Some(made) => made.join(SERVER_NAME),
            None => build_binary("nakd", Some("e2e-test"), &[]),
        };
        Self { nak, nakd }
    }
}

#[rustfmt::skip]
struct WireRow {
    name           : &'static str,
    variable       : &'static str,
    value          : &'static str,
    text           : String,
    offers_updates : bool,
}

#[rustfmt::skip]
#[derive(Default)]
struct Releases {
    manifest     : Vec<u8>,
    zlib         : Vec<u8>,
    binary_path  : String,
    holds_binary : bool,
    unavailable  : Vec<&'static str>,
    requests     : Vec<String>,
}

struct Server {
    port: u16,
    releases: Arc<(Mutex<Releases>, Condvar)>,
}

impl Server {
    fn start(manifest: Vec<u8>, zlib: Vec<u8>, triple: &str) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let releases = Arc::new((
            Mutex::new(Releases {
                manifest,
                zlib,
                binary_path: format!("/nak-labs/nak/releases/download/v{V2}/nak-{triple}.zlib"),
                ..Releases::default()
            }),
            Condvar::new(),
        ));
        let shared = Arc::clone(&releases);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let shared = Arc::clone(&shared);
                thread::spawn(move || answer(stream, &shared));
            }
        });
        Self { port, releases }
    }

    fn set_release(&self, manifest: Vec<u8>, zlib: Vec<u8>) {
        let mut releases = self.releases.0.lock().unwrap();
        releases.manifest = manifest;
        releases.zlib = zlib;
    }

    fn set_unavailable(&self, paths: &[&'static str]) {
        self.releases.0.lock().unwrap().unavailable = paths.to_vec();
    }

    fn hold_binary(&self) {
        self.releases.0.lock().unwrap().holds_binary = true;
    }

    fn release_binary(&self) {
        self.releases.0.lock().unwrap().holds_binary = false;
        self.releases.1.notify_all();
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.releases.0.lock().unwrap().requests)
    }

    fn wait_for_request(&self, path: &str) {
        wait_until(&format!("a request of {path}"), || {
            self.releases
                .0
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|request| request == path)
        });
    }
}

fn answer(mut stream: TcpStream, releases: &(Mutex<Releases>, Condvar)) {
    let mut head = Vec::new();
    let mut buffer = [0; 4096];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") && head.len() < MAX_REQUEST_HEAD_BYTES {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(count) => head.extend_from_slice(&buffer[..count]),
        }
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
    let (lock, released) = releases;
    let mut state = lock.lock().unwrap();
    state.requests.push(path.clone());
    let response = if state.unavailable.contains(&path.as_str()) {
        UNAVAILABLE.to_vec()
    } else if path == MANIFEST_PATH {
        build_redirect(MANIFEST_ASSET_PATH)
    } else if path == state.binary_path {
        build_redirect(BINARY_ASSET_PATH)
    } else if path == MANIFEST_ASSET_PATH {
        build_ok(&state.manifest)
    } else if path == BINARY_ASSET_PATH {
        while state.holds_binary {
            state = released.wait(state).unwrap();
        }
        build_ok(&state.zlib)
    } else {
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    };
    drop(state);
    let _ = stream.write_all(&response);
}

fn build_redirect(location: &str) -> Vec<u8> {
    format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

fn build_ok(body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

fn open_window(root: &Root, name: &str, mut command: Command) -> Window {
    let log = root.path.join(format!("{name}.status.log"));
    let output = root.path.join(format!("{name}.output.log"));
    command
        .env("NAK_E2E_STATUS_LOG", &log)
        .stdout(Stdio::from(fs::File::create(&output).unwrap()))
        .stderr(Stdio::from(
            fs::File::create(root.path.join(format!("{name}.error.log"))).unwrap(),
        ));
    Window {
        name: name.to_owned(),
        child: command.spawn().unwrap(),
        log,
    }
}

// A check of the copy against a port where nothing listens fails at once and leaves the network alone
fn find_closed_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn find_nak(root: &Path, made: Option<&Path>, version: &str) -> PathBuf {
    let dir = root.join(format!("build-{version}"));
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join(EXE_NAME);
    let built = match made {
        Some(made) => made.join(version).join(EXE_NAME),
        None => {
            let triple = format!("{}-{}", env::consts::ARCH, TARGET_SUFFIX);
            let envs = [("NAK_E2E_VERSION", version), ("NAK_UPDATE_TARGET", triple.as_str())];
            build_binary("nak-host", Some("e2e-test"), &envs)
        }
    };
    fs::copy(built, &exe).unwrap();
    exe
}

fn build_binary(package: &str, feature: Option<&str>, envs: &[(&str, &str)]) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let target = env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| workspace.join("target"), PathBuf::from)
        .join("update-e2e");
    let name = match package {
        "nak-host" => EXE_NAME,
        "nakd" => SERVER_NAME,
        _ => PACK_NAME,
    };
    let bin = name.trim_end_matches(".exe");
    let mut command = Command::new(env!("CARGO"));
    command
        .current_dir(&workspace)
        .args(["build", "--offline", "-p", package, "--bin", bin])
        .args(feature.map(|feature| ["--features", feature]).into_iter().flatten())
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .envs(envs.iter().copied());
    assert!(command.status().unwrap().success(), "the build of {package} failed");
    target.join("debug").join(name)
}

fn find_field<'a>(line: &'a str, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    (line.split('|').find_map(|field| field.strip_prefix(prefix.as_str()))).unwrap_or_default()
}

fn parse_client_size(line: &str) -> [i32; 2] {
    let (width, height) = find_field(line, "client").split_once('x').unwrap();
    [width, height].map(|side| side.parse().unwrap())
}

fn parse_view_rect(line: &str) -> [i32; 4] {
    let sides: Vec<i32> = find_field(line, "view")
        .split(',')
        .map(|side| side.parse().unwrap())
        .collect();
    sides.try_into().unwrap()
}

fn pack_guest(pack: &Path, key: &Path, name: &str, out: &Path) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let image = out.join(format!("{name}.nak"));
    let status = Command::new(pack)
        .arg("build")
        .arg("--manifest-path")
        .arg(workspace.join("guests").join("Cargo.toml"))
        .args(["-p", name, "--key"])
        .arg(key)
        .arg("--out")
        .arg(&image)
        .args(["--", "--offline"])
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .unwrap();
    assert!(status.success(), "nak-pack build of {name} failed");
    image
}

// nakd binds the port on UDP and TCP, so a port free on TCP alone can fail its start
fn find_free_port() -> u16 {
    loop {
        let port = find_closed_port();
        if UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

fn wait_until(what: &str, is_reached: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_reached() {
        assert!(started.elapsed() < WAIT_LIMIT, "{what} did not happen");
        thread::sleep(POLL_WAIT);
    }
}

#[cfg(windows)]
fn focus_second_window(_place: &Place, _root: &Root, first: &Window, second: &mut Window) {
    focus_window(first.child.id());
    focus_window(second.child.id());
    second.wait_for_line("card=installed 0.98.2|dot=0");
}

// Windows lets the foreground process hand the foreground to another window, so the harness joins the input of the
// foreground thread for the call
#[cfg(windows)]
fn focus_window(pid: u32) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
        SetForegroundWindow,
    };

    struct Search {
        pid: u32,
        window: HWND,
    }

    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> i32 {
        // @SAFETY EnumWindows passes back the pointer to the Search that focus_window owns for the whole call
        let search = unsafe { &mut *(search as *mut Search) };
        let mut pid = 0;
        let mut class = [0u16; 64];
        // @SAFETY The window handle comes from EnumWindows and the buffers outlive both calls
        let class_len = unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            GetClassNameW(window, class.as_mut_ptr(), class.len() as i32)
        };
        let class = String::from_utf16_lossy(&class[..class_len.max(0) as usize]);
        // @SAFETY The window handle comes from EnumWindows
        if pid == search.pid && class == "Window Class" && unsafe { IsWindowVisible(window) } != 0 {
            search.window = window;
            return 0;
        }
        1
    }

    let mut search = Search {
        pid,
        window: std::ptr::null_mut(),
    };
    // @SAFETY visit reads the Search through the pointer only while EnumWindows runs
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    assert!(!search.window.is_null(), "no window of process {pid}");
    // @SAFETY Plain calls on a window handle that EnumWindows returned and on thread ids of this session
    let is_focused = unsafe {
        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        let this_thread = GetCurrentThreadId();
        let is_attached = AttachThreadInput(this_thread, foreground, 1) != 0;
        BringWindowToTop(search.window);
        let is_set = SetForegroundWindow(search.window) != 0;
        if is_attached {
            AttachThreadInput(this_thread, foreground, 0);
        }
        is_set && GetForegroundWindow() == search.window
    };
    assert!(
        is_focused,
        "Windows refused the foreground to the window of process {pid}"
    );
}

// A Wayland client cannot focus another window, so a window opens over the second one and closes, and the compositor
// hands the focus back to the window under it
#[cfg(target_os = "linux")]
fn focus_second_window(place: &Place, root: &Root, _first: &Window, second: &mut Window) {
    for attempt in 0..FOCUS_ATTEMPTS {
        let mut cover = place.open_updates_window(root, &format!("cover-{attempt}"), false);
        cover.wait_for_line("card=");
        drop(cover);
        if second
            .wait_for_line_within(|line| line.contains("card=installed 0.98.2|dot=0"), FOCUS_WAIT)
            .is_some()
        {
            return;
        }
    }
    panic!("the second window did not take the focus\n{}", second.read_log());
}
