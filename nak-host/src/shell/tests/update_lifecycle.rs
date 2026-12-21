use miniz_oxide::deflate::compress_to_vec_zlib;
use nak_abi::delegation::NO_EXPIRATION_SECS;
use nak_abi::update::{ReleaseVersion, UpdateEndorsement};
use nak_pack::{UpdateFile, build_endorsement, build_unsigned_update, derive_pubkey, sign_update_manifest};

use super::*;
use crate::APP_VERSION;
use crate::os::install::{Installation, lock_exe};
use crate::update::tests::MemoryReleases;
use crate::update::{InstallActivity, ReleaseSource, UpdateCard, UpdateState};

const D1: [u8; 32] = [0x31; 32];
const D2: [u8; 32] = [0x32; 32];
const COLD: [u8; 32] = [0x3C; 32];
const MAINTAINER: [u8; 32] = [0x3D; 32];
const STRANGER: [u8; 32] = [0x37; 32];
const TRIPLE: &str = "x86_64-pc-windows-msvc";
const MANIFEST_URL: &str = "https://github.com/nak-labs/nak/releases/latest/download/update-v1";
const STATE_FILE: &str = "update.state";
const SETTINGS_FILE: &str = "settings.cfg";
const OLD_EXE: &[u8] = b"the bytes of the running nak";
const NEW_EXE: &[u8] = b"the bytes of the next nak, which the swap puts in place";
const NEWER_ITEM: &str = "An item of the newer release";
const PREVIOUS_ITEM: &str = "An item of an older release";
const PREVIOUS: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 0,
    patch: 0,
};
const CHECK_FOR_UPDATES: u64 = id("updates_check_now");
const CHECK_UPDATES_TOGGLE: u64 = id("updates_check_daily");
const INSTALL_UPDATE: u64 = id("updates_install");
const RESTART: u64 = id("updates_restart");
const OPEN_RELEASE_PAGE: u64 = id("updates_open_release_page");
const DAY_SECS: u64 = 24 * 60 * 60;
#[cfg(windows)]
const LEFTOVER_NAME: &str = "nak.exe.old";
#[cfg(not(windows))]
const LEFTOVER_NAME: &str = ".nak.new";
const CHECK_ONLY: Controls = Controls {
    install: false,
    release_page: false,
    check: true,
};
const INSTALL_AND_CHECK: Controls = Controls {
    install: true,
    release_page: false,
    check: true,
};
const RELEASE_PAGE_AND_CHECK: Controls = Controls {
    install: false,
    release_page: true,
    check: true,
};

// Catches a page without the dot, the changelog or the Install of a verified newer release, a Menu button or Updates
// item without the dot, an Updates item that opens another page, a swap that leaves the old exe, a state without the
// installed version, a Restart that closes the window or loses its button when the new nak does not start, and a second
// window that keeps offering the install after the first one swapped the exe
#[test]
fn an_update_by_the_daily_key_lights_the_dot_installs_and_reaches_a_second_window_on_focus() {
    let running = read_running();
    let newer = find_next_minor(running);
    let place = Place::create("update-lifecycle-install");
    let releases = MemoryReleases::new(&[
        (MANIFEST_URL, build_manifest(&D1, newer, None, Some(read_now()))),
        (&build_binary_url(newer), compress_to_vec_zlib(NEW_EXE, 6)),
    ]);
    let keys = build_keys(&[D1, COLD], &[]);
    let mut first = place.start_window(&keys, &releases, Automatic::Off);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut first);
    assert_eq!(count_update_dots(&mut first, &mut buffers), [0, 0]);
    click_view_element(&mut first, &mut buffers, CHECK_FOR_UPDATES);
    wait_for_jobs(&mut first);
    let update = &first.settings.update;
    let available = UpdateCard::Available {
        version: newer,
        can_install: true,
    };
    assert_eq!((&update.card, &update.error), (&available, &None), "{update:?}");
    buffers.draw(&mut first);
    let texts = read_page_texts(first.view(0));
    assert!(texts.iter().any(|text| text == NEWER_ITEM), "{texts:?}");
    assert!(!texts.iter().any(|text| text == PREVIOUS_ITEM), "{texts:?}");
    assert_eq!(count_update_dots(&mut first, &mut buffers), [1, 1]);

    let mut second = place.start_window(&keys, &releases, Automatic::Off);
    buffers.draw(&mut second);
    assert!(second.settings.update.has_dot());

    click_view_element(&mut first, &mut buffers, INSTALL_UPDATE);
    wait_for_jobs(&mut first);
    let update = &first.settings.update;
    let installed = UpdateCard::Installed { version: newer };
    assert_eq!(
        (&update.card, &update.install),
        (&installed, &InstallActivity::Idle),
        "{update:?}"
    );
    assert_eq!(fs::read(&place.exe).unwrap(), NEW_EXE);
    assert_eq!(count_update_dots(&mut first, &mut buffers), [0, 0]);
    let stored = place.read_state();
    assert_eq!(stored.installed.map(|installed| installed.version), Some(newer));

    // The bytes of this test are no program, so the new nak does not start and the window stays with Restart
    click_view_element(&mut first, &mut buffers, RESTART);
    assert!(!first.exit_requested);
    buffers.draw(&mut first);
    let texts = read_page_texts(first.view(0));
    assert!(texts.iter().any(|text| text.starts_with("cannot start ")), "{texts:?}");
    assert!(has_view_element(first.view(0), RESTART));

    assert!(second.settings.update.has_dot());
    assert!(second.refresh_settings());
    assert_eq!(second.settings.update.card, installed);
    assert!(!second.settings.update.has_dot());
    assert_eq!(
        releases.take_requests(),
        [MANIFEST_URL.to_owned(), build_binary_url(newer)]
    );

    second.apply_shell_action(MENU, 1280, 800);
    buffers.draw(&mut second);
    second.apply_shell_action(OPEN_UPDATES, 1280, 800);
    assert_eq!(second.tabs.len(), 2);
    assert_eq!(second.active_view().format_address(), "about:updates");
}

