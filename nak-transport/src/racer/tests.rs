use std::time::{Duration, Instant};

use super::*;

#[test]
fn tcp_starts_after_300_ms_or_on_a_quic_failure_and_the_loser_is_aborted() {
    let start = Instant::now();
    let mut slow = ConnectRacer::new(start);
    assert_eq!(
        slow.handle_timeout(start + FALLBACK_DELAY - Duration::from_millis(1)),
        None
    );
    assert_eq!(slow.poll_timeout(), Some(start + FALLBACK_DELAY));
    assert_eq!(
        slow.handle_timeout(start + FALLBACK_DELAY),
        Some(RacerAction::StartTcp)
    );
    assert_eq!(slow.poll_timeout(), None);
    assert_eq!(slow.on_tcp_connected(), Some(RacerAction::AbortQuic));
    assert_eq!(slow, ConnectRacer::Won(Transport::Tcp));

    let mut refused = ConnectRacer::new(start);
    assert_eq!(
        refused.on_quic_terminal_error(),
        Some(RacerAction::StartTcp)
    );
    assert_eq!(
        refused.handle_timeout(start + Duration::from_millis(5)),
        None
    );
    assert_eq!(refused.on_tcp_connected(), None);
    assert_eq!(refused, ConnectRacer::Won(Transport::Tcp));

    let mut fast = ConnectRacer::new(start);
    assert_eq!(fast.on_quic_connected(), None);
    assert_eq!(fast.handle_timeout(start + FALLBACK_DELAY), None);
    assert_eq!(fast, ConnectRacer::Won(Transport::Quic));

    let mut late_quic = ConnectRacer::new(start);
    late_quic.handle_timeout(start + FALLBACK_DELAY);
    assert_eq!(late_quic.on_quic_connected(), Some(RacerAction::AbortTcp));
    assert_eq!(late_quic.on_tcp_connected(), None);
    assert_eq!(late_quic, ConnectRacer::Won(Transport::Quic));

    let mut late_callback = ConnectRacer::new(start);
    late_callback.on_quic_terminal_error();
    assert_eq!(late_callback.on_quic_connected(), None);
    assert_eq!(late_callback.on_tcp_connected(), None);
    assert_eq!(late_callback, ConnectRacer::Won(Transport::Tcp));

    let mut down = ConnectRacer::new(start);
    down.handle_timeout(start + FALLBACK_DELAY);
    down.on_tcp_terminal_error();
    assert_ne!(down, ConnectRacer::Lost);
    down.on_quic_terminal_error();
    assert_eq!(down, ConnectRacer::Lost);
}
