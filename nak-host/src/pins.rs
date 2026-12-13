//! The publisher key of each remote host, the version floor of each app and the key position of each rotated publisher,
//! kept in `known_origins.bin` of the data folder.
//! The file is read by length, magic, reader version, checksum and records in turn, and only a missing file reads as empty.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::mem;
use std::net::IpAddr;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::crash_report::ignore_poison;
use crate::data_dir::{DataDir, format_file_error, rename_under_lock, update_atomically};
use crate::net::{
    KeySource, LoadError, PublisherChain, RemoteAddress, WakeProxy, format_host_with_port, is_public_server_name,
};
use nak_abi::delegation::validate_dns_name;
use nak_abi::nak_file::{NakHeader, parse_nak_envelope};
use nak_abi::rotation::PublisherIdentity;
use nak_ui::Tone;

pub(crate) const PINS_FILE_NAME: &str = "known_origins.bin";
const DAMAGED_PREFIX: &str = "known_origins.damaged-";
const DAMAGED_SUFFIX: &str = ".bin";
const MAGIC: [u8; 8] = [0x15, b'N', b'A', b'K', b'P', b'I', b'N', b'S'];
const READER_VERSION: u16 = 1;
const WRITER_VERSION: u16 = 1;
const HEADER_BYTES: usize = 16;
const TRAILER_BYTES: usize = 32;
const RESERVED_AT: usize = HEADER_BYTES - 4;
const RECORD_HEAD_BYTES: usize = 4;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const KIND_HOST_PIN: u16 = 1;
const KIND_APP_FLOOR: u16 = 2;
const KIND_KEY_POSITION: u16 = 3;
const HOST_PIN_FIELDS_BYTES: usize = 32 + 2 + 8 + 1;
const APP_FLOOR_FIELDS_BYTES: usize = 32 + 16 + 4;
const KEY_POSITION_FIELDS_BYTES: usize = 32 + 32 + 2;
const SECS_PER_DAY: u64 = 86_400;
const WRITER_THREAD_NAME: &str = "nak-pins";
const VERIFIED_STATUS: &str = "Verified";
const PINNED_STATUS: &str = "Pinned";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HostPin {
    pub genesis: [u8; 32],
    pub pinned_at: u64,
}

/// What the network thread checks on a connection before a request of a load leaves, `None` in place of this value
/// when the store holds neither.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PinExpectation {
    pub host: Option<HostPin>,
    pub position: Option<PublisherIdentity>,
}

impl PinExpectation {
    pub fn new(host: Option<HostPin>, position: Option<PublisherIdentity>) -> Option<Self> {
        (host.is_some() || position.is_some()).then_some(Self { host, position })
    }

    /// A resumed connection shows the leaf of its ticket without the keys between, so it passes only at the saved
    /// position itself.
    pub fn accepts_resumed(&self, last: &PublisherIdentity) -> bool {
        self.host.is_none_or(|host| host.genesis == last.genesis)
            && self.position.is_none_or(|position| position == *last)
    }

