use std::env;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, pipe};
use std::process::{self, Child, Command, ExitCode, Stdio};

use super::reload::build_flight1;
use super::*;
use crate::router::{AppError, Reply};

#[cfg(target_os = "linux")]
mod linux;

const SITE_VARIABLE: &str = "NAKD_TEST_SITE";
const KEY_VARIABLE: &str = "NAKD_TEST_KEY";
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
    let args = ["nakd".into(), site, "--port".into(), "0".into(), "--key".into(), key];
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