// Catches a manifest of an unknown key that lights the dot or draws an Install or a page of GitHub that its signer
// wrote, a redirect to http that the check follows, and a check that fails or meets an unknown key and leaves no Check
// for updates to try again
#[test]
fn an_unknown_key_and_a_failed_check_leave_the_exe_and_a_check_that_tries_again() {
    let newer = find_next_minor(read_running());
    let keys = build_keys(&[D1], &[]);
    let mut buffers = FrameBuffers::new();

    let place = Place::create("update-lifecycle-stranger");
    let releases = MemoryReleases::new(&[(MANIFEST_URL, build_manifest(&STRANGER, newer, None, None))]);
    let mut window = place.start_window(&keys, &releases, Automatic::Off);
    check_now(&mut window);
    let update = &window.settings.update;
    assert_eq!(update.card, UpdateCard::Current, "{update:?}");
    assert!(!update.has_dot());
    assert!(update.error.is_some());
    assert_eq!(read_controls(&mut window, &mut buffers), CHECK_ONLY);
    let texts = read_page_texts(window.view(0));
    assert!(
        !texts.iter().any(|text| text == "Install" || text == "Installing..."),
        "{texts:?}"
    );
    click_view_element(&mut window, &mut buffers, CHECK_FOR_UPDATES);
    wait_for_jobs(&mut window);
    assert_eq!(window.settings.update.card, UpdateCard::Current);
    assert_eq!(read_controls(&mut window, &mut buffers), CHECK_ONLY);
    assert_eq!(releases.take_requests(), [MANIFEST_URL, MANIFEST_URL]);
    assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);

    let place = Place::create("update-lifecycle-http");
    let redirect = b"HTTP/1.1 302 Found\r\nLocation: http://github.com/update-v1\r\nContent-Length: 0\r\n\r\n".to_vec();
    let releases = MemoryReleases::from_responses(&[(MANIFEST_URL, redirect)]);
    let mut window = place.start_window(&keys, &releases, Automatic::Off);
    check_now(&mut window);
    let update = &window.settings.update;
    assert_eq!(update.card, UpdateCard::Current, "{update:?}");
    assert!(update.error.is_some());
    assert_eq!(releases.take_requests(), [MANIFEST_URL]);
    assert_eq!(read_controls(&mut window, &mut buffers), CHECK_ONLY);
    releases.set_body(MANIFEST_URL, &build_manifest(&D1, newer, None, None));
    click_view_element(&mut window, &mut buffers, CHECK_FOR_UPDATES);
    wait_for_jobs(&mut window);
    let update = &window.settings.update;
    let available = UpdateCard::Available {
        version: newer,
        can_install: true,
    };
    assert_eq!((&update.card, &update.error), (&available, &None), "{update:?}");
    assert_eq!(read_controls(&mut window, &mut buffers), INSTALL_AND_CHECK);
    assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);
}

