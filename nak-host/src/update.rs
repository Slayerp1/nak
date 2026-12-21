//! Signed self-update coordination for `nak`: checks GitHub Releases for `update-v1`, persists verified state in
//! `update.state`, computes the card and warning dot state, and runs downloads and executable swaps on a worker thread.
#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use nak_abi::update::{MAX_UPDATE_MANIFEST_BYTES, ParsedUpdate, ReleaseVersion, UpdateTarget, validate_changelog};
use nak_transport::{UpdateCheckError, verify_update_manifest};

use crate::APP_VERSION;
use crate::UPDATE_TARGET;
use crate::crash_report::ignore_poison;
use crate::data_dir::{DataDir, FileStamp, SeenFile, format_file_error, read_stamped_file, update_atomically};
use crate::net::WakeProxy;
use crate::os::install::{
    InstallRequest, Installation, SwapGate, has_install_leftovers, lock_exe, remove_install_leftovers,
    write_installed_version,
};
use crate::os::startup::start_nak;
use fetch::{FetchError, MANIFEST_URL, Pacer, RELEASE_DOWNLOAD_URL, build_tls_config, inflate_changelog, open_hop};
pub use state::{CheckFailure, FailureKind, InstalledRecord, UpdateState};
use state::{STATE_FILE_NAME, cap_failure_text};

#[cfg(feature = "e2e-test")]
pub mod e2e;
mod fetch;
mod state;

const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const RETRY_INTERVAL_SECS: u64 = 60 * 60;
const MAX_STATE_BYTES: u64 = MAX_UPDATE_MANIFEST_BYTES as u64 + 4096;
const UPDATER_THREAD_NAME: &str = "nak-updater";
const SPAWN_ERROR: &str = "failed to start the update worker thread";
const NOT_INSTALLED_ERROR: &str = "nak is no longer installed, so the update was not applied";
const RELEASE_PAGE_URL: &str = "https://github.com/nak-labs/nak/releases/latest";
const RELEASE_TAG_URL: &str = "https://github.com/nak-labs/nak/releases/tag/v";
const EMBEDDED_CHANGELOG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/CHANGELOG.md.zlib"));
/// The release keys of nak, the daily key that signs each release and the cold key kept offline as its backup.
#[rustfmt::skip]
const COMPILED_UPDATE_KEYS: [[u8; 32]; 2] = [
    [0x56, 0x92, 0x85, 0xba, 0xe1, 0x9a, 0xfd, 0x89, 0x42, 0x93, 0x95, 0x67, 0x40, 0x3c, 0x48, 0x6d,
     0x0a, 0x7f, 0x8b, 0x37, 0x30, 0xc4, 0xd5, 0x73, 0xc0, 0x37, 0x69, 0xf4, 0xb4, 0x26, 0x8e, 0x91],
    [0x89, 0x66, 0x1d, 0xee, 0x62, 0xa1, 0x62, 0xe0, 0x55, 0x23, 0xc0, 0x25, 0x94, 0xe3, 0x74, 0x3b,
     0xa7, 0xe4, 0xaa, 0xd4, 0x1b, 0x45, 0x2c, 0x76, 0xd4, 0x2a, 0xdb, 0xcf, 0xd8, 0x56, 0x82, 0x23],
];
const REVOKED_UPDATE_KEYS: [[u8; 32]; 0] = [];

/// Compiled Ed25519 trust anchors and revoked keys used to verify `update-v1` manifests.
#[derive(Clone, Debug, Default)]
pub struct TrustedKeys {
    pub compiled: Vec<[u8; 32]>,
    pub revoked: Vec<[u8; 32]>,
}

impl TrustedKeys {
    pub fn of_this_build() -> Self {
        #[cfg_attr(
            not(feature = "e2e-test"),
            expect(unused_mut, reason = "the test key joins the list")
        )]
        let mut compiled = COMPILED_UPDATE_KEYS.to_vec();
        #[cfg(feature = "e2e-test")]
        compiled.push(e2e::TEST_UPDATE_KEY);
        Self {
            compiled,
            revoked: REVOKED_UPDATE_KEYS.to_vec(),
        }
    }

    fn verify<'a>(&self, manifest: &'a [u8], now_secs: Option<u64>) -> Result<ParsedUpdate<'a>, UpdateCheckError> {
        verify_update_manifest(manifest, &self.compiled, &self.revoked, now_secs)
    }
}

