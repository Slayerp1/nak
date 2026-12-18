use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const PAGE_WAIT: Duration = Duration::from_secs(20);
const POLL_WAIT: Duration = Duration::from_millis(5);
const ROUTE_RTT_US: u64 = 70_500;
const LONG_RTT_US: u64 = 300_000;
const MAX_WAKES: usize = 8;

// Catches a new tab or a navigation that shows app2 before the frame with the reply of its route, an address, a history
// or a Console that moves before that frame, a deadline or a hide of the window that keeps app2 behind app1, a wake of the
// deadline short of the millisecond the Shell clock reads, a launch that holds its app behind the loading page before the
// first frame of the window, an app2 behind the home page that solves with the address bar of the home page, a commit
// inside a wait for jobs, and a handler that runs twice for one load
#[test]
fn a_new_tab_and_a_navigation_show_app2_at_the_first_frame_with_the_reply_of_its_route() {
    let items = ItemsServer::start("shell-route-prefetch");
    let link = |route: &str| items.link(route);
    let mut launched = Shell::open_remote(link("/items/8"), None);
    let mut launch_loads = RouteLoads::take_from(&mut launched);
    let give_up = Instant::now() + PAGE_WAIT;
    while launch_loads.route_replies == 0 {
        assert!(Instant::now() < give_up, "the load of the launch ends");
        launch_loads.forward(&mut launched);
        thread::sleep(POLL_WAIT);
    }
    assert!(
        launched.view(0).guest().is_some(),
        "a load before the first frame of the window shows its app at once"
    );

    let mut shell = Shell::open_remote(link("/items/8"), None);
    let mut loads = RouteLoads::take_from(&mut shell);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    loads.run_until(&mut shell, &mut buffers, |shell| shell.view(0).guest().is_some());
    assert!(
        has_text(&shell, "page 8"),
        "the first frame of a new tab holds its data"
    );
    assert!(shell.view(0).history().peek(-1).is_none());

    navigate(&mut shell, link("/items/7"));
    loads.holds_route_reply = true;
    loads.run_until(&mut shell, &mut buffers, |shell| {
        shell.view(0).find_commit_at_us().is_some() && !shell.view(0).needs_staged_frame()
    });
    for _ in 0..4 {
        loads.forward(&mut shell);
        buffers.draw(&mut shell);
    }
    assert_eq!(read_route(&shell), "/items/8");
    assert!(has_text(&shell, "page 8"));
    loads.release(&mut shell);
    let deliver_job = |shell: &mut Shell| {
        if let Some(job) = shell.workers.try_receive_job() {
            shell.deliver_job(job);
        }
        assert_eq!(
            read_route(shell),
            "/items/8",
            "a frame of app2 delivered inside a wait for jobs keeps app1"
        );
    };
    loads.wait_until(&mut shell, deliver_job, |shell| shell.view(0).is_staged_commit_due());
    assert!(shell.receive_worker_replies());
    assert_eq!(read_route(&shell), "/items/7");
    assert!(has_text(&shell, "page 7"), "app2 commits at the frame with its data");
    let back = shell.view(0).history().peek(-1).map(|entry| entry.address.clone());
    assert!(back == Some(ViewAddress::Guest(GuestAddress::Remote(link("/items/8")))));

    loads.route_rtt_us = Some(ROUTE_RTT_US);
    for route in ["/items/10", "/items/9"] {
        let started = Instant::now();
        navigate(&mut shell, link(route));
        loads.holds_route_reply = true;
        loads.run_until(&mut shell, &mut buffers, |shell| {
            shell.view(0).find_commit_at_us().is_some()
        });
        assert_ne!(read_route(&shell), route);
        if route == "/items/9" {
            shell.started = started;
            let mut wakes = 0;
            while read_route(&shell) != route {
                assert!(wakes < MAX_WAKES, "the wake of the commit commits app2");
                let wake = shell.find_next_deadline().expect("the commit wakes the Shell");
                shell.advance_deadlines(wake);
                wakes += 1;
            }
        } else {
            shell.set_window_hidden(true);
            shell.apply_loads(1280, 800);
            shell.set_window_hidden(false);
        }
        assert_eq!(read_route(&shell), route);
        loads.release(&mut shell);
    }

    let mut home = Shell::new(View::from_page(HostPage::Home));
    let mut home_loads = RouteLoads::take_from(&mut home);
    let mut home_buffers = FrameBuffers::new();
    home_buffers.draw(&mut home);
    navigate(&mut home, link("/items/11"));
    home_loads.holds_route_reply = true;
    home_loads.run_until(&mut home, &mut home_buffers, |shell| {
        (shell.view(0).staged_viewport()).is_some_and(|viewport| viewport != [0, 0])
    });
    let pane = home.tab().calculate_pane_rects(home.body_rect)[0];
    let scale_permille = home.view(0).scale_permille();
    assert_eq!(
        home.view(0).staged_viewport(),
        Some(calculate_logical_viewport(pane, scale_permille)),
        "app2 behind the home page solves at the height it has after the commit"
    );
    home_loads.release(&mut home);
    home_loads.run_until(&mut home, &mut home_buffers, |shell| shell.view(0).guest().is_some());
    assert_eq!(read_route(&home), "/items/11");
    let committed_y = home_buffers.primitives[0].pos[1];
    home_buffers.draw(&mut home);
    assert_eq!(
        committed_y, home_buffers.primitives[0].pos[1],
        "app2 committed inside render_frame draws at the same y as the next frame, not shifted by the home address bar"
    );
    assert_eq!(items.calls.load(Ordering::SeqCst), 6);
}

