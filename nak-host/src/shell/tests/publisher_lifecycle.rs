use std::mem::offset_of;
use std::net::{IpAddr, Ipv4Addr};

use nak_abi::delegation::DelegationSan;
use nak_abi::nak_file::NakManifestSection;
use nak_pack::{
    PackOptions, PublisherKeyFile, build_delegation_with_chain, build_rotated_key_file, derive_pubkey,
    format_build_id, format_pubkey_hex, generate_seed, is_symbol_table_of, pack_with_options, parse_publisher_key_file,
    verify_image,
};
use nak_transport::{Clock, SystemClock};
use nakd::{KeyFiles, ServeOptions, ServerLimits, Site};

use super::*;
use crate::net::test_support::{Relay, SECS_PER_DAY, redirect_to_loopback};

const PUBLIC_HOST: &str = "publisher.example";
const APP_ID: [u8; 16] = *b"publisher-life-1";
const PANIC_FUNCTION: &str = "crash::unwrap_missing_value";
const NULL_WRITE_FUNCTION: &str = "crash::write_through_null_pointer";
const STALE_PANIC_FUNCTION: &str = "crash::unwrap_absent_value";
const STALE_TABLE_NOTICE: &str = "Skipped app.sym (from another build)";
const STOPPED_LINE: &str = "Stopped at pc ";
const CRASH_NULL_WRITE: u64 = id("null-write");
const COUNTER_MINUS: u64 = id("minus");
const COUNTER_PLUS: u64 = id("plus");
const COUNTER_RESET: u64 = id("reset");
const POLL_WAIT: Duration = Duration::from_millis(1);
const E_SHOFF: usize = 32;
const E_SHENTSIZE: usize = 46;
const E_SHNUM: usize = 48;
const E_SHSTRNDX: usize = 50;
const SH_OFFSET: usize = 16;
const MANIFEST_SECTION_NAME: &[u8] = b".nak_manifest\0";

