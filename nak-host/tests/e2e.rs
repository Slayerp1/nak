//! The end-to-end tests of the updater, of a copy beside the installed one, of the banners of a server that needs a
//! newer nak, of app mode, of a bundle, of the right click and of the undo chords of the theme editor. Two debug builds
//! of nak with the `e2e-test` feature, an install of the first with `--install`, windows of the installed copy and of
//! the builds, a server on the loopback address with releases
//! that `nak-pack` signs, and a debug build of nakd with the `e2e-test` feature. The bundle tests also build nak and
//! nak-pack with the release profile, whose optimizer the slot of a bundle has to pass.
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
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use miniz_oxide::deflate::compress_to_vec_zlib;

use nak_abi::nak_file::NakHeader;
use nak_pack::bundle_slot::{BUNDLE_MAGIC_MASK, BUNDLE_SLOT_BYTES, BundleSlot, unmask_bundle_magic};

#[cfg(windows)]
#[allow(dead_code, reason = "each test file sends some of the inputs")]
mod win_input;

const V1: &str = "0.98.1";
const V2: &str = "0.98.2";
const TEST_SEED: [u8; 32] = [0x45; 32];
const STRANGER_SEED: [u8; 32] = [0x46; 32];
const MANIFEST_PATH: &str = "/nak-labs/nak/releases/latest/download/update-v1";
const MANIFEST_ASSET_PATH: &str = "/assets/update-v1";
const BINARY_ASSET_PATH: &str = "/assets/nak.zlib";
const WAIT_LIMIT: Duration = Duration::from_secs(20);
// Above the check of 60 s, the stall of 30 s, the install of 32 s and the load of 30 s that these lines wait on
const UPDATE_WAIT: Duration = Duration::from_secs(75);
const LOAD_WAIT: Duration = Duration::from_secs(40);
const POLL_WAIT: Duration = Duration::from_millis(50);
#[cfg(windows)]
const MINES_GUEST: &str = "guests-fullstack/mines/guest";
#[cfg(windows)]
const MINES_SERVER: &str = "guests-fullstack/mines/server";
#[cfg(windows)]
const MINES_NAME: &str = "ada";
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;
const CHECK_ONLY: &str = "|install_button=0|release_page=0|check_button=1";
const INSTALL_AND_CHECK: &str = "|install_button=1|release_page=0|check_button=1";
const RELEASE_PAGE_AND_CHECK: &str = "|install_button=0|release_page=1|check_button=1";
const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const INSTALLED_BYTES: &[u8] = b"the nak installed on this computer";
const PICTURE_ASSET: &str = "nak-mark-96.png";
const CRATES_HEADING: &str = "Licenses of the third-party crates linked into nak";
#[cfg(windows)]
const VERSION_KEYS: [&str; 4] = ["FileDescription", "ProductName", "InternalName", "OriginalFilename"];
#[cfg(windows)]
const RT_ICON: u16 = 3;
#[cfg(windows)]
const RT_GROUP_ICON: u16 = 14;
#[cfg(windows)]
const SIGNING_SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
    $rsa = [System.Security.Cryptography.RSA]::Create(2048); \
    $request = New-Object System.Security.Cryptography.X509Certificates.CertificateRequest('CN=NAK bundle test', $rsa, \
    [System.Security.Cryptography.HashAlgorithmName]::SHA256, [System.Security.Cryptography.RSASignaturePadding]::Pkcs1); \
    $usages = New-Object System.Security.Cryptography.OidCollection; \
    [void]$usages.Add((New-Object System.Security.Cryptography.Oid('1.3.6.1.5.5.7.3.3'))); \
    $request.CertificateExtensions.Add((New-Object \
    System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension($usages, $false))); \
    $request.CertificateExtensions.Add((New-Object System.Security.Cryptography.X509Certificates.X509KeyUsageExtension(\
    [System.Security.Cryptography.X509Certificates.X509KeyUsageFlags]::DigitalSignature, $false))); \
    $now = [DateTimeOffset]::Now; \
    $certificate = $request.CreateSelfSigned($now.AddDays(-1), $now.AddDays(1)); \
    $folder = $env:NAK_TEST_SIGN_FOLDER; \
    $exe = $env:NAK_TEST_SIGN_EXE; \
    $cer = Join-Path $folder 'test-signing.cer'; \
    [System.IO.File]::WriteAllBytes($cer, \
    $certificate.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert)); \
    & $env:NAK_TEST_SIGNTOOL sign /dg $folder /f $cer /fd sha256 $exe; \
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; \
    $digest_path = Join-Path $folder ([System.IO.Path]::GetFileName($exe) + '.dig'); \
    $digest = [Convert]::FromBase64String([System.IO.File]::ReadAllText($digest_path)); \
    $signature = $rsa.SignHash($digest, [System.Security.Cryptography.HashAlgorithmName]::SHA256, \
    [System.Security.Cryptography.RSASignaturePadding]::Pkcs1); \
    [System.IO.File]::WriteAllText($digest_path + '.signed', [Convert]::ToBase64String($signature)); \
    & $env:NAK_TEST_SIGNTOOL sign /di $folder $exe; \
    exit $LASTEXITCODE";
