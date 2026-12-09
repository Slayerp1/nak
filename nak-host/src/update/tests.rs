use std::collections::HashMap;
use std::io::{self, Cursor};
use std::sync::Mutex;
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey};
use miniz_oxide::deflate::compress_to_vec_zlib;
use nak_abi::update::{UPDATE_DOMAIN, UpdateEndorsement, UpdateFields, encode_update, parse_update};
use nak_pack::{UpdateFile, build_endorsement, build_unsigned_update, derive_pubkey, sign_update_manifest};

use super::*;
use crate::data_dir::tests::{TempDir, build_named_data_dir};
use crate::data_dir::{FILE_STAMP_BYTES, build_portable_dir, find_data_dir};
use crate::net::HttpsUrl;
use crate::os::install::lock_exe;

const NOW: u64 = 1_800_000_000;
const DAY: u64 = CHECK_INTERVAL_SECS;
const HOUR: u64 = RETRY_INTERVAL_SECS;
const DAILY_KEY: [u8; 32] = [0x31; 32];
const COLD_KEY: [u8; 32] = [0x33; 32];
const MAINTAINER_KEY: [u8; 32] = [0x35; 32];
const STRANGER_KEY: [u8; 32] = [0x37; 32];
const TAG_OF_NEWER: &str = "https://github.com/nak-labs/nak/releases/tag/v0.3.0";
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
const HIGHEST: ReleaseVersion = ReleaseVersion {
    major: u16::MAX,
    minor: u16::MAX,
    patch: u16::MAX,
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

fn build_endorsed_manifest(seed: &[u8; 32], endorsement: UpdateEndorsement, signed_at: u64) -> Vec<u8> {
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    let file = UpdateFile {
        triple: TRIPLE,
        zlib: &zlib,
    };
    let changelog = format!("## v{NEWER} (2026-12-08)\n\n### Added\n\n- In-app updates\n");
    let unsigned = build_unsigned_update(NEWER, &[file], &changelog, Some(endorsement), Some(signed_at)).unwrap();
    sign_update_manifest(&unsigned, seed).unwrap()
}

/// A manifest of the daily key whose changelog the packager refuses, encoded and signed by hand.
fn build_manifest_with_changelog(version: ReleaseVersion, changelog: &str) -> Vec<u8> {
    let honest = build_manifest(&DAILY_KEY, version);
    let parsed = parse_update(&honest).unwrap();
    let changelog_zlib = compress_to_vec_zlib(changelog.as_bytes(), 6);
    let fields = UpdateFields {
        version,
        targets: parsed.targets(),
        changelog_zlib: &changelog_zlib,
        endorsement: None,
        signer: parsed.signer,
    };
    let mut manifest = vec![0; MAX_UPDATE_MANIFEST_BYTES];
    let signed_len = encode_update(&fields, &mut manifest).unwrap();
    manifest.truncate(signed_len);
    let signature = SigningKey::from_bytes(&DAILY_KEY).sign(&[UPDATE_DOMAIN, &manifest].concat());
    manifest.extend_from_slice(&signature.to_bytes());
    manifest
}

fn create_installed_exe(dir: &TempDir) -> PathBuf {
    let exe = dir.path.join("Programs").join("nak").join("nak.exe");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "running nak").unwrap();
    exe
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
    updater.set_data_dir(dir.map(build_named_data_dir).as_ref(), Some(NOW));
    updater
}

/// Blocks until the job that runs replies, without a time limit, and takes its reply.
fn wait_for_reply(updater: &mut Updater) -> UpdaterReplies {
    let reply = updater.replies.recv().unwrap();
    updater.reply_sender.send(reply).unwrap();
    updater.receive_replies(Some(NOW))
}

