use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::{env, fs};

use super::*;

const CORPUS_VARIABLE: &str = "NAK_FUZZ_CORPUS";

type FuzzTarget<'a> = (&'a str, &'a dyn Fn(&[u8]));

#[test]
fn every_corpus_input_passes_the_fuzz_targets_of_nakd() {
    let core = TcpCore::new();
    replay_corpus(&[
        ("nakd_parse_request", &check_request_head),
        ("nakd_response_reader", &play_upstream_response),
        ("nakd_flags_paths", &check_flags_and_paths),
        ("core_tcp", &|data| core.play(data)),
    ]);
}

#[test]
fn the_gateway_target_ends_with_zero_counters_after_requests_split_at_any_byte() {
    let gateway = GatewayCore::new();
    let request = |op: u8, path: u8, ip: u8, early: u8, body: u16| {
        let fields = [op, path, ip, early, (body >> 10) as u8, body as u8];
        [&[1, 6, 0][..], &fields].concat()
    };
    let feed = |count: u16| [&[2][..], &count.to_le_bytes()].concat();
    let write = |room: u16| [&[4][..], &room.to_le_bytes()].concat();
    let wait = |secs: u8| vec![3, 1, 0, secs];
    let close = vec![5, 0, 0];
    for split in [1, 7, 16, 63, 4096] {
        let input = [
            request(0, 0, 0, 0, 0),
            feed(split),
            feed(u16::MAX),
            write(u16::MAX),
            request(1, 1, 1, 0, 50_000),
            feed(split),
            write(5),
            feed(u16::MAX),
            write(u16::MAX),
            request(2, 2, 2, 0, 0),
            feed(u16::MAX),
            write(3),
            close.clone(),
            request(1, 1, 3, 1, 9),
            feed(u16::MAX),
            wait(30),
            write(u16::MAX),
        ]
        .concat();
        gateway.play(&input);
    }
}

/// A missing or empty folder fails, so a renamed target is not skipped.
fn replay_corpus(targets: &[FuzzTarget]) {
    let Some(corpus) = env::var_os(CORPUS_VARIABLE) else {
        println!("{CORPUS_VARIABLE} is not set, so the corpus is not replayed");
        return;
    };
    for &(target, check) in targets {
        let folder = Path::new(&corpus).join(target);
        let entries =
            fs::read_dir(&folder).unwrap_or_else(|error| panic!("{} cannot be read: {error}", folder.display()));
        let mut count = 0;
        for entry in entries {
            let path = entry.unwrap().path();
            let data = fs::read(&path).unwrap();
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| check(&data)));
            assert!(outcome.is_ok(), "{target} fails on {}", path.display());
            count += 1;
        }
        assert!(count > 0, "{} is empty", folder.display());
    }
}