#[test]
fn a_published_app_goes_from_a_faulting_release_through_refused_keys_to_a_key_rotation() {
    build_guests();
    let genesis = parse_publisher_key_file(&generate_seed()).unwrap();
    let foreign = parse_publisher_key_file(&generate_seed()).unwrap();
    let rotated = parse_publisher_key_file(&build_rotated_key_file(&genesis, &generate_seed()).unwrap()).unwrap();
    let crash = |key| Release {
        guest: "crash",
        version: 1,
        key,
    };
    let counter = |version, key| Release {
        guest: "counter",
        version,
        key,
    };

    let mut serving = StageServer::start("first", crash(&genesis), SymbolFile::OfTheBuild);
    let relay = Relay::start(serving.server.port());
    let link = |route: &str, key: Option<&[u8; 32]>| {
        let key = key.map_or_else(String::new, |key| format!("?nak-key={}", format_pubkey_hex(key)));
        RemoteAddress::parse(&format!("nak://{PUBLIC_HOST}:{}{route}{key}", relay.port())).expect("a test link")
    };
    let data = TempDir::create("publisher-lifecycle-data");
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    redirect_to_loopback(&mut shell.net);
    shell.pins = PinStore::new(Some(data.path.clone()), shell.clone_wake());
    shell.tabs[0].views[0] = View::open_remote(link("/app", None), &shell.net, &mut shell.pins);
    shell.fonts = HostFonts::with_empty_system();
    let mut buffers = FrameBuffers::new();
    draw_until(&mut shell, &mut buffers, "the first release draws its two buttons", |shell| {
        let view = shell.view(0);
        view.is_running() && has_view_element(view, CRASH_PANIC) && has_view_element(view, CRASH_NULL_WRITE)
    });
    let key = shell.view(0).publisher_key().expect("a guest has a publisher key");
    assert_eq!(
        (key.genesis, key.rotations, key.status),
        (genesis.identity.genesis, 0, KeyStatus::FirstVisit)
    );
    shell.pins.wait_for_writes();
    assert!(data.path.join(PINS_FILE_NAME).is_file());

    let [on_button, _] = find_crash_points(shell.view(0));
    click_view_element(&mut shell, &mut buffers, CRASH_PANIC);
    let named = format!("({PANIC_FUNCTION}+0x");
    draw_until(&mut shell, &mut buffers, "the fault names its function", |shell| {
        read_banner(shell).is_some_and(|text| text.contains(&named))
    });
    let banner = read_banner(&shell).unwrap();
    assert!(banner.contains(&format!(" in build {}", serving.build_id)), "{banner}");
    check_stopped_pane_ignores_input(&mut shell, &mut buffers, on_button);
    open_address(&mut shell, link("/app/null-write", None));
    let named = format!("({NULL_WRITE_FUNCTION}+0x");
    draw_until(&mut shell, &mut buffers, "the second fault names its function", |shell| {
        read_banner(shell).is_some_and(|text| text.contains(&named))
    });

    let stale = StageServer::start("stale", crash(&genesis), SymbolFile::Stale);
    assert!(stale.notices.iter().any(|notice| notice == STALE_TABLE_NOTICE), "{:?}", stale.notices);
    switch_server(&shell, &relay, &mut serving, stale);
    let stops = count_stops(shell.view(0));
    apply_reload_shortcut(&mut shell);
    draw_until(&mut shell, &mut buffers, "the fault without a table resolves", |shell| {
        let view = shell.view(0);
        view.is_stopped() && !view.is_fetching_symbol_table() && count_stops(view) > stops
    });
    let banner = read_banner(&shell).unwrap();
    assert!(banner.contains(" at pc 0x") && !banner.contains("+0x"), "{banner}");
    assert!(banner.contains(&format!(" in build {}", serving.build_id)), "{banner}");

    let fix = StageServer::start("fix", counter(2, &genesis), SymbolFile::OfTheBuild);
    switch_server(&shell, &relay, &mut serving, fix);
    apply_reload_shortcut(&mut shell);
    draw_until(&mut shell, &mut buffers, "the fix loads", |shell| {
        shell.view(0).is_running() && read_count(shell.view(0)) == Some("0")
    });
    let view = shell.view(0);
    assert!(view.build_banner().is_none());
    assert_eq!(view.publisher_key().unwrap().status, KeyStatus::Pinned);
    assert!(!has_view_element(view, COUNTER_RESET));
    check_disabled_reset_wakes_no_guest(&mut shell, &mut buffers);
    for (button, count) in [
        (COUNTER_PLUS, "1"),
        (COUNTER_PLUS, "2"),
        (COUNTER_MINUS, "1"),
        (COUNTER_RESET, "0"),
    ] {
        click_view_element(&mut shell, &mut buffers, button);
        draw_until(&mut shell, &mut buffers, "the press reaches the counter", |shell| {
            read_count(shell.view(0)) == Some(count)
        });
    }

    open_address(&mut shell, link("/app", Some(&foreign.identity.genesis)));
    let view = shell.view(0);
    match view.find_pin_failure() {
        Some((
            _,
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Link,
            },
        )) => assert_eq!((saved.genesis, *shown), (genesis.identity.genesis, foreign.identity.genesis)),
        refused => panic!("a foreign link key stops at the link, got {refused:?}"),
    }
    assert!(!view.is_loading() && !view.has_pending_load());
    buffers.draw(&mut shell);
    assert!(find_pin_failure_button(shell.view(0), PinFailureAction::TrustNewKey).is_none());
    press_pin_failure_button(&mut shell, PinFailureAction::OpenWithoutLinkKey);
    draw_until(&mut shell, &mut buffers, "the address without the link key loads", |shell| {
        shell.view(0).is_running()
    });
    assert_eq!(shell.view(0).format_address(), link("/app", None).to_string());
    assert_eq!(shell.view(0).publisher_key().unwrap().status, KeyStatus::Pinned);

    let rollback = StageServer::start("rollback", counter(1, &genesis), SymbolFile::OfTheBuild);
    switch_server(&shell, &relay, &mut serving, rollback);
    apply_reload_shortcut(&mut shell);
    let refused = wait_for_pin_failure(&mut shell, &mut buffers);
    assert_eq!(refused, LoadError::Rollback { floor: 2, version: 1 });
    check_runs_no_guest(&mut shell, &mut buffers);

    let foreign_release = StageServer::start("foreign", counter(3, &foreign), SymbolFile::OfTheBuild);
    switch_server(&shell, &relay, &mut serving, foreign_release);
    apply_reload_shortcut(&mut shell);
    match wait_for_pin_failure(&mut shell, &mut buffers) {
        LoadError::PinMismatch {
            saved,
            shown,
            source: KeySource::Server,
        } => assert_eq!((saved.genesis, shown), (genesis.identity.genesis, foreign.identity.genesis)),
        refused => panic!("a foreign publisher stops at its server key, got {refused:?}"),
    }
    check_runs_no_guest(&mut shell, &mut buffers);
    shell.pins.wait_for_writes();
    let saved = open_store(&data).validate_load(&link("/app", None)).unwrap();
    assert_eq!(saved.and_then(|pin| pin.host).map(|host| host.genesis), Some(genesis.identity.genesis));

    let rotation = StageServer::start("rotation", counter(3, &rotated), SymbolFile::OfTheBuild);
    switch_server(&shell, &relay, &mut serving, rotation);
    apply_reload_shortcut(&mut shell);
    draw_until(&mut shell, &mut buffers, "the release of the rotated key loads", |shell| {
        let view = shell.view(0);
        assert!(view.find_pin_failure().is_none(), "{:?}", view.find_pin_failure());
        view.is_running() && read_count(view) == Some("0")
    });
    let key = shell.view(0).publisher_key().unwrap();
    assert_eq!((key.genesis, key.rotations), (genesis.identity.genesis, 1));
    click_view_element(&mut shell, &mut buffers, COUNTER_PLUS);
    draw_until(&mut shell, &mut buffers, "Plus works after the rotation", |shell| {
        read_count(shell.view(0)) == Some("1")
    });
    shell.pins.wait_for_writes();
    let saved = open_store(&data).validate_load(&link("/app", None)).unwrap();
    assert_eq!(saved.and_then(|pin| pin.position), Some(rotated.identity));

    let downgrade = StageServer::start("downgrade", counter(3, &genesis), SymbolFile::OfTheBuild);
    switch_server(&shell, &relay, &mut serving, downgrade);
    apply_reload_shortcut(&mut shell);
    let refused = wait_for_pin_failure(&mut shell, &mut buffers);
    let downgraded = LoadError::KeyPositionConflict {
        saved_signing_key: rotated.identity.active,
        shown: genesis.identity,
        is_downgrade: true,
    };
    assert_eq!(refused, downgraded);
    buffers.draw(&mut shell);
    assert!(find_pin_failure_button(shell.view(0), PinFailureAction::TrustNewKey).is_none());
}