fn write_state_file(dir: &Path, state: &UpdateState) {
    let path = dir.join(STATE_FILE_NAME);
    let before = fs::metadata(&path).and_then(|metadata| metadata.modified()).ok();
    fs::write(&path, state.encode()).unwrap();
    // The modified time of a file moves in ticks of the coarse kernel clock, 4 ms on Linux, so a rewrite of the same
    // length inside one tick keeps the stamp the updater already saw and its refresh skips the file
    if let Some(before) = before {
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(before + Duration::from_secs(1)).unwrap();
    }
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
// after the swap of this copy, a swap by hand that the stamp does not catch, a card that names the version of the
// manifest when a later version waits for the next start, and an Install offered after an uninstall removed the exe
#[test]
fn the_card_follows_the_installation_the_running_version_and_the_installed_stamp() {
    let exe = PathBuf::from("nak.exe");
    let this_copy = Installation::ThisCopy { exe: exe.clone() };
    let another_copy = Installation::AnotherCopy { exe, version: None };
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
            exe_stamp: Some(build_stamp(installed.map_or(1, |(_, len)| len))),
            manifest,
            failure,
        };
        assert_eq!(build_card(&facts), card, "row {index}");
    }
    let uninstalled = CardFacts {
        installation: &this_copy,
        running: RUNNING,
        installed: None,
        exe_stamp: None,
        manifest: Some(&newer),
        failure: None,
    };
    assert_eq!(build_card(&uninstalled), available(false));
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
    let data_dir = build_named_data_dir(&dir.path);
    let write = write_state(Some(&data_dir), &UpdateState::default(), |state| {
        state.last_attempt_secs = Some(NOW);
    });
    assert_eq!(write.error, None);
    assert_eq!(read_stored_state(&dir.path).last_attempt_secs, Some(NOW));
    write_state(Some(&data_dir), &UpdateState::default(), |state| state.failure = None);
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

