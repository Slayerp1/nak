use std::path::Path;

use nak_pack::PackOptions;
use nak_pack::asset_index::build_folder_index;

use super::*;

const APP_WAIT: Duration = Duration::from_secs(20);
const POLL_WAIT: Duration = Duration::from_millis(5);

// Catches a failure page for a reload of the server that falls between the image of an app and its asset index, with a
// longer or a shorter index after it, a retry that takes the page on screen away from a Reload, and a client that asks a
// server whose index is always of another build again and again
#[test]
fn a_server_that_reloads_between_an_image_and_its_index_gives_the_new_app_and_a_second_time_the_failure() {
    build_guests();
    let dir = TempDir::create("shell-server-reload");
    let mut build = 0;
    write_build(&dir.path, build);
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let remote = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let mut shell = Shell::open_remote(remote, None);
    let (handed, loads) = mpsc::channel();
    let received = mem::replace(&mut shell.loads, loads);
    let mut buffers = FrameBuffers::new();
    // Runs a load whose first `reloads` images each meet a reload before the client reads them, and returns whether the
    // app of the last build shows its note, which the index of that build checks
    let mut run_load = |shell: &mut Shell, reloads: usize| {
        let last_build = build + reloads;
        let shown_note = format!("build {build}");
        let has_page = has_text(shell, &shown_note);
        let mut waits_for_index = false;
        let give_up = Instant::now() + APP_WAIT;
        while !has_text(shell, &format!("build {last_build}")) {
            assert!(Instant::now() < give_up, "the app or its failure comes");
            for result in received.try_iter() {
                if matches!(result.kind, NetEventKind::Load(_)) && build < last_build {
                    build += 1;
                    write_build(&dir.path, build);
                    server.reload();
                }
                waits_for_index = match result.kind {
                    NetEventKind::Load(_) => true,
                    NetEventKind::Call(_) => false,
                    _ => waits_for_index,
                };
                handed.send(result).unwrap();
            }
            shell.apply_loads(1280, 800);
            // The new app stays behind the page until its index answers, whatever its first frame takes
            if !waits_for_index {
                buffers.draw(shell);
            }
            if shell.view(0).is_stopped() {
                return false;
            }
            assert!(
                !has_page || has_text(shell, &shown_note) || has_text(shell, &format!("build {last_build}")),
                "the page of the running app stays until the new one"
            );
            thread::sleep(POLL_WAIT);
        }
        true
    };

    assert!(run_load(&mut shell, 1), "the first load of a tab");
    shell.reload_view(0, 1280, 800);
    assert!(run_load(&mut shell, 1), "a Reload over a running app");
    shell.reload_view(0, 1280, 800);
    assert!(!run_load(&mut shell, 2), "a second mismatch in a row fails the View");
    let banner = shell.view(0).build_banner().unwrap().text;
    assert!(banner.contains("it comes from another build"), "{banner}");
}

fn write_build(folder: &Path, serial: usize) {
    fs::create_dir_all(folder.join("data")).unwrap();
    fs::write(folder.join("data/note.txt"), format!("build {serial}")).unwrap();
    let extra = folder.join("data/extra.txt");
    if serial % 2 == 1 {
        fs::write(extra, "makes the index of every other build longer").unwrap();
    } else if serial > 0 {
        fs::remove_file(extra).unwrap();
    }
    let index = build_folder_index(folder).unwrap();
    let options = PackOptions {
        asset_index: Some(&index),
        ..PackOptions::default()
    };
    let packed = nak_pack::pack_with_options(&read_guest_elf("indexed_assets"), &TEST_KEY, options).unwrap();
    fs::write(folder.join("index.nak"), &packed.image).unwrap();
    fs::write(folder.join("index.nakidx"), &index).unwrap();
}

fn has_text(shell: &Shell, text: &str) -> bool {
    let solver = shell.view(0).solver();
    (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
}