struct Release<'a> {
    guest: &'a str,
    version: u32,
    key: &'a PublisherKeyFile,
}

enum SymbolFile {
    OfTheBuild,
    Stale,
}

struct StageServer {
    server: nakd::Server,
    notices: Vec<String>,
    build_id: String,
    _dir: TempDir,
}

impl StageServer {
    fn start(label: &str, release: Release<'_>, symbol_file: SymbolFile) -> Self {
        let mut elf = read_guest_elf(release.guest);
        write_manifest(&mut elf, release.version);
        let options = PackOptions {
            key_chain: release.key.key_chain(),
            ..PackOptions::default()
        };
        let packed = pack_with_options(&elf, &release.key.seed, options).expect("nak-pack signs the guest");
        let verified = verify_image(&packed.image).expect("the signed image verifies");
        let header = verified.envelope.header;
        assert_eq!(verified.identity, release.key.identity);
        assert_eq!((header.app_id, header.app_version), (APP_ID, release.version));
        let mut table = packed.symbol_table.expect("the guest has functions");
        if matches!(symbol_file, SymbolFile::Stale) {
            table = table.replace(PANIC_FUNCTION, STALE_PANIC_FUNCTION);
        }
        let is_of_the_build = matches!(symbol_file, SymbolFile::OfTheBuild);
        assert_eq!(is_symbol_table_of(&verified.envelope, table.as_bytes()), is_of_the_build);

        let dir = TempDir::create(&format!("publisher-lifecycle-{label}"));
        let site_folder = dir.path.join("site");
        fs::create_dir(&site_folder).unwrap();
        fs::write(site_folder.join("app.nak"), &packed.image).unwrap();
        fs::write(site_folder.join("app.sym"), table).unwrap();
        let server_seed = generate_seed();
        let unix_secs = SystemClock.unix_secs().unwrap();
        let cert = build_delegation_with_chain(
            &release.key.seed,
            1,
            unix_secs - SECS_PER_DAY,
            unix_secs + SECS_PER_DAY,
            derive_pubkey(&server_seed),
            &[DelegationSan::Ipv4([127, 0, 0, 1])],
            release.key.key_chain(),
        )
        .expect("the publisher signs the delegation");
        let cert_path = dir.path.join("cert.der");
        let server_key = dir.path.join("server.key");
        fs::write(&cert_path, cert).unwrap();
        fs::write(&server_key, server_seed).unwrap();
        let options = ServeOptions {
            target: site_folder,
            binds: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            port: Some(0),
            keys: KeyFiles::Delegation {
                cert: cert_path,
                server_key,
            },
            limits: ServerLimits::default(),
            upstreams: Vec::new(),
            statics: Vec::new(),
        };
        let site = Site::prepare(&options, unix_secs).expect("nakd accepts the stage folder");
        let notices = site.notices().to_vec();
        let server = nakd::Server::start(&site, nakd::Router::new()).expect("nakd binds a loopback port");
        Self {
            server,
            notices,
            build_id: format_build_id(&header),
            _dir: dir,
        }
    }
}