#[cfg(unix)]
const PROGRAM_MODE: u32 = 0o755;
#[cfg(windows)]
const BUNDLE_SUFFIX: &str = ".exe";
#[cfg(not(windows))]
const BUNDLE_SUFFIX: &str = "";
#[cfg(windows)]
const DATA_HOME_VARIABLE: &str = "LOCALAPPDATA";
#[cfg(not(windows))]
const DATA_HOME_VARIABLE: &str = "XDG_DATA_HOME";
#[cfg(windows)]
const INSTALLED_EXE_IN_DATA_HOME: [&str; 3] = ["Programs", "nak", "nak.exe"];
#[cfg(not(windows))]
const INSTALLED_EXE_IN_HOME: [&str; 3] = [".local", "bin", "nak"];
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
// can pass that turns Install off, a manifest of an unknown key that offers an install, and a Restart that leaves the old
// window open, starts the old version or drops the options of the run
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
    first.wait_for_update("card=available 0.98.2|dot=1|install=running");
    server.wait_for_request(BINARY_ASSET_PATH);
    let mut second = place.open_updates_window(&root, "second", false);
    second.wait_for_update("card=available 0.98.2|dot=1|install=idle");
    server.release_binary();
    first.wait_for_update("card=installed 0.98.2|dot=0|install=idle");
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
    third.wait_for_update("card=current|dot=0");
    wait_until("the start removes the leftovers of the swap", WAIT_LIMIT, || {
        !place.has_leftovers()
    });
    drop(third);

    eprintln!("stage 2, Restart closes the window of {V1} and opens {V2} with the data folder of --data-dir");
    let place = Place::install(&root, &builds, "restart", server.port);
    let other_data = root.path.join("data-other");
    let mut command = place.command(&place.exe);
    command
        .env("NAK_DATA_DIR", &other_data)
        .env("NAK_E2E_AUTO_INSTALL", "1")
        .env("NAK_E2E_AUTO_RESTART", "1")
        .arg("--data-dir")
        .arg(&place.data)
        .arg("about:updates");
    let mut window = open_window(&root, "restart", command);
    let opens_new = |log: &str| {
        let after_install = log.rsplit_once("card=installed 0.98.2|").map(|(_, after)| after);
        after_install.is_some_and(|after| after.contains("card=current|dot=0"))
    };
    wait_until("Restart opens the new version", UPDATE_WAIT, || {
        opens_new(&window.read_log())
    });
    wait_until("the window of the old version closes", WAIT_LIMIT, || {
        window.child.try_wait().unwrap().is_some_and(|status| status.success())
    });
    assert!(!other_data.exists());
    // The new nak holds the stdin of the old one, so it ends with this handle, and Windows then lets its exe go
    drop(window);
    wait_until("the new version ends", WAIT_LIMIT, || {
        fs::remove_file(&place.exe).is_ok()
    });

    eprintln!("stage 3, downloads that differ from the signed target");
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

    eprintln!("stage 4, failures that a retry can pass");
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

    eprintln!("stage 5, a manifest of a key this nak does not trust");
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
    held.wait_for_update("home_banner=1|replace_button=1|replacing=0|replace_error=another nak process");
    held.assert_running();
    drop(held);
    drop(lock);
    assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v1).unwrap());
    assert_eq!(place.read_version(), V1);

    eprintln!("stage 2, a newer copy replaces the installed one from the banner of the home page");
    let mut newer = place.open_home_window(&root, "newer", &builds.v2);
    newer.wait_for_line("home_banner=1|replace_button=0|replacing=1|replace_error=none");
    newer.wait_for_update("home_banner=0|replace_button=0|replacing=0|replace_error=none");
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
            let server = start_nakd(
                &root,
                &builds.nakd,
                &name,
                &key,
                &apps,
                &[(row.variable, row.value)],
                &[],
            );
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
            let first = window.wait_for_load(|line| line.starts_with(&failed_page) && line.contains(&banner));
            assert!(first.ends_with(&button), "{first}");
            if row.offers_updates {
                window.wait_for_line_where(|line| {
                    line.starts_with("page=about:updates|") && line.contains("|banner=none|")
                });
                let retry =
                    window.wait_for_load(|line| line.starts_with("page=about:updates|") && line.contains(&banner));
                assert!(retry.ends_with(&button), "{retry}");
            }
            let first_view = find_field(&first, "view");
            let again = window.wait_for_load(|line| {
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
    let hello = pack_guest(&pack, &key, "guests", "hello", &apps);
    let declared = pack_guest(&pack, &key, "guests", "app_mode", &apps);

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

    let server = start_nakd(&root, &builds.nakd, "link", &key, &apps, &[], &[]);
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

// Catches a slot that the optimizer of the release profile folds into the code or copies, a nak-pack whose file holds
// the magic of the slot, a bundle that draws its app other than nak draws the same app, a bare `.nak` with `--assets`
// that bundles into other bytes than its one file, and a plain nak of the same build that does not open its home page
#[test]
#[ignore = "builds nak and nak-pack with the release profile and the guests, run by hand"]
fn a_release_bundle_draws_its_app_as_nak_draws_it_and_the_plain_nak_opens_its_home_page() {
    let root = Root::create("bundle-release");
    let kit = BundleKit::create(&root, build_release("nak-host"), build_release("nak-pack"));
    assert_eq!(count_slot_magic(&fs::read(&kit.nak).unwrap()), 1);
    assert_eq!(count_slot_magic(&fs::read(&kit.pack).unwrap()), 0);
    let hello_exe = kit.bundle(&kit.hello, "hello", None);
    let pictures_exe = kit.bundle(&kit.pictures_bare, "pictures", Some(&kit.dist));
    let from_one_file = kit.bundle_as(&kit.pictures_one_file, "pictures-one-file", "pictures", None);
    assert!(fs::read(&pictures_exe).unwrap() == fs::read(&from_one_file).unwrap());
    for (exe, app, name) in [
        (&hello_exe, &kit.hello, "hello"),
        (&pictures_exe, &kit.pictures_one_file, "pictures"),
    ] {
        let from_nak = kit.write_screenshot(&kit.nak, Some(app.as_path()), &format!("{name}-nak"));
        let from_bundle = kit.write_screenshot(exe, None, &format!("{name}-bundle"));
        assert!(from_nak == from_bundle, "the screenshots of {name} differ");
    }
    kit.write_screenshot(&kit.nak, None, "home");
    #[cfg(windows)]
    {
        let bundle = read_exe_resources(&hello_exe);
        let nak = read_exe_resources(&kit.nak);
        assert_eq!(bundle.strings, ["Hello", "Hello", "hello", "hello.exe"]);
        assert_eq!(nak.strings, ["NAK", "NAK", "nak", "nak.exe"]);
        assert!(bundle.groups[0].is_some() && bundle.groups[0] == nak.groups[0]);
        assert!(bundle.groups[1].is_none() && nak.groups[1].is_some());
        assert!(!bundle.icons.is_empty() && bundle.icons == nak.icons);
    }
}

// Catches a release bundle whose bytes a signature of signtool does not cover, a changed byte of the app or of the slot
// up to the last byte of the app that a signed bundle still verifies with, a signature that keeps the bundle from
// starting or from serving the assets of its app or changes what it draws, and an unsigned bundle that Windows takes as
// signed
#[cfg(windows)]
#[test]
#[ignore = "builds nak and nak-pack with the release profile and needs signtool of the Windows SDK, run by hand"]
fn a_signed_bundle_verifies_to_its_untrusted_test_root_and_a_changed_byte_breaks_its_digest() {
    use windows_sys::Win32::Foundation::{CERT_E_UNTRUSTEDROOT, TRUST_E_BAD_DIGEST, TRUST_E_NOSIGNATURE};

    let root = Root::create("bundle-signed");
    let signtool = find_signtool();
    let kit = BundleKit::create(&root, build_release("nak-host"), build_release("nak-pack"));
    let unsigned = kit.bundle(&kit.pictures_one_file, "pictures", None);
    let signed = kit.bundle_as(&kit.pictures_one_file, "pictures-signed", "pictures", None);
    sign_with_test_certificate(&signtool, &signed, &root.path.join("signing"));
    let signed_bytes = fs::read(&signed).unwrap();
    assert_eq!(verify_trust(&unsigned), TRUST_E_NOSIGNATURE);
    assert_eq!(verify_trust(&signed), CERT_E_UNTRUSTEDROOT);
    let magic = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
    let slot_at = (signed_bytes.windows(magic.len()))
        .position(|window| window == magic)
        .expect("the signed bundle holds its slot");
    let slot = BundleSlot::parse(signed_bytes[slot_at..slot_at + BUNDLE_SLOT_BYTES].try_into().unwrap());
    let payload_end = (slot.payload_offset + slot.payload_len) as usize;
    let changed_bytes = [
        ("start of the payload", slot.payload_offset as usize + 64),
        ("last byte of the payload", payload_end - 1),
        ("slot", slot_at + magic.len()),
    ];
    for (index, (name, at)) in changed_bytes.into_iter().enumerate() {
        let mut changed = signed_bytes.clone();
        changed[at] ^= 1;
        let folder = root.path.join(format!("bundle-changed-{index}"));
        fs::create_dir_all(&folder).unwrap();
        let exe = folder.join(format!("pictures{BUNDLE_SUFFIX}"));
        fs::write(&exe, changed).unwrap();
        assert_eq!(verify_trust(&exe), TRUST_E_BAD_DIGEST, "a changed byte of the {name}");
    }
    let from_unsigned = kit.write_screenshot(&unsigned, None, "pictures-unsigned");
    let from_signed = kit.write_screenshot(&signed, None, "pictures-signed");
    assert!(
        from_unsigned == from_signed,
        "the screenshots of the signed and the unsigned bundle differ"
    );
}

// Catches a bundle with a changed byte of its app that starts, a bundle cut short that starts or fails with another
// text, a bundle that takes an address or an option of nak and touches the installed nak, the system entries or the
// registration, `--licenses` or `--version` failing or omitting the nak line, and a plain nak taking bundle options
#[test]
#[ignore = "builds nak and nak-pack with the release profile and the guests, run by hand"]
fn a_damaged_bundle_and_the_options_of_nak_fail_and_the_installed_nak_stays_as_it_was() {
    let root = Root::create("bundle-refusals");
    let kit = BundleKit::create(&root, build_release("nak-host"), build_release("nak-pack"));
    let hello_exe = kit.bundle(&kit.hello, "hello", None);
    let bytes = fs::read(&hello_exe).unwrap();
    let code_at = read_payload_offset(&bytes) + size_of::<NakHeader>();
    let mut changed = bytes.clone();
    changed[code_at] ^= 0xFF;
    let damaged = [
        ("changed", changed, "its signature does not match its contents"),
        (
            "cut",
            bytes[..bytes.len() - 1].to_vec(),
            "This program is damaged and cannot start",
        ),
    ];
    for (name, damaged_bytes, text) in damaged {
        let exe = root.path.join(format!("{name}{BUNDLE_SUFFIX}"));
        write_program(&exe, &damaged_bytes);
        for args in [&[][..], &["--version"], &["--help"]] {
            let output = kit.run(&exe, args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{name} {args:?} {stderr}");
            assert!(stderr.contains(text), "{name} {args:?} {stderr}");
            assert!(output.stdout.is_empty(), "{name} {args:?}");
        }
        assert_eq!(fs::read(&exe).unwrap(), damaged_bytes);
    }

    let installed = kit.write_installed_nak();
    let entries = list_tree(&kit.data_home);
    let keys = read_registration_keys();
    let data_dir = root.path.join("picked-data").into_os_string();
    let refusals = [
        (vec![OsStr::new("--install")], "--install is an option of nak"),
        (vec![OsStr::new("--uninstall")], "--uninstall is an option of nak"),
        (vec![OsStr::new("--register")], "--register is an option of nak"),
        (
            vec![OsStr::new("--data-dir"), &data_dir],
            "--data-dir is an option of nak",
        ),
        (vec![OsStr::new("--app")], "--app is an option of nak"),
        (
            vec![kit.hello.as_os_str()],
            "this program runs the app it holds and does not open",
        ),
    ];
    for (args, text) in refusals {
        let output = kit.run(&hello_exe, &args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?} {stderr}");
        assert!(stderr.contains(text), "{args:?} {stderr}");
        assert_eq!(fs::read(&installed).unwrap(), INSTALLED_BYTES, "{args:?}");
        assert_eq!(list_tree(&kit.data_home), entries, "{args:?}");
        assert!(!Path::new(&data_dir).exists(), "{args:?}");
        assert_eq!(list_tree(&kit.system_entries), Vec::<PathBuf>::new(), "{args:?}");
        assert_eq!(read_registration_keys(), keys, "{args:?}");
    }

    let source_line = "Mozilla Public License 2.0, source at https://github.com/nak-labs/nak";
    let licenses = kit.run(&hello_exe, &["--licenses"]);
    assert_eq!(licenses.status.code(), Some(0));
    let licenses = String::from_utf8_lossy(&licenses.stdout);
    let first = licenses.lines().next().unwrap_or_default();
    assert!(first.starts_with("nak ") && first.ends_with(source_line), "{first}");
    let crates = licenses
        .split_once("\nCrates\n\n")
        .map(|(_, crates)| crates)
        .unwrap_or_default();
    assert!(crates.starts_with(CRATES_HEADING), "the licenses leave out the crates");
    let version = kit.run(&hello_exe, &["--version"]);
    assert_eq!(version.status.code(), Some(0));
    let version = String::from_utf8_lossy(&version.stdout);
    let lines: Vec<&str> = version.lines().collect();
    assert!(
        lines.len() == 2 && lines[0] == "Hello" && lines[1].starts_with("nak "),
        "{version}"
    );
    let help = kit.run(&hello_exe, &["--help"]);
    assert_eq!(help.status.code(), Some(0));
    let help = String::from_utf8_lossy(&help.stdout);
    assert_eq!(help.lines().next(), Some("Hello"), "{help}");
    assert!(help.contains("\n  hello [options]\n"), "{help}");
    let refused = kit.run(&kit.nak, &["--licenses"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("--licenses works only in a bundled app"), "{stderr}");
}

// Catches a bundle whose Shell holds a data folder, which settings, saved keys, the state of the updater and the crash
// folder go into, and a bundle that writes into the folder that NAK_DATA_DIR names, into a nak-data folder beside its
// exe or into the data home of nak, while a plain nak under the same environment holds the named folder, and without
// NAK_DATA_DIR the folder in the data home
#[test]
#[ignore = "builds nak with the e2e-test feature and opens four windows, run by hand"]
fn a_bundle_does_not_write_into_a_data_folder_of_nak() {
    let root = Root::create("bundle-data");
    let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
    let kit = BundleKit::create(
        &root,
        find_nak(&root.path, made.as_deref(), V1),
        build_binary("nak-pack", None, &[]),
    );
    let hello_exe = kit.bundle(&kit.hello, "hello", None);
    let portable = hello_exe.with_file_name("nak-data");
    let named = root.path.join("named-data");
    fs::create_dir_all(&portable).unwrap();
    fs::create_dir_all(&named).unwrap();
    let home_data_dir = kit.data_home.join("nak");
    let home_folders = [
        portable.clone(),
        home_data_dir.clone(),
        kit.find_installed_nak().parent().unwrap().to_path_buf(),
    ];
    let open = |exe: &Path, app: Option<&Path>, named: Option<&Path>, name: &str| {
        let mut command = kit.command(exe);
        command.env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
        if let Some(named) = named {
            command.env("NAK_DATA_DIR", named);
        }
        if let Some(app) = app {
            command.arg(app);
        }
        open_window(&root, name, command)
    };

    for (named, round) in [(Some(named.as_path()), "named"), (None, "unset")] {
        let mut window = open(&hello_exe, None, named, &format!("bundle-{round}"));
        let line = window.wait_for_line_where(|line| line.starts_with("title=Hello|"));
        assert_eq!(find_field(&line, "data_dir"), "", "{round} {line}");
        window.assert_running();
        drop(window);
        for folder in home_folders.iter().chain(named.map(Path::to_path_buf).as_ref()) {
            assert_eq!(list_tree(folder), Vec::<PathBuf>::new(), "{round} {}", folder.display());
        }
        let mut window = open(&kit.nak, Some(&kit.hello), named, &format!("nak-{round}"));
        let line = window.wait_for_line_where(|line| !find_field(line, "data_dir").is_empty());
        let held = Path::new(find_field(&line, "data_dir"));
        assert_eq!(held, named.unwrap_or(&home_data_dir), "{round} {line}");
    }
}

// Catches the pinned button of a bundle whose command passes an address, which the bundle refuses, or names another
// exe, and a window of a bundle with the bars of nak or a title with the name of nak
#[test]
#[ignore = "builds nak with the e2e-test feature and opens a window, run by hand"]
fn the_pinned_button_of_a_bundle_starts_its_exe_without_an_address() {
    let root = Root::create("bundle-taskbar");
    let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
    let kit = BundleKit::create(
        &root,
        find_nak(&root.path, made.as_deref(), V1),
        build_binary("nak-pack", None, &[]),
    );
    let hello_exe = kit.bundle(&kit.hello, "hello", None);
    let mut command = kit.command(&hello_exe);
    command.env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "bundle", command);
    let line = window.wait_for_line_where(|line| {
        line.starts_with("title=Hello|") && (cfg!(not(windows)) || !find_field(line, "relaunch").is_empty())
    });
    assert!(line.contains("|tabs=1|views=1|"), "{line}");
    let [width, height] = parse_client_size(&line);
    assert_eq!(parse_view_rect(&line), [0, 0, width, height], "{line}");
    if cfg!(windows) {
        let relaunch = find_field(&line, "relaunch");
        let exe = relaunch.strip_prefix('"').and_then(|rest| rest.strip_suffix('"'));
        let exe = exe.unwrap_or_else(|| panic!("the command holds more than the quoted exe: {relaunch}"));
        assert_eq!(fs::canonicalize(exe).unwrap(), fs::canonicalize(&hello_exe).unwrap());
    }
    window.assert_running();
}

// Catches a right press on the window of nak that reaches no element or opens its menu away from the pointer, and
// Shift+F10 that misses the focused button or opens its menu away from the bottom left of the button
#[cfg(windows)]
#[test]
#[ignore = "builds nak with the e2e-test feature and a guest and sends the mouse and the keys to its window, run by hand"]
fn a_right_press_opens_the_menu_at_the_pointer_and_shift_f10_the_menu_of_the_focused_button_below_it() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, VK_F10, VK_SHIFT,
    };

    win_input::use_physical_pixels();
    let root = Root::create("right-click");
    let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
    let nak = find_nak(&root.path, made.as_deref(), V1);
    let pack = build_binary("nak-pack", None, &[]);
    let key = root.path.join("publisher.key");
    fs::write(&key, TEST_SEED).unwrap();
    let image = pack_guest(&pack, &key, "guests", "context_menu", &root.path);
    let mut command = Command::new(&nak);
    command
        .arg("--app")
        .arg(&image)
        .env("NAK_DATA_DIR", root.path.join("data"))
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "context_menu", command);
    let [under, button] = [nak_sdk::id("under"), nak_sdk::id("key_button")];
    let menu = nak_sdk::id("menu");
    let line = window.wait_for_line_where(|line| {
        find_box(line, "targets", under).is_some() && find_box(line, "targets", button).is_some()
    });
    let [under, button] = [under, button].map(|id| find_box(&line, "targets", id).unwrap());
    let point = [(under[0] + under[2]) / 2, (under[1] + under[3]) / 2];

    focus_window(window.child.id());
    let [x, y] = find_screen_point(&window, point);
    win_input::press_at(x, y, &[MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP]);
    let is_menu_at =
        |corner: [i32; 2]| move |line: &str| find_box(line, "menus", menu).is_some_and(|found| found[..2] == corner);
    window.wait_for_line_where(is_menu_at(point));
    win_input::send_keys(&[VK_SHIFT, VK_F10]);
    window.wait_for_line_where(is_menu_at([button[0], button[3]]));
}