/// Build and runtime eligibility policy controlling automatic update checks and in-app installation.
#[rustfmt::skip]
#[derive(Clone, Debug)]
pub struct UpdatePolicy {
    /// Target triple from `NAK_UPDATE_TARGET` in official release builds. Builds without it check only on user request.
    pub target               : Option<&'static str>,
    pub running              : Option<ReleaseVersion>,
    pub installation         : Installation,
    pub checks_automatically : bool,
    /// The arguments Restart starts the installed version with.
    pub restart_args         : Vec<OsString>,
}

impl UpdatePolicy {
    pub fn of_this_build(installation: Installation, measures: bool, restart_args: Vec<OsString>) -> Self {
        Self {
            target: UPDATE_TARGET,
            running: ReleaseVersion::parse(APP_VERSION),
            installation,
            checks_automatically: !measures,
            restart_args,
        }
    }
}

/// Transport seam for the updater worker thread. Production reads from GitHub Releases and tests serve from memory.
pub trait ReleaseSource: Send + Sync {
    fn fetch_manifest(&self) -> Result<Vec<u8>, FetchError>;

    fn download_target(&self, version: ReleaseVersion, target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError>;
}

/// Production [`ReleaseSource`] fetching signed manifests and target binaries from GitHub Releases over HTTPS.
pub struct GitHubReleases;

impl ReleaseSource for GitHubReleases {
    fn fetch_manifest(&self) -> Result<Vec<u8>, FetchError> {
        let config = build_tls_config()?;
        let pacer = Pacer::for_check(Box::new(Instant::now));
        fetch::fetch_manifest(|url, request| open_hop(&config, &pacer, url, request), MANIFEST_URL)
    }

    fn download_target(&self, version: ReleaseVersion, target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError> {
        let config = build_tls_config()?;
        let pacer = Pacer::for_download(Box::new(Instant::now));
        let open = |url: &_, request: &_| open_hop(&config, &pacer, url, request);
        fetch::download_target(open, RELEASE_DOWNLOAD_URL, version, target)
    }
}

/// Builds the release source for this binary, using GitHub Releases or the local `e2e-test` server.
pub fn build_release_source() -> Arc<dyn ReleaseSource> {
    #[cfg(feature = "e2e-test")]
    if let Some(local) = e2e::LocalReleases::from_env() {
        return Arc::new(local);
    }
    Arc::new(GitHubReleases)
}

/// High-level update state rendered by `about:updates` and reflected by the menu warning dot.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateCard {
    #[default]
    Current,
    /// A newer verified release is available. `can_install` is false when this copy cannot replace itself in place,
    /// when the build lacks `NAK_UPDATE_TARGET`, when the manifest omits this target triple, or when the installed exe
    /// is missing after an uninstall.
    Available { version: ReleaseVersion, can_install: bool },
    /// The newer release has already been swapped into place and will take effect on the next start.
    Installed { version: ReleaseVersion },
    /// The latest manifest is signed by a key that a compiled key endorsed, and the endorsement ended or the clock of this
    /// computer cannot be read, so its release is opened on GitHub.
    UnknownSigner,
}

/// Progress or terminal outcome of an in-app update download and executable swap.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum InstallActivity {
    #[default]
    Idle,
    Running,
    /// Another `nak` process currently holds the executable lock for this installation.
    Held,
    Failed(String),
}

/// Snapshot of updater state exposed to `SettingsState` and host pages.
#[rustfmt::skip]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateStatus {
    pub card               : UpdateCard,
    pub install            : InstallActivity,
    pub is_checking        : bool,
    pub is_installing_copy : bool,
    /// True after a download that differs from the signed target, until a check brings another manifest.
    pub is_install_refused : bool,
    /// True once the first-run and held-folder prompts are resolved and the updater is active.
    pub is_started         : bool,
    pub last_checked_secs  : Option<u64>,
    /// Failure message from a check after the last success, or from reading or writing `update.state`.
    pub error              : Option<String>,
    pub changelog          : Option<Arc<str>>,
}

impl UpdateStatus {
    /// Returns whether the menu and Updates warning dot should be shown.
    pub fn has_dot(&self) -> bool {
        matches!(self.card, UpdateCard::Available { .. })
    }

    /// Returns true while a check, copy install, or update swap is in flight, gating actions that change the data
    /// folder or first-run installation choices.
    pub fn is_busy(&self) -> bool {
        self.is_checking || self.is_installing_copy || self.install == InstallActivity::Running
    }

    pub fn offers_install(&self) -> bool {
        matches!(self.card, UpdateCard::Available { can_install: true, .. })
    }

    pub fn can_start_install(&self) -> bool {
        self.offers_install() && !self.is_busy() && !self.is_install_refused
    }