// Catches a download that differs from the signed target and leaves Install on, so every click downloads the same
// bytes, one that leaves no way to its release on GitHub, an install that inflates the bytes before their hash is
// checked or replaces the exe, and an Install or an error line that a newer manifest with another target leaves as
// they were
#[test]
fn a_download_that_differs_from_the_signed_target_keeps_install_off_until_another_manifest() {
    let newer = find_next_minor(read_running());
    let next = find_next_minor(newer);
    let keys = build_keys(&[D1], &[]);
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    let binary_url = build_binary_url(newer);
    let mut buffers = FrameBuffers::new();
    for (name, asset, error) in [
        (
            "hash",
            vec![0xFF; zlib.len()],
            "downloaded file does not match its signed SHA-256",
        ),
        (
            "size",
            zlib[..zlib.len() - 1].to_vec(),
            "downloaded file size does not match the signed manifest",
        ),
    ] {
        let place = Place::create(&format!("update-lifecycle-{name}"));
        let manifest = build_manifest_of(&D1, newer, &zlib, None, None);
        let releases = MemoryReleases::new(&[(MANIFEST_URL, manifest), (&binary_url, asset)]);
        let mut window = place.start_window(&keys, &releases, Automatic::Off);
        check_now(&mut window);
        buffers.draw(&mut window);
        click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
        wait_for_jobs(&mut window);
        assert_eq!(
            read_controls(&mut window, &mut buffers),
            RELEASE_PAGE_AND_CHECK,
            "{name}"
        );
        let texts = read_page_texts(window.view(0));
        assert!(texts.iter().any(|text| text == error), "{texts:?}");
        assert!(!window.updater.install_update());
        click_view_element(&mut window, &mut buffers, CHECK_FOR_UPDATES);
        wait_for_jobs(&mut window);
        assert_eq!(
            read_controls(&mut window, &mut buffers),
            RELEASE_PAGE_AND_CHECK,
            "{name}"
        );
        assert_eq!(
            releases.take_requests(),
            [MANIFEST_URL, binary_url.as_str(), MANIFEST_URL]
        );
        assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);
        assert_eq!(place.read_state().installed, None);

        releases.set_body(MANIFEST_URL, &build_manifest_of(&D1, next, &zlib, None, None));
        releases.set_body(&build_binary_url(next), &zlib);
        click_view_element(&mut window, &mut buffers, CHECK_FOR_UPDATES);
        wait_for_jobs(&mut window);
        assert_eq!(read_controls(&mut window, &mut buffers), INSTALL_AND_CHECK, "{name}");
        let texts = read_page_texts(window.view(0));
        assert!(!texts.iter().any(|text| text == error), "{texts:?}");
        click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
        wait_for_jobs(&mut window);
        assert_eq!(window.settings.update.card, UpdateCard::Installed { version: next });
        assert_eq!(fs::read(&place.exe).unwrap(), NEW_EXE);
    }
}

// Catches a failure that a retry can pass, a server that answers 503 or a lock that another window holds, which turns
// Install off, and a next click that does not install once the server answers or the lock is free
#[test]
fn a_server_failure_or_a_held_lock_leaves_install_on_and_the_next_click_installs() {
    let newer = find_next_minor(read_running());
    let keys = build_keys(&[D1], &[]);
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    let manifest = build_manifest_of(&D1, newer, &zlib, None, None);
    let binary_url = build_binary_url(newer);
    let installed = UpdateCard::Installed { version: newer };
    let mut buffers = FrameBuffers::new();

    let place = Place::create("update-lifecycle-unavailable");
    let manifest_response = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", manifest.len()).as_bytes(),
        &manifest,
    ]
    .concat();
    let unavailable = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n".to_vec();
    let releases = MemoryReleases::from_responses(&[(MANIFEST_URL, manifest_response), (&binary_url, unavailable)]);
    let mut window = place.start_window(&keys, &releases, Automatic::Off);
    check_now(&mut window);
    buffers.draw(&mut window);
    click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
    wait_for_jobs(&mut window);
    assert_eq!(read_controls(&mut window, &mut buffers), INSTALL_AND_CHECK);
    let texts = read_page_texts(window.view(0));
    assert!(texts.iter().any(|text| text == "server returned HTTP 503"), "{texts:?}");
    assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);
    releases.set_body(&binary_url, &zlib);
    click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
    wait_for_jobs(&mut window);
    assert_eq!(window.settings.update.card, installed);
    assert_eq!(fs::read(&place.exe).unwrap(), NEW_EXE);

    let place = Place::create("update-lifecycle-held");
    let releases = MemoryReleases::new(&[(MANIFEST_URL, manifest), (&binary_url, zlib)]);
    let mut window = place.start_window(&keys, &releases, Automatic::Off);
    check_now(&mut window);
    let lock = lock_exe(&place.exe).unwrap().unwrap();
    for _ in 0..2 {
        buffers.draw(&mut window);
        click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
        wait_for_jobs(&mut window);
        assert_eq!(window.settings.update.install, InstallActivity::Held);
        assert_eq!(read_controls(&mut window, &mut buffers), INSTALL_AND_CHECK);
        assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);
    }
    drop(lock);
    click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
    wait_for_jobs(&mut window);
    assert_eq!(window.settings.update.card, installed);
    assert_eq!(fs::read(&place.exe).unwrap(), NEW_EXE);
}

