use sha2::{Digest, Sha256};

use nak_abi::queue::CQE_OUTCOME_OK;
use nak_pack::asset_index::{AssetEntry, encode_asset_index};

use super::*;
use crate::bundle::read_bundle_app;

const NOTE_PATH: &str = "/notes.txt";
const NOTE: &[u8] = b"a note of the bundled app";
const NOTE_RECV_BYTES: u32 = 1024;
const RUNTIME_BYTES: usize = 777;
const MAX_NOTE_ANSWERS: usize = 8;

// Catches a bundle whose Reload or step Back after a fault reads the file of the program again, which a rename or a
// replacement of that file breaks, opens a failure page or another app, or lands on another route, and a guest whose
// query for an asset the renamed file no longer answers
#[test]
fn a_bundle_after_a_fault_comes_back_from_memory_on_reload_and_back_with_its_file_renamed() {
    let dir = TempDir::create("shell-bundle-fault");
    let exe = dir.path.join("app.exe");
    let mut shell = open_bundle(&exe, &build_note_guest());
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_reads_its_note(&mut shell, &mut buffers);
    let second = GuestAddress::Bundle {
        route: "/second".to_owned(),
    };
    shell.navigate(0, Navigation::Follow(second.clone()), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).guest().map(Guest::address), Some(&second));
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    fs::rename(&exe, dir.path.join("app.old")).unwrap();

    shell.reload_view(0, 1280, 800);
    assert_runs_from_memory(&mut shell, &mut buffers, &second);
    assert_reads_its_note(&mut shell, &mut buffers);
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    shell.navigate(0, Navigation::Back, 1280, 800);
    let first = GuestAddress::Bundle {
        route: ROOT_ROUTE.to_owned(),
    };
    assert_runs_from_memory(&mut shell, &mut buffers, &first);
    assert_reads_its_note(&mut shell, &mut buffers);
}