    /// The page of GitHub that Open on GitHub opens, the tag of the verified version when this copy cannot install it
    /// or its download differs from the signed target, and the latest release for a signer whose endorsement ended.
    pub fn format_release_page(&self) -> Option<String> {
        match &self.card {
            UpdateCard::Available { version, can_install } if !can_install || self.is_install_refused => {
                Some(format!("{RELEASE_TAG_URL}{version}"))
            }
            UpdateCard::UnknownSigner => Some(RELEASE_PAGE_URL.to_owned()),
            _ => None,
        }
    }

    pub fn can_check(&self) -> bool {
        self.is_started && !self.is_busy()
    }
}

#[rustfmt::skip]
pub struct CardFacts<'a> {
    pub installation : &'a Installation,
    pub running      : ReleaseVersion,
    pub installed    : Option<&'a InstalledRecord>,
    pub exe_stamp    : Option<FileStamp>,
    pub manifest     : Option<&'a VerifiedManifest>,
    pub failure      : Option<&'a CheckFailure>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedManifest {
    pub version: ReleaseVersion,
    pub target: Option<ReleaseTarget>,
    pub changelog: Arc<str>,
}

impl VerifiedManifest {
    pub fn verify(
        bytes: &[u8],
        keys: &TrustedKeys,
        now_secs: Option<u64>,
        triple: Option<&str>,
    ) -> Result<Self, CheckFailure> {
        let update = keys.verify(bytes, now_secs).map_err(describe_check_error)?;
        let changelog = inflate_changelog(update.changelog_zlib).map_err(describe_fetch_error)?;
        // The page shows the changelog under the version of the manifest, so its first release heading matches it
        let first =
            validate_changelog(&changelog).map_err(|error| build_check_failure(format!("update changelog {error}")))?;
        if first != update.version {
            let text = format!("update changelog starts at v{first}, expected v{}", update.version);
            return Err(build_check_failure(text));
        }
        Ok(Self {
            version: update.version,
            target: triple
                .and_then(|triple| update.find_target(triple))
                .map(ReleaseTarget::from_target),
            changelog: changelog.into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseTarget {
    triple: String,
    sha256: [u8; 32],
    inflated_bytes: u32,
    compressed_bytes: u32,
}

impl ReleaseTarget {
    fn from_target(target: &UpdateTarget<'_>) -> Self {
        Self {
            triple: target.triple.to_owned(),
            sha256: target.sha256,
            inflated_bytes: target.inflated_bytes,
            compressed_bytes: target.compressed_bytes,
        }
    }

    fn as_target(&self) -> UpdateTarget<'_> {
        UpdateTarget {
            triple: &self.triple,
            sha256: self.sha256,
            inflated_bytes: self.inflated_bytes,
            compressed_bytes: self.compressed_bytes,
        }
    }
}

#[derive(Debug, Default)]
pub struct UpdaterReplies {
    pub has_changed: bool,
    pub finished_install: Option<Result<(), String>>,
}

#[rustfmt::skip]
pub struct Updater {
    keys             : TrustedKeys,
    source           : Arc<dyn ReleaseSource>,
    policy           : Option<UpdatePolicy>,
    data_dir         : Option<DataDir>,

    wake             : WakeProxy,
    gate             : SwapGate,
    reply_sender     : Sender<JobReply>,
    replies          : Receiver<JobReply>,

    is_started       : bool,
    has_checked      : bool,
    is_checking      : bool,
    state            : UpdateState,
    seen_state       : SeenFile,
    write_error      : Option<String>,
    manifest         : Option<VerifiedManifest>,
    refused_manifest : Option<VerifiedManifest>,
    status           : UpdateStatus,

    install_job      : Option<InstallJob>,
    install          : InstallActivity,

    #[cfg(test)]
    startup_tasks    : Option<thread::JoinHandle<()>>,
}

impl Updater {
    pub fn new(wake: WakeProxy, keys: TrustedKeys, source: Arc<dyn ReleaseSource>) -> Self {
        let (reply_sender, replies) = mpsc::channel();
        Self {
            keys,
            source,
            policy: None,
            data_dir: None,
            wake,
            gate: SwapGate::default(),
            reply_sender,
            replies,
            is_started: false,
            has_checked: false,
            is_checking: false,
            state: UpdateState::default(),
            seen_state: SeenFile::Unread,
            write_error: None,
            manifest: None,
            refused_manifest: None,
            status: UpdateStatus::default(),
            install_job: None,
            install: InstallActivity::Idle,
            #[cfg(test)]
            startup_tasks: None,
        }
    }

    /// Sets the eligibility policy for this window. Until a policy is set, the updater reads no files, starts no
    /// background threads, and never touches the installed executable.
    pub fn set_policy(&mut self, policy: UpdatePolicy) {
        self.policy = Some(policy);
    }

    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    pub fn is_busy(&self) -> bool {
        self.is_checking || self.install_job.is_some()
    }

    // The cleanup takes the installed exe of the policy, which a test points at its temporary folder
    pub fn run_startup_tasks(&mut self) {
        let Some(policy) = self.policy.as_ref().filter(|policy| policy.checks_automatically) else {
            return;
        };
        let is_this_copy = matches!(policy.installation, Installation::ThisCopy { .. });
        let installed = policy.installation.installed_exe().map(Path::to_path_buf);
        let spawned = thread::Builder::new()
            .name(UPDATER_THREAD_NAME.to_owned())
            .spawn(move || {
                if let Some(installed) = installed {
                    remove_install_leftovers(&installed);
                    if is_this_copy {
                        let _ = write_installed_version(&installed, APP_VERSION);
                    }
                }
            });
        #[cfg(test)]
        {
            self.startup_tasks = spawned.ok();
        }
        #[cfg(not(test))]
        drop(spawned);
    }

    #[cfg(test)]
    pub fn wait_for_startup_tasks(&mut self) {
        if let Some(tasks) = self.startup_tasks.take() {
            tasks.join().unwrap();
        }
    }

    /// Loads `update.state` and starts an automatic check if one is due. Called once the first-run and held-folder
    /// prompts are settled so no update file is written before the user chooses their data folder.
    pub fn start(&mut self, checks_updates: bool, now_secs: Option<u64>) -> bool {
        if self.policy.is_none() || self.is_started {
            return false;
        }
        self.is_started = true;
        self.read_state(now_secs);
        self.start_due_check(checks_updates, now_secs);
        self.update_status()
    }

    pub fn set_data_dir(&mut self, dir: Option<&DataDir>, now_secs: Option<u64>) -> bool {
        if self.data_dir.as_ref() == dir {
            return false;
        }
        self.data_dir = dir.cloned();
        self.seen_state = SeenFile::Unread;
        if !self.is_started {
            return false;
        }
        self.read_state(now_secs);
        self.update_status()
    }

    pub fn refresh(&mut self, now_secs: Option<u64>) -> bool {
        let Some(dir) = self.data_dir.as_ref().filter(|_| self.is_started) else {
            return false;
        };
        if SeenFile::read(&dir.path.join(STATE_FILE_NAME)) == self.seen_state {
            return false;
        }
        self.read_state(now_secs);
        self.update_status()
    }

    // The status reads the stamp of the installed exe here once per focus, which catches an exe replaced by hand
    pub fn check_if_due(&mut self, checks_updates: bool, now_secs: Option<u64>) -> bool {
        let has_started = self.start_due_check(checks_updates, now_secs);
        self.update_status() || has_started
    }

    pub fn check_now(&mut self, now_secs: Option<u64>) -> bool {
        if !self.is_started || self.is_busy() {
            return false;
        }
        let has_started = self.start_check(now_secs);
        self.update_status() || has_started
    }

    pub fn install_update(&mut self) -> bool {
        let (Some(policy), Some(manifest)) = (&self.policy, &self.manifest) else {
            return false;
        };
        let Installation::ThisCopy { exe } = &policy.installation else {
            return false;
        };
        let (UpdateCard::Available { can_install: true, .. }, Some(target)) = (&self.status.card, &manifest.target)
        else {
            return false;
        };
        if self.is_busy() || self.refused_manifest.is_some() {
            return false;
        }
        let job = UpdateInstallJob {
            source: Arc::clone(&self.source),
            exe: exe.clone(),
            data_dir: self.data_dir.clone(),
            base: self.state.clone(),
            manifest: manifest.clone(),
            target: target.clone(),
            gate: self.gate.clone(),
        };
        if !self.spawn(move || job.run()) {
            self.install = InstallActivity::Failed(SPAWN_ERROR.to_owned());
            return self.update_status();
        }
        self.install_job = Some(InstallJob::Update);
        self.install = InstallActivity::Running;
        self.update_status()
    }

    /// Starts the installed version and returns whether it launched so this window can close. On failure, records the
    /// error in the status.
    pub fn start_installed(&mut self) -> bool {
        let (Some(policy), UpdateCard::Installed { .. }) = (&self.policy, &self.status.card) else {
            return false;
        };
        let Installation::ThisCopy { exe } = &policy.installation else {
            return false;
        };
        self.write_error = start_nak(exe, &policy.restart_args).err().map(cap_failure_text);
        self.update_status();
        self.write_error.is_none()
    }

    pub fn install_copy(&mut self, request: InstallRequest) -> bool {
        if self.is_busy() {
            return false;
        }
        let gate = self.gate.clone();
        if !self.spawn(move || JobReply::CopyInstalled(request.run(&gate))) {
            let failure = JobReply::CopyInstalled(Err(SPAWN_ERROR.to_owned()));
            send_reply(&self.reply_sender, &self.wake, failure);
        }
        self.install_job = Some(InstallJob::Copy);
        self.update_status();
        true
    }

    pub fn receive_replies(&mut self, now_secs: Option<u64>) -> UpdaterReplies {
        let mut replies = UpdaterReplies::default();
        let mut has_reply = false;
        while let Ok(reply) = self.replies.try_recv() {
            has_reply = true;
            match reply {
                JobReply::Checked(write) => {
                    self.is_checking = false;
                    self.apply_write(write, now_secs);
                }
                JobReply::Installed {
                    manifest,
                    write,
                    outcome,
                } => {
                    self.install_job = None;
                    if let Some(write) = write {
                        self.apply_write(write, now_secs);
                    }
                    // A focus that read a newer manifest of another window during the job leaves the outcome to the
                    // manifest the job started for, so the card of the newer one shows neither a refusal nor a failure
                    let is_current = self.manifest.as_ref() == Some(&manifest);
                    self.install = match outcome {
                        Ok(InstallOutcome::Swapped | InstallOutcome::AlreadyInstalled) => InstallActivity::Idle,
                        Ok(InstallOutcome::Held) | Err(_) if !is_current => InstallActivity::Idle,
                        Ok(InstallOutcome::Held) => InstallActivity::Held,
                        Err(failure) => {
                            if failure.is_bad_download {
                                self.refused_manifest = Some(manifest);
                            }
                            InstallActivity::Failed(cap_failure_text(failure.text))
                        }
                    };
                }
                JobReply::CopyInstalled(result) => {
                    if let Some(InstallJob::Copy) = self.install_job.take() {
                        replies.finished_install = Some(result);
                    }
                }
            }
        }
        replies.has_changed = has_reply && self.update_status();
        replies
    }

    fn start_due_check(&mut self, checks_updates: bool, now_secs: Option<u64>) -> bool {
        let Some(policy) = &self.policy else {
            return false;
        };
        let is_allowed = policy.target.is_some() && policy.checks_automatically && checks_updates;
        if !self.is_started || self.is_busy() || !is_allowed {
            return false;
        }
        let is_due = match (now_secs, &self.data_dir) {
            (Some(now_secs), Some(_)) => is_check_due(&self.state, now_secs),
            _ => !self.has_checked,
        };
        is_due && self.start_check(now_secs)
    }

    fn start_check(&mut self, now_secs: Option<u64>) -> bool {
        let Some(policy) = &self.policy else {
            return false;
        };
        let job = CheckJob {
            source: Arc::clone(&self.source),
            keys: self.keys.clone(),
            triple: policy.target,
            now_secs,
            data_dir: self.data_dir.clone(),
            base: self.state.clone(),
        };
        if !self.spawn(move || JobReply::Checked(job.run())) {
            self.write_error = Some(SPAWN_ERROR.to_owned());
            return false;
        }
        self.has_checked = true;
        self.is_checking = true;
        true
    }

    fn spawn(&self, job: impl FnOnce() -> JobReply + Send + 'static) -> bool {
        let sender = self.reply_sender.clone();
        let wake = Arc::clone(&self.wake);
        let spawned = thread::Builder::new()
            .name(UPDATER_THREAD_NAME.to_owned())
            .spawn(move || send_reply(&sender, &wake, job()));
        spawned.is_ok()
    }

    // A file that is there and cannot be read keeps the state of this process, so the dot, the stored manifest, the
    // 24 hours and the guard of an install stay
    fn read_state(&mut self, now_secs: Option<u64>) {
        let Some(dir) = &self.data_dir else {
            self.verify_manifest(now_secs);
            return;
        };
        match read_state_file(&dir.path) {
            Ok((state, seen_state)) => {
                self.state = state;
                self.seen_state = seen_state;
                self.write_error = None;
                self.verify_manifest(now_secs);
            }
            Err(error) => {
                self.seen_state = SeenFile::read(&dir.path.join(STATE_FILE_NAME));
                self.write_error = Some(cap_failure_text(error));
            }
        }
    }

    fn apply_write(&mut self, write: StateWrite, now_secs: Option<u64>) {
        self.state = write.state;
        if let Some(stamp) = write.stamp {
            self.seen_state = SeenFile::Present(stamp);
        }
        self.write_error = write.error.map(cap_failure_text);
        match write.known_manifest {
            Some(manifest) => self.set_manifest(manifest),
            None => self.verify_manifest(now_secs),
        }
    }

    // A stored manifest that this build cannot verify stays in the file for the build that wrote it
    fn verify_manifest(&mut self, now_secs: Option<u64>) {
        let triple = self.policy.as_ref().and_then(|policy| policy.target);
        let stored = self.state.manifest.as_deref();
        let manifest = stored.and_then(|bytes| VerifiedManifest::verify(bytes, &self.keys, now_secs, triple).ok());
        self.set_manifest(manifest);
    }

    // The refusal of a download and the outcome of an install belong to the manifest they ran for, so a manifest that
    // a check of this window or a focus after another window brings starts without them
    fn set_manifest(&mut self, manifest: Option<VerifiedManifest>) {
        if manifest == self.manifest {
            return;
        }
        self.manifest = manifest;
        self.refused_manifest = None;
        if self.install_job.is_none() {
            self.install = InstallActivity::Idle;
        }
    }

    fn update_status(&mut self) -> bool {
        let Some(policy) = &self.policy else {
            return false;
        };
        let exe_stamp = match &policy.installation {
            Installation::ThisCopy { exe } => read_file_stamp(exe),
            _ => None,
        };
        let card = policy.running.map_or(UpdateCard::Current, |running| {
            build_card(&CardFacts {
                installation: &policy.installation,
                running,
                installed: self.state.installed.as_ref(),
                exe_stamp,
                manifest: self.manifest.as_ref(),
                failure: self.state.failure.as_ref(),
            })
        });
        let has_changelog = matches!(card, UpdateCard::Available { .. } | UpdateCard::Installed { .. });
        let status = UpdateStatus {
            changelog: (self.manifest.as_ref())
                .filter(|_| has_changelog)
                .map(|manifest| Arc::clone(&manifest.changelog)),
            card,
            install: self.install.clone(),
            is_checking: self.is_checking,
            is_installing_copy: matches!(self.install_job, Some(InstallJob::Copy)),
            is_install_refused: self.refused_manifest.is_some(),
            is_started: self.is_started,
            last_checked_secs: self.state.last_success_secs,
            error: (self.write_error.clone())
                .or_else(|| self.state.failure.as_ref().map(|failure| failure.text.clone())),
        };
        if status == self.status {
            return false;
        }
        self.status = status;
        #[cfg(feature = "e2e-test")]
        {
            e2e::write_status_line(&self.status);
            if e2e::takes_auto_install(&self.status) {
                self.install_update();
            }
        }
        true
    }
}

impl Drop for Updater {
    // A window that closes during the renames of a swap waits for them, and a swap after this is refused. A test window
    // waits for the startup cleanup too, so the temporary folder of the test outlives it on Windows
    fn drop(&mut self) {
        self.gate.close();
        #[cfg(test)]
        if let Some(tasks) = self.startup_tasks.take() {
            let _ = tasks.join();
        }
    }
}

/// Pure decision function deriving the [`UpdateCard`] from the installation mode, running version, recorded swap
/// stamp, verified manifest, and latest check failure.
pub fn build_card(facts: &CardFacts<'_>) -> UpdateCard {
    let is_this_copy = matches!(facts.installation, Installation::ThisCopy { .. });
    let installed = (facts.installed)
        .filter(|record| is_this_copy && Some(record.stamp) == facts.exe_stamp)
        .map(|record| record.version);
    match facts.manifest.filter(|manifest| manifest.version > facts.running) {
        Some(manifest) => match installed.filter(|&installed| manifest.version <= installed) {
            Some(installed) => UpdateCard::Installed { version: installed },
            None => UpdateCard::Available {
                version: manifest.version,
                can_install: is_this_copy && manifest.target.is_some() && facts.exe_stamp.is_some(),
            },
        },
        None if facts.failure.is_some_and(|failure| failure.kind == FailureKind::Signer) => UpdateCard::UnknownSigner,
        None => UpdateCard::Current,
    }
}

/// Returns true when 24 hours have passed since the last successful check and at least 1 hour has passed since any
/// failed attempt. Timestamps in the future are treated as due so a clock jump cannot silence checks.
pub fn is_check_due(state: &UpdateState, now_secs: u64) -> bool {
    let is_stale =
        (state.last_success_secs).is_none_or(|success| success > now_secs || now_secs - success >= CHECK_INTERVAL_SECS);
    let has_recent_failure = state.failure.is_some()
        && (state.last_attempt_secs)
            .is_some_and(|attempt| attempt <= now_secs && now_secs - attempt < RETRY_INTERVAL_SECS);
    is_stale && !has_recent_failure
}

/// Returns the embedded `CHANGELOG.md` history for this build, or an empty string if none was embedded.
pub fn read_history() -> &'static str {
    static HISTORY: OnceLock<String> = OnceLock::new();
    HISTORY.get_or_init(|| match EMBEDDED_CHANGELOG {
        [] => String::new(),
        zlib => inflate_changelog(zlib).unwrap_or_default(),
    })
}

pub fn read_unix_secs() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|since| since.as_secs())
}