// Catches a client that skipped the release of a key change and refuses the next daily key, a clock that cannot be read
// refusing an endorsement without an end, a revoked key that still installs through its endorsement, a maintainer key
// that outlives its end, and an endorsed key that endorses another
#[test]
fn endorsements_carry_a_key_change_and_a_maintainer_key_and_the_revoked_list_and_the_end_refuse_them() {
    let newer = find_next_minor(read_running());
    let now = read_now();
    let compiled = [D1, COLD];
    let rows = [
        (
            D2,
            build_endorsement(&COLD, &derive_pubkey(&D2), NO_EXPIRATION_SECS),
            &[][..],
            Some(now),
            true,
        ),
        (
            D2,
            build_endorsement(&COLD, &derive_pubkey(&D2), NO_EXPIRATION_SECS),
            &[][..],
            None,
            true,
        ),
        (
            D2,
            build_endorsement(&COLD, &derive_pubkey(&D2), NO_EXPIRATION_SECS),
            &[D2][..],
            Some(now),
            false,
        ),
        (
            MAINTAINER,
            build_endorsement(&D1, &derive_pubkey(&MAINTAINER), now + DAY_SECS),
            &[][..],
            Some(now),
            true,
        ),
        (
            MAINTAINER,
            build_endorsement(&D1, &derive_pubkey(&MAINTAINER), now - DAY_SECS),
            &[][..],
            Some(now),
            false,
        ),
        (
            MAINTAINER,
            build_endorsement(&D2, &derive_pubkey(&MAINTAINER), NO_EXPIRATION_SECS),
            &[][..],
            Some(now),
            false,
        ),
    ];
    for (row, (signer, endorsement, revoked, now_secs, is_accepted)) in rows.into_iter().enumerate() {
        let place = Place::create(&format!("update-lifecycle-endorsement-{row}"));
        let signed_at = endorsement.not_after.min(now) - 1;
        let manifest = build_manifest(&signer, newer, Some(endorsement), Some(signed_at));
        let releases = MemoryReleases::new(&[(MANIFEST_URL, manifest)]);
        let mut window = place.start_window(&build_keys(&compiled, revoked), &releases, Automatic::Off);
        assert!(window.updater.check_now(now_secs));
        window.show_update_status();
        wait_for_jobs(&mut window);
        let update = &window.settings.update;
        assert_eq!(update.has_dot(), is_accepted, "row {row}: {update:?}");
        assert_eq!(update.error.is_none(), is_accepted, "row {row}: {update:?}");
    }
}

// Catches a Check for updates that a click presses before the answer of the first start, and an automatic check that
// writes update.state into a folder the person has not chosen yet
#[test]
fn the_updater_waits_for_the_answer_of_the_first_start() {
    let place = Place::create("update-lifecycle-first-run");
    let releases = MemoryReleases::new(&[]);
    let mut window = place.open_window(&build_keys(&[D1], &[]), &releases, Automatic::On);
    let home = place.data.path.join("home");
    window.settings.first_run = Some(FirstRun::new(place.data.path.clone(), home, false));
    window.finish_first_present();
    let update = &window.settings.update;
    assert!(!update.is_started && !update.is_checking, "{update:?}");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut window);
    assert!(!has_view_element(window.view(0), CHECK_FOR_UPDATES));
    assert!(!place.data.path.join(STATE_FILE).exists());

    window.settings.first_run = None;
    assert!(window.refresh_settings());
    assert!(window.settings.update.is_checking, "{:?}", window.settings.update);
    wait_for_jobs(&mut window);
    assert!(place.data.path.join(STATE_FILE).exists());
    buffers.draw(&mut window);
    assert!(has_view_element(window.view(0), CHECK_FOR_UPDATES));
}