// Catches a right press on selected text of a page that gives no menu of nak, and a Copy of that menu that leaves the
// clipboard of Windows without the selected text
#[cfg(windows)]
#[test]
#[ignore = "builds nak with the e2e-test feature and a guest and sends the mouse and the keys to its window, run by hand"]
fn copy_in_the_menu_of_nak_puts_the_selected_text_of_the_page_on_the_clipboard_of_windows() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, VK_A, VK_CONTROL,
    };

    win_input::use_physical_pixels();
    let root = Root::create("nak-menu-copy");
    let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
    let nak = find_nak(&root.path, made.as_deref(), V1);
    let pack = build_binary("nak-pack", None, &[]);
    let key = root.path.join("publisher.key");
    fs::write(&key, TEST_SEED).unwrap();
    let image = pack_guest(&pack, &key, "guests", "context_menu", &root.path);
    let mut command = Command::new(&nak);
    command
        .arg("--app")
        .arg(&image)
        .env("NAK_DATA_DIR", root.path.join("data"))
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "context_menu", command);
    let [cell, copy] = [nak_sdk::id("cell"), nak_sdk::id("item_copy")];
    let line = window.wait_for_line_where(|line| find_box(line, "targets", cell).is_some());
    let cell = find_box(&line, "targets", cell).unwrap();
    let _kept = KeptClipboard(run_powershell("Get-Clipboard -Raw", ""));
    run_powershell("Set-Clipboard -Value 'Before the copy'", "");

    focus_window(window.child.id());
    win_input::send_keys(&[VK_CONTROL, VK_A]);
    let [x, y] = find_screen_point(&window, [(cell[0] + cell[2]) / 2, cell[3] + 4]);
    win_input::press_at(x, y, &[MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP]);
    let line = window.wait_for_line_where(|line| find_box(line, "items", copy).is_some());
    let item = find_box(&line, "items", copy).unwrap();
    let [x, y] = find_screen_point(&window, [(item[0] + item[2]) / 2, (item[1] + item[3]) / 2]);
    let lines_before = window.read_log().lines().count();
    win_input::press_at(x, y, &[MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]);
    let started = Instant::now();
    while !(window.read_log().lines().skip(lines_before))
        .any(|line| line.starts_with("menus=") && find_box(line, "items", copy).is_none())
    {
        if let Ok(Some(status)) = window.child.try_wait() {
            panic!("nak ended with {status}\n{}", window.read_log());
        }
        assert!(
            started.elapsed() < WAIT_LIMIT,
            "the menu of nak stayed open\n{}",
            window.read_log()
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(run_powershell("Get-Clipboard", "").contains("Card clicks"));
}

// Catches Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z that the window of nak does not route to the theme editor, a chord in a hex
// field that steps the page before the typed text or keeps the focus once the text has no step left, and a step that
// leaves the row or the draft file with the color of another step
#[cfg(windows)]
#[test]
#[ignore = "builds nak with the e2e-test feature and sends the mouse and the keys to its window, run by hand"]
fn the_undo_and_redo_chords_step_the_typed_text_of_a_hex_field_and_then_the_colors_and_the_draft_file() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VK_CONTROL, VK_SHIFT, VK_Y, VK_Z,
    };

    const TYPED_BG: &str = "#102030";
    const TYPED_CARD: &str = "#203040";
    const UNDO: &[u16] = &[VK_CONTROL, VK_Z];
    const REDO: &[u16] = &[VK_CONTROL, VK_Y];
    const REDO_WITH_SHIFT: &[u16] = &[VK_CONTROL, VK_SHIFT, VK_Z];

    win_input::use_physical_pixels();
    let root = Root::create("theme-chords");
    let made = env::var_os("NAK_E2E_BUILDS").map(PathBuf::from);
    let nak = find_nak(&root.path, made.as_deref(), V1);
    let data = root.path.join("data");
    fs::create_dir_all(&data).unwrap();
    // A data folder with the answer of the first run opens on the page, with no question over it
    fs::write(data.join("settings.cfg"), "first_run_answered=true\n").unwrap();
    let draft_file = data.join("drafts").join("slate.theme");
    let mut command = Command::new(&nak);
    command
        .arg("about:themes")
        .env("NAK_DATA_DIR", &data)
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "theme_chords", command);
    // The rows of `bg` and `card` are the first two of the color list
    let [bg, card] = [0, 1].map(|slot| nak_sdk::item_id("themes_color", slot));
    let line = window.wait_for_state(|line| find_box(line, "fields", card).is_some());
    let [slate_bg, slate_card] = [bg, card].map(|id| find_value(&line, id).expect("the row has its color"));
    assert!(![TYPED_BG, TYPED_CARD].contains(&slate_bg.as_str()) && slate_card != TYPED_CARD);
    focus_window(window.child.id());

    // Each step checks the colors of the two rows, the field in edit and the colors of the draft file, `None` for no file
    let expect = |window: &mut Window, keys: &[u16], colors: [&str; 2], focus: u64, file: Option<[&str; 2]>| {
        if !keys.is_empty() {
            win_input::send_keys(keys);
        }
        let colors = colors.map(str::to_owned);
        window.wait_for_state(|line| {
            [bg, card].map(|id| find_value(line, id).unwrap_or_default()) == colors
                && find_field(line, "focus") == format!("{focus:x}")
        });
        let text = fs::read_to_string(&draft_file).ok();
        let read_color = |key: &str| {
            let lines = text.as_deref().unwrap_or_default().lines();
            { lines }.find_map(|line| line.strip_prefix(key)).map(str::to_owned)
        };
        let colors_of_file = text.as_ref().map(|_| ["bg=", "card="].map(read_color));
        let wanted = file.map(|colors| colors.map(|color| Some(color.to_owned())));
        assert_eq!(colors_of_file, wanted, "after {keys:?}");
    };
    let click_field = |window: &Window, line: &str, id: u64| {
        let [x, y, end_x, end_y] = find_box(line, "fields", id).unwrap();
        let [x, y] = find_screen_point(window, [(x + end_x) / 2, (y + end_y) / 2]);
        win_input::press_at(x, y, &[MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]);
    };
    let [slate_bg, slate_card] = [slate_bg.as_str(), slate_card.as_str()];
    let with_bg = Some([TYPED_BG, slate_card]);
    let with_both = Some([TYPED_BG, TYPED_CARD]);

    // The press that gives a hex field the focus selects its text, so the typed color takes its place
    click_field(&window, &line, bg);
    expect(&mut window, &[], [slate_bg, slate_card], bg, None);
    win_input::send_text(TYPED_BG);
    expect(&mut window, &[], [TYPED_BG, slate_card], bg, with_bg);
    click_field(&window, &line, card);
    expect(&mut window, &[], [TYPED_BG, slate_card], card, with_bg);
    win_input::send_text(TYPED_CARD);
    expect(&mut window, &[], [TYPED_BG, TYPED_CARD], card, with_both);

    // With the field in edit a chord steps its typed text first, and the color and the file follow the text
    expect(&mut window, UNDO, [TYPED_BG, slate_card], card, with_bg);
    expect(&mut window, REDO, [TYPED_BG, TYPED_CARD], card, with_both);
    expect(&mut window, UNDO, [TYPED_BG, slate_card], card, with_bg);
    expect(&mut window, REDO_WITH_SHIFT, [TYPED_BG, TYPED_CARD], card, with_both);
    expect(&mut window, UNDO, [TYPED_BG, slate_card], card, with_bg);

    // The text has no step left, so the next undo steps the page and the field gives up the focus
    expect(&mut window, UNDO, [slate_bg, slate_card], 0, None);
    expect(&mut window, REDO, [TYPED_BG, slate_card], 0, with_bg);
    expect(&mut window, REDO_WITH_SHIFT, [TYPED_BG, TYPED_CARD], 0, with_both);
    expect(&mut window, UNDO, [TYPED_BG, slate_card], 0, with_bg);
    expect(&mut window, UNDO, [slate_bg, slate_card], 0, None);
    expect(&mut window, REDO_WITH_SHIFT, [TYPED_BG, slate_card], 0, with_bg);
    expect(&mut window, REDO, [TYPED_BG, TYPED_CARD], 0, with_both);

    // The window closes at the end of its stdin, as nak closes when its harness goes
    drop(window.child.stdin.take());
    let closed = Instant::now();
    while window.child.try_wait().unwrap().is_none() {
        assert!(
            closed.elapsed() < WAIT_LIMIT,
            "the window stayed open past the end of its stdin"
        );
        thread::sleep(POLL_WAIT);
    }
}

