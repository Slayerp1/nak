use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Mutex;
use std::sync::mpsc::SyncSender;

use miniz_oxide::deflate::compress_to_vec_zlib;
use nak_pack::{UpdateFile, build_unsigned_update, derive_pubkey, sign_update_manifest};

use super::*;
use crate::data_dir::FILE_STAMP_BYTES;
use crate::data_dir::tests::TempDir;
use crate::net::HttpsUrl;
use crate::os::install::lock_exe;

const NOW: u64 = 1_800_000_000;
const DAY: u64 = CHECK_INTERVAL_SECS;
const HOUR: u64 = RETRY_INTERVAL_SECS;
const DAILY_KEY: [u8; 32] = [0x31; 32];
const STRANGER_KEY: [u8; 32] = [0x37; 32];
const TRIPLE: &str = "x86_64-pc-windows-msvc";
const MANIFEST_URL: &str = "https://github.com/nak-labs/nak/releases/latest/download/update-v1";
const NEW_EXE: &[u8] = b"the bytes of the next nak";
const RUNNING: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 2,
    patch: 0,
};
const OLDER: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 1,
    patch: 0,
};
const NEWER: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 3,
    patch: 0,
};
const NEWEST: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 4,
    patch: 0,
};
const DAILY_RELEASE_MANIFEST: &[u8] = include_bytes!("../../test-update/daily-0.0.0.bin");
const COLD_RELEASE_MANIFEST: &[u8] = include_bytes!("../../test-update/cold-0.0.0.bin");

/// The releases of GitHub from memory, whole HTTP responses by URL read through the framing and the redirects of the
/// program, 404 for any other URL.
pub(crate) struct MemoryReleases {
    responses: Mutex<HashMap<String, Vec<u8>>>,
    requests: Mutex<Vec<String>>,
}