enum InstallJob {
    Update,
    Copy,
}

enum JobReply {
    Checked(StateWrite),
    Installed {
        manifest: VerifiedManifest,
        write: Option<StateWrite>,
        outcome: Result<InstallOutcome, InstallFailure>,
    },
    CopyInstalled(Result<(), String>),
}

enum InstallOutcome {
    Swapped,
    AlreadyInstalled,
    Held,
}

struct InstallFailure {
    text: String,
    is_bad_download: bool,
}

impl From<String> for InstallFailure {
    fn from(text: String) -> Self {
        Self {
            text,
            is_bad_download: false,
        }
    }
}

struct StateWrite {
    state: UpdateState,
    stamp: Option<FileStamp>,
    error: Option<String>,
    /// The manifest of `state` as the job verified it, `None` when the job did not verify it.
    known_manifest: Option<Option<VerifiedManifest>>,
}

#[rustfmt::skip]
struct CheckJob {
    source   : Arc<dyn ReleaseSource>,
    keys     : TrustedKeys,
    triple   : Option<&'static str>,
    now_secs : Option<u64>,
    data_dir : Option<DataDir>,
    base     : UpdateState,
}

impl CheckJob {
    fn run(self) -> StateWrite {
        let fetched = (self.source.fetch_manifest())
            .map_err(describe_fetch_error)
            .and_then(|bytes| {
                let manifest = VerifiedManifest::verify(&bytes, &self.keys, self.now_secs, self.triple)?;
                Ok((bytes, manifest))
            });
        let mut known_manifest = None;
        let mut write = write_state(self.data_dir.as_ref(), &self.base, |state| {
            known_manifest = self.record(state, &fetched);
        });
        write.known_manifest = known_manifest;
        write
    }