// Catches a game of Mines whose reveal, flag or win does not end in the window, and a name the best times do not show
#[cfg(windows)]
#[test]
#[ignore = "builds nak, nakd, mines-server and the Mines guest and plays a game in a window, run by hand"]
fn a_game_of_mines_won_with_a_flag_puts_its_name_and_time_into_the_best_times() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, VK_RETURN,
    };

    win_input::use_physical_pixels();
    let root = Root::create("mines");
    let builds = WireBuilds::create(&root.path);
    let pack = build_binary("nak-pack", None, &[]);
    let key = root.path.join("publisher.key");
    fs::write(&key, TEST_SEED).unwrap();
    let apps = root.path.join("apps");
    fs::create_dir_all(&apps).unwrap();
    pack_guest(&pack, &key, MINES_GUEST, "mines", &apps);
    let mines = MinesServer::start(&root);
    let upstream = format!("mines=127.0.0.1:{}", mines.server.port);
    let server = start_nakd(
        &root,
        &builds.nakd,
        "mines",
        &key,
        &apps,
        &[],
        &["--upstream", &upstream, "--max-connections-per-ip", "32"],
    );
    let address = format!("nak://127.0.0.1:{}/mines", server.port);
    let mut command = Command::new(&builds.nak);
    command
        .args(["--app", "--", &address])
        .env("NAK_DATA_DIR", root.path.join("data"))
        .env("NAK_E2E_RELEASES_PORT", find_closed_port().to_string());
    let mut window = open_window(&root, "mines", command);
    let cells: Vec<u64> = (0..81).map(|cell| nak_sdk::item_id("cell", cell)).collect();
    let mut line = window.wait_for_line_where(|line| find_box(line, "targets", cells[80]).is_some());
    focus_window(window.child.id());
    click_box(&window, &line, cells[40], [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]);
    let layout = mines.wait_for_layout();
    let flagged = cells[layout[0]];
    line = window.wait_for_line_where(|line| {
        find_box(line, "targets", flagged).is_some() && find_box(line, "targets", cells[40]).is_none()
    });
    click_box(&window, &line, flagged, [MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP]);
    click_box(&window, &line, flagged, [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]);
    let is_safe = |cell: &usize| !layout.contains(cell);
    while let Some(cell) = (0..81)
        .filter(is_safe)
        .map(|cell| cells[cell])
        .find(|&id| find_box(&line, "targets", id).is_some())
    {
        click_box(&window, &line, cell, [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]);
        window.wait_for_line_where(|line| {
            find_box(line, "targets", flagged).is_some() && find_box(line, "targets", cell).is_none()
        });
        line = window
            .read_log()
            .lines()
            .rev()
            .find(|line| line.starts_with("menus="))
            .unwrap()
            .to_owned();
    }
    window.wait_for_line_where(|line| find_box(line, "fields", nak_sdk::id("name")).is_some());
    win_input::send_text(MINES_NAME);
    win_input::send_keys(&[VK_RETURN]);

    let page_text = root.path.join("best.txt");
    wait_until("the best times show the name", WAIT_LIMIT, || {
        let output = Command::new(&builds.nak)
            .arg("--screenshot")
            .arg(root.path.join("best.png"))
            .arg(&address)
            .env("NAK_DATA_DIR", root.path.join("data-best"))
            .env("NAK_E2E_PAGE_TEXT", &page_text)
            .output()
            .unwrap();
        output.status.success()
            && fs::read_to_string(&page_text).is_ok_and(|text| text.contains(&format!("1. {MINES_NAME}")))
    });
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
            .env_remove("NAK_E2E_AUTO_RESTART")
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
        files.into_iter().chain(read_registration_keys()).collect()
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
        let line = window.wait_for_update(part);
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

    fn wait_for_update(&mut self, part: &str) -> String {
        self.wait_for_line_by(|line| line.contains(part), UPDATE_WAIT)
    }

    fn wait_for_line_where(&mut self, is_wanted: impl Fn(&str) -> bool) -> String {
        self.wait_for_line_by(is_wanted, WAIT_LIMIT)
    }

    fn wait_for_load(&mut self, is_wanted: impl Fn(&str) -> bool) -> String {
        self.wait_for_line_by(is_wanted, LOAD_WAIT)
    }

    fn wait_for_line_by(&mut self, is_wanted: impl Fn(&str) -> bool, limit: Duration) -> String {
        let line = self.wait_for_line_within(is_wanted, limit);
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

    // The last line of the menus and the fields is the page as it is now, while an earlier line can show a state the
    // page has left
    #[cfg(windows)]
    fn wait_for_state(&mut self, is_wanted: impl Fn(&str) -> bool) -> String {
        let started = Instant::now();
        loop {
            let log = self.read_log();
            let last = log.lines().rev().find(|line| line.starts_with("menus="));
            if let Some(line) = last.filter(|line| is_wanted(line)) {
                eprintln!("{}: {line}", self.name);
                return line.to_owned();
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!("{} ended with {status}\n{log}", self.name);
            }
            assert!(
                started.elapsed() < WAIT_LIMIT,
                "{} did not reach the state\n{log}",
                self.name
            );
            thread::sleep(POLL_WAIT);
        }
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

struct ServerProcess {
    port: u16,
    child: Child,
}

impl ServerProcess {
    // Ends the server on a timeout too, and panics with its log when it ends before it listens
    fn spawn(mut command: Command, port: u16, error_log: &Path) -> Self {
        let child = command
            .stderr(Stdio::from(fs::File::create(error_log).unwrap()))
            .spawn()
            .unwrap();
        let mut server = Self { port, child };
        let started = Instant::now();
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            if let Ok(Some(status)) = server.child.try_wait() {
                panic!(
                    "{} ended with {status}\n{}",
                    error_log.display(),
                    fs::read_to_string(error_log).unwrap_or_default()
                );
            }
            assert!(
                started.elapsed() < WAIT_LIMIT,
                "no listener on {port}, see {}",
                error_log.display()
            );
            thread::sleep(POLL_WAIT);
        }
        server
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_nakd(
    root: &Root,
    nakd: &Path,
    name: &str,
    key: &Path,
    apps: &Path,
    envs: &[(&str, &str)],
    args: &[&str],
) -> ServerProcess {
    let port = find_free_port();
    let output_log = root.path.join(format!("{name}.nakd.output.log"));
    let mut command = Command::new(nakd);
    command
        .arg("--key")
        .arg(key)
        .args(["--bind", "127.0.0.1", "--port", &port.to_string()])
        .args(args)
        .arg(apps)
        .env_remove("NAK_E2E_WIRE_VERSION")
        .env_remove("NAK_E2E_ALPN")
        .envs(envs.iter().copied())
        .stdout(Stdio::from(fs::File::create(output_log).unwrap()));
    ServerProcess::spawn(command, port, &root.path.join(format!("{name}.nakd.error.log")))
}

#[cfg(windows)]
struct MinesServer {
    server: ServerProcess,
    log: PathBuf,
}

#[cfg(windows)]
impl MinesServer {
    fn start(root: &Root) -> Self {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(MINES_SERVER)
            .join("Cargo.toml");
        let built = Command::new(env!("CARGO"))
            .args(["build", "--offline", "--manifest-path"])
            .arg(&manifest)
            .env_remove("CARGO_TARGET_DIR")
            .status()
            .unwrap();
        assert!(built.success(), "the build of mines-server failed");
        let exe = manifest
            .with_file_name("target")
            .join("debug")
            .join(format!("mines-server{}", env::consts::EXE_SUFFIX));
        let port = find_free_port();
        let log = root.path.join("mines-server.error.log");
        let mut command = Command::new(exe);
        command.arg("--data").arg(root.path.join("mines-data")).args([
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--seed",
            "7",
        ]);
        let server = ServerProcess::spawn(command, port, &log);
        Self { server, log }
    }

    // A server with a seed writes the mines of each game it starts to its error log
    fn wait_for_layout(&self) -> Vec<usize> {
        let read = || -> Option<Vec<usize>> {
            let log = fs::read_to_string(&self.log).ok()?;
            let mines = log.lines().find_map(|line| line.strip_prefix("mines-server: mines "))?;
            mines.split(',').map(|cell| cell.parse().ok()).collect()
        };
        wait_until("a game of mines starts", WAIT_LIMIT, || read().is_some());
        read().unwrap()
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

#[cfg(windows)]
struct ExeResources {
    strings: [String; 4],
    groups: [Option<Vec<u8>>; 2],
    icons: Vec<Vec<u8>>,
}

#[rustfmt::skip]
struct BundleKit {
    root              : PathBuf,
    nak               : PathBuf,
    pack              : PathBuf,
    hello             : PathBuf,
    pictures_bare     : PathBuf,
    pictures_one_file : PathBuf,
    dist              : PathBuf,
    data_home         : PathBuf,
    home              : PathBuf,
    system_entries    : PathBuf,
}

impl BundleKit {
    fn create(root: &Root, nak: PathBuf, pack: PathBuf) -> Self {
        let key = root.path.join("publisher.key");
        fs::write(&key, TEST_SEED).unwrap();
        let apps = root.path.join("apps");
        let dist = root.path.join("dist");
        let data_home = root.path.join("data-home");
        let home = root.path.join("home");
        let system_entries = match SYSTEM_ENTRIES_VARIABLE == DATA_HOME_VARIABLE {
            true => data_home.clone(),
            false => root.path.join("system-entries"),
        };
        for folder in [&apps, &dist, &data_home, &home, &system_entries] {
            fs::create_dir_all(folder).unwrap();
        }
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let picture = workspace.join("guests/showcase/assets").join(PICTURE_ASSET);
        fs::copy(picture, dist.join(PICTURE_ASSET)).unwrap();
        let hello = pack_guest(&pack, &key, "guests", "hello", &apps);
        let pictures_bare = apps.join("pictures.nak");
        let pictures_one_file = apps.join("site.nak");
        pack_picture_guest(&pack, &key, &dist, &pictures_bare, false);
        pack_picture_guest(&pack, &key, &dist, &pictures_one_file, true);
        Self {
            root: root.path.clone(),
            nak,
            pack,
            hello,
            pictures_bare,
            pictures_one_file,
            dist,
            data_home,
            home,
            system_entries,
        }
    }

    fn bundle(&self, app: &Path, name: &str, assets: Option<&Path>) -> PathBuf {
        self.bundle_as(app, name, name, assets)
    }

    // Each bundle goes into a separate folder, which a nak-data folder beside it then belongs to
    fn bundle_as(&self, app: &Path, folder_name: &str, file_name: &str, assets: Option<&Path>) -> PathBuf {
        let folder = self.root.join(format!("bundle-{folder_name}"));
        fs::create_dir_all(&folder).unwrap();
        let out = folder.join(format!("{file_name}{BUNDLE_SUFFIX}"));
        let output = Command::new(&self.pack)
            .arg("bundle")
            .arg(app)
            .arg("--out")
            .arg(&out)
            .arg("--runtime")
            .arg(&self.nak)
            .args(
                assets
                    .map(|assets| [OsStr::new("--assets"), assets.as_os_str()])
                    .into_iter()
                    .flatten(),
            )
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        out
    }

    fn command(&self, exe: &Path) -> Command {
        let mut command = Command::new(exe);
        command
            .env(DATA_HOME_VARIABLE, &self.data_home)
            .env("HOME", &self.home)
            .env_remove("NAK_DATA_DIR")
            .env_remove("NAK_E2E_STATUS_LOG")
            .env_remove("NAK_E2E_AUTO_INSTALL")
            .env_remove("NAK_E2E_AUTO_REPLACE");
        if SYSTEM_ENTRIES_VARIABLE != DATA_HOME_VARIABLE {
            command.env(SYSTEM_ENTRIES_VARIABLE, &self.system_entries);
        }
        command
    }

    fn run<S: AsRef<OsStr>>(&self, exe: &Path, args: &[S]) -> Output {
        self.command(exe).args(args).output().unwrap()
    }

    fn write_screenshot(&self, exe: &Path, app: Option<&Path>, name: &str) -> Vec<u8> {
        let png = self.root.join(format!("{name}.png"));
        let mut command = self.command(exe);
        command
            .arg("--screenshot")
            .arg(&png)
            .env("NAK_DATA_DIR", self.root.join(format!("data-{name}")));
        if let Some(app) = app {
            command.arg("--").arg(app);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{name} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read(png).unwrap()
    }

    fn find_installed_nak(&self) -> PathBuf {
        #[cfg(windows)]
        let path = INSTALLED_EXE_IN_DATA_HOME
            .iter()
            .fold(self.data_home.clone(), |path, part| path.join(part));
        #[cfg(not(windows))]
        let path = INSTALLED_EXE_IN_HOME
            .iter()
            .fold(self.home.clone(), |path, part| path.join(part));
        path
    }

    fn write_installed_nak(&self) -> PathBuf {
        let path = self.find_installed_nak();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, INSTALLED_BYTES).unwrap();
        path
    }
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
        wait_until(&format!("a request of {path}"), UPDATE_WAIT, || {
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
        .stdin(Stdio::piped())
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
    build_with_profile(package, feature, envs, false)
}

fn build_release(package: &str) -> PathBuf {
    build_with_profile(package, None, &[], true)
}

fn build_with_profile(package: &str, feature: Option<&str>, envs: &[(&str, &str)], is_release: bool) -> PathBuf {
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
        .args(is_release.then_some("--release"))
        .args(feature.map(|feature| ["--features", feature]).into_iter().flatten())
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .envs(envs.iter().copied());
    assert!(command.status().unwrap().success(), "the build of {package} failed");
    let profile = if is_release { "release" } else { "debug" };
    target.join(profile).join(name)
}

#[cfg(windows)]
fn find_box(line: &str, name: &str, id: u64) -> Option<[i32; 4]> {
    find_field(line, name).split(';').find_map(|entry| {
        let (hex, sides) = entry.split_once('@')?;
        (u64::from_str_radix(hex, 16).ok()? == id).then(|| {
            let sides: Vec<i32> = sides.split(',').map(|side| side.parse().unwrap()).collect();
            sides.try_into().unwrap()
        })
    })
}

// The text of the text input `id` in a line of the menus and the fields
#[cfg(windows)]
fn find_value(line: &str, id: u64) -> Option<String> {
    find_field(line, "values").split(';').find_map(|entry| {
        let (hex, text) = entry.split_once('@')?;
        (u64::from_str_radix(hex, 16).ok()? == id).then(|| text.to_owned())
    })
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

fn pack_guest(pack: &Path, key: &Path, workspace: &str, name: &str, out: &Path) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let image = out.join(format!("{name}.nak"));
    let status = Command::new(pack)
        .arg("build")
        .arg("--manifest-path")
        .arg(root.join(workspace).join("Cargo.toml"))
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

fn pack_picture_guest(pack: &Path, key: &Path, dist: &Path, out: &Path, is_one_file: bool) {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let status = Command::new(pack)
        .arg("build")
        .arg("--manifest-path")
        .arg(workspace.join("guests").join("Cargo.toml"))
        .args(["-p", "pictures", "--bin", "pictures_by_path", "--key"])
        .arg(key)
        .arg("--out")
        .arg(out)
        .arg("--assets")
        .arg(dist)
        .args(is_one_file.then_some("--one-file"))
        .args(["--", "--offline"])
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .unwrap();
    assert!(status.success(), "nak-pack build of pictures_by_path failed");
}

fn count_slot_magic(bytes: &[u8]) -> usize {
    let magic = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
    bytes.windows(magic.len()).filter(|window| *window == magic).count()
}

fn read_payload_offset(bundle: &[u8]) -> usize {
    let magic = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
    let at = (bundle.windows(magic.len()))
        .position(|window| window == magic)
        .expect("the bundle holds its slot");
    let slot = BundleSlot::parse(bundle[at..at + BUNDLE_SLOT_BYTES].try_into().unwrap());
    slot.payload_offset as usize
}

fn list_tree(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut waiting = vec![folder.to_path_buf()];
    while let Some(next) = waiting.pop() {
        for entry in fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                waiting.push(path.clone());
            }
            found.push(path);
        }
    }
    found.sort();
    found
}

#[cfg(windows)]
fn read_exe_resources(exe: &Path) -> ExeResources {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::slice;

    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows_sys::Win32::System::LibraryLoader::{
        FindResourceW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW, LoadResource,
        LockResource, SizeofResource,
    };

    let wide: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    // @SAFETY The path is a NUL terminated UTF-16 string that outlives the call
    let info_len = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), ptr::null_mut()) };
    let mut info = vec![0u16; (info_len as usize).div_ceil(2)];
    // @SAFETY The buffer of UTF-16 units holds at least the `info_len` bytes the call writes
    let has_info = unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, info_len, info.as_mut_ptr().cast()) } != 0;
    assert!(has_info, "{} lacks version info", exe.display());
    let strings = VERSION_KEYS.map(|key| {
        let query: Vec<u16> = format!("\\StringFileInfo\\040904B0\\{key}")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut value = ptr::null_mut();
        let mut len = 0u32;
        // @SAFETY The block is the buffer GetFileVersionInfoW filled, and the query is NUL terminated
        let has_value = unsafe { VerQueryValueW(info.as_ptr().cast(), query.as_ptr(), &mut value, &mut len) } != 0;
        if !has_value || len == 0 {
            return String::new();
        }
        // @SAFETY VerQueryValueW points `value` at `len` UTF-16 units inside the block, which `info` keeps aligned
        let units = unsafe { slice::from_raw_parts(value as *const u16, len as usize) };
        String::from_utf16_lossy(units).trim_end_matches('\0').to_owned()
    });
    let flags = LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE;
    // @SAFETY The path is NUL terminated, and a data file module does not run code from the file
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), flags) };
    assert!(!module.is_null(), "{} does not load as a data file", exe.display());
    let read_resource = |kind: u16, id: u16| -> Option<Vec<u8>> {
        // @SAFETY An id below 0x10000 passes as the pointer value of the name and of the type, as MAKEINTRESOURCE does
        let found = unsafe { FindResourceW(module, usize::from(id) as *const u16, usize::from(kind) as *const u16) };
        if found.is_null() {
            return None;
        }
        // @SAFETY The resource comes from FindResourceW on the module, which stays loaded until FreeLibrary below
        let (loaded, len) = unsafe { (LoadResource(module, found), SizeofResource(module, found) as usize) };
        assert!(
            !loaded.is_null() && len > 0,
            "resource {kind}/{id} of {} does not load",
            exe.display()
        );
        // @SAFETY The handle came from LoadResource on the module above
        let data = unsafe { LockResource(loaded) } as *const u8;
        assert!(
            !data.is_null(),
            "resource {kind}/{id} of {} does not lock",
            exe.display()
        );
        // @SAFETY LockResource points `data` at the `len` bytes SizeofResource gives, inside the loaded module
        Some(unsafe { slice::from_raw_parts(data, len) }.to_vec())
    };
    let groups = [1, 2].map(|id| read_resource(RT_GROUP_ICON, id));
    let icons = (groups[0].as_deref())
        .map(|group| {
            let count = usize::from(u16::from_le_bytes([group[4], group[5]]));
            let entries = group
                .get(6..6 + count * 14)
                .expect("an icon group holds the entries of its count");
            (entries.as_chunks::<14>().0.iter())
                .map(|entry| u16::from_le_bytes([entry[12], entry[13]]))
                .map(|id| {
                    read_resource(RT_ICON, id)
                        .unwrap_or_else(|| panic!("icon {id} of group 1 of {} does not load", exe.display()))
                })
                .collect()
        })
        .unwrap_or_default();
    // @SAFETY The module came from LoadLibraryExW above and is freed once
    unsafe { FreeLibrary(module) };
    ExeResources { strings, groups, icons }
}