// Catches a new tab that drops its loading page for an app without the reply of its route before the frame with the data
// that app fetches after its first frame, a Loading badge of the bar over that page, and a frame of the page for an answer
// of the app behind it
#[test]
fn a_new_tab_keeps_its_loading_page_until_the_data_of_an_app_without_the_reply_of_its_route() {
    let items = ItemsServer::start("shell-loading-page");
    let mut shell = Shell::open_remote(items.link("/items/5"), None);
    let mut loads = RouteLoads::take_from(&mut shell);
    loads.drops_route_payload = true;
    loads.holds_calls = true;
    loads.route_rtt_us = Some(LONG_RTT_US);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    loads.run_until(&mut shell, &mut buffers, |shell| {
        shell.view(0).find_commit_at_us().is_some() && !shell.view(0).needs_staged_frame()
    });
    for _ in 0..4 {
        loads.forward(&mut shell);
        buffers.draw(&mut shell);
    }
    let view = shell.view(0);
    assert!(
        view.guest().is_none() && view.is_loading(),
        "the loading page stays while the app waits for its data"
    );
    let bar = &shell.shell_solver;
    assert!(
        (0..bar.elements().len()).all(|index| bar.element_text(index) != "Loading"),
        "the bar adds no Loading badge to the loading page"
    );
    assert_ne!(
        loads.release(&mut shell),
        AppliedLoads::CallAnswers,
        "an answer of the app behind the loading page draws no frame of the page"
    );
    loads.run_until(&mut shell, &mut buffers, |shell| shell.view(0).guest().is_some());
    assert!(
        has_text(&shell, "page 5"),
        "the first frame of the app on screen holds its data"
    );
}

// Catches a navigation that shows an app without the reply of its route before the frame with its data
#[test]
fn a_navigation_keeps_the_home_page_until_the_data_of_an_app_without_the_reply_of_its_route() {
    let items = ItemsServer::start("shell-navigation-hold");
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let mut loads = RouteLoads::take_from(&mut shell);
    loads.drops_route_payload = true;
    loads.holds_calls = true;
    loads.route_rtt_us = Some(LONG_RTT_US);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    navigate(&mut shell, items.link("/items/6"));
    loads.run_until(&mut shell, &mut buffers, |shell| {
        shell.view(0).find_commit_at_us().is_some() && !shell.view(0).needs_staged_frame()
    });
    for _ in 0..4 {
        loads.forward(&mut shell);
        buffers.draw(&mut shell);
    }
    assert!(
        shell.view(0).guest().is_none() && shell.view(0).has_pending_load(),
        "the home page stays while the app waits for its data"
    );
    loads.release(&mut shell);
    loads.run_until(&mut shell, &mut buffers, |shell| shell.view(0).guest().is_some());
    assert!(
        has_text(&shell, "page 6"),
        "the first frame of the app on screen holds its data"
    );
}

/// The load channel of a Shell, which holds the reply of the route of the latest load while `holds_route_reply` and the other
/// answers while `holds_calls`. With `drops_route_payload` a load reads as one of an app without the reply of its route.
#[rustfmt::skip]
struct RouteLoads {
    fetched             : Receiver<NetEvent>,
    handed              : Sender<NetEvent>,
    route_ticket        : Option<u64>,
    route_replies       : usize,
    held                : Vec<NetEvent>,
    holds_route_reply   : bool,
    holds_calls         : bool,
    drops_route_payload : bool,
    route_rtt_us        : Option<u64>,
}

