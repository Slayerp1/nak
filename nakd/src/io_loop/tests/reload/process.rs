use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{self, Child, ChildStdout, Command, Stdio};

use super::*;
use crate::test_support::{SYMBOL_TABLE, build_image_with_symbols};

const SITE_VARIABLE: &str = "NAKD_TEST_SITE";
const KEY_VARIABLE: &str = "NAKD_TEST_KEY";
const PROCESS_ARGS: &str = "--exact io_loop::tests::reload::process::nakd_process --ignored --nocapture";

// Catches a `SIGHUP` that ends the server or does not reload it, a server that keeps the apps of its start after a reload,
// and a refused reload that the operator does not read
#[test]
fn a_hangup_signal_reloads_a_nakd_that_runs_without_a_terminal() {
    let site = Site::create();
    let build_photos = |photo: &[u8]| build_one_file(&PUBLISHER_KEY, "photos", &[("/a.bin", photo)]);
    let photos = site.dir.write("photos.nak", &build_photos(b"old"));
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(PROCESS_ARGS.split(' ')).stdin(Stdio::null());
    let mut nakd = NakdProcess::spawn(command, &site);
    let mut client = RealClient::connect(nakd.read_port());

    let new_hello = build_image_with_symbols(&PUBLISHER_KEY, Some("hello"), SYMBOL_TABLE);
    site.dir.write("hello.nak", &new_hello);
    fs::rename(site.dir.write(".photos.partial", &build_photos(b"new")), photos).unwrap();
    assert!(nakd.send_signal("-HUP"));
    nakd.read_line("Reloaded 2 apps, 2 changed");
    assert!(!nakd.holds_deleted_file(), "the one file of the start stays open");
    assert_eq!(client.ask(build_open(b"/hello", 0)), build_flight1("hello", &new_hello));

    site.dir.write("hello.nak", &site.hello[..site.hello.len() / 2]);
    assert!(nakd.send_signal("-HUP"));
    nakd.read_line("Reload refused, keeping served apps: hello.nak is currently served");
    assert_eq!(client.ask(build_open(b"/hello", 0)), build_flight1("hello", &new_hello));
}

// Catches an Enter in the terminal that does not reload
#[test]
fn enter_reloads_a_nakd_in_a_terminal() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn_in_terminal("exec", "", &site);
    nakd.read_line("Press Enter to reload the apps");
    site.dir.write("added.nak", &build_image(&PUBLISHER_KEY, Some("added")));
    nakd.child.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    nakd.read_line("Reloaded 2 apps, 1 added");
}

// Catches a server in the background of its terminal that the read of that terminal stops
#[test]
fn a_nakd_in_the_background_of_its_terminal_goes_on_serving() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn_in_terminal("set -m;", "& wait", &site);
    let port = nakd.read_port();
    nakd.read_line("Press Enter to reload the apps");
    let bound = Instant::now() + WAIT_BOUND;
    while nakd.has_reload_thread() {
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

#[test]
#[ignore = "runs as the child process of the reload tests"]
fn nakd_process() {
    println!("process {}", process::id());
    // Ends the output that a test waits on when the line it looks for does not come, and a process whose test was killed
    thread::spawn(|| {
        thread::sleep(WAIT_BOUND);
        process::exit(1);
    });
    let [site, key] = [SITE_VARIABLE, KEY_VARIABLE].map(|name| env::var_os(name).unwrap());
    let args = ["nakd".into(), site, "--port".into(), "0".into(), "--key".into(), key];
    let _ = crate::run(args, Router::new());
}

struct Site {
    dir: TempDir,
    keys: TempDir,
    hello: Vec<u8>,
}

impl Site {
    fn create() -> Self {
        let dir = TempDir::create("reload-process");
        let hello = build_image(&PUBLISHER_KEY, Some("hello"));
        dir.write("hello.nak", &hello);
        let keys = TempDir::create("reload-process-keys");
        Self { dir, keys, hello }
    }
}

struct NakdProcess {
    child: Child,
    stdout: BufReader<ChildStdout>,
    pid: String,
}

impl NakdProcess {
    fn spawn(mut command: Command, site: &Site) -> Self {
        let mut child = command
            .env(SITE_VARIABLE, site.dir.path())
            .env(KEY_VARIABLE, site.keys.write("publisher.key", &PUBLISHER_KEY))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut nakd = Self {
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            pid: String::new(),
        };
        nakd.pid = nakd.read_word("process ");
        nakd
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

    fn read_line(&mut self, text: &str) -> String {
        loop {
            let mut line = String::new();
            let len = self.stdout.read_line(&mut line).unwrap();
            assert!(len > 0, "the output ends before '{text}'");
            if let Some((_, rest)) = line.split_once(text) {
                return rest.to_owned();
            }
        }
    }

    fn read_word(&mut self, before: &str) -> String {
        self.read_line(before).split_whitespace().next().unwrap().to_owned()
    }

    fn read_port(&mut self) -> u16 {
        self.read_word("on port ").parse().unwrap()
    }

    fn send_signal(&self, signal: &str) -> bool {
        let line = format!("kill {signal} {}", self.pid);
        (Command::new("sh").args(["-c", &line]).status()).is_ok_and(|status| status.success())
    }

    fn holds_deleted_file(&self) -> bool {
        let files = fs::read_dir(format!("/proc/{}/fd", self.pid)).unwrap();
        files
            .filter_map(|file| fs::read_link(file.ok()?.path()).ok())
            .any(|target| target.to_string_lossy().ends_with(".nak (deleted)"))
    }

    fn has_reload_thread(&self) -> bool {
        let threads = fs::read_dir(format!("/proc/{}/task", self.pid)).unwrap();
        threads
            .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("comm")).ok())
            .any(|name| name.trim_end() == "nakd-reload")
    }
}

impl Drop for NakdProcess {
    fn drop(&mut self) {
        if !self.pid.is_empty() {
            self.send_signal("-KILL");
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