    // @SECURITY A verified manifest of the latest release replaces the stored one at any version, so a manifest of a
    // leaked key at the highest version does not hold a client below the release that revokes that key
    fn record(
        &self,
        state: &mut UpdateState,
        fetched: &Result<(Vec<u8>, VerifiedManifest), CheckFailure>,
    ) -> Option<Option<VerifiedManifest>> {
        state.last_attempt_secs = self.now_secs.or(state.last_attempt_secs);
        let (bytes, manifest) = match fetched {
            Ok(fetched) => fetched,
            Err(failure) => {
                state.failure = Some(failure.clone());
                return None;
            }
        };
        state.last_success_secs = self.now_secs.or(state.last_success_secs);
        state.failure = None;
        state.manifest = Some(bytes.clone());
        Some(Some(manifest.clone()))
    }
}

#[rustfmt::skip]
struct UpdateInstallJob {
    source   : Arc<dyn ReleaseSource>,
    exe      : PathBuf,
    data_dir : Option<DataDir>,
    base     : UpdateState,
    manifest : VerifiedManifest,
    target   : ReleaseTarget,
    gate     : SwapGate,
}

impl UpdateInstallJob {
    // Under the lock the state is read again, so a version another window installed is not downloaded twice, and
    // installed_version is written before the lock goes
    fn run(self) -> JobReply {
        let (write, outcome) = match self.install() {
            Ok((write, outcome)) => (write, Ok(outcome)),
            Err(error) => (None, Err(error)),
        };
        JobReply::Installed {
            manifest: self.manifest,
            write,
            outcome,
        }
    }

