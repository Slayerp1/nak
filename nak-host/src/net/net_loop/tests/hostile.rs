use nak_abi::nak_file::MAX_IMAGE_SIZE;
use nak_abi::wire::MUX_MAX_STREAMS;

use super::tcp_peer::{ClientRig, RESPONSE_HEAD_LEN, ResponsePart};
use super::*;

const TRICKLE_STEP: Duration = Duration::from_millis(200);
const TRICKLE_BYTES: usize = 3;

#[test]
fn a_lying_length_with_a_trickling_body_ends_at_the_load_timeout_and_the_origin_loads_again() {
    let started = Instant::now();
    let mut rig = start_live_rig(vec![Job::new(1, JobKind::Image, "/", started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    rig.tcp.answer(ResponsePart::Head {
        nak_len: MAX_IMAGE_SIZE as u32,
    });
    rig.run_until(|rig| rig.find_job(1).rx_bytes == RESPONSE_HEAD_LEN);
    for arrived in 1..=TRICKLE_BYTES {
        rig.now = started + TRICKLE_STEP * arrived as u32;
        rig.tcp.answer(ResponsePart::Body {
            len: 1,
            is_fin: false,
        });
        rig.run_until(|rig| rig.find_job(1).rx_bytes == RESPONSE_HEAD_LEN + arrived);
    }
    rig.now = started + LOAD_TIMEOUT - Duration::from_millis(1);
    rig.turn();
    assert!(rig.results.is_empty());
    rig.now = started + LOAD_TIMEOUT;
    rig.turn();
    assert_eq!(rig.take_results(), [(1, Err(LoadError::TimedOut))]);

    rig.add_job(2);
    rig.tcp.answer_all();
    rig.run_until(|rig| !rig.results.is_empty());
    assert_eq!(rig.take_results(), [(2, Ok(()))]);
}

#[test]
fn withheld_fins_hold_the_stream_slots_of_an_origin_and_its_next_load_ends_at_the_load_timeout() {
    let started = Instant::now();
    let jobs = (1..=MUX_MAX_STREAMS as u64)
        .map(|ticket| Job::new(ticket, JobKind::Image, "/", started))
        .collect();
    let mut rig = start_live_rig(jobs, started);
    rig.run_until(|rig| rig.tcp.held_len() == MUX_MAX_STREAMS);
    rig.tcp.answer(ResponsePart::WHOLE_WITHOUT_FIN);
    rig.run_until(|rig| rig.results.len() == MUX_MAX_STREAMS);
    assert!(
        rig.take_results()
            .iter()
            .all(|(_, outcome)| outcome.is_ok())
    );

    let ticket = MUX_MAX_STREAMS as u64 + 1;
    rig.add_job(ticket);
    rig.turn();
    assert!(rig.find_job(ticket).sent.is_none());
    rig.now = started + LOAD_TIMEOUT;
    rig.turn();
    assert_eq!(rig.take_results(), [(ticket, Err(LoadError::TimedOut))]);
}

#[test]
fn a_load_queued_behind_an_expired_load_on_a_connection_past_its_delegation_races_again() {
    let started = Instant::now();
    let mut rig = start_live_rig(vec![Job::new(1, JobKind::Image, "/", started)], started);
    rig.run_until(|rig| rig.tcp.held_len() == 1);
    let Phase::Live { main, .. } = &mut rig.find_origin().phase else {
        panic!("the origin is live");
    };
    main.not_after = Some(0);
    rig.now = started + Duration::from_secs(1);
    rig.add_job(2);
    rig.turn();
    assert!(rig.find_job(2).sent.is_none());
    rig.now = started + LOAD_TIMEOUT;
    rig.turn();
    assert_eq!(rig.take_results(), [(1, Err(LoadError::TimedOut))]);
    let is_racing = matches!(rig.find_origin().phase, Phase::Racing(_));
    let next = rig
        .net_loop
        .find_next_deadline()
        .expect("the loop holds a deadline");
    assert!(
        is_racing || next <= rig.now,
        "the loop sleeps until {:?}",
        next - started
    );
}

fn start_live_rig(jobs: Vec<Job>, now: Instant) -> ClientRig {
    let mut rig = ClientRig::start(now);
    connect_live(&mut rig.net_loop, rig.tcp.address, jobs);
    rig
}