    pub fn find_conflict(&self, shown: &PublisherChain, source: KeySource) -> Option<LoadError> {
        if let Some(saved) = self.host
            && saved.genesis != shown.id.genesis
        {
            return Some(LoadError::PinMismatch {
                saved,
                shown: shown.id.genesis,
                source,
            });
        }
        let saved = self.position?;
        (!holds_position(saved, shown)).then_some(LoadError::KeyPositionConflict {
            saved_signing_key: saved.active,
            shown: shown.id,
            is_downgrade: shown.id.chain_len < saved.chain_len,
        })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyStatus {
    File,
    /// An app of a folder opened from the disk, whose key is not saved.
    Folder,
    Unsaved,
    FirstVisit,
    Pinned,
    Verified,
}

impl KeyStatus {
    pub fn is_checked(self) -> bool {
        matches!(self, Self::Pinned | Self::Verified)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PublisherKey {
    pub genesis: [u8; 32],
    pub rotations: u16,
    pub status: KeyStatus,
}

impl PublisherKey {
    pub fn pick_tone(&self) -> Tone {
        if self.status.is_checked() {
            Tone::Success
        } else {
            Tone::Neutral
        }
    }

    pub fn format_status(&self) -> Option<Cow<'static, str>> {
        match self.status {
            KeyStatus::File | KeyStatus::Folder => None,
            KeyStatus::Verified => Some(Cow::Borrowed(VERIFIED_STATUS)),
            KeyStatus::Pinned => Some(Cow::Borrowed(PINNED_STATUS)),
            KeyStatus::Unsaved | KeyStatus::FirstVisit => {
                let [first, second, .., last] = self.genesis;
                Some(Cow::Owned(format!("Key {first:02x}{second:02x}..{last:02x}")))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinStoreError {
    Damaged(String),
    Newer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SameKey {
    pub first_host: Option<String>,
    pub more_hosts: usize,
    pub other_apps: usize,
}

#[rustfmt::skip]
pub struct PinStore {
    dir            : Option<DataDir>,
    wake           : WakeProxy,
    pins           : Pins,
    error          : Option<PinStoreError>,
    seen           : Seen,
    in_flight      : Option<Vec<PinChange>>,
    pending        : Vec<PinChange>,
    moved          : Vec<PublisherIdentity>,
    write_error    : Option<String>,
    writer         : Option<Writer>,
    read_unix_secs : fn() -> u64,
}

impl PinStore {
    pub fn new(dir: Option<DataDir>, wake: WakeProxy) -> Self {
        Self {
            dir,
            wake,
            pins: Pins::empty(),
            error: None,
            seen: Seen::Unread,
            in_flight: None,
            pending: Vec::new(),
            moved: Vec::new(),
            write_error: None,
            writer: None,
            read_unix_secs,
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_ref().map(|dir| dir.path.as_path())
    }

    pub fn validate_load(&mut self, remote: &RemoteAddress) -> Result<Option<PinExpectation>, LoadError> {
        if !remote.has_public_host() {
            return Ok(None);
        }
        self.refresh();
        self.validate_ready()?;
        let pin = self.find_host_pin(remote);
        if let (Some(key), Some(saved)) = (remote.key(), pin)
            && *key != saved.genesis
        {
            return Err(LoadError::PinMismatch {
                saved,
                shown: *key,
                source: KeySource::Link,
            });
        }
        let genesis = pin.map(|pin| pin.genesis).or(remote.key().copied());
        let position = genesis.and_then(|genesis| self.find_position(&genesis));
        Ok(PinExpectation::new(pin, position))
    }

    /// `image` passed `verify_nak`.
    pub fn record_load(&mut self, remote: &RemoteAddress, image: &[u8]) -> Result<KeyStatus, LoadError> {
        let envelope = parse_nak_envelope(image)
            .map_err(|error| LoadError::Protocol(format!("the app does not parse, {error}")))?;
        let chain = PublisherChain::from_chain(envelope.header.pubkey, envelope.key_chain);
        self.record_pins(remote, &chain, Some(&envelope.header))
    }

    /// Pins the host of `remote` to `identity`, the publisher of its connection, as `record_load` does for a page without
    /// an app, and leaves every floor as it is.
    pub fn record_host(&mut self, remote: &RemoteAddress, identity: &PublisherChain) -> Result<KeyStatus, LoadError> {
        self.record_pins(remote, identity, None)
    }

    /// The status of the key of a guest at `remote` that `record_load` already checked, read without a change to the
    /// store.
    pub fn read_key_status(&mut self, remote: &RemoteAddress) -> KeyStatus {
        if remote.key().is_some() {
            return KeyStatus::Verified;
        }
        if !remote.has_public_host() {
            return KeyStatus::Unsaved;
        }
        self.refresh();
        match self.find_host_pin(remote) {
            Some(_) => KeyStatus::Pinned,
            None => KeyStatus::FirstVisit,
        }
    }

    /// Takes the key that `refused` showed for the host of `remote`, a server of another key or a fork of the saved
    /// position. The floors of the old key stay with that key.
    // @SECURITY The page acts on the store it was built from, so a page left open while this window or another one moved
    // the pin or the position does not change the store, and its reload shows the page of the store as it is
    pub fn trust_key(&mut self, remote: &RemoteAddress, refused: &LoadError) {
        self.refresh();
        if self.error.is_some() {
            return;
        }
        let key = HostKey::from_remote(remote);
        let replaced_pin = self.find_host_pin(remote).map(|pin| pin.genesis);
        let pinned_at = (self.read_unix_secs)();
        let change = match *refused {
            LoadError::PinMismatch {
                saved,
                shown,
                source: KeySource::Server,
            } if replaced_pin == Some(saved.genesis) => PinChange::ReplaceHostPin {
                key,
                pin: HostPin {
                    genesis: shown,
                    pinned_at,
                },
                replaced: saved.genesis,
            },
            // @INVARIANT A key position holds at least one link, or the file that holds it reads as damaged
            LoadError::KeyPositionConflict {
                saved_signing_key,
                shown,
                is_downgrade: false,
            } if shown.chain_len > 0
                && self.find_position(&shown.genesis).map(|position| position.active) == Some(saved_signing_key) =>
            {
                PinChange::ReplacePosition {
                    key,
                    pin: HostPin {
                        genesis: shown.genesis,
                        pinned_at,
                    },
                    replaced_pin,
                    position: shown,
                    replaced_active: saved_signing_key,
                }
            }
            _ => return,
        };
        self.make_changes(vec![change]);
    }

    /// The key positions that a load or a trusted key moved since the last call, for the calls of the open guests.
    pub fn take_moved_positions(&mut self) -> Vec<PublisherIdentity> {
        mem::take(&mut self.moved)
    }

    /// Renames a damaged file under its lock, so the next load starts an empty store. A file that parses by then stays.
    pub fn move_damaged_file_aside(&mut self) -> Result<(), String> {
        self.refresh();
        if !matches!(self.error, Some(PinStoreError::Damaged(_))) {
            return Ok(());
        }
        let Some(dir) = self.dir.as_ref().map(|dir| dir.path.clone()) else {
            return Ok(());
        };
        let unix_secs = (self.read_unix_secs)();
        rename_under_lock(&dir, PINS_FILE_NAME, |path| {
            let is_damaged = match read_capped(path) {
                Ok(bytes) => matches!(Pins::parse(&bytes), Err(PinStoreError::Damaged(_))),
                Err(error) => error.kind() != ErrorKind::NotFound,
            };
            is_damaged.then(|| find_free_damaged_name(&dir, unix_secs))
        })?;
        self.pins = Pins::empty();
        self.error = None;
        self.seen = Seen::Unread;
        self.pending.clear();
        self.write_error = None;
        Ok(())
    }

    pub fn take_writer_answers(&mut self) {
        while let Some(answer) = self.writer.as_ref().and_then(|writer| writer.answers.try_recv().ok()) {
            self.take_answer(answer);
        }
    }

    pub fn write_error(&self) -> Option<&str> {
        self.write_error.as_deref()
    }

    pub fn find_same_key(
        &mut self,
        genesis: &[u8; 32],
        own_host: Option<&RemoteAddress>,
        own_app: Option<&[u8; 16]>,
    ) -> Option<SameKey> {
        self.refresh();
        self.validate_ready().ok()?;
        let own_host = own_host.map(HostKey::from_remote);
        let mut hosts = (self.pins.hosts.iter())
            .filter(|(key, saved)| {
                saved.value.genesis == *genesis && Some(*key) != own_host.as_ref() && is_public_server_name(&key.host)
            })
            .map(|(key, _)| key);
        let first_host = hosts.next().map(|key| format_host_with_port(&key.host, key.port));
        let more_hosts = hosts.count();
        let other_apps = (self.pins.floors.keys())
            .filter(|key| key.genesis == *genesis && Some(&key.app_id) != own_app)
            .count();
        let same_key = SameKey {
            first_host,
            more_hosts,
            other_apps,
        };
        (same_key.first_host.is_some() || other_apps > 0).then_some(same_key)
    }

    /// Takes the answers of the writer, then reads the file again when its trailer moved.
    fn refresh(&mut self) {
        self.take_writer_answers();
        let Some(dir) = &self.dir else {
            return;
        };
        let path = dir.path.join(PINS_FILE_NAME);
        if read_trailer(&path).is_some_and(|seen| seen == self.seen) {
            return;
        }
        self.read_file(&path);
    }

    fn read_file(&mut self, path: &Path) {
        let parsed = match read_capped(path) {
            Ok(bytes) => Pins::parse(&bytes).map(|pins| {
                let seen = find_trailer(&bytes).map_or(Seen::Unread, Seen::Present);
                (pins, seen)
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok((Pins::empty(), Seen::Missing)),
            Err(error) => Err(PinStoreError::Damaged(format_file_error("read", path, &error))),
        };
        match parsed {
            Ok((pins, seen)) => {
                self.pins = pins;
                self.seen = seen;
                self.error = None;
                for change in self.in_flight.iter().flatten().chain(&self.pending) {
                    self.pins.apply(change);
                }
            }
            Err(error) => {
                self.seen = Seen::Unread;
                self.error = Some(error);
            }
        }
    }

    fn validate_ready(&self) -> Result<(), LoadError> {
        match &self.error {
            Some(error) => Err(LoadError::PinStore(error.clone())),
            None => Ok(()),
        }
    }

    fn find_host_pin(&self, remote: &RemoteAddress) -> Option<HostPin> {
        let key = HostKey::from_remote(remote);
        self.pins.hosts.get(&key).map(|saved| saved.value)
    }

    fn find_position(&self, genesis: &[u8; 32]) -> Option<PublisherIdentity> {
        self.pins.positions.get(genesis).map(|saved| saved.value)
    }

    // A rollback is found before any change, so it does not pin the host
    fn record_pins(
        &mut self,
        remote: &RemoteAddress,
        identity: &PublisherChain,
        app: Option<&NakHeader>,
    ) -> Result<KeyStatus, LoadError> {
        let has_link_key = remote.key().is_some();
        if !remote.has_public_host() {
            return Ok(if has_link_key {
                KeyStatus::Verified
            } else {
                KeyStatus::Unsaved
            });
        }
        self.refresh();
        self.validate_ready()?;
        let genesis = identity.id.genesis;
        let saved = self.find_host_pin(remote);
        // @SECURITY The key position is checked on every host of the publisher, so a retired key fails on a host
        // this computer did not know yet
        let position = self.find_position(&genesis);
        let source = if has_link_key {
            KeySource::Link
        } else {
            KeySource::Server
        };
        if let Some(error) =
            PinExpectation::new(saved, position).and_then(|expected| expected.find_conflict(identity, source))
        {
            return Err(error);
        }
        let pin = HostPin {
            genesis,
            pinned_at: (self.read_unix_secs)(),
        };
        let mut changes = vec![PinChange::PinHost {
            key: HostKey::from_remote(remote),
            pin,
        }];
        if identity.id.chain_len > position.map_or(0, |position| position.chain_len) {
            changes.push(PinChange::MovePosition(identity.clone()));
        }
        if let Some(header) = app {
            let key = AppKey {
                genesis,
                app_id: header.app_id,
            };
            if let Some(floor) = self.pins.floors.get(&key)
                && header.app_version < floor.value
            {
                return Err(LoadError::Rollback {
                    floor: floor.value,
                    version: header.app_version,
                });
            }
            changes.push(PinChange::RaiseFloor {
                key,
                version: header.app_version,
            });
        }
        self.make_changes(changes);
        Ok(match (has_link_key, saved) {
            (true, _) => KeyStatus::Verified,
            (false, Some(_)) => KeyStatus::Pinned,
            (false, None) => KeyStatus::FirstVisit,
        })
    }

    fn make_changes(&mut self, changes: Vec<PinChange>) {
        for change in changes {
            if !self.pins.apply(&change) {
                continue;
            }
            match &change {
                PinChange::MovePosition(chain) => self.moved.push(chain.id),
                PinChange::ReplacePosition { position, .. } => self.moved.push(*position),
                PinChange::PinHost { .. } | PinChange::ReplaceHostPin { .. } | PinChange::RaiseFloor { .. } => {}
            }
            if self.dir.is_some() {
                self.pending.push(change);
            }
        }
        self.send_pending();
    }

    fn send_pending(&mut self) {
        if self.in_flight.is_some() || self.pending.is_empty() {
            return;
        }
        let Some(dir) = &self.dir else {
            return;
        };
        if self.writer.is_none() {
            match Writer::spawn(dir.clone(), self.wake.clone()) {
                Ok(writer) => self.writer = Some(writer),
                Err(error) => {
                    self.write_error = Some(error);
                    return;
                }
            }
        }
        let Some(writer) = &self.writer else {
            return;
        };
        let batch = mem::take(&mut self.pending);
        if writer.batches.send(batch.clone()).is_err() {
            self.pending = batch;
            self.write_error = Some("the thread that writes the saved keys stopped".to_owned());
            return;
        }
        self.in_flight = Some(batch);
    }

    fn take_answer(&mut self, answer: Result<Written, WriteError>) {
        let batch = self.in_flight.take().unwrap_or_default();
        match answer {
            Ok(written) => {
                self.seen = Seen::Present(written.trailer);
                self.write_error = None;
                self.pins = written.pins;
                for change in &self.pending {
                    self.pins.apply(change);
                }
                self.send_pending();
            }
            Err(WriteError::Io(error)) => {
                self.pending.splice(0..0, batch);
                self.write_error = Some(error);
            }
            Err(WriteError::Store(error)) => {
                self.pending.splice(0..0, batch);
                self.error = Some(error);
                self.seen = Seen::Unread;
            }
        }
    }
}

impl Drop for PinStore {
    fn drop(&mut self) {
        let answer = (self.in_flight.as_ref())
            .and(self.writer.as_ref())
            .and_then(|writer| writer.answers.recv().ok());
        if let Some(answer) = answer {
            self.take_answer(answer);
        }
        if self.error.is_none() {
            self.send_pending();
        }
        if let Some(writer) = self.writer.take() {
            drop(writer.batches);
            let _ = writer.thread.join();
        }
    }
}

/// The UTC date of a pin, left out for a time of 0 and for one more than a day ahead of `unix_secs`.
pub fn format_pinned_date(pinned_at: u64, unix_secs: u64) -> Option<String> {
    if pinned_at == 0 || pinned_at > unix_secs.saturating_add(SECS_PER_DAY) {
        return None;
    }
    Some(format_utc_date(pinned_at))
}

/// Formats a Unix timestamp in seconds as a UTC `YYYY-MM-DD` date.
pub fn format_utc_date(unix_secs: u64) -> String {
    let (year, month, day) = calculate_civil_date((unix_secs / SECS_PER_DAY) as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The publisher of an image with the keys of its chain, `None` for an image that does not parse.
pub(crate) fn parse_app_identity(image: &[u8]) -> Option<PublisherChain> {
    let envelope = parse_nak_envelope(image).ok()?;
    Some(PublisherChain::from_chain(envelope.header.pubkey, envelope.key_chain))
}

#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pins {
    hosts          : BTreeMap<HostKey, Saved<HostPin>>,
    floors         : BTreeMap<AppKey, Saved<u32>>,
    positions      : BTreeMap<[u8; 32], Saved<PublisherIdentity>>,
    unknown        : Vec<u8>,
    writer_version : u16,
    reserved       : [u8; 4],
}

impl Pins {
    fn empty() -> Self {
        Self {
            hosts: BTreeMap::new(),
            floors: BTreeMap::new(),
            positions: BTreeMap::new(),
            unknown: Vec::new(),
            writer_version: WRITER_VERSION,
            reserved: [0; 4],
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self, PinStoreError> {
        let damaged = |reason: &str| Err(PinStoreError::Damaged(reason.to_owned()));
        if bytes.is_empty() {
            return damaged("the file is empty");
        }
        let Some(reserved) = read_array(bytes, RESERVED_AT) else {
            return damaged("the file is shorter than its header");
        };
        if bytes.len() > MAX_FILE_BYTES {
            return damaged("the file is larger than 16 MiB");
        }
        if bytes.first_chunk() != Some(&MAGIC) {
            return damaged("the file does not start with the bytes of a pin store");
        }
        let (Some(min_reader_version), Some(writer_version)) = (read_u16(bytes, 8), read_u16(bytes, 10)) else {
            return damaged("the file is shorter than its header");
        };
        if min_reader_version == 0 {
            return damaged("the reader version of the file is 0");
        }
        if min_reader_version > READER_VERSION {
            return Err(PinStoreError::Newer);
        }
        let Some((body, trailer)) =
            (bytes.split_last_chunk::<TRAILER_BYTES>()).filter(|(body, _)| body.len() >= HEADER_BYTES)
        else {
            return damaged("the file is shorter than its header and checksum");
        };
        if writer_version < min_reader_version {
            return damaged("the writer version of the file is below its reader version");
        }
        let checksum: [u8; 32] = Sha256::digest(body).into();
        if checksum != *trailer {
            return damaged("the checksum of the file does not match its bytes");
        }
        let mut pins = Self {
            writer_version,
            reserved,
            ..Self::empty()
        };
        let mut at = HEADER_BYTES;
        while at < body.len() {
            let (Some(kind), Some(len)) = (read_u16(body, at), read_u16(body, at + 2)) else {
                return damaged("a record runs past the checksum");
            };
            let payload_at = at + RECORD_HEAD_BYTES;
            let end = payload_at + usize::from(len);
            let (Some(record), Some(payload)) = (body.get(at..end), body.get(payload_at..end)) else {
                return damaged("a record runs past the checksum");
            };
            match kind {
                0 => return damaged("a record has kind 0"),
                KIND_HOST_PIN => pins.parse_host_pin(payload)?,
                KIND_APP_FLOOR => pins.parse_app_floor(payload)?,
                KIND_KEY_POSITION => pins.parse_key_position(payload)?,
                _ => pins.unknown.extend_from_slice(record),
            }
            at = end;
        }
        Ok(pins)
    }

    fn parse_host_pin(&mut self, payload: &[u8]) -> Result<(), PinStoreError> {
        let damaged = |reason: &str| Err(PinStoreError::Damaged(reason.to_owned()));
        let (Some(genesis), Some(port), Some(pinned_at), Some(&host_len)) = (
            read_array(payload, 0),
            read_u16(payload, 32),
            read_array(payload, 34),
            payload.get(HOST_PIN_FIELDS_BYTES - 1),
        ) else {
            return damaged("a host pin is shorter than its fields");
        };
        let host_end = HOST_PIN_FIELDS_BYTES + usize::from(host_len);
        let (Some(host), Some(extra)) = (payload.get(HOST_PIN_FIELDS_BYTES..host_end), payload.get(host_end..)) else {
            return damaged("a host pin is shorter than its fields");
        };
        let Some(host) = std::str::from_utf8(host).ok().filter(|host| is_canonical_host(host)) else {
            return damaged("a host pin holds a host in another spelling than its canonical one");
        };
        if port == 0 {
            return damaged("a host pin has port 0");
        }
        let key = HostKey {
            host: host.to_owned(),
            port,
        };
        let saved = Saved {
            value: HostPin {
                genesis,
                pinned_at: u64::from_le_bytes(pinned_at),
            },
            extra: extra.to_vec(),
        };
        if self.hosts.insert(key, saved).is_some() {
            return damaged("two host pins name one host and port");
        }
        Ok(())
    }

    fn parse_app_floor(&mut self, payload: &[u8]) -> Result<(), PinStoreError> {
        let damaged = |reason: &str| Err(PinStoreError::Damaged(reason.to_owned()));
        let (Some(genesis), Some(app_id), Some(version), Some(extra)) = (
            read_array(payload, 0),
            read_array(payload, 32),
            read_array(payload, 48),
            payload.get(APP_FLOOR_FIELDS_BYTES..),
        ) else {
            return damaged("an app floor is shorter than its fields");
        };
        let version = u32::from_le_bytes(version);
        if version == u32::MAX {
            return damaged("an app floor holds a version that an app cannot carry");
        }
        let key = AppKey { genesis, app_id };
        let saved = Saved {
            value: version,
            extra: extra.to_vec(),
        };
        if self.floors.insert(key, saved).is_some() {
            return damaged("two app floors name one app");
        }
        Ok(())
    }

    // A count of links above the limit of this build parses, so a later nak that allows more keeps this store readable
    fn parse_key_position(&mut self, payload: &[u8]) -> Result<(), PinStoreError> {
        let damaged = |reason: &str| Err(PinStoreError::Damaged(reason.to_owned()));
        let (Some(genesis), Some(active), Some(chain_len), Some(extra)) = (
            read_array(payload, 0),
            read_array(payload, 32),
            read_array(payload, 64),
            payload.get(KEY_POSITION_FIELDS_BYTES..),
        ) else {
            return damaged("a key position is shorter than its fields");
        };
        let position = PublisherIdentity {
            genesis,
            active,
            chain_len: u16::from_le_bytes(chain_len),
        };
        if position.chain_len == 0 {
            return damaged("a key position holds a chain without a link");
        }
        if position.active == position.genesis {
            return damaged("a key position names its genesis key as its signing key");
        }
        let saved = Saved {
            value: position,
            extra: extra.to_vec(),
        };
        if self.positions.insert(position.genesis, saved).is_some() {
            return damaged("two key positions name one genesis key");
        }
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&READER_VERSION.to_le_bytes());
        bytes.extend_from_slice(&self.writer_version.max(WRITER_VERSION).to_le_bytes());
        bytes.extend_from_slice(&self.reserved);
        for (key, saved) in &self.hosts {
            #[expect(clippy::expect_used, reason = "is_canonical_host keeps a host under 256 bytes")]
            let host_len = [u8::try_from(key.host.len()).expect("a host passed its check")];
            let payload = [
                &saved.value.genesis[..],
                &key.port.to_le_bytes(),
                &saved.value.pinned_at.to_le_bytes(),
                &host_len,
                key.host.as_bytes(),
                &saved.extra,
            ]
            .concat();
            write_record(&mut bytes, KIND_HOST_PIN, &payload);
        }
        for (key, saved) in &self.floors {
            let version = saved.value.to_le_bytes();
            let payload = [&key.genesis[..], &key.app_id, &version, &saved.extra].concat();
            write_record(&mut bytes, KIND_APP_FLOOR, &payload);
        }
        for (genesis, saved) in &self.positions {
            let chain_len = saved.value.chain_len.to_le_bytes();
            let payload = [&genesis[..], &saved.value.active, &chain_len, &saved.extra].concat();
            write_record(&mut bytes, KIND_KEY_POSITION, &payload);
        }
        bytes.extend_from_slice(&self.unknown);
        let checksum: [u8; 32] = Sha256::digest(&bytes).into();
        bytes.extend_from_slice(&checksum);
        bytes
    }

    /// Returns whether the entry of `change` changed.
    fn apply(&mut self, change: &PinChange) -> bool {
        match change {
            PinChange::PinHost { key, pin } => match self.hosts.entry(key.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(Saved {
                        value: *pin,
                        extra: Vec::new(),
                    });
                    true
                }
                Entry::Occupied(_) => false,
            },
            // @SECURITY A replacement lands only over the pin and the position its page was built from, so a window that
            // checked a trusted key against a stale page cannot write it over the key another window moved meanwhile
            PinChange::ReplaceHostPin { key, pin, replaced } => {
                if self.hosts.get(key).map(|saved| saved.value.genesis) != Some(*replaced) {
                    return false;
                }
                self.hosts.insert(
                    key.clone(),
                    Saved {
                        value: *pin,
                        extra: Vec::new(),
                    },
                );
                true
            }
            PinChange::RaiseFloor { key, version } => match self.floors.entry(*key) {
                Entry::Vacant(entry) => {
                    entry.insert(Saved {
                        value: *version,
                        extra: Vec::new(),
                    });
                    true
                }
                Entry::Occupied(mut entry) if entry.get().value < *version => {
                    entry.get_mut().value = *version;
                    true
                }
                Entry::Occupied(_) => false,
            },
            PinChange::MovePosition(chain) => match self.positions.entry(chain.id.genesis) {
                Entry::Vacant(entry) => {
                    entry.insert(Saved {
                        value: chain.id,
                        extra: Vec::new(),
                    });
                    true
                }
                // @SECURITY A position moves only forward along its own chain, so a window that checked a fork against
                // an older position cannot write it over the position another window moved meanwhile
                Entry::Occupied(mut entry)
                    if entry.get().value.chain_len < chain.id.chain_len && holds_position(entry.get().value, chain) =>
                {
                    entry.get_mut().value = chain.id;
                    true
                }
                Entry::Occupied(_) => false,
            },
            PinChange::ReplacePosition {
                key,
                pin,
                replaced_pin,
                position,
                replaced_active,
            } => {
                if self.hosts.get(key).map(|saved| saved.value.genesis) != *replaced_pin
                    || self.positions.get(&position.genesis).map(|saved| saved.value.active) != Some(*replaced_active)
                {
                    return false;
                }
                self.hosts.insert(
                    key.clone(),
                    Saved {
                        value: *pin,
                        extra: Vec::new(),
                    },
                );
                self.positions.insert(
                    position.genesis,
                    Saved {
                        value: *position,
                        extra: Vec::new(),
                    },
                );
                true
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct HostKey {
    host: String,
    port: u16,
}

impl HostKey {
    fn from_remote(remote: &RemoteAddress) -> Self {
        Self {
            host: remote.host().format_server_name(),
            port: remote.port(),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct AppKey {
    genesis: [u8; 32],
    app_id: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Saved<T> {
    value: T,
    extra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PinChange {
    PinHost {
        key: HostKey,
        pin: HostPin,
    },
    ReplaceHostPin {
        key: HostKey,
        pin: HostPin,
        replaced: [u8; 32],
    },
    RaiseFloor {
        key: AppKey,
        version: u32,
    },
    /// Moves the key position of a publisher forward along the chain that holds it.
    MovePosition(PublisherChain),
    /// Takes the key position of a fork that the person trusts, longer or shorter, with the pin of its host.
    ReplacePosition {
        key: HostKey,
        pin: HostPin,
        replaced_pin: Option<[u8; 32]>,
        position: PublisherIdentity,
        replaced_active: [u8; 32],
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Seen {
    Unread,
    Missing,
    Present([u8; 32]),
}

struct Writer {
    batches: Sender<Vec<PinChange>>,
    answers: Receiver<Result<Written, WriteError>>,
    thread: JoinHandle<()>,
}

impl Writer {
    fn spawn(dir: DataDir, wake: WakeProxy) -> Result<Self, String> {
        let (batches, received) = mpsc::channel::<Vec<PinChange>>();
        let (answer, answers) = mpsc::channel();
        let thread = thread::Builder::new()
            .name(WRITER_THREAD_NAME.to_owned())
            .spawn(move || {
                for batch in received {
                    let _ = answer.send(write_batch(&dir, &batch));
                    if let Some(proxy) = &*ignore_poison(wake.lock()) {
                        let _ = proxy.send_event(());
                    }
                }
            })
            .map_err(|error| format!("cannot start the thread that writes the saved keys: {error}"))?;
        Ok(Self {
            batches,
            answers,
            thread,
        })
    }
}

struct Written {
    trailer: [u8; 32],
    pins: Pins,
}

enum WriteError {
    Store(PinStoreError),
    Io(String),
}

fn write_batch(dir: &DataDir, batch: &[PinChange]) -> Result<Written, WriteError> {
    let mut store_error = None;
    let mut written = None;
    dir.create_unless_portable().map_err(WriteError::Io)?;
    let result = update_atomically(&dir.path, PINS_FILE_NAME, true, |current| {
        let mut pins = match current.map(Pins::parse) {
            None => Pins::empty(),
            Some(Ok(pins)) => pins,
            Some(Err(error)) => {
                store_error = Some(error);
                return Err(String::new());
            }
        };
        for change in batch {
            pins.apply(change);
        }
        let bytes = pins.encode();
        if bytes.len() > MAX_FILE_BYTES {
            return Err("the saved keys reached 16 MiB".to_owned());
        }
        #[expect(clippy::expect_used, reason = "encode writes a header and a checksum")]
        let trailer = find_trailer(&bytes).expect("an encoded file holds its checksum");
        written = Some(Written { trailer, pins });
        Ok(bytes)
    });
    if let Some(error) = store_error {
        return Err(WriteError::Store(error));
    }
    result.map_err(WriteError::Io)?;
    #[expect(
        clippy::expect_used,
        reason = "update_atomically writes only the bytes the closure encoded"
    )]
    let written = written.expect("a write that passed encoded its pins");
    Ok(written)
}

fn read_capped(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The last 32 bytes of the file at `path`, or `None` when only a full read can tell what it holds.
fn read_trailer(path: &Path) -> Option<Seen> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(Seen::Missing),
        Err(_) => return None,
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let at = file.seek(SeekFrom::End(-(TRAILER_BYTES as i64))).ok()?;
    if at < (HEADER_BYTES as u64) {
        return None;
    }
    let mut trailer = [0; TRAILER_BYTES];
    file.read_exact(&mut trailer).ok()?;
    Some(Seen::Present(trailer))
}

fn find_trailer(bytes: &[u8]) -> Option<[u8; 32]> {
    if bytes.len() < HEADER_BYTES + TRAILER_BYTES {
        return None;
    }
    bytes.last_chunk().copied()
}

fn find_free_damaged_name(dir: &Path, unix_secs: u64) -> String {
    let mut name = format!("{DAMAGED_PREFIX}{unix_secs}{DAMAGED_SUFFIX}");
    let mut count = 1;
    while dir.join(&name).symlink_metadata().is_ok() {
        count += 1;
        name = format!("{DAMAGED_PREFIX}{unix_secs}-{count}{DAMAGED_SUFFIX}");
    }
    name
}

/// A lowercase DNS name or an IP in its canonical spelling, so one address has one key.
fn is_canonical_host(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_canonical().to_string() == host,
        Err(_) => !host.bytes().any(|byte| byte.is_ascii_uppercase()) && validate_dns_name(host).is_ok(),
    }
}

/// Whether `shown` holds the saved key position at its place, so it is that chain or a later handover of it.
fn holds_position(saved: PublisherIdentity, shown: &PublisherChain) -> bool {
    shown.id.genesis == saved.genesis && shown.key_at(usize::from(saved.chain_len)) == Some(saved.active)
}

#[expect(
    clippy::expect_used,
    reason = "a record is one that parse read with a length of 2 bytes, or a new pin under 64 KiB"
)]
fn write_record(bytes: &mut Vec<u8>, kind: u16, payload: &[u8]) {
    let len = u16::try_from(payload.len()).expect("a record keeps the length it was read with");
    bytes.extend_from_slice(&kind.to_le_bytes());
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(payload);
}

fn read_array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    read_array(bytes, at).map(u16::from_le_bytes)
}

/// The year, month and day of a count of days since 1970-01-01, by the algorithm of Howard Hinnant.
fn calculate_civil_date(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
impl PinStore {
    pub fn wait_for_writes(&mut self) {
        while self.in_flight.is_some() {
            let writer = self.writer.as_ref().expect("a batch in flight has its writer");
            let answer = writer.answers.recv().expect("the writer answers each batch");
            self.take_answer(answer);
        }
    }

    pub fn is_unread(&self) -> bool {
        self.seen == Seen::Unread
    }

    pub fn has_changes_to_write(&self) -> bool {
        self.in_flight.is_some() || !self.pending.is_empty()
    }

    pub fn replace_clock(&mut self, read_unix_secs: fn() -> u64) {
        self.read_unix_secs = read_unix_secs;
    }
}

#[cfg(test)]
pub(crate) mod tests;