    fn install(&self) -> Result<(Option<StateWrite>, InstallOutcome), InstallFailure> {
        // A folder that an uninstall left without nak gets no lock file
        if !self.exe.exists() && !has_install_leftovers(&self.exe) {
            return Err(NOT_INSTALLED_ERROR.to_owned().into());
        }
        let Some(lock) = lock_exe(&self.exe)? else {
            return Ok((None, InstallOutcome::Held));
        };
        // A lone .old of a failed rollback takes the name of the exe back first, so only an exe that an uninstall removed
        // while this window stayed open refuses the swap, which would put nak back into the folder
        lock.remove_leftovers();
        let Some(exe_stamp) = read_file_stamp(&self.exe) else {
            return Err(NOT_INSTALLED_ERROR.to_owned().into());
        };
        let (current, stamp) = match &self.data_dir {
            Some(dir) => match read_state_file(&dir.path)? {
                (state, SeenFile::Present(stamp)) => (state, Some(stamp)),
                (state, _) => (state, None),
            },
            None => (self.base.clone(), None),
        };
        let installed = (current.installed)
            .filter(|record| record.stamp == exe_stamp)
            .map(|record| record.version);
        if installed.is_some_and(|installed| installed >= self.manifest.version) {
            let write = StateWrite {
                state: current,
                stamp,
                error: None,
                known_manifest: None,
            };
            return Ok((Some(write), InstallOutcome::AlreadyInstalled));
        }
        let bytes = (self.source)
            .download_target(self.manifest.version, &self.target.as_target())
            .map_err(|error| InstallFailure {
                text: error.to_string(),
                is_bad_download: error.is_bad_download(),
            })?;
        let pass = lock.replace_exe(&bytes, &self.gate)?;
        // The exe is already swapped, and a version file that fails here is written again when the installed copy starts
        let _ = write_installed_version(&self.exe, &self.manifest.version.to_string());
        let record = read_file_stamp(&self.exe).map(|stamp| InstalledRecord {
            version: self.manifest.version,
            stamp,
        });
        let write = write_state(self.data_dir.as_ref(), &current, |state| state.installed = record);
        drop(pass);
        drop(lock);
        Ok((Some(write), InstallOutcome::Swapped))
    }
}