impl MemoryReleases {
    pub(crate) fn new(bodies: &[(&str, Vec<u8>)]) -> Arc<Self> {
        let responses = bodies
            .iter()
            .map(|(url, body)| ((*url).to_owned(), build_ok_response(body)));
        Arc::new(Self {
            responses: Mutex::new(responses.collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn from_responses(responses: &[(&str, Vec<u8>)]) -> Arc<Self> {
        let responses = responses.iter().map(|(url, raw)| ((*url).to_owned(), raw.clone()));
        Arc::new(Self {
            responses: Mutex::new(responses.collect()),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn set_body(&self, url: &str, body: &[u8]) {
        self.responses
            .lock()
            .unwrap()
            .insert(url.to_owned(), build_ok_response(body));
    }

    pub(crate) fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    fn answer(&self, url: &HttpsUrl, _request: &[u8]) -> Result<Cursor<Vec<u8>>, FetchError> {
        let url = url.to_string();
        self.requests.lock().unwrap().push(url.clone());
        let response = match self.responses.lock().unwrap().get(&url) {
            Some(response) => response.clone(),
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        };
        Ok(Cursor::new(response))
    }
}

impl ReleaseSource for MemoryReleases {
    fn fetch_manifest(&self) -> Result<Vec<u8>, FetchError> {
        fetch::fetch_manifest(|url, request| self.answer(url, request), fetch::MANIFEST_URL)
    }

    fn download_target(&self, version: ReleaseVersion, target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError> {
        let open = |url: &HttpsUrl, request: &[u8]| self.answer(url, request);
        fetch::download_target(open, fetch::RELEASE_DOWNLOAD_URL, version, target)
    }
}

fn build_ok_response(body: &[u8]) -> Vec<u8> {
    [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(),
        body,
    ]
    .concat()
}

/// Releases from memory that answer each call only after the test sends a token, so the test orders the jobs.
struct HeldReleases {
    inner: Arc<MemoryReleases>,
    tokens: Mutex<Receiver<()>>,
}

impl HeldReleases {
    fn new(inner: &Arc<MemoryReleases>) -> (Arc<Self>, SyncSender<()>) {
        let (token_sender, tokens) = mpsc::sync_channel(4);
        let held = Arc::new(Self {
            inner: Arc::clone(inner),
            tokens: Mutex::new(tokens),
        });
        (held, token_sender)
    }
}

impl ReleaseSource for HeldReleases {
    fn fetch_manifest(&self) -> Result<Vec<u8>, FetchError> {
        self.tokens.lock().unwrap().recv().unwrap();
        self.inner.fetch_manifest()
    }

    fn download_target(&self, version: ReleaseVersion, target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError> {
        self.tokens.lock().unwrap().recv().unwrap();
        self.inner.download_target(version, target)
    }
}

fn build_keys() -> TrustedKeys {
    TrustedKeys {
        compiled: vec![derive_pubkey(&DAILY_KEY)],
        revoked: Vec::new(),
    }
}

fn build_manifest(seed: &[u8; 32], version: ReleaseVersion) -> Vec<u8> {
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    let file = UpdateFile {
        triple: TRIPLE,
        zlib: &zlib,
    };
    let changelog = format!("## v{version} (2026-12-08)\n\n### Added\n\n- In-app updates\n");
    let unsigned = build_unsigned_update(version, &[file], &changelog, None, Some(NOW)).unwrap();
    sign_update_manifest(&unsigned, seed).unwrap()
}

fn build_binary_url(version: ReleaseVersion) -> String {
    format!("https://github.com/nak-labs/nak/releases/download/v{version}/nak-{TRIPLE}.zlib")
}

fn build_policy(installation: Installation) -> UpdatePolicy {
    UpdatePolicy {
        target: Some(TRIPLE),
        running: Some(RUNNING),
        installation,
        checks_automatically: true,
    }
}

fn build_updater(source: &Arc<MemoryReleases>, policy: UpdatePolicy, dir: Option<&Path>) -> Updater {
    let source: Arc<dyn ReleaseSource> = Arc::clone(source) as Arc<dyn ReleaseSource>;
    let mut updater = Updater::new(WakeProxy::default(), build_keys(), source);
    updater.set_policy(policy);
    updater.set_data_dir(dir, Some(NOW));
    updater
}

/// Blocks until the job that runs replies, without a time limit, and takes its reply.
fn wait_for_reply(updater: &mut Updater) -> UpdaterReplies {
    let reply = updater.replies.recv().unwrap();
    updater.reply_sender.send(reply).unwrap();
    updater.receive_replies(Some(NOW))
}

fn write_state_file(dir: &Path, state: &UpdateState) {
    fs::write(dir.join(STATE_FILE_NAME), state.encode()).unwrap();
}

fn read_stored_state(dir: &Path) -> UpdateState {
    UpdateState::parse(&fs::read(dir.join(STATE_FILE_NAME)).unwrap()).unwrap()
}

fn build_stamp(len: u64) -> FileStamp {
    let mut bytes = [0; FILE_STAMP_BYTES];
    bytes[..8].copy_from_slice(&len.to_le_bytes());
    FileStamp::decode(&bytes).unwrap()
}

fn build_verified(version: ReleaseVersion, has_target: bool) -> VerifiedManifest {
    VerifiedManifest {
        version,
        target: has_target.then(|| ReleaseTarget {
            triple: TRIPLE.to_owned(),
            sha256: [0; 32],
            inflated_bytes: 1,
            compressed_bytes: 1,
        }),
        changelog: Arc::from(""),
    }
}

// Catches a window that checks GitHub at every focus, one that waits days after a failure, and a clock moved back that
// stops the checks for good
#[test]
fn a_check_is_due_a_day_after_a_success_and_an_hour_after_a_failure() {
    let failure = Some(CheckFailure {
        kind: FailureKind::Check,
        text: String::new(),
    });
    let rows = [
        (None, None, None, true),
        (Some(NOW - DAY + 1), Some(NOW - DAY + 1), None, false),
        (Some(NOW - DAY), Some(NOW - DAY), None, true),
        (Some(NOW + 1), Some(NOW + 1), None, true),
        (Some(NOW - 2 * DAY), Some(NOW - HOUR + 1), failure.clone(), false),
        (Some(NOW - 2 * DAY), Some(NOW - HOUR), failure.clone(), true),
        (None, Some(NOW + 1), failure.clone(), true),
        (Some(NOW - 1), Some(NOW - 2 * HOUR), failure, false),
    ];
    for (index, (last_success_secs, last_attempt_secs, failure, is_due)) in rows.into_iter().enumerate() {
        let state = UpdateState {
            last_success_secs,
            last_attempt_secs,
            failure,
            ..UpdateState::default()
        };
        assert_eq!(is_check_due(&state, NOW), is_due, "row {index}");
    }
}

// Catches a dot for a version that runs already, an Install offered to a copy that cannot swap itself, a dot that stays
// after the swap of this copy, a swap by hand that the stamp does not catch, and a card that names the version of the
// manifest when a later version waits for the next start
#[test]
fn the_card_follows_the_installation_the_running_version_and_the_installed_stamp() {
    let exe = PathBuf::from("nak.exe");
    let this_copy = Installation::ThisCopy { exe: exe.clone() };
    let another_copy = Installation::AnotherCopy { exe };
    let swapped = InstalledRecord {
        version: NEWER,
        stamp: build_stamp(1),
    };
    let older_swap = InstalledRecord {
        version: RUNNING,
        stamp: build_stamp(1),
    };
    let later_swap = InstalledRecord {
        version: NEWEST,
        stamp: build_stamp(1),
    };
    let signer = CheckFailure {
        kind: FailureKind::Signer,
        text: String::new(),
    };
    let network = CheckFailure {
        kind: FailureKind::Check,
        text: String::new(),
    };
    let [newer, untargeted, same] = [
        build_verified(NEWER, true),
        build_verified(NEWER, false),
        build_verified(RUNNING, true),
    ];
    let available = |can_install| UpdateCard::Available {
        version: NEWER,
        can_install,
    };
    #[rustfmt::skip]
    let rows = [
        (&this_copy,     None,               None,                    None,           UpdateCard::Current),
        (&this_copy,     Some(&same),        None,                    None,           UpdateCard::Current),
        (&this_copy,     Some(&newer),       None,                    None,           available(true)),
        (&this_copy,     Some(&untargeted),  None,                    None,           available(false)),
        (&another_copy,  Some(&newer),       None,                    None,           available(false)),
        (&this_copy,     Some(&newer),       Some((&swapped, 1)),     None,           UpdateCard::Installed { version: NEWER }),
        (&this_copy,     Some(&newer),       Some((&swapped, 2)),     None,           available(true)),
        (&this_copy,     Some(&newer),       Some((&older_swap, 1)),  None,           available(true)),
        (&this_copy,     Some(&newer),       Some((&later_swap, 1)),  None,           UpdateCard::Installed { version: NEWEST }),
        (&another_copy,  Some(&newer),       Some((&swapped, 1)),     None,           available(false)),
        (&this_copy,     None,               None,                    Some(&signer),  UpdateCard::UnknownSigner),
        (&this_copy,     Some(&newer),       None,                    Some(&signer),  available(true)),
        (&this_copy,     None,               None,                    Some(&network), UpdateCard::Current),
    ];
    for (index, (installation, manifest, installed, failure, card)) in rows.into_iter().enumerate() {
        let facts = CardFacts {
            installation,
            running: RUNNING,
            installed: installed.map(|(record, _)| record),
            exe_stamp: installed.map(|(_, len)| build_stamp(len)),
            manifest,
            failure,
        };
        assert_eq!(build_card(&facts), card, "row {index}");
    }
}

// Catches a format change that reads back other fields, and a cut or padded file that the updater takes for a state
#[test]
fn a_state_reads_back_whole_and_a_cut_or_longer_file_reads_as_none() {
    let state = UpdateState {
        last_success_secs: Some(NOW),
        last_attempt_secs: Some(NOW + 1),
        failure: Some(CheckFailure {
            kind: FailureKind::Signer,
            text: "ο υπογράφων".to_owned(),
        }),
        manifest: Some(build_manifest(&DAILY_KEY, NEWER)),
        installed: Some(InstalledRecord {
            version: NEWER,
            stamp: build_stamp(7),
        }),
    };
    let bytes = state.encode();
    assert_eq!(UpdateState::parse(&bytes), Some(state));
    assert_eq!(UpdateState::parse(&bytes[..bytes.len() - 1]), None);
    assert_eq!(UpdateState::parse(&[bytes.as_slice(), &[0]].concat()), None);
    assert_eq!(
        UpdateState::parse(&UpdateState::default().encode()),
        Some(UpdateState::default())
    );
}

// Catches a damaged state that stops every later write, and a write that drops the fields it does not change
#[test]
fn a_state_that_does_not_parse_is_replaced_by_the_next_write() {
    let dir = TempDir::create("update-damaged-state");
    fs::write(dir.path.join(STATE_FILE_NAME), b"not a state").unwrap();
    let write = write_state(Some(&dir.path), &UpdateState::default(), |state| {
        state.last_attempt_secs = Some(NOW);
    });
    assert_eq!(write.error, None);
    assert_eq!(read_stored_state(&dir.path).last_attempt_secs, Some(NOW));
    write_state(Some(&dir.path), &UpdateState::default(), |state| state.failure = None);
    assert_eq!(read_stored_state(&dir.path).last_attempt_secs, Some(NOW));
}

// Catches a build with other keys that deletes the manifest a newer build stored, and a manifest it cannot verify that
// lights its dot
#[test]
fn a_stored_manifest_this_build_cannot_verify_stays_through_a_failed_check_and_lights_no_dot() {
    let dir = TempDir::create("update-foreign-manifest");
    let foreign = build_manifest(&STRANGER_KEY, NEWER);
    write_state_file(
        &dir.path,
        &UpdateState {
            manifest: Some(foreign.clone()),
            ..UpdateState::default()
        },
    );
    let source = MemoryReleases::new(&[]);
    let exe = dir.path.join("nak.exe");
    let mut updater = build_updater(
        &source,
        build_policy(Installation::NotInstalled { exe }),
        Some(&dir.path),
    );
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert_eq!(source.take_requests(), [MANIFEST_URL]);
    assert_eq!(updater.status().card, UpdateCard::Current);
    assert!(updater.status().error.is_some());
    let stored = read_stored_state(&dir.path);
    assert_eq!(stored.manifest, Some(foreign));
    assert_eq!(stored.last_attempt_secs, Some(NOW));
    assert_eq!(stored.last_success_secs, None);
}

// Catches an automatic check that reaches GitHub from a build without the marker, against the setting, or inside a run
// that measures, and a check that does not run once they all allow it
#[test]
fn only_the_marker_the_setting_and_a_run_without_measures_send_the_automatic_check() {
    let manifest = build_manifest(&DAILY_KEY, NEWER);
    let exe = PathBuf::from("nak.exe");
    let policy = build_policy(Installation::NotInstalled { exe });
    let without_marker = UpdatePolicy {
        target: None,
        ..policy.clone()
    };
    let measures = UpdatePolicy {
        checks_automatically: false,
        ..policy.clone()
    };
    for (policy, checks_updates) in [(without_marker, true), (measures, true), (policy.clone(), false)] {
        let source = MemoryReleases::new(&[(MANIFEST_URL, manifest.clone())]);
        let mut updater = build_updater(&source, policy, None);
        updater.start(checks_updates, Some(NOW));
        updater.check_if_due(checks_updates, Some(NOW));
        assert!(!updater.status().is_checking);
        assert!(source.take_requests().is_empty());
    }
    let source = MemoryReleases::new(&[(MANIFEST_URL, manifest)]);
    let mut updater = build_updater(&source, policy, None);
    assert!(updater.start(true, Some(NOW)));
    assert!(updater.status().is_checking);
    wait_for_reply(&mut updater);
    assert_eq!(source.take_requests(), [MANIFEST_URL]);
    assert_eq!(
        updater.status().card,
        UpdateCard::Available {
            version: NEWER,
            can_install: false
        }
    );
    assert!(updater.status().has_dot());
    updater.check_if_due(true, Some(NOW + DAY));
    assert!(source.take_requests().is_empty());
    assert!(updater.check_now(Some(NOW + HOUR)));
    wait_for_reply(&mut updater);
    assert_eq!(source.take_requests(), [MANIFEST_URL]);
}

// Catches a dot for the version that runs, and a release marked latest by mistake that takes back the stored manifest,
// lights a dot or shows an error
#[test]
fn a_fetched_version_at_or_below_the_stored_one_lights_no_dot_and_keeps_the_stored_manifest() {
    let dir = TempDir::create("update-lower-manifest");
    let running = build_manifest(&DAILY_KEY, RUNNING);
    let older = build_manifest(&DAILY_KEY, OLDER);
    let exe = dir.path.join("nak.exe");
    for (fetched, stored) in [(&running, &running), (&older, &running), (&running, &older)] {
        write_state_file(
            &dir.path,
            &UpdateState {
                manifest: Some(stored.clone()),
                ..UpdateState::default()
            },
        );
        let source = MemoryReleases::new(&[(MANIFEST_URL, fetched.clone())]);
        let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
        let mut updater = build_updater(&source, policy, Some(&dir.path));
        updater.start(true, Some(NOW));
        wait_for_reply(&mut updater);
        let state = read_stored_state(&dir.path);
        assert_eq!(state.manifest.as_ref(), Some(&running));
        assert_eq!(state.last_success_secs, Some(NOW));
        assert_eq!(updater.status().card, UpdateCard::Current);
        assert_eq!(updater.status().error, None);
    }
}

// Catches an Install that swaps without the signed bytes, one that leaves the dot lit after the swap, a second click
// that downloads again, an install that runs while another window holds the lock, and a window whose card went stale
// that downloads and swaps the version another window installed
#[test]
fn an_install_swaps_the_installed_copy_and_a_held_lock_skips_it() {
    let dir = TempDir::create("update-install");
    let exe = dir.path.join("Programs").join("nak").join("nak.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "running nak").unwrap();
    let data_dir = dir.path.join("data");
    let manifest = build_manifest(&DAILY_KEY, NEWER);
    let binary = compress_to_vec_zlib(NEW_EXE, 6);
    let source = MemoryReleases::new(&[(MANIFEST_URL, manifest), (&build_binary_url(NEWER), binary)]);
    let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
    let mut updater = build_updater(&source, policy.clone(), Some(&data_dir));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    source.take_requests();
    assert_eq!(
        updater.status().card,
        UpdateCard::Available {
            version: NEWER,
            can_install: true
        }
    );

    let held = lock_exe(&exe).unwrap().unwrap();
    assert!(updater.install_update());
    assert!(!updater.install_update());
    wait_for_reply(&mut updater);
    assert_eq!(updater.status().install, InstallActivity::Held);
    assert_eq!(fs::read(&exe).unwrap(), b"running nak");
    assert!(source.take_requests().is_empty());
    drop(held);
    let mut stale_window = build_updater(&source, policy.clone(), Some(&data_dir));
    stale_window.start(true, Some(NOW));
    assert!(stale_window.status().has_dot());

    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert_eq!(source.take_requests(), [build_binary_url(NEWER)]);
    assert_eq!(fs::read(&exe).unwrap(), NEW_EXE);
    assert_eq!(updater.status().card, UpdateCard::Installed { version: NEWER });
    assert_eq!(updater.status().install, InstallActivity::Idle);
    assert!(!updater.status().has_dot());
    assert!(!updater.install_update());

    assert!(stale_window.install_update());
    wait_for_reply(&mut stale_window);
    assert!(source.take_requests().is_empty());
    assert_eq!(fs::read(&exe).unwrap(), NEW_EXE);
    assert_eq!(stale_window.status().card, UpdateCard::Installed { version: NEWER });
    assert_eq!(stale_window.status().install, InstallActivity::Idle);

    let mut second_window = build_updater(&source, policy, Some(&data_dir));
    second_window.start(true, Some(NOW));
    assert_eq!(second_window.status().card, UpdateCard::Installed { version: NEWER });
    fs::write(&exe, "replaced by hand").unwrap();
    assert!(!second_window.refresh(Some(NOW)));
    assert!(second_window.check_if_due(true, Some(NOW)));
    assert!(matches!(second_window.status().card, UpdateCard::Available { .. }));
    assert!(source.take_requests().is_empty());
}

// Catches a revoked key that lights the card of an unknown signer, which would send the person to the release on GitHub
// that the stolen key signed
#[test]
fn a_manifest_of_a_revoked_signer_is_a_plain_failure_without_the_card_of_an_unknown_signer() {
    let source = MemoryReleases::new(&[(MANIFEST_URL, build_manifest(&DAILY_KEY, NEWER))]);
    let exe = PathBuf::from("nak.exe");
    let keys = TrustedKeys {
        compiled: vec![derive_pubkey(&DAILY_KEY)],
        revoked: vec![derive_pubkey(&DAILY_KEY)],
    };
    let mut updater = Updater::new(
        WakeProxy::default(),
        keys,
        Arc::clone(&source) as Arc<dyn ReleaseSource>,
    );
    updater.set_policy(build_policy(Installation::ThisCopy { exe }));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert_eq!(updater.status().card, UpdateCard::Current);
    assert!(updater.status().error.is_some());
    assert_eq!(
        updater.state.failure.as_ref().map(|failure| failure.kind),
        Some(FailureKind::Check)
    );
}

// Catches an update.state that is there and cannot be read, which reset the state in memory, so the dot went out, a
// check ran at every focus and the install skipped its guard and swapped the same version again
#[test]
fn an_update_state_that_cannot_be_read_keeps_the_state_held_and_stops_the_install_before_the_download() {
    let dir = TempDir::create("update-unreadable-state");
    let exe = dir.path.join("Programs").join("nak").join("nak.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "running nak").unwrap();
    let data_dir = dir.path.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    write_state_file(
        &data_dir,
        &UpdateState {
            last_success_secs: Some(NOW),
            last_attempt_secs: Some(NOW),
            manifest: Some(build_manifest(&DAILY_KEY, NEWER)),
            ..UpdateState::default()
        },
    );
    let source = MemoryReleases::new(&[(&build_binary_url(NEWER), compress_to_vec_zlib(NEW_EXE, 6))]);
    let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
    let mut updater = build_updater(&source, policy, Some(&data_dir));
    updater.start(true, Some(NOW));
    assert!(updater.status().has_dot());

    let state_path = data_dir.join(STATE_FILE_NAME);
    fs::remove_file(&state_path).unwrap();
    fs::create_dir(&state_path).unwrap();
    updater.refresh(Some(NOW + HOUR));
    updater.check_if_due(true, Some(NOW + HOUR));
    assert!(updater.status().has_dot());
    assert!(updater.status().error.is_some());
    assert!(source.take_requests().is_empty());

    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert!(matches!(updater.status().install, InstallActivity::Failed(_)));
    assert!(source.take_requests().is_empty());
    assert_eq!(fs::read(&exe).unwrap(), b"running nak");
}

// Catches a check and an install that run at once, where the reply of the check lands after the swap with a state that
// lacks the installed record and lights the dot again for the version just put in place
#[test]
fn one_updater_job_runs_at_a_time_so_a_check_cannot_relight_the_dot_after_a_swap() {
    let dir = TempDir::create("update-one-job");
    let exe = dir.path.join("Programs").join("nak").join("nak.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "running nak").unwrap();
    let data_dir = dir.path.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let manifest = build_manifest(&DAILY_KEY, NEWER);
    write_state_file(
        &data_dir,
        &UpdateState {
            manifest: Some(manifest.clone()),
            ..UpdateState::default()
        },
    );
    let binary = compress_to_vec_zlib(NEW_EXE, 6);
    let memory = MemoryReleases::new(&[(MANIFEST_URL, manifest), (&build_binary_url(NEWER), binary)]);
    let (held, tokens) = HeldReleases::new(&memory);
    let mut updater = Updater::new(WakeProxy::default(), build_keys(), held as Arc<dyn ReleaseSource>);
    updater.set_policy(build_policy(Installation::ThisCopy { exe: exe.clone() }));
    updater.set_data_dir(Some(&data_dir), Some(NOW));
    updater.start(true, Some(NOW));
    assert!(updater.status().is_checking);
    assert!(updater.status().has_dot());
    assert!(!updater.install_update());
    tokens.send(()).unwrap();
    wait_for_reply(&mut updater);

    assert!(updater.install_update());
    assert!(!updater.check_now(Some(NOW + DAY)));
    updater.check_if_due(true, Some(NOW + DAY));
    assert!(!updater.status().is_checking);
    tokens.send(()).unwrap();
    wait_for_reply(&mut updater);
    assert_eq!(
        memory.take_requests(),
        [MANIFEST_URL.to_owned(), build_binary_url(NEWER)]
    );
    assert_eq!(fs::read(&exe).unwrap(), NEW_EXE);
    assert_eq!(updater.status().card, UpdateCard::Installed { version: NEWER });
    assert!(updater.replies.try_recv().is_err());
}

#[test]
fn the_release_keys_of_this_build_verify_a_manifest_signed_by_each_of_them() {
    let zero = ReleaseVersion {
        major: 0,
        minor: 0,
        patch: 0,
    };
    let keys = TrustedKeys::of_this_build();
    for (manifest, key) in [DAILY_RELEASE_MANIFEST, COLD_RELEASE_MANIFEST]
        .into_iter()
        .zip(COMPILED_UPDATE_KEYS)
    {
        assert_eq!(keys.verify(manifest, Some(NOW)).unwrap().signer, key);
        let verified = VerifiedManifest::verify(manifest, &keys, Some(NOW), Some(TRIPLE)).unwrap();
        assert_eq!(verified.version, zero);
        assert!(verified.target.is_some());
        assert!(verified.version < ReleaseVersion::parse(APP_VERSION).unwrap());
        assert!(TrustedKeys::default().verify(manifest, Some(NOW)).is_err());
    }
}
