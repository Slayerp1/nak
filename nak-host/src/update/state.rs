use nak_abi::update::{MAX_UPDATE_MANIFEST_BYTES, ReleaseVersion};

use crate::data_dir::{FILE_STAMP_BYTES, FileStamp};

pub const STATE_FILE_NAME: &str = "update.state";
const STATE_MAGIC: [u8; 4] = *b"NAKS";
const STATE_FORMAT_VERSION: u8 = 1;
const MAX_FAILURE_TEXT_BYTES: usize = 1024;
const ABSENT: u8 = 0;
const PRESENT: u8 = 1;
const FAILURE_OF_CHECK: u8 = 0;
const FAILURE_OF_SIGNER: u8 = 1;

/// Persisted update check and installation state stored in `update.state`.
#[rustfmt::skip]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateState {
    pub last_success_secs : Option<u64>,
    pub last_attempt_secs : Option<u64>,
    pub failure           : Option<CheckFailure>,
    pub manifest          : Option<Vec<u8>>,
    pub installed         : Option<InstalledRecord>,
}

impl UpdateState {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(64 + self.manifest.as_ref().map_or(0, Vec::len));
        bytes.extend_from_slice(&STATE_MAGIC);
        bytes.push(STATE_FORMAT_VERSION);
        write_optional_secs(&mut bytes, self.last_success_secs);
        write_optional_secs(&mut bytes, self.last_attempt_secs);
        match &self.failure {
            Some(failure) => {
                let text = cut_at_char_boundary(&failure.text, MAX_FAILURE_TEXT_BYTES);
                bytes.push(PRESENT);
                bytes.push(match failure.kind {
                    FailureKind::Check => FAILURE_OF_CHECK,
                    FailureKind::Signer => FAILURE_OF_SIGNER,
                });
                bytes.extend_from_slice(&(text.len() as u16).to_le_bytes());
                bytes.extend_from_slice(text.as_bytes());
            }
            None => bytes.push(ABSENT),
        }
        let manifest = self.manifest.as_deref().unwrap_or_default();
        bytes.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        bytes.extend_from_slice(manifest);
        match &self.installed {
            Some(installed) => {
                bytes.push(PRESENT);
                let version = installed.version;
                for part in [version.major, version.minor, version.patch] {
                    bytes.extend_from_slice(&part.to_le_bytes());
                }
                bytes.extend_from_slice(&installed.stamp.encode());
            }
            None => bytes.push(ABSENT),
        }
        bytes
    }

    /// Returns `None` for unknown format versions, truncated buffers, or trailing bytes.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let mut reader = StateReader { rest: bytes };
        if reader.take_array::<4>()? != STATE_MAGIC || reader.take_byte()? != STATE_FORMAT_VERSION {
            return None;
        }
        let last_success_secs = reader.take_optional_secs()?;
        let last_attempt_secs = reader.take_optional_secs()?;
        let failure = match reader.take_byte()? {
            ABSENT => None,
            PRESENT => {
                let kind = match reader.take_byte()? {
                    FAILURE_OF_CHECK => FailureKind::Check,
                    FAILURE_OF_SIGNER => FailureKind::Signer,
                    _ => return None,
                };
                let len = usize::from(u16::from_le_bytes(reader.take_array::<2>()?));
                let text = str::from_utf8(reader.take_slice(len)?).ok()?.to_owned();
                Some(CheckFailure { kind, text })
            }
            _ => return None,
        };
        let manifest_len = u32::from_le_bytes(reader.take_array::<4>()?) as usize;
        if manifest_len > MAX_UPDATE_MANIFEST_BYTES {
            return None;
        }
        let manifest = reader.take_slice(manifest_len)?;
        let manifest = (!manifest.is_empty()).then(|| manifest.to_vec());
        let installed = match reader.take_byte()? {
            ABSENT => None,
            PRESENT => {
                let [major, minor, patch] = [(); 3].map(|()| reader.take_array::<2>().map(u16::from_le_bytes));
                let version = ReleaseVersion {
                    major: major?,
                    minor: minor?,
                    patch: patch?,
                };
                let stamp = FileStamp::decode(&reader.take_array::<FILE_STAMP_BYTES>()?)?;
                Some(InstalledRecord { version, stamp })
            }
            _ => return None,
        };
        reader.rest.is_empty().then_some(Self {
            last_success_secs,
            last_attempt_secs,
            failure,
            manifest,
            installed,
        })
    }
}

/// Cuts an error text on a char boundary to the length the state file keeps, so a window holds the text another window
/// reads back.
pub(super) fn cap_failure_text(mut text: String) -> String {
    let end = cut_at_char_boundary(&text, MAX_FAILURE_TEXT_BYTES).len();
    text.truncate(end);
    text
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckFailure {
    pub kind: FailureKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FailureKind {
    Check,
    Signer,
}

/// Version written into the installed executable path, honored while the executable keeps the stamp of that swap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstalledRecord {
    pub version: ReleaseVersion,
    pub stamp: FileStamp,
}

struct StateReader<'a> {
    rest: &'a [u8],
}

impl<'a> StateReader<'a> {
    fn take_slice(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        Some(taken)
    }

    fn take_array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (taken, rest) = self.rest.split_first_chunk::<N>()?;
        self.rest = rest;
        Some(*taken)
    }

    fn take_byte(&mut self) -> Option<u8> {
        self.take_array::<1>().map(|[byte]| byte)
    }

    fn take_optional_secs(&mut self) -> Option<Option<u64>> {
        match self.take_byte()? {
            ABSENT => Some(None),
            PRESENT => Some(Some(u64::from_le_bytes(self.take_array::<8>()?))),
            _ => None,
        }
    }
}

fn write_optional_secs(bytes: &mut Vec<u8>, secs: Option<u64>) {
    match secs {
        Some(secs) => {
            bytes.push(PRESENT);
            bytes.extend_from_slice(&secs.to_le_bytes());
        }
        None => bytes.push(ABSENT),
    }
}

fn cut_at_char_boundary(text: &str, max_bytes: usize) -> &str {
    let end = (0..=max_bytes.min(text.len()))
        .rev()
        .find(|&end| text.is_char_boundary(end))
        .unwrap_or_default();
    text.get(..end).unwrap_or_default()
}
