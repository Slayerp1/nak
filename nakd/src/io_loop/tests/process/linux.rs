use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;

use super::*;
use crate::test_support::{SYMBOL_TABLE, build_image_with_symbols, build_one_file};

const SIGTERM: i32 = 15;

// Catches `SIGHUP` failing to reload, retaining stale app files, hiding a refused reload, or `SIGUSR1` omitting status
#[test]
fn sighup_reloads_headless_server_and_sigusr1_prints_status() {
    let site = Site::create();
    let build_photos = |photo: &[u8]| build_one_file(&PUBLISHER_KEY, "photos", &[("/a.bin", photo)]);
    let photos = site.dir.write("photos.nak", &build_photos(b"old"));
    let mut nakd = NakdProcess::spawn(build_command(), &site);
    let mut client = RealClient::connect(nakd.read_port());

    let new_hello = build_image_with_symbols(&PUBLISHER_KEY, Some("hello"), SYMBOL_TABLE);
    site.dir.write("hello.nak", &new_hello);
    fs::rename(site.dir.write(".photos.partial", &build_photos(b"new")), photos).unwrap();
    assert!(nakd.send_signal("-HUP"));
    nakd.read_line("Reloaded 2 apps, 2 changed");
    assert!(!nakd.holds_deleted_file(), "the one file of the start stays open");
    assert_eq!(client.ask(build_open(b"/hello", 0)), build_flight1("hello", &new_hello));
    assert!(nakd.send_signal("-USR1"));
    let status = nakd.read_line("] up ");
    assert!(
        status.contains(", 2 apps, 0 QUIC and 1 TCP connections of "),
        "{status}"
    );
    assert!(status.contains(", 1 request, "), "{status}");

    site.dir.write("hello.nak", &site.hello[..site.hello.len() / 2]);
    assert!(nakd.send_signal("-HUP"));
    nakd.read_line("warning: Reload refused, keeping served apps: hello.nak is currently served");
    assert_eq!(client.ask(build_open(b"/hello", 0)), build_flight1("hello", &new_hello));
}

// Catches Enter failing to reload, `s` triggering a reload, or unknown commands failing to print the prompt
#[test]
fn terminal_enter_reloads_apps_and_s_prints_status() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn_in_terminal("exec", "", &site);
    let _client = RealClient::connect(nakd.read_port());
    nakd.read_line("Press Enter to reload the apps");
    site.dir.write("added.nak", &build_image(&PUBLISHER_KEY, Some("added")));
    nakd.child.stdin.as_mut().unwrap().write_all(b"s\nhelp\n\n").unwrap();
    let status = nakd.read_line("] up ");
    assert!(status.contains(", 1 app, 0 QUIC and 1 TCP connections of "), "{status}");
    nakd.read_line("Press Enter to reload the apps");
    nakd.read_line("Reloaded 2 apps, 1 added");
}

// Catches `SIGTERM` dropping the final summary, killing the caller before `run` returns, or hanging on a stuck handler, and
// a second `SIGTERM` that the caller cannot be ended with
#[test]
fn sigterm_flushes_pending_summary_returns_from_run_and_bounds_stuck_handlers() {
    for is_stuck in [false, true] {
        let site = Site::create();
        let mut nakd = NakdProcess::spawn(build_command(), &site);
        let port = nakd.read_port();
        let mut client = RealClient::connect(port);
        if is_stuck {
            client.open(build_request(WIRE_OP_QUERY, b"hello", b"/stuck", b"", 0));
            nakd.read_line("handler runs");
        }
        send_bad_connection(port);
        nakd.read_line("rejected 1 connection (tls_or_alpn=1), top: 127.0.0.1 (1)");
        send_bad_connection(port);
        assert!(nakd.send_signal("-TERM"));
        let refusal = nakd.read_line("rejected 1 connection");
        assert!(refusal.ends_with(" (tls_or_alpn=1), top: 127.0.0.1 (1)\n"), "{refusal}");
        if !is_stuck {
            nakd.read_line("run returned success=true");
            assert!(nakd.send_signal("-TERM"));
        }
        let status = nakd.child.wait().unwrap();
        let expected = if is_stuck {
            (Some(0), None)
        } else {
            (None, Some(SIGTERM))
        };
        assert_eq!((status.code(), status.signal()), expected);
    }
}

// Catches a server in the background of its terminal that the read of that terminal stops
#[test]
fn a_nakd_in_the_background_of_its_terminal_goes_on_serving() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn_in_terminal("set -m;", "& wait", &site);
    let port = nakd.read_port();
    nakd.read_line("Press Enter to reload the apps");
    let bound = Instant::now() + WAIT_BOUND;
    while nakd.has_control_thread() {
        let status = fs::read_to_string(format!("/proc/{}/status", nakd.pid)).unwrap();
        assert!(!status.contains("State:\tT"), "the terminal stopped the server");
        assert!(Instant::now() < bound, "the read of the terminal does not end");
        thread::yield_now();
    }
    let mut client = RealClient::connect(port);
    assert_eq!(
        client.ask(build_open(b"/hello", 0)),
        build_flight1("hello", &site.hello)
    );
}

// Catches journal lines missing a systemd priority prefix or carrying a duplicate UTC timestamp
#[test]
fn journal_stdout_prefixes_lines_with_systemd_priority() {
    let site = Site::create();
    let (reader, writer) = pipe().unwrap();
    let journal = File::from(OwnedFd::from(writer.try_clone().unwrap()))
        .metadata()
        .unwrap();
    let mut command = build_command();
    command.env("JOURNAL_STREAM", format!("{}:{}", journal.dev(), journal.ino()));
    site.dir.write("broken.nak", b"half a file");
    let mut nakd = NakdProcess::spawn_on((reader, writer), command, &site);
    for text in ["<4>[nakd] Skipped broken.nak (", "<6>[nakd] Serving 1 app on port "] {
        assert_eq!(nakd.read_split_line(text).0, "", "{text}");
    }
}

impl NakdProcess {
    pub(super) fn send_signal(&self, signal: &str) -> bool {
        let line = format!("kill {signal} {}", self.pid);
        (Command::new("sh").args(["-c", &line]).status()).is_ok_and(|status| status.success())
    }

    fn spawn_in_terminal(before: &str, after: &str, site: &Site) -> Self {
        let line = format!(
            "{before} '{}' {PROCESS_ARGS} {after}",
            env::current_exe().unwrap().display()
        );
        let mut command = Command::new("script");
        command.args(["-qec", &line, "/dev/null"]).stdin(Stdio::piped());
        Self::spawn(command, site)
    }

    fn holds_deleted_file(&self) -> bool {
        let files = fs::read_dir(format!("/proc/{}/fd", self.pid)).unwrap();
        files
            .filter_map(|file| fs::read_link(file.ok()?.path()).ok())
            .any(|target| target.to_string_lossy().ends_with(".nak (deleted)"))
    }

    fn has_control_thread(&self) -> bool {
        let threads = fs::read_dir(format!("/proc/{}/task", self.pid)).unwrap();
        threads
            .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("comm")).ok())
            .any(|name| name.trim_end() == "nakd-control")
    }
}