// Writes the app id of the story and `version` into the manifest of `elf`, which nak-pack copies into the signed header
fn write_manifest(elf: &mut [u8], version: u32) {
    let section_headers = read_le(elf, E_SHOFF, 4);
    let header_bytes = read_le(elf, E_SHENTSIZE, 2);
    let find_header = |index: usize| section_headers + index * header_bytes;
    let names = read_le(elf, find_header(read_le(elf, E_SHSTRNDX, 2)) + SH_OFFSET, 4);
    let manifest = (0..read_le(elf, E_SHNUM, 2))
        .map(find_header)
        .find(|&at| elf[names + read_le(elf, at, 4)..].starts_with(MANIFEST_SECTION_NAME))
        .expect("the guest has a manifest section");
    let section = read_le(elf, manifest + SH_OFFSET, 4);
    let app_id = section + offset_of!(NakManifestSection, app_id);
    let app_version = section + offset_of!(NakManifestSection, app_version);
    elf[app_id..app_id + APP_ID.len()].copy_from_slice(&APP_ID);
    elf[app_version..app_version + 4].copy_from_slice(&version.to_le_bytes());
}

fn read_le(bytes: &[u8], at: usize, len: usize) -> usize {
    (bytes[at..at + len].iter().rev()).fold(0, |value, &byte| (value << 8) | usize::from(byte))
}

fn switch_server(shell: &Shell, relay: &Relay, serving: &mut StageServer, next: StageServer) {
    relay.forward_to(next.server.port());
    *serving = next;
    shell.net.close_connections();
}

// The action Ctrl+R runs on the active View
fn apply_reload_shortcut(shell: &mut Shell) {
    shell.apply_shell_action(item_id(BAR_RELOAD_ID_NAME, 0), 1280, 800);
}

fn open_address(shell: &mut Shell, remote: RemoteAddress) {
    let typed = TypedAddress {
        address: ViewAddress::Guest(GuestAddress::Remote(remote)),
        typed_host: None,
    };
    shell.navigate(0, Navigation::Open(typed), 1280, 800);
}

fn draw_until(shell: &mut Shell, buffers: &mut FrameBuffers, state: &str, is_reached: impl Fn(&Shell) -> bool) {
    let give_up = Instant::now() + LOAD_WAIT;
    loop {
        shell.apply_loads(1280, 800);
        shell.advance_deadlines(Instant::now());
        buffers.draw(shell);
        if is_reached(shell) {
            return;
        }
        assert!(Instant::now() < give_up, "{state}, banner {:?}", read_banner(shell));
        wait_for_arrivals(shell);
        thread::sleep(POLL_WAIT);
    }
}