impl RouteLoads {
    // The clock of the Shell stands at 0, so the hold of app2 ends with its data however slow the machine is
    fn take_from(shell: &mut Shell) -> Self {
        shell.started = Instant::now() + CLOCK_MARGIN;
        let (handed, held) = mpsc::channel();
        let fetched = mem::replace(&mut shell.loads, held);
        Self {
            fetched,
            handed,
            route_ticket: None,
            route_replies: 0,
            held: Vec::new(),
            holds_route_reply: false,
            holds_calls: false,
            drops_route_payload: false,
            route_rtt_us: None,
        }
    }

    fn forward(&mut self, shell: &mut Shell) {
        while let Ok(mut result) = self.fetched.try_recv() {
            if let NetEventKind::Load(Ok(Fetched::App(body))) = &mut result.kind
                && body.has_route_payload
            {
                self.route_ticket = Some(result.ticket);
                body.load.rtt_us = self.route_rtt_us.unwrap_or(body.load.rtt_us);
                body.has_route_payload = !self.drops_route_payload;
            }
            let is_call = matches!(result.kind, NetEventKind::Call(_));
            let is_route_reply = is_call && self.route_ticket == Some(result.ticket);
            self.route_replies += usize::from(is_route_reply);
            if is_route_reply && self.drops_route_payload {
                continue;
            }
            if (is_route_reply && self.holds_route_reply) || (is_call && !is_route_reply && self.holds_calls) {
                self.held.push(result);
                continue;
            }
            self.handed.send(result).unwrap();
        }
        shell.apply_loads(1280, 800);
    }

    /// Waits until the network thread has delivered a reply to hold, then releases held replies to `shell`.
    fn release(&mut self, shell: &mut Shell) -> AppliedLoads {
        let give_up = Instant::now() + PAGE_WAIT;
        while self.held.is_empty() {
            assert!(Instant::now() < give_up, "the reply to hold comes");
            self.forward(shell);
            thread::sleep(POLL_WAIT);
        }
        self.holds_route_reply = false;
        self.holds_calls = false;
        for result in self.held.drain(..) {
            self.handed.send(result).unwrap();
        }
        shell.apply_loads(1280, 800)
    }

    fn run_until(&mut self, shell: &mut Shell, buffers: &mut FrameBuffers, is_done: impl Fn(&Shell) -> bool) {
        let draw = |shell: &mut Shell| {
            buffers.draw(shell);
        };
        self.wait_until(shell, draw, is_done);
    }

    /// Forwards the answers and runs `step` until `is_done`, since an app can hold its frame for an answer still on its way.
    fn wait_until(&mut self, shell: &mut Shell, mut step: impl FnMut(&mut Shell), is_done: impl Fn(&Shell) -> bool) {
        let give_up = Instant::now() + PAGE_WAIT;
        while !is_done(shell) {
            assert!(
                Instant::now() < give_up,
                "the Shell reaches the state the test waits for"
            );
            self.forward(shell);
            step(shell);
            thread::sleep(POLL_WAIT);
        }
    }
}

struct ItemsServer {
    server: LocalServer,
    calls: Arc<AtomicUsize>,
    _dir: TempDir,
}

impl ItemsServer {
    fn start(name: &str) -> Self {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).unwrap();
        let dir = TempDir::create(name);
        fs::write(dir.path.join("index.nak"), &packed.image).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let router = nakd::Router::new().query("/items/:id", {
            let calls = Arc::clone(&calls);
            move |request| {
                calls.fetch_add(1, Ordering::SeqCst);
                let id = request.param("id").unwrap_or_default();
                Ok(nakd::Reply::text(format!("page {id}")))
            }
        });
        let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, nakd::ServerLimits::default(), router);
        Self {
            server,
            calls,
            _dir: dir,
        }
    }

    fn link(&self, route: &str) -> RemoteAddress {
        RemoteAddress::parse(&self.server.format_link(route, None)).unwrap()
    }
}

fn read_route(shell: &Shell) -> String {
    let guest = shell.view(0).guest().expect("a guest runs");
    guest.remote().expect("a remote guest").route().to_owned()
}

fn has_text(shell: &Shell, text: &str) -> bool {
    let solver = shell.view(0).solver();
    (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
}
