use std::net::{IpAddr, Ipv4Addr};

use nak_transport::Clock;

use crate::startup::KeyFiles;
use crate::startup::ServeOptions;
use crate::test_support::{PUBLISHER_KEY, TempDir, build_image};

use super::*;

#[test]
fn an_accept_error_pauses_the_listener_without_spinning_and_drains_the_backlog_at_expiry() {
    let dir = TempDir::create("accept-pause");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let keys = TempDir::create("accept-pause-keys");
    let options = ServeOptions {
        target: dir.path().to_owned(),
        binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        port: Some(0),
        keys: KeyFiles::Publisher(keys.write("publisher.key", &PUBLISHER_KEY)),
    };
    let site = Site::prepare(&options, SystemClock.unix_secs().unwrap()).unwrap();
    let configs = ServerConfigs::build(&site, Arc::new(SystemClock)).unwrap();
    let sockets = bind_sockets(&site.binds, 0).unwrap();
    let port = sockets.port;
    let poll = Poll::new().unwrap();
    let core = ServerCore::new(site.catalog.clone(), &configs);
    let mut io_loop = IoLoop::new(poll, sockets, core, Arc::new(AtomicBool::new(false))).unwrap();

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let _first = std::net::TcpStream::connect(addr).unwrap();
    let _second = std::net::TcpStream::connect(addr).unwrap();
    let mut events = Events::with_capacity(16);
    io_loop
        .poll
        .poll(&mut events, Some(Duration::from_secs(2)))
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.token() == Token(FIRST_LISTENER))
    );

    let started = Instant::now();
    io_loop.accept_from(0, started, |_| Err(io::Error::other("descriptor limit")));
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    assert_eq!(io_loop.next_deadline(), Some(started + RETRY_PAUSE));
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + Duration::from_millis(50));
    assert_eq!(io_loop.accept_paused_until, Some(started + RETRY_PAUSE));
    assert!(io_loop.links.is_empty());

    io_loop.resume_paused(started + RETRY_PAUSE);
    assert!(io_loop.accept_paused_until.is_none());
    assert_eq!(io_loop.links.len(), 2);

    let _third = std::net::TcpStream::connect(addr).unwrap();
    io_loop
        .poll
        .poll(&mut events, Some(Duration::from_secs(2)))
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.token() == Token(FIRST_LISTENER))
    );
    io_loop.accept(0, started + RETRY_PAUSE);
    assert_eq!(io_loop.links.len(), 3);
}