// Catches a dot for the version that runs, an error for a release at or below it, and a stored manifest that a lower
// fetched one leaves in place, which a manifest of a leaked key at the highest version would hold for good
#[test]
fn a_fetched_manifest_replaces_the_stored_one_at_any_version_and_lights_no_dot_at_or_below_the_running_one() {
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
        assert_eq!(state.manifest.as_ref(), Some(fetched));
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
    updater.set_data_dir(Some(&build_named_data_dir(&data_dir)), Some(NOW));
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

// Catches a stored manifest of a leaked daily key at the highest version that holds every client below the recovery
// release of the cold key, whose exe revokes the leaked key, so the revocation does not reach the clients
#[test]
fn a_recovery_release_replaces_a_stored_manifest_of_a_leaked_key() {
    let dir = TempDir::create("update-recovery-release");
    let exe = create_installed_exe(&dir);
    let data_dir = dir.path.join("data");
    let keys = TrustedKeys {
        compiled: vec![derive_pubkey(&DAILY_KEY), derive_pubkey(&COLD_KEY)],
        revoked: Vec::new(),
    };
    let leaked = build_manifest(&DAILY_KEY, HIGHEST);
    let source = MemoryReleases::new(&[(MANIFEST_URL, leaked)]);
    let open_window = || {
        let source = Arc::clone(&source) as Arc<dyn ReleaseSource>;
        let mut updater = Updater::new(WakeProxy::default(), keys.clone(), source);
        updater.set_policy(build_policy(Installation::ThisCopy { exe: exe.clone() }));
        updater.set_data_dir(Some(&build_named_data_dir(&data_dir)), Some(NOW));
        updater
    };
    let mut updater = open_window();
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    let highest = UpdateCard::Available {
        version: HIGHEST,
        can_install: true,
    };
    assert_eq!(updater.status().card, highest);

    let recovery = build_manifest(&COLD_KEY, NEWER);
    source.set_body(MANIFEST_URL, &recovery);
    source.take_requests();
    let mut later_window = open_window();
    later_window.start(true, Some(NOW + 2 * DAY));
    wait_for_reply(&mut later_window);
    assert_eq!(source.take_requests(), [MANIFEST_URL]);
    assert_eq!(read_stored_state(&data_dir).manifest, Some(recovery));
    let recovered = UpdateCard::Available {
        version: NEWER,
        can_install: true,
    };
    assert_eq!(later_window.status().card, recovered);
}

// Catches a release signed by a key that the person who published it made, or endorsed by such a key, that lights the
// card of an unknown signer with Open on GitHub, which leads to the release page that person wrote, and an ended
// endorsement of a compiled key that loses the page of the latest release
#[test]
fn only_an_ended_endorsement_of_a_compiled_key_offers_the_release_page_of_an_unverified_manifest() {
    let maintainer = derive_pubkey(&MAINTAINER_KEY);
    let untrusted = build_endorsement(&STRANGER_KEY, &maintainer, NOW + DAY);
    let ended = build_endorsement(&DAILY_KEY, &maintainer, NOW - 1);
    let rows = [
        (build_manifest(&STRANGER_KEY, NEWER), None),
        (build_endorsed_manifest(&MAINTAINER_KEY, untrusted, NOW), None),
        (
            build_endorsed_manifest(&MAINTAINER_KEY, ended, NOW - 2),
            Some(RELEASE_PAGE_URL),
        ),
    ];
    for (row, (manifest, release_page)) in rows.into_iter().enumerate() {
        let source = MemoryReleases::new(&[(MANIFEST_URL, manifest)]);
        let exe = PathBuf::from("nak.exe");
        let mut updater = build_updater(&source, build_policy(Installation::ThisCopy { exe }), None);
        updater.start(true, Some(NOW));
        wait_for_reply(&mut updater);
        let status = updater.status();
        assert_eq!(
            status.format_release_page().as_deref(),
            release_page,
            "row {row}: {status:?}"
        );
        assert!(!status.has_dot(), "row {row}");
        assert!(status.error.is_some(), "row {row}");
    }
}

// Catches a transfer without a length that the network cuts, which read as a file that differs from its signed target
// and kept Install off for that release through every later check of the same manifest
#[test]
fn a_cut_download_keeps_install_on_through_a_check_of_the_same_release() {
    let dir = TempDir::create("update-cut-download");
    let exe = create_installed_exe(&dir);
    let zlib = compress_to_vec_zlib(NEW_EXE, 6);
    let manifest = build_manifest(&DAILY_KEY, NEWER);
    let binary_url = build_binary_url(NEWER);
    let cut = [b"HTTP/1.1 200 OK\r\n\r\n".as_slice(), &zlib[..zlib.len() / 2]].concat();
    let manifest_response = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", manifest.len()).as_bytes(),
        &manifest,
    ]
    .concat();
    let source = MemoryReleases::from_responses(&[(MANIFEST_URL, manifest_response), (&binary_url, cut)]);
    let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
    let mut updater = build_updater(&source, policy, Some(&dir.path.join("data")));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert!(updater.status().can_start_install());

    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert!(matches!(updater.status().install, InstallActivity::Failed(_)));
    assert!(!updater.status().is_install_refused);
    source.set_body(&binary_url, &zlib);
    assert!(updater.check_now(Some(NOW)));
    wait_for_reply(&mut updater);
    assert!(updater.status().can_start_install());
    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert_eq!(fs::read(&exe).unwrap(), NEW_EXE);
}

// Catches a download that differs from its signed target with no way left to the release, and a release page that
// opens the latest release when the verified version is another one
#[test]
fn a_download_that_differs_from_its_signed_target_offers_the_tag_page_of_its_version() {
    let dir = TempDir::create("update-bad-download-page");
    let exe = create_installed_exe(&dir);
    let other = compress_to_vec_zlib(b"another binary of the same release", 6);
    let source = MemoryReleases::new(&[
        (MANIFEST_URL, build_manifest(&DAILY_KEY, NEWER)),
        (&build_binary_url(NEWER), other),
    ]);
    let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
    let mut updater = build_updater(&source, policy, Some(&dir.path.join("data")));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert_eq!(updater.status().format_release_page(), None);
    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert!(updater.status().is_install_refused);
    assert_eq!(updater.status().format_release_page().as_deref(), Some(TAG_OF_NEWER));
    assert_eq!(fs::read(&exe).unwrap(), b"running nak");

    let another_copy_policy = build_policy(Installation::AnotherCopy { exe, version: None });
    let mut another_copy = build_updater(&source, another_copy_policy, Some(&dir.path.join("data")));
    another_copy.start(true, Some(NOW));
    assert_eq!(
        another_copy.status().format_release_page().as_deref(),
        Some(TAG_OF_NEWER)
    );
}

