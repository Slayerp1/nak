//! The end-to-end test of the updater. Two debug builds of nak with the `update-e2e-test` feature, an install of the
//! first with `--install`, two windows of it, and a server on the loopback address with releases that `nak-pack` signs.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the harness fails the test with its message"
)]

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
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
const LOCK_NAME: &str = "nak.exe.lock";
#[cfg(not(windows))]
const LOCK_NAME: &str = ".nak.lock";

// Catches an update that does not reach a real install, a swap that fails while two windows run the exe, a second
// window that keeps offering the install after the swap, a new start that runs the old version, a failure that
// replaces the exe, a failed download that leaves Install on where a retry downloads the same bytes, a failure a retry
// can pass that turns Install off, and a manifest of an unknown key that offers an install
#[test]
#[ignore = "builds nak twice and opens windows, run by hand"]
fn nak_updates_itself_from_v1_to_v2_and_each_failure_leaves_the_controls_a_retry_can_use() {
    let root = Root::create();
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
    let mut first = place.open_window(&root, "first", true);
    first.wait_for_line("card=available 0.98.2|dot=1|install=running");
    server.wait_for_request(BINARY_ASSET_PATH);
    let mut second = place.open_window(&root, "second", false);
    second.wait_for_line("card=available 0.98.2|dot=1|install=idle");
    server.release_binary();
    first.wait_for_line("card=installed 0.98.2|dot=0|install=idle");
    assert_eq!(fs::read(&place.exe).unwrap(), v2_bytes);
    first.assert_running();
    second.assert_running();
    focus_second_window(&place, &root, &first, &mut second);
    drop(first);
    drop(second);
    let version = place.run(&["--version"]);
    assert!(version.contains(V2), "{version}");
    let mut third = place.open_window(&root, "third", false);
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

#[cfg(windows)]
const TARGET_SUFFIX: &str = "pc-windows-msvc";
#[cfg(not(windows))]
const TARGET_SUFFIX: &str = "unknown-linux-gnu";

struct Root {
    path: PathBuf,
}

impl Root {
    fn create() -> Self {
        let path = env::temp_dir().join(format!("nak-update-e2e-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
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
    fn create(root: &Path) -> Self {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let target = env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| workspace.join("target"), PathBuf::from)
            .join("update-e2e");
        let triple = format!("{}-{}", env::consts::ARCH, TARGET_SUFFIX);
        let build = |version: &str| {
            let status = Command::new(env!("CARGO"))
                .current_dir(&workspace)
                .args([
                    "build",
                    "--offline",
                    "-p",
                    "nak-host",
                    "--bin",
                    "nak",
                    "--features",
                    "update-e2e-test",
                ])
                .env("CARGO_TARGET_DIR", &target)
                .env("CARGO_PROFILE_DEV_DEBUG", "0")
                .env("NAK_E2E_VERSION", version)
                .env("NAK_UPDATE_TARGET", &triple)
                .status()
                .unwrap();
            assert!(status.success(), "the build of {version} failed");
            let dir = root.join(format!("build-{version}"));
            fs::create_dir_all(&dir).unwrap();
            let exe = dir.join(EXE_NAME);
            fs::copy(target.join("debug").join(EXE_NAME), &exe).unwrap();
            exe
        };
        let v1 = build(V1);
        let v2 = build(V2);
        let status = Command::new(env!("CARGO"))
            .current_dir(&workspace)
            .args(["build", "--offline", "-p", "nak-pack", "--bin", "nak-pack"])
            .env("CARGO_TARGET_DIR", &target)
            .status()
            .unwrap();
        assert!(status.success(), "the build of nak-pack failed");
        Self {
            v1,
            v2,
            pack: target.join("debug").join(PACK_NAME),
        }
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

struct Place {
    install: PathBuf,
    data: PathBuf,
    exe: PathBuf,
    port: u16,
}

impl Place {
    fn install(root: &Root, builds: &Builds, name: &str, port: u16) -> Self {
        let place = Self {
            install: root.path.join(format!("install-{name}")),
            data: root.path.join(format!("data-{name}")),
            exe: root.path.join(format!("install-{name}")).join(EXE_NAME),
            port,
        };
        let output = place.command(&builds.v1).arg("--install").output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(fs::read(&place.exe).unwrap(), fs::read(&builds.v1).unwrap());
        place
    }

    fn command(&self, exe: &Path) -> Command {
        let mut command = Command::new(exe);
        command
            .env("NAK_E2E_INSTALL_DIR", &self.install)
            .env("NAK_DATA_DIR", &self.data)
            .env("NAK_E2E_RELEASES_PORT", self.port.to_string())
            .env_remove("NAK_E2E_AUTO_INSTALL")
            .env_remove("NAK_E2E_STATUS_LOG");
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.command(&self.exe).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn open_window(&self, root: &Root, name: &str, installs: bool) -> Window {
        let log = root.path.join(format!("{name}.status.log"));
        let output = root.path.join(format!("{name}.output.log"));
        let mut command = self.command(&self.exe);
        command
            .arg("about:updates")
            .env("NAK_E2E_STATUS_LOG", &log)
            .stdout(Stdio::from(fs::File::create(&output).unwrap()))
            .stderr(Stdio::from(
                fs::File::create(root.path.join(format!("{name}.error.log"))).unwrap(),
            ));
        if installs {
            command.env("NAK_E2E_AUTO_INSTALL", "1");
        }
        Window {
            name: name.to_owned(),
            child: command.spawn().unwrap(),
            log,
        }
    }

    fn open_failed_window(&self, root: &Root, builds: &Builds, name: &str, part: &str, controls: &str) -> String {
        let mut window = self.open_window(root, name, true);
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
        let line = self.wait_for_line_within(part, WAIT_LIMIT);
        line.unwrap_or_else(|| panic!("{} did not reach {part:?}\n{}", self.name, self.read_log()))
    }

    fn wait_for_line_within(&mut self, part: &str, limit: Duration) -> Option<String> {
        let started = Instant::now();
        while started.elapsed() < limit {
            if let Some(line) = self.read_log().lines().find(|line| line.contains(part)) {
                eprintln!("{}: {line}", self.name);
                return Some(line.to_owned());
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!("{} ended with {status} before {part:?}\n{}", self.name, self.read_log());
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
        let mut cover = place.open_window(root, &format!("cover-{attempt}"), false);
        cover.wait_for_line("card=");
        drop(cover);
        if second
            .wait_for_line_within("card=installed 0.98.2|dot=0", FOCUS_WAIT)
            .is_some()
        {
            return;
        }
    }
    panic!("the second window did not take the focus\n{}", second.read_log());
}
