//! Test seams for the updater end-to-end test, compiled only in debug builds with the `update-e2e-test` feature.
//! Redirects release fetches to a local port and logs each `UpdateStatus` transition for the test harness.

use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};

use nak_abi::update::{ReleaseVersion, UpdateTarget};

use super::fetch::{self, FetchError};
use super::{InstallActivity, ReleaseSource, UpdateCard, UpdateStatus};
use crate::net::{Host, HttpsUrl};

/// Test Ed25519 public key (seed `[0x45; 32]`) added to trusted keys under `update-e2e-test`.
pub const TEST_UPDATE_KEY: [u8; 32] = [
    0x63, 0x55, 0x69, 0x1C, 0x17, 0x8A, 0x8F, 0xF9, 0x10, 0x07, 0xA7, 0x47, 0x8A, 0xFB, 0x95, 0x5E, 0xF7, 0x35, 0x2C,
    0x63, 0xE7, 0xB2, 0x57, 0x03, 0x98, 0x4C, 0xF7, 0x8B, 0x26, 0xE2, 0x1A, 0x56,
];
const RELEASES_PORT_VARIABLE: &str = "NAK_E2E_RELEASES_PORT";
const AUTO_INSTALL_VARIABLE: &str = "NAK_E2E_AUTO_INSTALL";
const STATUS_LOG_VARIABLE: &str = "NAK_E2E_STATUS_LOG";
const RELEASES_PATH: &str = "/nak-labs/nak/releases";

static HAS_AUTO_INSTALLED: AtomicBool = AtomicBool::new(false);

pub struct LocalReleases {
    releases_url: String,
}

impl LocalReleases {
    pub fn from_env() -> Option<Self> {
        let port: u16 = env::var(RELEASES_PORT_VARIABLE).ok()?.parse().ok()?;
        Some(Self {
            releases_url: format!("https://127.0.0.1:{port}{RELEASES_PATH}"),
        })
    }
}

impl ReleaseSource for LocalReleases {
    fn fetch_manifest(&self) -> Result<Vec<u8>, FetchError> {
        let url = format!("{}/latest/download/update-v1", self.releases_url);
        fetch::fetch_manifest(open_local_hop, &url)
    }

    fn download_target(&self, version: ReleaseVersion, target: &UpdateTarget<'_>) -> Result<Vec<u8>, FetchError> {
        let url = format!("{}/download", self.releases_url);
        fetch::download_target(open_local_hop, &url, version, target)
    }
}

// Only the loopback address of the harness is reached, so a redirect elsewhere fails as a host without a public address
fn open_local_hop(url: &HttpsUrl, request: &[u8]) -> Result<TcpStream, FetchError> {
    if url.host() != &Host::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST)) {
        return Err(FetchError::NoPublicAddress);
    }
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, url.port())).map_err(FetchError::Connect)?;
    socket.write_all(request).map_err(FetchError::Io)?;
    Ok(socket)
}

pub fn write_status_line(status: &UpdateStatus) {
    let Some(path) = env::var_os(STATUS_LOG_VARIABLE) else {
        return;
    };
    let line = format_status_line(status);
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = written {
        let _ = writeln!(io::stderr(), "cannot write the status log: {error}");
    }
}

/// Returns true once when `NAK_E2E_AUTO_INSTALL` is set and the card offers an in-place install.
pub fn takes_auto_install(status: &UpdateStatus) -> bool {
    let offers_install = matches!(status.card, UpdateCard::Available { can_install: true, .. })
        && status.install == InstallActivity::Idle
        && !status.is_checking;
    offers_install && env::var_os(AUTO_INSTALL_VARIABLE).is_some() && !HAS_AUTO_INSTALLED.swap(true, Ordering::Relaxed)
}

fn format_status_line(status: &UpdateStatus) -> String {
    let card = match &status.card {
        UpdateCard::Current => "current".to_owned(),
        UpdateCard::Available {
            version,
            can_install: true,
        } => format!("available {version}"),
        UpdateCard::Available { version, .. } => format!("available {version} on github"),
        UpdateCard::Installed { version } => format!("installed {version}"),
        UpdateCard::UnknownSigner => "unknown signer".to_owned(),
    };
    let install = match &status.install {
        InstallActivity::Idle => "idle".to_owned(),
        InstallActivity::Running => "running".to_owned(),
        InstallActivity::Held => "held".to_owned(),
        InstallActivity::Failed(error) => format!("failed {error}"),
    };
    let error = status.error.as_deref().unwrap_or("none");
    let dot = u8::from(status.has_dot());
    let checking = u8::from(status.is_checking);
    let controls = [
        status.can_start_install(),
        status.format_release_page().is_some(),
        status.can_check(),
    ]
    .map(u8::from);
    let [install_button, release_page, check_button] = controls;
    format!(
        "card={card}|dot={dot}|install={install}|checking={checking}|error={error}|install_button={install_button}\
         |release_page={release_page}|check_button={check_button}\n"
    )
}