#[cfg(windows)]
fn find_signtool() -> PathBuf {
    let on_path = (env::var_os("PATH").iter())
        .flat_map(env::split_paths)
        .map(|folder| folder.join("signtool.exe"))
        .find(|path| path.is_file());
    if let Some(path) = on_path {
        return path;
    }
    let program_files = env::var_os("ProgramFiles(x86)").unwrap_or_default();
    let sdk_bin = Path::new(&program_files).join("Windows Kits").join("10").join("bin");
    let versions = fs::read_dir(&sdk_bin).into_iter().flatten().flatten();
    let newest = versions
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version: Option<Vec<u32>> = name.split('.').map(|part| part.parse().ok()).collect();
            let signtool = entry.path().join("x64").join("signtool.exe");
            version
                .filter(|_| signtool.is_file())
                .map(|version| (version, signtool))
        })
        .max_by(|left, right| left.0.cmp(&right.0));
    let Some((_, signtool)) = newest else {
        panic!(
            "signtool.exe is not on PATH or under {}, so install the Windows SDK",
            sdk_bin.display()
        );
    };
    signtool
}

// The key of a code-signing certificate stays in the memory of one PowerShell process, which signs the digest that
// `signtool` writes into `work`, without touching a certificate store or a key folder of the user
#[cfg(windows)]
fn sign_with_test_certificate(signtool: &Path, exe: &Path, work: &Path) {
    fs::create_dir_all(work).unwrap();
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", SIGNING_SCRIPT])
        .env("NAK_TEST_SIGNTOOL", signtool)
        .env("NAK_TEST_SIGN_FOLDER", work)
        .env("NAK_TEST_SIGN_EXE", exe)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "signing {} failed\n{}\n{}",
        exe.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
fn verify_trust(exe: &Path) -> i32 {
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Security::WinTrust::{
        WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
        WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE,
        WTD_STATEACTION_IGNORE, WTD_UI_NONE, WinVerifyTrust,
    };

    let wide: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_IGNORE,
        dwProvFlags: WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // @SAFETY `data` points at `file`, which points at the NUL terminated path, and all three outlive the call. The
    // state action does not keep a handle that a second call would have to close
    unsafe { WinVerifyTrust(ptr::null_mut(), &mut action, (&raw mut data).cast()) }
}

fn write_program(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(PROGRAM_MODE)).unwrap();
}

