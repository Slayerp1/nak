use std::time::Instant;

use nak_sdk::net::{NetError, Query, TransportError};

use super::guest::SdkGuest;
use super::lock_sdk_statics;
use super::network::SplitMix64;
use super::seeds::{count_stress_seeds, run_seed};
use super::world::run_world;
use crate::layout::sqe_fuzz;
use nak_abi::nak_file::SectionLayout;
use nak_abi::queue::{
    OP_ACTION, OP_CANCEL, OP_NAVIGATE_ROUTE, OP_QUERY, OP_STREAM_OPEN, OP_STREAM_READ, Sqe,
};

const FIXED_SEEDS: u64 = 50;
const REPEATED_SEEDS: u64 = 5;
const WORLD_SEEDS: u64 = 20;
const SQE_SEEDS: usize = 600;
const SQE_SEED_BASE: u64 = 0x5EED;

// Catches an SDK frame whose Sqe the real Pass 0 refuses, a completion that does not reach the guest through the input
// region, or a GuestNet without an origin that leaves a Query loading
#[test]
fn a_query_of_a_guest_without_an_origin_ends_with_no_network_origin_through_the_real_host_path() {
    let _statics = lock_sdk_statics();
    let mut guest = SdkGuest::new(None);
    let mut query = Query::new();
    let now = Instant::now();
    let first = guest.run_frame(now, 1_000, |ui| query.fetch(ui, "/items"));
    assert_eq!(first.sqes, 1);
    let second = guest.run_frame(now, 2_000, |ui| query.fetch(ui, "/items"));
    assert_eq!(second.cqes, 1);
    assert_eq!(
        query.error(),
        Some(NetError::Transport(TransportError::NoNetworkOrigin))
    );
}

// Catches a property of an app of nak_sdk that breaks under some order of requests, answers, splits and cancels
#[test]
fn fixed_seeds_keep_every_property_of_the_guest_half() {
    for seed in 0..FIXED_SEEDS {
        if std::panic::catch_unwind(|| run_seed(seed)).is_err() {
            panic!("seed {seed} broke a property");
        }
    }
}

// Catches a run that depends on the time, a thread or a hash order, which would make a failing seed impossible to replay
#[test]
fn a_seed_runs_the_same_twice() {
    for seed in 0..REPEATED_SEEDS {
        assert_eq!(run_seed(seed), run_seed(seed), "seed {seed}");
    }
}

#[test]
#[ignore]
fn stress_seeds_keep_every_property_of_the_guest_half_and_of_the_whole_world() {
    for seed in 0..count_stress_seeds() {
        let started = std::panic::catch_unwind(|| (run_seed(seed), run_world(seed)));
        assert!(
            started.is_ok(),
            "seed {seed} failed, run it again with run_seed({seed}) and run_world({seed})"
        );
    }
}

// Catches a Pass 0 capture that panics, copies bytes other than those an Sqe names, or keeps part of a refused list,
// on lists of near valid Sqes aimed at every section and on raw bytes
#[test]
fn fixed_seeds_of_hostile_sqe_lists_pass_the_body_of_host_sqe() {
    let layout = sqe_fuzz::find_layout();
    let mut rng = SplitMix64::new(SQE_SEED_BASE);
    let mut taken = 0;
    for _ in 0..SQE_SEEDS {
        let count = 1 + rng.pick(6);
        let sqes: Vec<Sqe> = (0..count).map(|_| draw_sqe(&mut rng, &layout)).collect();
        let bytes: Vec<u8> = (0..rng.pick(512)).map(|_| rng.next_u64() as u8).collect();
        taken += usize::from(sqe_fuzz::play_sqes(&sqe_fuzz::build_input(&sqes, &bytes)));
        let raw: Vec<u8> = (0..rng.pick(2048)).map(|_| rng.next_u64() as u8).collect();
        sqe_fuzz::play_sqes(&raw);
    }
    assert!(
        taken > SQE_SEEDS / 4,
        "a quarter of the lists of the seeds pass Pass 0"
    );
}

fn draw_sqe(rng: &mut SplitMix64, layout: &SectionLayout) -> Sqe {
    let path = (
        layout.rodata_offset + rng.pick(256) as u32,
        1 + rng.pick(64) as u32,
    );
    let body = (
        layout.data_offset + rng.pick(1024) as u32,
        rng.pick(512) as u32,
    );
    let recv = (
        layout.heap_offset + 8 * rng.pick(256) as u32,
        1 + rng.pick(4096) as u32,
    );
    let op = 1 + rng.pick(7) as u16;
    let mut sqe = Sqe {
        user_data: 1 + rng.pick(1000) as u64,
        op,
        ..Sqe::default()
    };
    match op {
        OP_QUERY | OP_ACTION | OP_STREAM_OPEN => {
            (sqe.path_ptr, sqe.path_len) = path;
            (sqe.recv_ptr, sqe.recv_len) = recv;
            if op == OP_ACTION && body.1 > 0 {
                (sqe.send_ptr, sqe.send_len) = body;
            }
        }
        OP_STREAM_READ => {
            sqe.handle = 1 + rng.pick(32) as u32;
            (sqe.recv_ptr, sqe.recv_len) = recv;
        }
        OP_CANCEL if rng.chance(50) => {
            sqe.handle = 1 + rng.pick(32) as u32;
            sqe.user_data = 0;
        }
        OP_NAVIGATE_ROUTE => {
            sqe.user_data = 0;
            (sqe.path_ptr, sqe.path_len) = path;
        }
        _ => {}
    }
    if rng.chance(16) {
        let any = rng.next_u64() as u32;
        match rng.pick(6) {
            0 => sqe.path_ptr = any,
            1 => sqe.path_len = any,
            2 => sqe.recv_ptr = any,
            3 => sqe.send_len = any,
            4 => sqe.flags = any as u16,
            _ => sqe.reserved0 = any as u16,
        }
    }
    sqe
}

// Catches a property of the guests that breaks once their calls cross the real network thread, transport and server,
// and a world whose results depend on anything other than its seed
#[test]
fn fixed_seeds_of_the_whole_world_keep_every_property_and_run_the_same_twice() {
    for seed in 0..WORLD_SEEDS {
        let first = run_world(seed);
        if seed < REPEATED_SEEDS {
            assert_eq!(first, run_world(seed), "seed {seed}");
        }
    }
}
