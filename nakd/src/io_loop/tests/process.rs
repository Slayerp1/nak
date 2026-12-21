use std::env;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, pipe};
use std::net::Shutdown;
use std::process::{self, Child, Command, ExitCode, Stdio};

use super::reload::build_flight1;
use super::*;
use crate::router::{AppError, Reply};

#[cfg(target_os = "linux")]
mod linux;

const SITE_VARIABLE: &str = "NAKD_TEST_SITE";
const KEY_VARIABLE: &str = "NAKD_TEST_KEY";
const LOG_REQUESTS_VARIABLE: &str = "NAKD_TEST_LOG_REQUESTS";
const PROCESS_ARGS: &str = "--exact io_loop::tests::process::nakd_process --ignored --nocapture";

// Catches a log write to a closed stdout pipe terminating the server
#[test]
fn server_with_closed_stdout_keeps_serving_after_unwritable_log_line() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn(build_command(), &site);
    let port = nakd.read_port();
    nakd.stdout = None;

    send_bad_connection(port);
    let mut client = RealClient::connect(port);
    assert_eq!(
        client.ask(build_open(b"/hello", 0)),
        build_flight1("hello", &site.hello)
    );
}

// Catches missing or duplicate request lines, misclassified outcomes, wrong byte counts, or leaked query strings
#[test]
fn tcp_request_log_records_outcome_strips_query_and_tracks_aborts() {
    let site = Site::create();
    let mut command = build_command();
    command.env(LOG_REQUESTS_VARIABLE, "1");
    let mut nakd = NakdProcess::spawn(command, &site);
    let mut client = RealClient::connect(nakd.read_port());

    client.ask(build_open(b"/hello?token=secret", 0));
    let len = site.hello.len();
    nakd.check_request_line(&format!("OPEN_APP app=hello result=ok bytes={len}"), "", "/hello");
    client.ask(build_request(WIRE_OP_QUERY, b"hello", b"/missing?token=secret", b"", 0));
    nakd.check_request_line("QUERY app=hello result=not_found bytes=0", "", "/missing");

    for result in ["cancelled", "lost"] {
        let stream = client.open(build_request(WIRE_OP_QUERY, b"hello", b"/stuck", b"", 0));
        nakd.read_line("handler runs");
        if result == "cancelled" {
            client.cancel(stream);
        } else {
            client.socket.shutdown(Shutdown::Both).unwrap();
        }
        let fields = format!("QUERY app=hello result={result} bytes=0");
        nakd.check_request_line(&fields, "0 first_ms=- total_ms=", "/stuck");
    }
}

#[test]
fn a_server_without_the_flag_does_not_print_request_lines() {
    let site = Site::create();
    let mut nakd = NakdProcess::spawn(build_command(), &site);
    let port = nakd.read_port();
    let mut client = RealClient::connect(port);
    // The answer of the second request comes after the end of the first
    for _ in 0..2 {
        client.ask(build_open(b"/hello", 0));
    }
    send_bad_connection(port);
    let mut lines = nakd.stdout.as_mut().unwrap().lines().map(Result::unwrap);
    let line = lines.find(|line| line.contains(" request ip=") || line.contains(" rejected "));
    assert!(
        line.as_ref().is_some_and(|line| line.contains(" rejected ")),
        "{line:?}"
    );
}

#[test]
#[ignore = "runs as the child process of the process tests"]
fn nakd_process() {
    println!("process {}", process::id());
    // Terminates the child if an expected line does not arrive or the parent test runner is killed
    thread::spawn(|| {
        thread::sleep(WAIT_BOUND);
        process::exit(1);
    });
    let [site, key] = [SITE_VARIABLE, KEY_VARIABLE].map(|name| env::var_os(name).unwrap());
    let hello = Router::new().query("/stuck", |_| -> Result<Reply, AppError> {
        println!("handler runs");
        park_forever()
    });
    let flag = env::var_os(LOG_REQUESTS_VARIABLE).map(|_| "--log-requests".into());
    let args = ["nakd".into(), site, "--port".into(), "0".into(), "--key".into(), key];
    let args = args.into_iter().chain(flag);
    let code = crate::run(args, Router::new().app("hello", hello));
    println!("run returned success={}", code == ExitCode::SUCCESS);
    park_forever()
}

fn park_forever() -> ! {
    loop {
        thread::park();
    }
}

fn send_bad_connection(port: u16) {
    let mut stranger = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stranger.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    // Closing the rejected socket happens at the end of the turn that queues its rejection
    let _ = stranger.read_to_end(&mut Vec::new());
}

fn build_command() -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(PROCESS_ARGS.split(' ')).stdin(Stdio::null());
    // Simulates an inherited `JOURNAL_STREAM` after stdout was redirected away from journald
    command.env("JOURNAL_STREAM", "0:0");
    command
}

struct Site {
    dir: TempDir,
    keys: TempDir,
    hello: Vec<u8>,
}

impl Site {
    fn create() -> Self {
        let dir = TempDir::create("process");
        let hello = build_image(&PUBLISHER_KEY, Some("hello"));
        dir.write("hello.nak", &hello);
        let keys = TempDir::create("process-keys");
        Self { dir, keys, hello }
    }
}

struct NakdProcess {
    child: Child,
    stdout: Option<BufReader<PipeReader>>,
    pid: String,
}

impl NakdProcess {
    fn spawn(command: Command, site: &Site) -> Self {
        Self::spawn_on(pipe().unwrap(), command, site)
    }

    fn spawn_on((reader, writer): (PipeReader, PipeWriter), mut command: Command, site: &Site) -> Self {
        let child = command
            .env(SITE_VARIABLE, site.dir.path())
            .env(KEY_VARIABLE, site.keys.write("publisher.key", &PUBLISHER_KEY))
            .stdout(writer)
            .spawn()
            .unwrap();
        // Drop `Command` so the parent closes its copy of the pipe write end and sees EOF when the child exits
        drop(command);
        let mut nakd = Self {
            stdout: Some(BufReader::new(reader)),
            child,
            pid: String::new(),
        };
        nakd.pid = nakd.read_word("process ");
        nakd
    }

    fn read_line(&mut self, text: &str) -> String {
        self.read_split_line(text).1
    }

    /// Reads up to the first line that holds `text` and returns its parts before and after `text`.
    fn read_split_line(&mut self, text: &str) -> (String, String) {
        loop {
            let mut line = String::new();
            let len = self.stdout.as_mut().unwrap().read_line(&mut line).unwrap();
            assert!(len > 0, "the output ends before '{text}'");
            if let Some((before, rest)) = line.split_once(text) {
                return (before.to_owned(), rest.to_owned());
            }
        }
    }

    fn read_word(&mut self, before: &str) -> String {
        self.read_line(before).split_whitespace().next().unwrap().to_owned()
    }

    fn check_request_line(&mut self, fields: &str, times: &str, path: &str) {
        let line = self.read_line(" request ");
        let before = format!("ip=127.0.0.1 via=tcp early=no op={fields} recv_ms={times}");
        let after = format!(" path={path}\n");
        assert!(line.starts_with(&before) && line.ends_with(&after), "{line}");
    }

    fn read_port(&mut self) -> u16 {
        self.read_word("on port ").parse().unwrap()
    }
}

impl Drop for NakdProcess {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if !self.pid.is_empty() {
            self.send_signal("-KILL");
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