/// A state in the file that does not parse counts as empty, and this write replaces it.
fn write_state(dir: Option<&DataDir>, base: &UpdateState, mut change: impl FnMut(&mut UpdateState)) -> StateWrite {
    let mut written = None;
    let result = match dir {
        Some(dir) => dir
            .create_unless_portable()
            .and_then(|()| {
                update_atomically(&dir.path, STATE_FILE_NAME, false, |current| {
                    let mut state = current.and_then(UpdateState::parse).unwrap_or_default();
                    change(&mut state);
                    let bytes = state.encode();
                    written = Some(state);
                    Ok(bytes)
                })
            })
            .map(Some),
        None => Ok(None),
    };
    match (result, written) {
        (Ok(stamp), Some(state)) => StateWrite {
            state,
            stamp,
            error: None,
            known_manifest: None,
        },
        (result, _) => {
            let mut state = base.clone();
            change(&mut state);
            StateWrite {
                state,
                stamp: None,
                error: result.err(),
                known_manifest: None,
            }
        }
    }
}

fn read_state_file(dir: &Path) -> Result<(UpdateState, SeenFile), String> {
    let path = dir.join(STATE_FILE_NAME);
    match read_stamped_file(&path, MAX_STATE_BYTES) {
        Ok(Some((bytes, stamp))) => Ok((UpdateState::parse(&bytes).unwrap_or_default(), SeenFile::Present(stamp))),
        Ok(None) => Ok((UpdateState::default(), SeenFile::Missing)),
        Err(error) => Err(format_file_error("read", &path, &error)),
    }
}