fn wait_for_pin_failure(shell: &mut Shell, buffers: &mut FrameBuffers) -> LoadError {
    draw_until(shell, buffers, "the load stops at a pin", |shell| {
        shell.view(0).find_pin_failure().is_some()
    });
    shell.view(0).find_pin_failure().unwrap().1.clone()
}

fn check_stopped_pane_ignores_input(shell: &mut Shell, buffers: &mut FrameBuffers, on_button: [i32; 2]) {
    let read_focus = |view: &View| (view.focused_id(), view.input.keyboard_focus, view.input.focus_ring_id);
    let still = draw_view_frame(shell, buffers);
    let focus = read_focus(shell.view(0));
    shell.devtools.timings.guest_fuel.instructions = 0;
    let check = |shell: &mut Shell, buffers: &mut FrameBuffers, input: &str| {
        let drawn = draw_view_frame(shell, buffers);
        assert_eq!(drawn.cursor, still.cursor, "{input}");
        assert_eq!(read_focus(shell.view(0)), focus, "{input}");
        assert!(shell.view(0).input.selection.is_none(), "{input}");
        assert!(shell.shell_selection.is_none(), "{input}");
        assert_eq!(shell.view(0).input.pressed_id, 0, "{input}");
        assert!(!shell.workers.has_jobs_in_flight(), "{input}");
        assert_eq!(shell.devtools.timings.guest_fuel.instructions, 0, "{input}");
    };
    move_pointer_to(shell, [on_button[0] + 1, on_button[1]]);
    check(shell, buffers, "a pointer move");
    press_left(shell);
    release_left(shell);
    check(shell, buffers, "a click");
    shell.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), Instant::now());
    check(shell, buffers, "the wheel");
    shell.move_keyboard_focus(false);
    check(shell, buffers, "Tab");
    let enter = Key::Named(NamedKey::Enter);
    let code = PhysicalKey::Code(KeyCode::Enter);
    assert_ne!(shell.apply_focused_control_key(code, &enter, None, false, [1280, 800]), Some(true));
    assert!(!shell.send_key_press(0, code, &enter, None, false));
    check(shell, buffers, "Enter");
    shell.select_all_text();
    check(shell, buffers, "Ctrl+A");
}

fn check_disabled_reset_wakes_no_guest(shell: &mut Shell, buffers: &mut FrameBuffers) {
    let reset = find_text_center(shell.view(0), "Reset");
    assert_eq!(shell.view(0).find_hot_id(reset[0], reset[1]), DISABLED_ID);
    move_pointer_to(shell, reset);
    buffers.draw(shell);
    wait_for_arrivals(shell);
    buffers.draw(shell);
    press_left(shell);
    let input = &shell.view(0).input;
    assert_eq!((input.pending_click, input.pressed_id), (None, 0));
    release_left(shell);
    assert!(!buffers.draw_and_detect_render(shell));
    assert!(!shell.workers.has_jobs_in_flight());
    assert_eq!(read_count(shell.view(0)), Some("0"));
}

fn check_runs_no_guest(shell: &mut Shell, buffers: &mut FrameBuffers) {
    assert!(shell.view(0).guest().is_none());
    for _ in 0..CACHE_IDLE_FRAMES {
        assert!(!buffers.draw_and_detect_render(shell));
    }
    assert!(!shell.workers.has_jobs_in_flight());
}

fn read_banner(shell: &Shell) -> Option<String> {
    shell.view(0).build_banner().map(|banner| banner.text)
}

fn count_stops(view: &View) -> u32 {
    (view.console().lines().iter())
        .filter(|line| line.text.starts_with(STOPPED_LINE))
        .map(|line| line.count)
        .sum()
}

fn read_count(view: &View) -> Option<&str> {
    let solver = view.solver();
    (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .filter(|text| !text.is_empty())
        .skip_while(|&text| text != "Counter")
        .nth(1)
}

fn find_text_center(view: &View, text: &str) -> [i32; 2] {
    let solver = view.solver();
    let index = (0..solver.elements().len())
        .find(|&index| solver.element_text(index) == text)
        .unwrap_or_else(|| panic!("the view shows {text}"));
    let rect = solver.node_rect(index);
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}
