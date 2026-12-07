use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use quinn_proto::TimeSource;
use rustls::time_provider::TimeProvider;
use rustls_pki_types::UnixTime;

use nak_abi::delegation::DelegationSan;
use nak_pack::{
    PublisherKeyFile, build_delegation, build_delegation_with_chain, build_rotated_key_file, derive_pubkey,
    parse_publisher_key_file,
};

pub const PUBLISHER_KEY: [u8; 32] = [0x11; 32];
pub const SERVER_KEY: [u8; 32] = [0x22; 32];
pub const NOW: u64 = 1_795_737_600;
pub const NOT_BEFORE: u64 = NOW - 300;
pub const NOT_AFTER: u64 = NOW + 3600;
pub const TICKET_CAPACITY: usize = 1024;
pub const TOKEN_USES: u64 = 1000;
pub const SANS: [DelegationSan<'static>; 3] = [
    DelegationSan::Dns("nak.example"),
    DelegationSan::Ipv4([192, 0, 2, 1]),
    DelegationSan::Ipv6([0x20, 0x01, 0x0D, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
];

#[derive(Debug)]
pub struct TestClock {
    secs: Mutex<Option<u64>>,
}

impl TestClock {
    pub fn new(secs: u64) -> Arc<Self> {
        Arc::new(Self {
            secs: Mutex::new(Some(secs)),
        })
    }

    pub fn set(&self, secs: Option<u64>) {
        *self.secs.lock().unwrap() = secs;
    }

    fn read_secs(&self) -> Option<u64> {
        *self.secs.lock().unwrap()
    }
}

impl TimeProvider for TestClock {
    fn current_time(&self) -> Option<UnixTime> {
        self.read_secs()
            .map(|secs| UnixTime::since_unix_epoch(Duration::from_secs(secs)))
    }
}

impl TimeSource for TestClock {
    fn now(&self) -> SystemTime {
        self.read_secs().map_or(UNIX_EPOCH - Duration::from_secs(1), |secs| {
            UNIX_EPOCH + Duration::from_secs(secs)
        })
    }
}

pub fn build_leaf() -> Vec<u8> {
    build_delegation(
        &PUBLISHER_KEY,
        0x1515,
        NOT_BEFORE,
        NOT_AFTER,
        derive_pubkey(&SERVER_KEY),
        &SANS,
    )
    .expect("the test delegation builds")
}

pub fn build_rotated_key(rotations: u8) -> PublisherKeyFile {
    let mut key = parse_publisher_key_file(&PUBLISHER_KEY).expect("a seed of 32 bytes reads");
    for rotation in 0..rotations {
        let file = build_rotated_key_file(&key, &[0x40 + rotation; 32]).expect("the test key rotates");
        key = parse_publisher_key_file(&file).expect("a rotated key file reads back");
    }
    key
}

pub fn build_rotated_leaf(key: &PublisherKeyFile) -> Vec<u8> {
    build_delegation_with_chain(
        &key.seed,
        0x1515,
        NOT_BEFORE,
        NOT_AFTER,
        derive_pubkey(&SERVER_KEY),
        &SANS,
        key.key_chain(),
    )
    .expect("the rotated test delegation builds")
}