// The reply wakes the event loop, which takes it in the next turn and lets go of the buttons the job held
fn send_reply(sender: &Sender<JobReply>, wake: &WakeProxy, reply: JobReply) {
    if sender.send(reply).is_ok()
        && let Some(proxy) = &*ignore_poison(wake.lock())
    {
        let _ = proxy.send_event(());
    }
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    fs::metadata(path)
        .ok()
        .map(|metadata| FileStamp::from_metadata(&metadata))
}

fn build_check_failure(text: String) -> CheckFailure {
    CheckFailure {
        kind: FailureKind::Check,
        text: cap_failure_text(text),
    }
}

fn describe_fetch_error(error: FetchError) -> CheckFailure {
    build_check_failure(error.to_string())
}

// @SECURITY Only a release whose endorsement by a compiled key and whose own signature both verified sends the person
// to GitHub. A key this build does not know and a revoked key stay plain failures, since anyone who can publish a
// release signs it with a key that person made and writes the release page it would open.
fn describe_check_error(error: UpdateCheckError) -> CheckFailure {
    let kind = match error {
        UpdateCheckError::EndorsementExpired { .. } | UpdateCheckError::ClockUnreadable { .. } => FailureKind::Signer,
        UpdateCheckError::Malformed(_)
        | UpdateCheckError::RevokedSigner
        | UpdateCheckError::RevokedEndorser
        | UpdateCheckError::UnknownSigner
        | UpdateCheckError::UntrustedEndorser
        | UpdateCheckError::BadEndorsement
        | UpdateCheckError::BadSignature => FailureKind::Check,
    };
    CheckFailure {
        kind,
        text: cap_failure_text(format!("update manifest {error}")),
    }
}

#[cfg(test)]
pub(crate) mod tests;