// Catches a daily toggle that does not reach settings.cfg, and one that turns the check on without the check that is due
// until the window loses and gains the focus again
#[test]
fn the_daily_toggle_writes_check_updates_and_turning_it_on_starts_the_check_that_is_due() {
    let place = Place::create("update-lifecycle-toggle");
    let settings_path = place.data.path.join(SETTINGS_FILE);
    fs::write(&settings_path, "check_updates=off\n").unwrap();
    let releases = MemoryReleases::new(&[]);
    let mut window = place.start_window(&build_keys(&[D1], &[]), &releases, Automatic::On);
    let update = &window.settings.update;
    assert!(!update.is_checking, "{update:?}");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut window);
    assert!(releases.take_requests().is_empty());

    // The check of a fast machine can end and reach the window inside the click, so its request is what the test reads
    click_view_element(&mut window, &mut buffers, CHECK_UPDATES_TOGGLE);
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), "check_updates=on\n");
    assert!(window.settings.values.checks_updates);
    wait_for_jobs(&mut window);
    assert_eq!(releases.take_requests().len(), 1, "{:?}", window.settings.update);
    assert!(place.data.path.join(STATE_FILE).exists());

    buffers.draw(&mut window);
    click_view_element(&mut window, &mut buffers, CHECK_UPDATES_TOGGLE);
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), "check_updates=off\n");
    assert!(!window.settings.values.checks_updates);
}

// Catches a start that cleans the install folder of this machine and leaves the leftovers of the copy its policy names
#[test]
fn the_cleanup_at_start_removes_the_leftovers_beside_the_installed_exe_of_the_policy() {
    let place = Place::create("update-lifecycle-leftovers");
    let leftover = place.exe.with_file_name(LEFTOVER_NAME);
    fs::write(&leftover, OLD_EXE).unwrap();
    let releases = MemoryReleases::new(&[]);
    let mut window = place.start_window(&build_keys(&[D1], &[]), &releases, Automatic::On);
    window.updater.wait_for_startup_tasks();
    wait_for_jobs(&mut window);
    assert!(!leftover.exists());
    assert_eq!(fs::read(&place.exe).unwrap(), OLD_EXE);
}

// Catches the start of a copy that is not installed, which put the lock file of nak into a folder of programs that
// holds no nak, such as ~/.local/bin on Linux
#[test]
fn a_start_of_a_copy_that_is_not_installed_leaves_the_install_folder_as_it_was() {
    let place = Place::create("update-lifecycle-not-installed");
    fs::remove_file(&place.exe).unwrap();
    let bin = place.exe.parent().unwrap().to_path_buf();
    fs::write(bin.join("another-tool"), "a program of another project").unwrap();
    let releases = MemoryReleases::new(&[]);
    let mut window = place.start_window(&build_keys(&[D1], &[]), &releases, Automatic::On);
    window.updater.wait_for_startup_tasks();
    wait_for_jobs(&mut window);
    assert_eq!(list_names(&bin), ["another-tool"]);
}

// Catches an Install click in a window left open across an uninstall, which wrote nak back into the install folder
// with no shortcut and no entry in the installed apps, or left its lock file there
#[test]
fn an_install_click_after_an_uninstall_leaves_the_copy_uninstalled() {
    let newer = find_next_minor(read_running());
    let place = Place::create("update-lifecycle-uninstalled");
    let releases = MemoryReleases::new(&[
        (MANIFEST_URL, build_manifest(&D1, newer, None, Some(read_now()))),
        (&build_binary_url(newer), compress_to_vec_zlib(NEW_EXE, 6)),
    ]);
    let mut window = place.start_window(&build_keys(&[D1], &[]), &releases, Automatic::Off);
    check_now(&mut window);
    assert!(window.settings.update.offers_install());
    let bin = place.exe.parent().unwrap().to_path_buf();
    fs::remove_file(&place.exe).unwrap();
    window.refresh_settings();
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut window);
    click_view_element(&mut window, &mut buffers, INSTALL_UPDATE);
    wait_for_jobs(&mut window);
    assert_eq!(list_names(&bin), Vec::<String>::new());
    assert_eq!(releases.take_requests(), [MANIFEST_URL]);
    assert!(
        !window.settings.update.can_start_install(),
        "{:?}",
        window.settings.update
    );
}