// Catches a bundle whose F12 opens the DevTools without `--devtools`, one whose F12 does not open them with the flag, a
// refused F12 that takes Back and Forward with it, and an F12 under pointer capture that skips the captured guest while
// the DevTools stay closed
#[test]
fn f12_opens_the_devtools_of_a_bundle_only_with_its_flag() {
    let dir = TempDir::create("shell-bundle-devtools");
    for allows_devtools in [false, true] {
        let mut shell = open_bundle(
            &dir.path.join(format!("app-{allows_devtools}.exe")),
            &counted_loop_image(1),
        );
        shell.set_devtools_allowed(allows_devtools);
        let devtools = shell.find_action_id(ShellAction::DevTools);
        assert_eq!(devtools, allows_devtools.then_some(DEVTOOLS));
        if let Some(id) = devtools {
            shell.apply_shell_action(id, 1280, 800);
        }
        assert_eq!(shell.devtools.visible, allows_devtools);
        let steps = [ShellAction::Back, ShellAction::Forward];
        assert!(steps.into_iter().all(|action| shell.find_action_id(action).is_some()));
    }

    let files = GuestFiles::write("bundle_f12_capture", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    let f12 = Key::Named(NamedKey::F12);
    for allows_devtools in [false, true] {
        shell.set_devtools_allowed(allows_devtools);
        assert!(shell.capture().is_some());
        assert_eq!(shell.keeps_key_in_capture(&f12), !allows_devtools);
        assert!(shell.keeps_key_in_capture(&Key::Named(NamedKey::Escape)));
    }
}

// Catches a bundle that leaves its app for another address, opens a tab, takes a dropped file, loses Forward after
// Back, or keeps a link of the web or of mail from the handler of the system
#[test]
fn a_bundle_follows_its_routes_and_hands_web_and_mail_links_to_the_system() {
    let dir = TempDir::create("shell-bundle-links");
    let mut shell = open_bundle(&dir.path.join("app.exe"), &counted_loop_image(1));
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let bundle = |route: &str| GuestAddress::Bundle {
        route: route.to_owned(),
    };
    let read_address = |shell: &Shell| shell.view(0).guest().map(Guest::address).cloned();
    shell.follow_link_target(0, Ok("/about".to_owned()), LinkOpening::Here, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_address(&shell), Some(bundle("/about")));
    let serial = shell.view(0).serial();
    for (target, opening) in [
        ("/gallery", LinkOpening::BackgroundTab),
        ("nak://example.org/app", LinkOpening::Here),
        ("nak:/chat", LinkOpening::Here),
    ] {
        shell.follow_link_target(0, Ok(target.to_owned()), opening, 1280, 800);
        assert_eq!(shell.view(0).serial(), serial, "{target}");
        assert_eq!((shell.tabs.len(), shell.tab().views.len()), (1, 1), "{target}");
        assert!(shell.pending_external.is_none(), "{target}");
    }
    let lines = shell.view(0).console().lines();
    let refused: u64 = (lines.iter())
        .filter(|line| line.text == APP_MODE_REFUSAL_LINE)
        .map(|line| u64::from(line.count))
        .sum();
    assert_eq!(refused, 2, "{lines:?}");
    assert!(
        (lines.iter()).any(|line| line.text.contains("a bundled app does not have one")),
        "{lines:?}"
    );
    for url in ["https://example.org/page", "mailto:a@example.org"] {
        shell.follow_link_target(0, Ok(url.to_owned()), LinkOpening::Here, 1280, 800);
        assert_eq!(
            shell.pending_external.take().map(|pending| pending.url),
            Some(url.to_owned())
        );
    }
    let dropped = dir.path.join("other.nak");
    fs::write(&dropped, counted_loop_image(1)).unwrap();
    shell.open_dropped_file(&dropped, 1280, 800);
    assert_eq!(shell.view(0).serial(), serial);
    assert_eq!(read_address(&shell), Some(bundle("/about")));

    shell.navigate(0, Navigation::Back, 1280, 800);
    assert_runs_from_memory(&mut shell, &mut buffers, &bundle(ROOT_ROUTE));
    shell.navigate(0, Navigation::Forward, 1280, 800);
    assert_runs_from_memory(&mut shell, &mut buffers, &bundle("/about"));
}

fn open_bundle(exe: &Path, guest: &[u8]) -> Shell {
    let index = encode_asset_index(&[AssetEntry {
        path: NOTE_PATH,
        len: NOTE.len() as u64,
        sha256: Sha256::digest(NOTE).into(),
        size: [0, 0],
    }])
    .unwrap();
    let image = add_asset_index_record(guest, &index);
    let payload = [&image[..], &index, NOTE].concat();
    fs::write(exe, [&vec![0x90; RUNTIME_BYTES][..], &payload].concat()).unwrap();
    let app = read_bundle_app(File::open(exe).unwrap(), RUNTIME_BYTES as u64, payload.len() as u64).unwrap();
    let mut shell = Shell::open_local(|net| {
        net.local_files().hold_bundle(Arc::new(app));
        View::open_bundle(ROOT_ROUTE, net)
    })
    .unwrap();
    shell.lock_to_app();
    shell.render_opening_frame(1280, 800);
    shell
}

fn build_note_guest() -> Vec<u8> {
    build_requesting_frame_image(NOTE_PATH.as_bytes(), |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: NOTE_PATH.len() as u32,
            recv_offset: heap,
            recv_len: NOTE_RECV_BYTES,
            ..build_request(OP_QUERY, 1)
        }]
    })
}

fn assert_runs_from_memory(shell: &mut Shell, buffers: &mut FrameBuffers, address: &GuestAddress) {
    for _ in 0..MAX_FAULT_DRAWS {
        buffers.draw(shell);
        wait_for_arrivals(shell);
    }
    let view = shell.view(0);
    assert_eq!(view.guest().map(Guest::address), Some(address));
    assert!(view.is_running() && !view.is_stopped(), "{address:?}");
    assert_eq!(shell.tabs.len(), 1);
}

fn assert_reads_its_note(shell: &mut Shell, buffers: &mut FrameBuffers) {
    let held = HeldLoads::take_from(shell);
    for _ in 0..MAX_NOTE_ANSWERS {
        let answer = held
            .fetched
            .recv_timeout(LOAD_WAIT)
            .expect("the file of the bundle answers");
        held.handed.send(answer).unwrap();
        shell.apply_loads(1280, 800);
        buffers.draw(shell);
        wait_for_arrivals(shell);
        let rows = shell.view(0).guest().expect("the bundle runs").requests().rows();
        let has_note = (rows.iter())
            .any(|row| (row.path.as_str(), row.outcome, row.bytes) == (NOTE_PATH, CQE_OUTCOME_OK, NOTE.len() as u64));
        if has_note {
            shell.loads = held.fetched;
            return;
        }
    }
    panic!("the guest of the bundle does not get its note");
}
