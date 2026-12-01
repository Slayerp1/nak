use nak_abi::nak_file::MAX_IMAGE_SIZE;
use nak_abi::wire::MUX_MAX_STREAMS;

use super::tcp_peer::{RESPONSE_HEAD_LEN, ResponsePart, TcpPeer};
use super::*;

const TRICKLE_STEP: Duration = Duration::from_millis(200);
const TRICKLE_BYTES: usize = 3;
const WAIT_TURNS: usize = 1000;
const POLL_WAIT: Duration = Duration::from_millis(10);

#[test]
fn a_lying_length_with_a_trickling_body_ends_at_the_load_timeout_and_the_origin_loads_again() {
    let started = Instant::now();
    let mut rig = HostileRig::start(vec![Job::new(1, JobKind::Image, "/", started)], started);
    rig.run_until(|rig| rig.peer.held_len() == 1);
    rig.peer.answer(ResponsePart::Head {
        nak_len: MAX_IMAGE_SIZE as u32,
    });
    rig.run_until(|rig| rig.find_job(1).rx_bytes == RESPONSE_HEAD_LEN);
    for arrived in 1..=TRICKLE_BYTES {
        rig.now = started + TRICKLE_STEP * arrived as u32;
        rig.peer.answer(ResponsePart::Body {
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

    rig.add_job(Job::new(2, JobKind::Image, "/", rig.now));
    rig.peer.answer_all();
    rig.run_until(|rig| !rig.results.is_empty());
    assert_eq!(rig.take_results(), [(2, Ok(()))]);
}

#[test]
fn withheld_fins_hold_the_stream_slots_of_an_origin_and_its_next_load_ends_at_the_load_timeout() {
    let started = Instant::now();
    let jobs = (1..=MUX_MAX_STREAMS as u64)
        .map(|ticket| Job::new(ticket, JobKind::Image, "/", started))
        .collect();
    let mut rig = HostileRig::start(jobs, started);
    rig.run_until(|rig| rig.peer.held_len() == MUX_MAX_STREAMS);
    rig.peer.answer(ResponsePart::WHOLE_WITHOUT_FIN);
    rig.run_until(|rig| rig.results.len() == MUX_MAX_STREAMS);
    assert!(
        rig.take_results()
            .iter()
            .all(|(_, outcome)| outcome.is_ok())
    );

    let ticket = MUX_MAX_STREAMS as u64 + 1;
    rig.add_job(Job::new(ticket, JobKind::Image, "/", started));
    rig.turn();
    assert!(rig.find_job(ticket).sent.is_none());
    rig.now = started + LOAD_TIMEOUT;
    rig.turn();
    assert_eq!(rig.take_results(), [(ticket, Err(LoadError::TimedOut))]);
}

#[test]
fn a_load_queued_behind_an_expired_load_on_a_connection_past_its_delegation_races_again() {
    let started = Instant::now();
    let mut rig = HostileRig::start(vec![Job::new(1, JobKind::Image, "/", started)], started);
    rig.run_until(|rig| rig.peer.held_len() == 1);
    let Phase::Live { main, .. } = &mut rig.find_origin().phase else {
        panic!("the origin is live");
    };
    main.not_after = Some(0);
    rig.now = started + Duration::from_secs(1);
    rig.add_job(Job::new(2, JobKind::Image, "/", rig.now));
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

#[rustfmt::skip]
struct HostileRig {
    net_loop  : NetLoop,
    /// Held open so `take_commands` does not read a closed channel as `Stop`.
    _commands : Sender<Command>,
    loads     : Receiver<LoadResult>,
    results   : Vec<(u64, Result<(), LoadError>)>,
    peer      : TcpPeer,
    now       : Instant,
}

impl HostileRig {
    fn start(jobs: Vec<Job>, now: Instant) -> Self {
        let peer = TcpPeer::start();
        let (mut net_loop, commands, loads) = build_loop();
        connect_live(&mut net_loop, peer.address, jobs);
        Self {
            net_loop,
            _commands: commands,
            loads,
            results: Vec::new(),
            peer,
            now,
        }
    }

    fn add_job(&mut self, job: Job) {
        self.find_origin().jobs.push(job);
    }

    fn turn(&mut self) {
        self.peer.serve();
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        self.net_loop
            .poll
            .poll(&mut events, Some(Duration::ZERO))
            .unwrap();
        assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
        self.collect_results();
    }

    fn run_until(&mut self, is_done: impl Fn(&Self) -> bool) {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        for _ in 0..WAIT_TURNS {
            self.peer.serve();
            self.net_loop
                .poll
                .poll(&mut events, Some(POLL_WAIT))
                .unwrap();
            assert!(self.net_loop.run_turn(&events, self.now, TURN_BUDGET));
            self.collect_results();
            if is_done(self) {
                return;
            }
        }
        panic!("the loop reaches the state the row waits for");
    }

    fn find_origin(&mut self) -> &mut Origin {
        self.net_loop.origins.values_mut().next().unwrap()
    }

    fn find_job(&self, ticket: u64) -> &Job {
        let origin = self.net_loop.origins.values().next().unwrap();
        origin
            .jobs
            .iter()
            .find(|job| job.ticket == ticket)
            .expect("the origin holds the job")
    }

    fn take_results(&mut self) -> Vec<(u64, Result<(), LoadError>)> {
        mem::take(&mut self.results)
    }

    fn collect_results(&mut self) {
        for result in self.loads.try_iter() {
            let outcome = match result.payload {
                LoadPayload::Image(outcome) => outcome.map(|_| ()),
                LoadPayload::Symbol(_) => unreachable!("the rows load images"),
            };
            self.results.push((result.ticket, outcome));
        }
    }
}