// Catches a window that stays on the nak-data folder another window moved to the computer, and a check of that window
// that makes the folder again beside the program, where the next start finds it first
#[test]
fn a_move_in_one_window_and_a_focus_of_another_leave_nak_data_removed() {
    let root = TempDir::create("update-lifecycle-move-focus");
    let program = root.path.join("program");
    let home = root.path.join("home");
    let portable = build_portable_dir(&program);
    fs::create_dir_all(&portable).unwrap();
    fs::write(portable.join(SETTINGS_FILE), "wheel_lines=7\n").unwrap();
    let releases = MemoryReleases::new(&[]);
    let keys = build_keys(&[D1], &[]);
    let exe = root.path.join("install").join("nak.exe");
    let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
    let open = || {
        let mut settings = SettingsState::read(Settings::default(), Some(find()));
        settings.move_target = find_move_target(&find(), Some(&program), Some(&home));
        let mut shell = Shell::new(View::from_page(HostPage::Settings));
        let source = Arc::clone(&releases) as Arc<dyn ReleaseSource>;
        shell.updater = Updater::new(shell.clone_wake(), keys.clone(), source);
        shell.fonts = HostFonts::with_empty_system();
        shell.set_settings(settings);
        shell.set_update_policy(UpdatePolicy {
            target: Some(TRIPLE),
            running: Some(read_running()),
            installation: Installation::NotInstalled { exe: exe.clone() },
            checks_automatically: true,
            restart_args: Vec::new(),
        });
        shell.render_opening_frame(1280, 800);
        shell.finish_first_present();
        wait_for_jobs(&mut shell);
        shell
    };
    let mut first = open();
    let mut second = open();
    assert!(portable.join(STATE_FILE).exists());
    second.apply_settings_action(0, SettingsAction::MoveDataDir, 1280, 800);
    assert!(!portable.exists());
    first.refresh_settings();
    first.check_updates_if_due();
    wait_for_jobs(&mut first);
    assert!(!portable.exists(), "{:?}", list_names(&portable));
    let home_data = build_home_data_dir(&home);
    assert_eq!(first.settings.data_dir.as_ref().map(|dir| &dir.path), Some(&home_data));
    assert_eq!(first.pins.dir(), Some(home_data.as_path()));
    assert!(matches!(first.settings.values.scroll.wheel_step, WheelStep::Lines(7)));
}

#[derive(Copy, Clone, PartialEq)]
enum Automatic {
    On,
    Off,
}

// The controls of the card that a click acts on, Install and Check for updates when enabled
#[derive(Debug, PartialEq)]
struct Controls {
    install: bool,
    release_page: bool,
    check: bool,
}

struct Place {
    data: TempDir,
    _install: TempDir,
    exe: PathBuf,
}

impl Place {
    fn create(name: &str) -> Self {
        let data = TempDir::create(&format!("{name}-data"));
        let install = TempDir::create(&format!("{name}-install"));
        let exe = install.path.join("nak.exe");
        fs::write(&exe, OLD_EXE).unwrap();
        Self {
            data,
            _install: install,
            exe,
        }
    }

    fn start_window(&self, keys: &TrustedKeys, releases: &Arc<MemoryReleases>, automatic: Automatic) -> Shell {
        let mut shell = self.open_window(keys, releases, automatic);
        shell.finish_first_present();
        assert!(shell.settings.update.is_started);
        shell
    }

    // An automatic window runs as a copy that is not installed, since the start of an installed copy writes the
    // version into the apps entry of this machine
    fn open_window(&self, keys: &TrustedKeys, releases: &Arc<MemoryReleases>, automatic: Automatic) -> Shell {
        let mut shell = Shell::new(View::from_page(HostPage::Updates));
        let source = Arc::clone(releases) as Arc<dyn ReleaseSource>;
        shell.updater = Updater::new(shell.clone_wake(), keys.clone(), source);
        shell.fonts = HostFonts::with_empty_system();
        let installation = match automatic {
            Automatic::On => Installation::NotInstalled { exe: self.exe.clone() },
            Automatic::Off => Installation::ThisCopy { exe: self.exe.clone() },
        };
        let mut settings = read_temp_settings(&self.data, Settings::default());
        settings.installation = installation.clone();
        shell.set_settings(settings);
        shell.set_update_policy(UpdatePolicy {
            target: Some(TRIPLE),
            running: Some(read_running()),
            installation,
            checks_automatically: automatic == Automatic::On,
            restart_args: Vec::new(),
        });
        shell.render_opening_frame(1280, 800);
        shell
    }