// Catches a refusal and a failed install of an older manifest that stay on the card of a newer manifest that another
// window wrote, so Install stays off for a release whose download did not run yet
#[test]
fn a_newer_manifest_read_on_focus_drops_the_refusal_and_the_failure_of_the_older_one() {
    let dir = TempDir::create("update-focus-manifest");
    let exe = create_installed_exe(&dir);
    let data_dir = dir.path.join("data");
    let source = MemoryReleases::new(&[
        (MANIFEST_URL, build_manifest(&DAILY_KEY, NEWER)),
        (
            &build_binary_url(NEWER),
            compress_to_vec_zlib(b"not the signed binary", 6),
        ),
    ]);
    let policy = build_policy(Installation::ThisCopy { exe });
    let mut updater = build_updater(&source, policy, Some(&data_dir));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert!(updater.status().is_install_refused);

    let mut state = read_stored_state(&data_dir);
    state.manifest = Some(build_manifest(&DAILY_KEY, NEWEST));
    write_state_file(&data_dir, &state);
    assert!(updater.refresh(Some(NOW)));
    let status = updater.status();
    let newest = UpdateCard::Available {
        version: NEWEST,
        can_install: true,
    };
    assert_eq!(status.card, newest);
    assert!(!status.is_install_refused);
    assert_eq!(status.install, InstallActivity::Idle);
    assert!(status.can_start_install());
}

// Catches a changelog that reorders its text on the page with a bidi character, and one whose first release is another
// version than the manifest, which the page would show as the notes of the offered version
#[test]
fn a_changelog_with_a_bidi_character_or_the_first_release_of_another_version_fails_the_check() {
    let rows = [
        format!("## v{NEWER} (2026-12-08)\n\n### Fixed\n\n- Signed by the \u{202E}yek dloc\n"),
        format!("## v{NEWEST} (2026-12-08)\n\n### Added\n\n- In-app updates\n"),
    ];
    for changelog in rows {
        let source = MemoryReleases::new(&[(MANIFEST_URL, build_manifest_with_changelog(NEWER, &changelog))]);
        let exe = PathBuf::from("nak.exe");
        let mut updater = build_updater(&source, build_policy(Installation::ThisCopy { exe }), None);
        updater.start(true, Some(NOW));
        wait_for_reply(&mut updater);
        let status = updater.status();
        assert_eq!(status.card, UpdateCard::Current, "{changelog:?}");
        assert!(
            status
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("update changelog ")),
            "{status:?}"
        );
    }
}

// Catches an error text past what update.state keeps, which one window shows whole and the next window reads cut, and a
// cut inside a character
#[test]
fn an_error_text_of_the_updater_is_cut_on_a_char_boundary_to_the_length_the_state_file_keeps() {
    let long = "ω".repeat(1000);
    let failure = describe_fetch_error(FetchError::Io(io::Error::other(long)));
    let stored = UpdateState {
        failure: Some(failure.clone()),
        ..UpdateState::default()
    };
    assert!(failure.text.len() <= 1024, "{}", failure.text.len());
    assert!(failure.text.starts_with("connection error: ωω"));
    assert_eq!(UpdateState::parse(&stored.encode()).unwrap().failure, Some(failure));
}