fn read_registration_keys() -> Vec<Vec<u8>> {
    #[cfg(windows)]
    let keys = REGISTRATION_KEYS.map(|key| {
        let output = Command::new("reg").args(["query", key, "/ve"]).output().unwrap();
        [format!("{:?}", output.status.code()).into_bytes(), output.stdout].concat()
    });
    #[cfg(not(windows))]
    let keys: [Vec<u8>; 0] = [];
    keys.to_vec()
}

fn wait_until(what: &str, limit: Duration, mut is_reached: impl FnMut() -> bool) {
    let started = Instant::now();
    while !is_reached() {
        assert!(started.elapsed() < limit, "{what} did not happen");
        thread::sleep(POLL_WAIT);
    }
}

#[cfg(windows)]
fn focus_second_window(_place: &Place, _root: &Root, first: &Window, second: &mut Window) {
    focus_window(first.child.id());
    focus_window(second.child.id());
    second.wait_for_update("card=installed 0.98.2|dot=0");
}

#[cfg(windows)]
fn click_box(window: &Window, line: &str, id: u64, buttons: [u32; 2]) {
    let [x, y, end_x, end_y] = find_box(line, "targets", id).expect("the window shows the tile");
    let [x, y] = find_screen_point(window, [(x + end_x) / 2, (y + end_y) / 2]);
    win_input::press_at(x, y, &buttons);
}