    fn read_state(&self) -> UpdateState {
        UpdateState::parse(&fs::read(self.data.path.join(STATE_FILE)).unwrap()).unwrap()
    }
}

fn read_running() -> ReleaseVersion {
    ReleaseVersion::parse(APP_VERSION).unwrap()
}

fn read_now() -> u64 {
    read_unix_secs().unwrap()
}

fn find_next_minor(version: ReleaseVersion) -> ReleaseVersion {
    ReleaseVersion {
        minor: version.minor + 1,
        ..version
    }
}

fn build_keys(compiled: &[[u8; 32]], revoked: &[[u8; 32]]) -> TrustedKeys {
    TrustedKeys {
        compiled: compiled.iter().map(derive_pubkey).collect(),
        revoked: revoked.iter().map(derive_pubkey).collect(),
    }
}

fn build_manifest(
    seed: &[u8; 32],
    version: ReleaseVersion,
    endorsement: Option<UpdateEndorsement>,
    signed_at: Option<u64>,
) -> Vec<u8> {
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    build_manifest_of(seed, version, &zlib, endorsement, signed_at)
}

fn build_manifest_of(
    seed: &[u8; 32],
    version: ReleaseVersion,
    zlib: &[u8],
    endorsement: Option<UpdateEndorsement>,
    signed_at: Option<u64>,
) -> Vec<u8> {
    let changelog = format!(
        "## v{version} (2026-12-09)\n\n### Added\n\n- {NEWER_ITEM}\n\n## v{PREVIOUS} (2026-12-08)\n\n### Added\n\n- {PREVIOUS_ITEM}\n"
    );
    let file = UpdateFile { triple: TRIPLE, zlib };
    let unsigned = build_unsigned_update(version, &[file], &changelog, endorsement, signed_at).unwrap();
    sign_update_manifest(&unsigned, seed).unwrap()
}

fn build_binary_url(version: ReleaseVersion) -> String {
    format!("https://github.com/nak-labs/nak/releases/download/v{version}/nak-{TRIPLE}.zlib")
}

fn check_now(shell: &mut Shell) {
    assert!(shell.updater.check_now(read_unix_secs()));
    shell.show_update_status();
    wait_for_jobs(shell);
}

fn wait_for_jobs(shell: &mut Shell) {
    while shell.updater.is_busy() {
        if !shell.receive_updater_replies() {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn read_controls(shell: &mut Shell, buffers: &mut FrameBuffers) -> Controls {
    buffers.draw(shell);
    let view = shell.view(0);
    Controls {
        install: has_view_element(view, INSTALL_UPDATE),
        release_page: has_view_element(view, OPEN_RELEASE_PAGE),
        check: has_view_element(view, CHECK_FOR_UPDATES),
    }
}

fn read_page_texts(view: &View) -> Vec<String> {
    let solver = view.solver();
    (0..solver.elements().len())
        .map(|index| solver.element_text(index).to_owned())
        .collect()
}

fn list_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn count_update_dots(shell: &mut Shell, buffers: &mut FrameBuffers) -> [usize; 2] {
    shell.apply_shell_action(MENU, 1280, 800);
    buffers.draw(shell);
    let solver = &shell.shell_solver;
    let dots: Vec<NodeRect> = (0..solver.elements().len())
        .filter(|&index| solver.elements()[index].bg_color == solver.theme().palette.warning)
        .map(|index| solver.node_rect(index))
        .collect();
    let counts = [MENU, OPEN_UPDATES].map(|id| {
        let holder = find_shell_rect(shell, id).expect("the menu shows Updates");
        let holds = |dot: &&NodeRect| {
            holder.x <= dot.x
                && dot.x + dot.w <= holder.x + holder.w
                && holder.y <= dot.y
                && dot.y + dot.h <= holder.y + holder.h
        };
        dots.iter().filter(holds).count()
    });
    shell.close_popover();
    buffers.draw(shell);
    counts
}