// Catches a check in a window whose nak-data folder another window moved to the computer, which made the folder again
// beside the program, where the next start finds it first
#[test]
fn a_check_does_not_make_again_a_nak_data_folder_that_another_window_moved_away() {
    let dir = TempDir::create("update-moved-portable");
    let program = dir.path.join("program");
    let portable = build_portable_dir(&program);
    fs::create_dir_all(&portable).unwrap();
    let data_dir = find_data_dir(None, None, Some(&program), Some(&dir.path.join("home"))).unwrap();
    assert!(data_dir.is_portable());
    let source = MemoryReleases::new(&[(MANIFEST_URL, build_manifest(&DAILY_KEY, NEWER))]);
    let exe = PathBuf::from("nak.exe");
    let mut updater = Updater::new(
        WakeProxy::default(),
        build_keys(),
        Arc::clone(&source) as Arc<dyn ReleaseSource>,
    );
    updater.set_policy(build_policy(Installation::NotInstalled { exe }));
    updater.set_data_dir(Some(&data_dir), Some(NOW));
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert!(portable.join(STATE_FILE_NAME).exists());

    fs::remove_dir_all(&portable).unwrap();
    assert!(updater.check_now(Some(NOW + HOUR)));
    wait_for_reply(&mut updater);
    assert!(!portable.exists());
    assert!(updater.status().error.is_some());
}

// Catches an install of one manifest that ends after a focus read a newer manifest of another window, which put the
// refusal and the failure of the older download on the card of the newer release
#[test]
fn an_install_that_ends_after_a_newer_manifest_arrived_leaves_the_newer_card_without_its_outcome() {
    let dir = TempDir::create("update-install-across-focus");
    let exe = create_installed_exe(&dir);
    let data_dir = dir.path.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    write_state_file(
        &data_dir,
        &UpdateState {
            manifest: Some(build_manifest(&DAILY_KEY, NEWER)),
            ..UpdateState::default()
        },
    );
    let other = compress_to_vec_zlib(b"not the signed binary", 6);
    let memory = MemoryReleases::new(&[(&build_binary_url(NEWER), other)]);
    let (held, tokens) = HeldReleases::new(&memory);
    let mut updater = Updater::new(WakeProxy::default(), build_keys(), held as Arc<dyn ReleaseSource>);
    updater.set_policy(build_policy(Installation::ThisCopy { exe }));
    updater.set_data_dir(Some(&build_named_data_dir(&data_dir)), Some(NOW));
    updater.start(false, Some(NOW));
    assert!(updater.install_update());

    let mut state = read_stored_state(&data_dir);
    state.manifest = Some(build_manifest(&DAILY_KEY, NEWEST));
    write_state_file(&data_dir, &state);
    updater.refresh(Some(NOW));
    tokens.send(()).unwrap();
    wait_for_reply(&mut updater);
    assert_eq!(memory.take_requests(), [build_binary_url(NEWER)]);
    let status = updater.status();
    let newest = UpdateCard::Available {
        version: NEWEST,
        can_install: true,
    };
    assert_eq!(status.card, newest);
    assert!(!status.is_install_refused, "{status:?}");
    assert_eq!(status.install, InstallActivity::Idle);
    assert!(status.can_start_install());
}

// Catches a check before the lock of an install that takes the lone .old of a failed rollback in another window for
// an uninstalled copy, which would leave the folder without nak until the next start
#[cfg(windows)]
#[test]
fn an_install_puts_back_the_lone_old_copy_of_a_failed_rollback_and_swaps() {
    let dir = TempDir::create("update-install-lone-old");
    let exe = create_installed_exe(&dir);
    let source = MemoryReleases::new(&[
        (MANIFEST_URL, build_manifest(&DAILY_KEY, NEWER)),
        (&build_binary_url(NEWER), compress_to_vec_zlib(NEW_EXE, 6)),
    ]);
    let policy = build_policy(Installation::ThisCopy { exe: exe.clone() });
    let mut updater = build_updater(&source, policy, None);
    updater.start(true, Some(NOW));
    wait_for_reply(&mut updater);
    assert!(updater.status().can_start_install());
    let old = exe.with_file_name("nak.exe.old");
    fs::rename(&exe, &old).unwrap();
    assert!(updater.install_update());
    wait_for_reply(&mut updater);
    assert_eq!(fs::read(&exe).unwrap(), NEW_EXE);
    assert!(!old.exists());
}