#[cfg(windows)]
struct KeptClipboard(String);

#[cfg(windows)]
impl Drop for KeptClipboard {
    fn drop(&mut self) {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Set-Clipboard -Value $env:NAK_E2E_CLIPBOARD",
        ]);
        _ = command
            .env("NAK_E2E_CLIPBOARD", self.0.trim_end_matches(['\r', '\n']))
            .status();
    }
}

#[cfg(windows)]
fn run_powershell(script: &str, value: &str) -> String {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("NAK_E2E_CLIPBOARD", value)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{script} failed\n{stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(windows)]
fn find_screen_point(window: &Window, [x, y]: [i32; 2]) -> [i32; 2] {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;

    let handle = win_input::find_window(window.child.id()).expect("a window of nak");
    let mut point = POINT { x, y };
    // @SAFETY The window handle comes from EnumWindows and the call writes one POINT into a local
    unsafe { ClientToScreen(handle, &mut point) };
    [point.x, point.y]
}

// Windows lets the foreground process hand the foreground to another window, so the harness joins the input of the
// foreground thread for the call
#[cfg(windows)]
fn focus_window(pid: u32) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };

    let window = win_input::find_window(pid).unwrap_or_else(|| panic!("no window of process {pid}"));
    // @SAFETY Plain calls on a window handle that EnumWindows returned and on thread ids of this session
    let is_focused = unsafe {
        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        let this_thread = GetCurrentThreadId();
        let is_attached = AttachThreadInput(this_thread, foreground, 1) != 0;
        BringWindowToTop(window);
        let is_set = SetForegroundWindow(window) != 0;
        if is_attached {
            AttachThreadInput(this_thread, foreground, 0);
        }
        is_set && GetForegroundWindow() == window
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
