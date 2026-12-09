use std::fs::{self, File};

use super::*;
use crate::data_dir::tests::{TempDir, build_named_data_dir};
use crate::data_dir::{build_portable_dir, find_data_dir, lock_file};
use crate::sandbox::test_support::test_header;

pub(crate) const PINNED_SECS: u64 = 1_796_259_600;
const LATER_SECS: u64 = PINNED_SECS + 5 * SECS_PER_DAY;
pub(crate) const KEY_A: [u8; 32] = [0xa1; 32];
const KEY_B: [u8; 32] = [0xb2; 32];
const APP_ID: [u8; 16] = [0x07; 16];
const OTHER_APP_ID: [u8; 16] = [0x08; 16];
const EXTRA: [u8; 5] = [1, 2, 3, 4, 5];
const UNKNOWN_KIND: u16 = 9;
const UNKNOWN_PAYLOAD_BYTES: usize = u16::MAX as usize;
const CAP_MARGIN: usize = 64;
const PUBLIC_ADDRESS: &str = "nak://example.org/app";
const APP_A: AppKey = AppKey {
    genesis: KEY_A,
    app_id: APP_ID,
};

pub(crate) fn build_memory_pins() -> PinStore {
    PinStore::new(None, WakeProxy::default())
}

pub(crate) fn open_store(dir: &TempDir) -> PinStore {
    let mut store = PinStore::new(Some(build_named_data_dir(&dir.path)), WakeProxy::default());
    store.replace_clock(|| PINNED_SECS);
    store
}

pub(crate) fn record(store: &mut PinStore, remote: &RemoteAddress, genesis: [u8; 32], version: u32) -> KeyStatus {
    store.record_load(remote, &build_test_image(genesis, version)).unwrap()
}

/// An image whose envelope parses, with an unsigned payload of one word, since the store reads a verified image.
pub(crate) fn build_test_image(genesis: [u8; 32], app_version: u32) -> Vec<u8> {
    build_app_image(genesis, APP_ID, app_version)
}

// Catches a store whose bytes on disk read back as other pins than the ones it holds, and a repeat visit that writes the file
#[test]
fn a_first_load_pins_its_host_and_floor_on_disk_and_a_second_load_reads_pinned_without_a_write() {
    let dir = TempDir::create("pins-first-visit");
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    let status = store.record_load(&remote, &build_test_image(KEY_A, 3));
    assert_eq!(status, Ok(KeyStatus::FirstVisit));
    store.wait_for_writes();
    let written = read_file(&dir);
    assert_eq!(Pins::parse(&written).unwrap(), store.pins);
    assert_eq!(store.pins.hosts.len(), 1);
    assert_eq!(store.pins.floors.len(), 1);
    let status = store.record_load(&remote, &build_test_image(KEY_A, 3));
    assert_eq!(status, Ok(KeyStatus::Pinned));
    assert!(store.in_flight.is_none());
    assert!(store.pending.is_empty());
    assert_eq!(read_file(&dir), written);
}

// Catches a damaged file read as an empty store, which would let any server take a host the file pinned
#[test]
fn every_damaged_form_of_the_file_fails_every_nak_address() {
    let pin = build_host_pin("example.org", 443, KEY_A);
    let floor = build_app_floor(KEY_A, APP_ID, 5);
    let mut wrong_magic = encode_file(&[]);
    wrong_magic[1] = b'X';
    let mut wrong_checksum = encode_file(&[(KIND_HOST_PIN, pin.clone())]);
    *wrong_checksum.last_mut().unwrap() ^= 1;
    let past_trailer = encode_file_with(1, 1, &[[1, 0, 200, 0].as_slice(), &[0; 10]].concat());
    let rows: [(&str, Vec<u8>); 23] = [
        ("0 bytes", Vec::new()),
        ("under 16 bytes", MAGIC.to_vec()),
        ("a wrong magic", wrong_magic),
        ("min_reader_version 0", encode_file_with(0, 1, &[])),
        ("under 48 bytes", encode_file_with(1, 1, &[])[..36].to_vec()),
        ("a writer_version under min_reader_version", encode_file_with(1, 0, &[])),
        ("a wrong checksum", wrong_checksum),
        ("a record past the trailer", past_trailer),
        ("a record of kind 0", encode_file(&[(0, vec![0; 4])])),
        ("a short kind 1", encode_file(&[(KIND_HOST_PIN, pin[..20].to_vec())])),
        ("a short kind 2", encode_file(&[(KIND_APP_FLOOR, floor[..30].to_vec())])),
        (
            "a host with an uppercase letter",
            encode_file(&[(KIND_HOST_PIN, build_host_pin("Example.org", 443, KEY_A))]),
        ),
        (
            "a host pin with port 0",
            encode_file(&[(KIND_HOST_PIN, build_host_pin("example.org", 0, KEY_A))]),
        ),
        (
            "a floor of u32::MAX",
            encode_file(&[(KIND_APP_FLOOR, build_app_floor(KEY_A, APP_ID, u32::MAX))]),
        ),
        (
            "a host pin twice",
            encode_file(&[(KIND_HOST_PIN, pin.clone()), (KIND_HOST_PIN, pin.clone())]),
        ),
        (
            "a floor twice",
            encode_file(&[(KIND_APP_FLOOR, floor.clone()), (KIND_APP_FLOOR, floor.clone())]),
        ),
        (
            "an IPv6 host with a leading zero",
            encode_file(&[(KIND_HOST_PIN, build_host_pin("2001:0db8::1", 443, KEY_A))]),
        ),
        (
            "an IPv4 host in its mapped IPv6 spelling",
            encode_file(&[(KIND_HOST_PIN, build_host_pin("::ffff:1.1.1.1", 443, KEY_A))]),
        ),
        ("a file past 16 MiB", vec![0; MAX_FILE_BYTES + 1]),
        (
            "a key position shorter than its fields",
            encode_file(&[(KIND_KEY_POSITION, build_key_position(KEY_A, KEY_B, 1)[..65].to_vec())]),
        ),
        (
            "a key position without a link",
            encode_file(&[(KIND_KEY_POSITION, build_key_position(KEY_A, KEY_B, 0))]),
        ),
        (
            "a key position whose signing key is its genesis key",
            encode_file(&[(KIND_KEY_POSITION, build_key_position(KEY_A, KEY_A, 1))]),
        ),
        (
            "two key positions of one genesis key",
            encode_file(&[
                (KIND_KEY_POSITION, build_key_position(KEY_A, KEY_B, 1)),
                (KIND_KEY_POSITION, build_key_position(KEY_A, KEY_B, 2)),
            ]),
        ),
    ];
    let remote = parse_remote(PUBLIC_ADDRESS);
    for (name, bytes) in rows {
        let dir = TempDir::create("pins-damaged-form");
        fs::write(dir.path.join(PINS_FILE_NAME), &bytes).unwrap();
        let mut store = open_store(&dir);
        let checked = store.validate_load(&remote);
        assert!(
            matches!(checked, Err(LoadError::PinStore(PinStoreError::Damaged(_)))),
            "{name}: {checked:?}"
        );
        let recorded = store.record_load(&remote, &build_test_image(KEY_A, 1));
        assert!(
            matches!(recorded, Err(LoadError::PinStore(PinStoreError::Damaged(_)))),
            "{name}"
        );
        assert_eq!(read_file(&dir), bytes, "{name}");
    }
    let dir = TempDir::create("pins-damaged-folder");
    fs::create_dir(dir.path.join(PINS_FILE_NAME)).unwrap();
    let checked = open_store(&dir).validate_load(&remote);
    assert!(matches!(checked, Err(LoadError::PinStore(PinStoreError::Damaged(_)))));
}

// Catches a press that loses a file another window repaired, a name that overwrites an earlier damaged file, and a
// store that keeps its damaged state after the file was set aside
#[test]
fn a_damaged_file_is_set_aside_under_the_seconds_of_the_press_and_the_next_load_passes() {
    let dir = TempDir::create("pins-set-aside");
    let damaged = b"a damaged pin store".to_vec();
    let path = dir.path.join(PINS_FILE_NAME);
    fs::write(&path, &damaged).unwrap();
    let first_name = format!("{DAMAGED_PREFIX}{LATER_SECS}{DAMAGED_SUFFIX}");
    fs::write(dir.path.join(&first_name), b"an earlier damaged file").unwrap();
    let mut store = open_store(&dir);
    store.read_unix_secs = || LATER_SECS;
    let remote = parse_remote(PUBLIC_ADDRESS);
    assert!(store.validate_load(&remote).is_err());
    store.move_damaged_file_aside().unwrap();
    let second_name = format!("{DAMAGED_PREFIX}{LATER_SECS}-2{DAMAGED_SUFFIX}");
    assert_eq!(fs::read(dir.path.join(&second_name)).unwrap(), damaged);
    assert!(!path.exists());
    assert!(store.is_unread());
    assert_eq!(store.validate_load(&remote), Ok(None));
    assert_eq!(
        store.record_load(&remote, &build_test_image(KEY_A, 1)),
        Ok(KeyStatus::FirstVisit)
    );
    store.wait_for_writes();

    fs::write(&path, &damaged).unwrap();
    let mut stale = open_store(&dir);
    assert!(stale.validate_load(&remote).is_err());
    let repaired = encode_file(&[(KIND_HOST_PIN, build_host_pin("example.org", 443, KEY_B))]);
    fs::write(&path, &repaired).unwrap();
    let before = read_file_names(&dir);
    stale.move_damaged_file_aside().unwrap();
    assert_eq!(read_file_names(&dir), before);
    assert_eq!(read_file(&dir), repaired);
    assert!(stale.validate_load(&remote).unwrap().is_some());
}

// Catches an older nak that writes over a file of a newer reader version, or reads it as damaged and offers to set it aside
#[test]
fn a_file_of_a_newer_reader_version_closes_nak_addresses_and_keeps_its_bytes() {
    let dir = TempDir::create("pins-newer");
    let mut newer = encode_file(&[(KIND_HOST_PIN, build_host_pin("example.org", 443, KEY_A))]);
    newer[8] = 2;
    fs::write(dir.path.join(PINS_FILE_NAME), &newer).unwrap();
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    let refused = store.validate_load(&remote);
    assert_eq!(refused, Err(LoadError::PinStore(PinStoreError::Newer)));
    assert!(refused.unwrap_err().to_string().contains("newer nak"));
    let recorded = store.record_load(&remote, &build_test_image(KEY_A, 1));
    assert_eq!(recorded, Err(LoadError::PinStore(PinStoreError::Newer)));
    assert_eq!(store.move_damaged_file_aside(), Ok(()));
    assert_eq!(read_file(&dir), newer);

    let dir = TempDir::create("pins-newer-under-the-writer");
    let mut store = open_store(&dir);
    let lock = take_file_lock(&dir);
    record(&mut store, &remote, KEY_A, 1);
    fs::write(dir.path.join(PINS_FILE_NAME), &newer).unwrap();
    drop(lock);
    store.wait_for_writes();
    assert_eq!(store.error, Some(PinStoreError::Newer));
    assert_eq!(read_file(&dir), newer);
}

// Catches a write of this build that drops what a newer writer put in the file
#[test]
fn unknown_records_and_the_bytes_after_known_fields_survive_a_write_of_this_build() {
    let dir = TempDir::create("pins-unknown-records");
    let unknown = vec![0xee; 12];
    let longer_position = [&KEY_A[..], &KEY_B, &40u16.to_le_bytes(), &EXTRA].concat();
    let longer_pin = [build_host_pin("example.org", 443, KEY_A), EXTRA.to_vec()].concat();
    let private_pin = build_host_pin("192.168.1.5", 443, KEY_B);
    let mut file = encode_file(&[
        (UNKNOWN_KIND, unknown.clone()),
        (KIND_HOST_PIN, longer_pin.clone()),
        (KIND_KEY_POSITION, longer_position.clone()),
        (KIND_HOST_PIN, private_pin),
    ]);
    file[12..16].copy_from_slice(&[9, 8, 7, 6]);
    let end = file.len() - TRAILER_BYTES;
    let checksum: [u8; 32] = Sha256::digest(&file[..end]).into();
    file[end..].copy_from_slice(&checksum);
    fs::write(dir.path.join(PINS_FILE_NAME), &file).unwrap();
    let mut store = open_store(&dir);
    let private = parse_remote("nak://192.168.1.5/app");
    assert_eq!(store.validate_load(&private), Ok(None));
    assert!(store.is_unread());
    let other = parse_remote("nak://other.example.org/app");
    assert_eq!(
        store.record_load(&other, &build_test_image(KEY_B, 1)),
        Ok(KeyStatus::FirstVisit)
    );
    store.wait_for_writes();
    let written = read_file(&dir);
    assert_eq!(written[12..16], [9, 8, 7, 6]);
    let records_end = written.len() - TRAILER_BYTES;
    assert!(written[..records_end].ends_with(&encode_record(UNKNOWN_KIND, &unknown)));
    for longer_run in [
        encode_record(KIND_HOST_PIN, &longer_pin),
        encode_record(KIND_KEY_POSITION, &longer_position),
    ] {
        assert!(written.windows(longer_run.len()).any(|run| run == longer_run));
    }
}

// Catches a new key that takes over the fields a newer writer recorded for the old one, and a raised floor that drops them
#[test]
fn a_trusted_key_drops_the_extra_bytes_of_the_old_pin_and_a_raised_floor_keeps_its_own() {
    let dir = TempDir::create("pins-trust-extra");
    let longer_pin = [build_host_pin("example.org", 443, KEY_A), EXTRA.to_vec()].concat();
    let longer_floor = [build_app_floor(KEY_A, APP_ID, 2), EXTRA.to_vec()].concat();
    let file = encode_file(&[(KIND_HOST_PIN, longer_pin), (KIND_APP_FLOOR, longer_floor)]);
    fs::write(dir.path.join(PINS_FILE_NAME), &file).unwrap();
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    assert_eq!(
        store.record_load(&remote, &build_test_image(KEY_A, 4)),
        Ok(KeyStatus::Pinned)
    );
    store.wait_for_writes();
    trust_server_key(&mut store, &remote, KEY_B);
    store.wait_for_writes();
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    let host = HostKey::from_remote(&remote);
    assert_eq!(pins.hosts[&host].value.genesis, KEY_B);
    assert!(pins.hosts[&host].extra.is_empty());
    let floor = &pins.floors[&APP_A];
    assert_eq!((floor.value, floor.extra.as_slice()), (4, &EXTRA[..]));
}

// Catches two windows that lose a pin of the other, and a second key of one host that replaces the first one written
#[test]
fn two_stores_on_one_folder_keep_both_hosts_and_the_first_written_key_of_one_host() {
    let dir = TempDir::create("pins-two-stores");
    let mut first = open_store(&dir);
    let mut second = open_store(&dir);
    let one = parse_remote("nak://one.example.org/app");
    let two = parse_remote("nak://two.example.org/app");
    record(&mut first, &one, KEY_A, 1);
    first.wait_for_writes();
    record(&mut second, &two, KEY_A, 1);
    second.wait_for_writes();
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(pins.hosts.len(), 2);

    let shared = parse_remote("nak://shared.example.org/app");
    let three = parse_remote("nak://three.example.org/app");
    let lock = take_file_lock(&dir);
    record(&mut second, &three, KEY_A, 1);
    record(&mut second, &shared, KEY_B, 1);
    drop(lock);
    let answer = hold_answer(&second);
    let first_status = first.record_load(&shared, &build_test_image(KEY_A, 1));
    first.wait_for_writes();
    second.take_answer(answer);
    second.wait_for_writes();
    assert_eq!(first_status, Ok(KeyStatus::FirstVisit));
    let host = HostKey::from_remote(&shared);
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(pins.hosts[&host].value.genesis, KEY_A);
    assert_eq!(second.pins.hosts[&host].value.genesis, KEY_A);
}

// Catches a read of the file that drops a pin whose write is in flight, a failed write that is lost, and two changes of
// one host that reach the disk out of order
#[test]
fn a_write_in_flight_keeps_its_pin_and_a_failed_write_goes_out_again_ahead_of_the_next_change() {
    let dir = TempDir::create("pins-in-flight");
    let mut first = open_store(&dir);
    let mut second = open_store(&dir);
    let one = parse_remote("nak://one.example.org/app");
    let two = parse_remote("nak://two.example.org/app");
    let three = parse_remote("nak://three.example.org/app");
    record(&mut second, &one, KEY_A, 1);
    second.wait_for_writes();
    let lock = take_file_lock(&dir);
    record(&mut first, &two, KEY_A, 1);
    let mut elsewhere = Pins::parse(&read_file(&dir)).unwrap();
    elsewhere.apply(&PinChange::PinHost {
        key: HostKey::from_remote(&three),
        pin: HostPin {
            genesis: KEY_B,
            pinned_at: PINNED_SECS,
        },
    });
    fs::write(dir.path.join(PINS_FILE_NAME), elsewhere.encode()).unwrap();
    assert!(first.in_flight.is_some());
    assert!(first.validate_load(&two).unwrap().is_some());
    drop(lock);
    first.wait_for_writes();
    for remote in [&one, &two, &three] {
        assert!(first.validate_load(remote).unwrap().is_some());
    }

    let temporary = dir.path.join(format!("{PINS_FILE_NAME}.tmp"));
    fs::create_dir(&temporary).unwrap();
    let four = parse_remote("nak://four.example.org/app");
    record(&mut first, &four, KEY_A, 1);
    first.wait_for_writes();
    assert!(first.write_error().is_some());
    assert!(first.validate_load(&four).unwrap().is_some());
    assert!(first.validate_load(&one).unwrap().is_some());
    trust_server_key(&mut first, &four, KEY_B);
    first.wait_for_writes();
    assert!(matches!(
        first.pending[..],
        [PinChange::PinHost { .. }, PinChange::ReplaceHostPin { .. }]
    ));
    fs::remove_dir(&temporary).unwrap();
    trust_server_key(&mut first, &four, [0xc3; 32]);
    first.wait_for_writes();
    assert_eq!(first.write_error(), None);
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(pins.hosts[&HostKey::from_remote(&four)].value.genesis, [0xc3; 32]);
    assert_eq!(pins.hosts.len(), 4);
}

// Catches a change whose write failed once and that a closing nak drops, so the host reads as a first visit next time
#[test]
fn a_change_whose_write_failed_reaches_the_file_when_the_store_drops() {
    let dir = TempDir::create("pins-drop-pending");
    let temporary = dir.path.join(format!("{PINS_FILE_NAME}.tmp"));
    fs::create_dir(&temporary).unwrap();
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut store, &remote, KEY_A, 1);
    store.wait_for_writes();
    assert!(store.write_error().is_some());
    fs::remove_dir(&temporary).unwrap();
    drop(store);
    let saved = open_store(&dir).validate_load(&remote).unwrap();
    assert_eq!(saved.and_then(|pin| pin.host).map(|pin| pin.genesis), Some(KEY_A));
}

// Catches a saved key written in a window whose nak-data folder another window moved to the computer, which made the
// folder again beside the program, where the next start finds it first
#[test]
fn a_write_after_another_window_moved_the_nak_data_folder_does_not_make_it_again() {
    let dir = TempDir::create("pins-moved-portable");
    let program = dir.path.join("program");
    let portable = build_portable_dir(&program);
    fs::create_dir_all(&portable).unwrap();
    let data_dir = find_data_dir(None, None, Some(&program), Some(&dir.path.join("home"))).unwrap();
    let mut store = PinStore::new(Some(data_dir), WakeProxy::default());
    store.replace_clock(|| PINNED_SECS);
    fs::remove_dir_all(&portable).unwrap();
    record(&mut store, &parse_remote(PUBLIC_ADDRESS), KEY_A, 1);
    store.wait_for_writes();
    assert!(!portable.exists());
    assert!(store.write_error().is_some());
}

// Catches a store past 16 MiB that replaces a valid file with one the next run reads as damaged
#[test]
fn a_store_past_16_mib_keeps_the_file_it_has_and_reports_the_write() {
    let dir = TempDir::create("pins-past-cap");
    let record_len = RECORD_HEAD_BYTES + UNKNOWN_PAYLOAD_BYTES;
    let room = MAX_FILE_BYTES - HEADER_BYTES - TRAILER_BYTES - CAP_MARGIN;
    let last_len = room % record_len - RECORD_HEAD_BYTES;
    let unknown = [
        encode_record(UNKNOWN_KIND, &[0xee; UNKNOWN_PAYLOAD_BYTES]).repeat(room / record_len),
        encode_record(UNKNOWN_KIND, &vec![0xee; last_len]),
    ]
    .concat();
    let file = encode_file_with(READER_VERSION, WRITER_VERSION, &unknown);
    assert_eq!(file.len(), MAX_FILE_BYTES - CAP_MARGIN);
    fs::write(dir.path.join(PINS_FILE_NAME), &file).unwrap();
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut store, &remote, KEY_A, 1);
    store.wait_for_writes();
    assert!(store.write_error().is_some());
    assert!(store.validate_load(&remote).unwrap().is_some());
    assert!(read_file(&dir) == file);
}

// Catches a damaged file put back in its valid form that the window keeps reading as damaged
#[test]
fn a_valid_file_put_back_over_a_damaged_one_reads_again() {
    let dir = TempDir::create("pins-put-back");
    let valid = encode_file(&[(KIND_HOST_PIN, build_host_pin("example.org", 443, KEY_A))]);
    let mut damaged_record = valid.clone();
    damaged_record[HEADER_BYTES + RECORD_HEAD_BYTES] ^= 1;
    let mut damaged_trailer = valid.clone();
    *damaged_trailer.last_mut().unwrap() ^= 1;
    let path = dir.path.join(PINS_FILE_NAME);
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    for damaged in [damaged_record, damaged_trailer] {
        fs::write(&path, &damaged).unwrap();
        assert!(store.validate_load(&remote).is_err());
        fs::write(&path, &valid).unwrap();
        let saved = store.validate_load(&remote).unwrap();
        assert_eq!(saved.and_then(|pin| pin.host).map(|pin| pin.genesis), Some(KEY_A));
    }
}

// Catches a popover that names its own host or a local host of the file, counts its own app, drops the port or the
// brackets of a host, or reads a damaged store as a key without other hosts
#[test]
fn the_same_key_names_the_other_hosts_with_their_ports_and_counts_the_other_apps() {
    let mut store = build_memory_pins();
    let first = parse_remote(PUBLIC_ADDRESS);
    let second = parse_remote("nak://nak-labs.org/app");
    record(&mut store, &first, KEY_A, 1);
    assert_eq!(store.find_same_key(&KEY_A, Some(&first), Some(&APP_ID)), None);
    record(&mut store, &second, KEY_A, 1);
    store
        .record_load(&second, &build_app_image(KEY_A, OTHER_APP_ID, 1))
        .unwrap();
    let expected = SameKey {
        first_host: Some("nak-labs.org".to_owned()),
        more_hosts: 0,
        other_apps: 1,
    };
    assert_eq!(store.find_same_key(&KEY_A, Some(&first), Some(&APP_ID)), Some(expected));
    let every_app = store.find_same_key(&KEY_A, Some(&first), None).unwrap();
    assert_eq!(every_app.other_apps, 2, "a catalog counts every app of its key");
    let named = parse_remote("nak://example.org:9000/app");
    let literal = parse_remote("nak://[2606:4700::1]:9000/app");
    record(&mut store, &named, KEY_B, 1);
    record(&mut store, &literal, KEY_B, 1);
    let find_first_host = |store: &mut PinStore, own: &RemoteAddress| {
        let same_key = store.find_same_key(&KEY_B, Some(own), Some(&APP_ID)).unwrap();
        same_key.first_host.unwrap()
    };
    assert_eq!(find_first_host(&mut store, &named), "[2606:4700::1]:9000");
    assert_eq!(find_first_host(&mut store, &literal), "example.org:9000");
    let local_dir = TempDir::create("pins-same-key-local");
    let file = encode_file(&[
        (KIND_HOST_PIN, build_host_pin("example.org", 443, KEY_A)),
        (KIND_HOST_PIN, build_host_pin("nak-labs.org", 443, KEY_A)),
        (KIND_HOST_PIN, build_host_pin("localhost", 443, KEY_A)),
        (KIND_HOST_PIN, build_host_pin("192.168.1.5", 443, KEY_A)),
    ]);
    fs::write(local_dir.path.join(PINS_FILE_NAME), file).unwrap();
    let mut local = open_store(&local_dir);
    let expected = SameKey {
        first_host: Some("nak-labs.org".to_owned()),
        more_hosts: 0,
        other_apps: 0,
    };
    assert_eq!(local.find_same_key(&KEY_A, Some(&first), Some(&APP_ID)), Some(expected));
    let dir = TempDir::create("pins-same-key-damaged");
    let mut saved = open_store(&dir);
    record(&mut saved, &first, KEY_A, 1);
    record(&mut saved, &second, KEY_A, 1);
    saved.wait_for_writes();
    assert!(saved.find_same_key(&KEY_A, Some(&first), Some(&APP_ID)).is_some());
    fs::write(dir.path.join(PINS_FILE_NAME), b"damaged").unwrap();
    assert_eq!(saved.find_same_key(&KEY_A, Some(&first), Some(&APP_ID)), None);
}

// Catches a catalog that raises a floor, skips the check of the saved key, or saves the key of a local server
#[test]
fn a_catalog_pins_its_host_without_a_floor_and_checks_the_saved_key() {
    let dir = TempDir::create("pins-record-host");
    let mut store = open_store(&dir);
    let remote = parse_remote("nak://example.org/");
    assert_eq!(
        store.record_host(&remote, &PublisherChain::from_chain(KEY_A, None)),
        Ok(KeyStatus::FirstVisit)
    );
    store.wait_for_writes();
    let mut reread = open_store(&dir);
    assert_eq!(
        reread
            .validate_load(&remote)
            .unwrap()
            .and_then(|pin| pin.host)
            .map(|pin| pin.genesis),
        Some(KEY_A)
    );
    assert!(reread.pins.floors.is_empty());
    let app = parse_remote(PUBLIC_ADDRESS);
    assert_eq!(record(&mut reread, &app, KEY_A, 1), KeyStatus::Pinned);
    assert!(matches!(
        reread.record_host(&remote, &PublisherChain::from_chain(KEY_B, None)),
        Err(LoadError::PinMismatch {
            source: KeySource::Server,
            ..
        })
    ));
    let local_dir = TempDir::create("pins-record-host-local");
    let mut local = open_store(&local_dir);
    let loopback = parse_remote("nak://127.0.0.1:9000/");
    assert_eq!(
        local.record_host(&loopback, &PublisherChain::from_chain(KEY_A, None)),
        Ok(KeyStatus::Unsaved)
    );
    local.wait_for_writes();
    assert!(!local_dir.path.join(PINS_FILE_NAME).exists());
}

// Catches a machine without a data folder that starts a thread or loses the pins of the run
#[test]
fn a_store_without_a_folder_keeps_its_pins_for_the_run_and_does_not_start_a_writer() {
    let mut store = build_memory_pins();
    let remote = parse_remote(PUBLIC_ADDRESS);
    let image = build_test_image(KEY_A, 1);
    assert_eq!(store.record_load(&remote, &image), Ok(KeyStatus::FirstVisit));
    assert_eq!(store.record_load(&remote, &image), Ok(KeyStatus::Pinned));
    assert!(store.pending.is_empty());
    assert!(store.writer.is_none());
    assert_eq!(store.write_error(), None);
}

// Catches an app that goes back to a version this computer already ran, which a server of the same key could serve
#[test]
fn a_floor_refuses_an_older_version_passes_the_same_one_and_rises_with_a_newer_one() {
    let dir = TempDir::create("pins-floor");
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut store, &remote, KEY_A, 5);
    store.wait_for_writes();
    assert_eq!(
        store.record_load(&remote, &build_test_image(KEY_A, 3)),
        Err(LoadError::Rollback { floor: 5, version: 3 })
    );
    assert_eq!(
        store.record_load(&remote, &build_test_image(KEY_A, 5)),
        Ok(KeyStatus::Pinned)
    );
    assert!(store.in_flight.is_none());
    record(&mut store, &remote, KEY_A, 6);
    store.wait_for_writes();
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    let app = APP_A;
    assert_eq!(pins.floors[&app].value, 6);
}

// Catches a developer address that reads or writes the store, which would put a mismatch page between two local projects
#[test]
fn addresses_outside_the_store_leave_it_unread_and_its_folder_empty() {
    let dir = TempDir::create("pins-local");
    let mut store = open_store(&dir);
    let image = build_test_image(KEY_A, 1);
    for address in [
        "nak://localhost:9000/app",
        "nak://127.0.0.1:9000/app",
        "nak://[::1]:9000/app",
        "nak://192.168.1.5/app",
        "nak://10.0.0.1/app",
        "nak://100.64.0.1/app",
    ] {
        let remote = parse_remote(address);
        assert_eq!(store.validate_load(&remote), Ok(None), "{address}");
        assert_eq!(store.record_load(&remote, &image), Ok(KeyStatus::Unsaved), "{address}");
        let linked = parse_remote(&format!("{address}?nak-key={}", "a1".repeat(32)));
        assert_eq!(store.record_load(&linked, &image), Ok(KeyStatus::Verified), "{address}");
    }
    assert!(store.is_unread());
    assert!(read_file_names(&dir).is_empty());
}

// Catches a date that reads a day or a year wrong, a date shown for a pin without a clock, and a replaced pin that keeps
// the time of the old one
#[test]
fn the_date_of_a_pin_is_its_utc_day_and_a_replaced_pin_carries_the_time_of_the_replacement() {
    assert_eq!(
        format_pinned_date(PINNED_SECS, LATER_SECS).as_deref(),
        Some("2026-12-03")
    );
    assert_eq!(
        format_pinned_date(951_782_400, LATER_SECS).as_deref(),
        Some("2000-02-29")
    );
    assert_eq!(format_pinned_date(0, LATER_SECS), None);
    assert_eq!(format_pinned_date(LATER_SECS + SECS_PER_DAY + 1, LATER_SECS), None);
    let dir = TempDir::create("pins-dates");
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut store, &remote, KEY_A, 1);
    store.wait_for_writes();
    store.read_unix_secs = || LATER_SECS;
    trust_server_key(&mut store, &remote, KEY_B);
    store.wait_for_writes();
    let pin = store.validate_load(&remote).unwrap().unwrap();
    assert_eq!(pin.host.unwrap().pinned_at, LATER_SECS);
}

// Catches a window that misses a change of another window that kept the length of the file
#[test]
fn a_change_of_the_same_length_by_another_window_is_seen_through_the_trailer() {
    let dir = TempDir::create("pins-same-length");
    let mut first = open_store(&dir);
    let mut second = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut first, &remote, KEY_A, 1);
    first.wait_for_writes();
    let length = read_file(&dir).len();
    record(&mut second, &remote, KEY_A, 2);
    second.wait_for_writes();
    trust_server_key(&mut second, &remote, KEY_B);
    second.wait_for_writes();
    assert_eq!(read_file(&dir).len(), length);
    assert_eq!(
        first.validate_load(&remote).unwrap().unwrap().host.unwrap().genesis,
        KEY_B
    );
    let app = APP_A;
    assert_eq!(first.pins.floors[&app].value, 2);
}

// Catches a press on a stale page that changes a store whose file turned damaged, and a press that renames a file
// whose only fault was a write the folder refused
#[test]
fn a_press_on_a_stale_page_leaves_the_store_and_setting_aside_drops_only_a_damaged_store() {
    let dir = TempDir::create("pins-stale-press");
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    record(&mut store, &remote, KEY_A, 1);
    store.wait_for_writes();
    let damaged = b"damaged by another window".to_vec();
    fs::write(dir.path.join(PINS_FILE_NAME), &damaged).unwrap();
    trust_server_key(&mut store, &remote, KEY_B);
    assert!(store.in_flight.is_none());
    assert!(store.pending.is_empty());
    assert!(matches!(
        store.validate_load(&remote),
        Err(LoadError::PinStore(PinStoreError::Damaged(_)))
    ));
    assert_eq!(read_file(&dir), damaged);

    let dir = TempDir::create("pins-aside-ready");
    let mut store = open_store(&dir);
    let temporary = dir.path.join(format!("{PINS_FILE_NAME}.tmp"));
    fs::create_dir(&temporary).unwrap();
    record(&mut store, &remote, KEY_A, 1);
    store.wait_for_writes();
    let names = read_file_names(&dir);
    assert_eq!(store.move_damaged_file_aside(), Ok(()));
    assert_eq!(read_file_names(&dir), names);
    assert_eq!(store.pending.len(), 2);

    fs::write(dir.path.join(PINS_FILE_NAME), &damaged).unwrap();
    trust_server_key(&mut store, &remote, KEY_B);
    assert!(store.validate_load(&remote).is_err());
    store.move_damaged_file_aside().unwrap();
    assert!(store.pending.is_empty());
    assert_eq!(store.write_error(), None);
}

// Catches a writer that writes over a file it cannot parse, and a batch that a damaged file drops for good
#[test]
fn a_file_damaged_under_the_writer_damages_the_store_and_its_batch_lands_once_the_file_goes() {
    let dir = TempDir::create("pins-damaged-under-writer");
    let mut store = open_store(&dir);
    let one = parse_remote("nak://one.example.org/app");
    let two = parse_remote("nak://two.example.org/app");
    let lock = take_file_lock(&dir);
    record(&mut store, &one, KEY_A, 1);
    let damaged = b"damaged while the window ran".to_vec();
    fs::write(dir.path.join(PINS_FILE_NAME), &damaged).unwrap();
    drop(lock);
    store.wait_for_writes();
    assert!(matches!(store.error, Some(PinStoreError::Damaged(_))));
    assert_eq!(read_file(&dir), damaged);
    fs::remove_file(dir.path.join(PINS_FILE_NAME)).unwrap();
    assert!(store.validate_load(&one).unwrap().is_some());
    record(&mut store, &two, KEY_A, 1);
    store.wait_for_writes();
    let pins = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(pins.hosts.len(), 2);
}

// Catches a store that does not follow a handover, or lets an older signing key or a second handover from the old key
// through on a host it knows or on one it meets for the first time
#[test]
fn a_store_follows_a_handover_and_refuses_an_older_signing_key_and_a_fork_on_every_host() {
    let dir = TempDir::create("pins-key-position");
    let mut store = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    let other = parse_remote("nak://other.example.org/app");
    let [k0, k1, k2, k3, fork] = [KEY_A, KEY_B, [0xc3; 32], [0xd4; 32], [0xe5; 32]];
    let id = build_chain_identity;
    assert_eq!(store.record_host(&remote, &id(&[k0])), Ok(KeyStatus::FirstVisit));
    assert_eq!(store.record_host(&remote, &id(&[k0, k1])), Ok(KeyStatus::Pinned));
    store.wait_for_writes();
    let written = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(written.positions[&k0].value, id(&[k0, k1]).id);
    assert_eq!(written, store.pins);

    let refusals = [
        ("the old signing key", &remote, id(&[k0]), true),
        ("the old signing key on a new host", &other, id(&[k0]), true),
        ("a second handover from the old key", &remote, id(&[k0, fork]), false),
        ("a handover after a fork", &remote, id(&[k0, fork, k2]), false),
    ];
    for (name, remote, shown, is_downgrade) in refusals {
        let refused = LoadError::KeyPositionConflict {
            saved_signing_key: k1,
            shown: shown.id,
            is_downgrade,
        };
        assert_eq!(store.record_host(remote, &shown), Err(refused), "{name}");
    }
    assert_eq!(store.validate_load(&other), Ok(None));

    assert_eq!(
        store.record_host(&remote, &id(&[k0, k1, k2, k3])),
        Ok(KeyStatus::Pinned),
        "a jump of two handovers through the key between"
    );
    let forked = id(&[k0, k1, k2, fork]);
    let refused = store.record_host(&remote, &forked).unwrap_err();
    assert!(matches!(
        refused,
        LoadError::KeyPositionConflict {
            is_downgrade: false,
            ..
        }
    ));
    store.trust_key(&remote, &refused);
    assert_eq!(store.record_host(&remote, &forked), Ok(KeyStatus::Pinned));
    store.wait_for_writes();
    let written = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(written.positions[&k0].value, forked.id);

    let mut jump = build_memory_pins();
    assert_eq!(jump.record_host(&remote, &id(&[k0])), Ok(KeyStatus::FirstVisit));
    assert_eq!(jump.record_host(&remote, &id(&[k0, k1, k2])), Ok(KeyStatus::Pinned));
    assert!(matches!(
        jump.record_host(&remote, &id(&[k0, k1])),
        Err(LoadError::KeyPositionConflict { is_downgrade: true, .. })
    ));
}

// Catches a window that checked a fork against the position it read before another window moved it, and that writes
// the fork over the newer position under the lock of the file
#[test]
fn a_window_that_read_an_older_position_does_not_move_the_saved_position_to_a_fork() {
    let dir = TempDir::create("pins-stale-position");
    let mut first = open_store(&dir);
    let mut second = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    let other = parse_remote("nak://other.example.org/app");
    let [k0, k1, k2, f2, f3] = [KEY_A, KEY_B, [0xc3; 32], [0xd4; 32], [0xe5; 32]];
    let id = build_chain_identity;
    first.record_host(&remote, &id(&[k0, k1])).unwrap();
    first.wait_for_writes();
    assert!(second.validate_load(&remote).unwrap().is_some());
    let lock = take_file_lock(&dir);
    second.record_host(&other, &id(&[k0, k1])).unwrap();
    assert_eq!(
        second.record_host(&remote, &id(&[k0, k1, f2, f3])),
        Ok(KeyStatus::Pinned)
    );
    first.record_host(&remote, &id(&[k0, k1, k2])).unwrap();
    drop(lock);
    first.wait_for_writes();
    second.wait_for_writes();
    let written = Pins::parse(&read_file(&dir)).unwrap();
    assert_eq!(written.positions[&k0].value, id(&[k0, k1, k2]).id);
}

// Catches a Trust this key pressed on a page built before the store moved, which writes the key of that page over the
// newer pin or position
#[test]
fn a_trust_on_a_page_the_store_moved_past_changes_no_saved_key() {
    let mut store = build_memory_pins();
    let remote = parse_remote(PUBLIC_ADDRESS);
    let [k0, k1, k2, fork] = [KEY_A, KEY_B, [0xc3; 32], [0xe5; 32]];
    let id = build_chain_identity;
    store.record_host(&remote, &id(&[k0, k1])).unwrap();
    store.record_host(&remote, &id(&[k0, k1, k2])).unwrap();
    let moved = Some(PinExpectation {
        host: store.find_host_pin(&remote),
        position: Some(id(&[k0, k1, k2]).id),
    });
    let stale_pages = [
        LoadError::KeyPositionConflict {
            saved_signing_key: k1,
            shown: id(&[k0, fork]).id,
            is_downgrade: false,
        },
        LoadError::PinMismatch {
            saved: HostPin {
                genesis: fork,
                pinned_at: 0,
            },
            shown: [0xf6; 32],
            source: KeySource::Server,
        },
    ];
    for page in stale_pages {
        store.trust_key(&remote, &page);
        assert_eq!(store.validate_load(&remote), Ok(moved), "{page:?}");
    }
    let current = id(&[k0, k1, fork]).id;
    store.trust_key(
        &remote,
        &LoadError::KeyPositionConflict {
            saved_signing_key: k2,
            shown: current,
            is_downgrade: false,
        },
    );
    let position = store.validate_load(&remote).unwrap().and_then(|pin| pin.position);
    assert_eq!(position, Some(current));
}

// Catches a window with a write in flight that reads a stale store, and trusts on pages built before another window
// rotated that land over the rotation under the lock of the file, whole or in part
#[test]
fn a_trust_on_pages_another_window_moved_past_leaves_its_rotated_pins_and_positions_on_disk() {
    let dir = TempDir::create("pins-stale-trust-under-lock");
    let mut stale = open_store(&dir);
    let mut rotating = open_store(&dir);
    let remote = parse_remote(PUBLIC_ADDRESS);
    let pinned = parse_remote("nak://pinned.example.org/app");
    let unpinned = parse_remote("nak://unpinned.example.org/app");
    let unpinned_sibling = parse_remote("nak://unpinned-sibling.example.org/app");
    let claimed = parse_remote("nak://claimed.example.org/app");
    let claimed_sibling = parse_remote("nak://claimed-sibling.example.org/app");
    let one = parse_remote("nak://one.example.org/app");
    let [first_key, server_key, fork] = [[0xe5; 32], [0xf6; 32], [0xd4; 32]];
    let [k0, k1, k2] = [KEY_A, KEY_B, [0xc3; 32]];
    let [h0, h1, h2] = [[0x41; 32], [0x42; 32], [0x43; 32]];
    let [g0, g1, claimed_key] = [[0x31; 32], [0x32; 32], [0x34; 32]];
    let id = build_chain_identity;
    stale.record_host(&remote, &id(&[first_key])).unwrap();
    stale.record_host(&pinned, &id(&[k0, k1])).unwrap();
    stale.record_host(&unpinned_sibling, &id(&[h0, h1])).unwrap();
    stale.record_host(&claimed_sibling, &id(&[g0, g1])).unwrap();
    stale.wait_for_writes();
    assert!(rotating.validate_load(&remote).unwrap().is_some());

    let lock = take_file_lock(&dir);
    stale.record_host(&one, &id(&[first_key])).unwrap();
    let pages = [
        (&remote, stale.record_host(&remote, &id(&[fork])).unwrap_err()),
        (&pinned, stale.record_host(&pinned, &id(&[k0, fork])).unwrap_err()),
        (&unpinned, stale.record_host(&unpinned, &id(&[h0, fork])).unwrap_err()),
        (&claimed, stale.record_host(&claimed, &id(&[g0, fork])).unwrap_err()),
    ];
    for (remote, page) in &pages {
        stale.trust_key(remote, page);
    }
    assert_eq!(stale.pending.len(), pages.len());
    drop(lock);
    let answer = hold_answer(&stale);
    trust_server_key(&mut rotating, &remote, server_key);
    let rotations = [
        rotating.record_host(&pinned, &id(&[k0, k1, k2])),
        rotating.record_host(&unpinned_sibling, &id(&[h0, h1, h2])),
        rotating.record_host(&claimed, &id(&[claimed_key])),
    ];
    rotating.wait_for_writes();
    let rotated = read_file(&dir);
    let was_in_flight = stale.in_flight.is_some();
    let read_in_flight = [stale.validate_load(&pinned), stale.validate_load(&remote)];
    let pins_in_flight = stale.pins.clone();
    stale.take_answer(answer);
    stale.wait_for_writes();

    let pinned_status = Ok(KeyStatus::Pinned);
    assert_eq!(
        rotations,
        [pinned_status.clone(), pinned_status, Ok(KeyStatus::FirstVisit)]
    );
    assert!(was_in_flight);
    let [pinned_read, remote_read] = read_in_flight.map(|read| read.unwrap().unwrap());
    assert_eq!(pinned_read.position, Some(id(&[k0, k1, k2]).id));
    assert_eq!(remote_read.host.map(|pin| pin.genesis), Some(server_key));
    assert_eq!(read_file(&dir), rotated);
    let written = Pins::parse(&read_file(&dir)).unwrap();
    let find_genesis = |remote| (written.hosts.get(&HostKey::from_remote(remote))).map(|pin| pin.value.genesis);
    assert_eq!(find_genesis(&remote), Some(server_key));
    assert_eq!(find_genesis(&pinned), Some(k0));
    assert_eq!(find_genesis(&unpinned), None);
    assert_eq!(find_genesis(&claimed), Some(claimed_key));
    assert_eq!(written.positions[&k0].value, id(&[k0, k1, k2]).id);
    assert_eq!(written.positions[&h0].value, id(&[h0, h1, h2]).id);
    assert_eq!(written.positions[&g0].value, id(&[g0, g1]).id);
    assert_eq!(pins_in_flight, written);
    assert!(stale.validate_load(&remote).unwrap().is_some());
    assert_eq!(stale.pins, written);
}

/// Presses Trust this key on the page of a server of `shown`, built from the pin this store holds for `remote`.
fn trust_server_key(store: &mut PinStore, remote: &RemoteAddress, shown: [u8; 32]) {
    let saved = store.find_host_pin(remote).expect("the host is pinned");
    let page = LoadError::PinMismatch {
        saved,
        shown,
        source: KeySource::Server,
    };
    store.trust_key(remote, &page);
}

/// Holds the lock of the file as another window would, so a write of the store waits until the lock drops.
fn take_file_lock(dir: &TempDir) -> File {
    lock_file(&dir.path, PINS_FILE_NAME).unwrap()
}

/// Holds the answer of the write in flight of `store`, so another window writes before the store takes it.
fn hold_answer(store: &PinStore) -> Result<Written, WriteError> {
    store.writer.as_ref().unwrap().answers.recv().unwrap()
}

fn parse_remote(text: &str) -> RemoteAddress {
    RemoteAddress::parse(text).unwrap()
}

fn read_file(dir: &TempDir) -> Vec<u8> {
    fs::read(dir.path.join(PINS_FILE_NAME)).unwrap()
}

fn read_file_names(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn build_host_pin(host: &str, port: u16, genesis: [u8; 32]) -> Vec<u8> {
    let mut payload = genesis.to_vec();
    payload.extend_from_slice(&port.to_le_bytes());
    payload.extend_from_slice(&PINNED_SECS.to_le_bytes());
    payload.push(host.len() as u8);
    payload.extend_from_slice(host.as_bytes());
    payload
}

fn build_app_floor(genesis: [u8; 32], app_id: [u8; 16], version: u32) -> Vec<u8> {
    [&genesis[..], &app_id[..], &version.to_le_bytes()[..]].concat()
}

fn build_key_position(genesis: [u8; 32], active: [u8; 32], chain_len: u16) -> Vec<u8> {
    [&genesis[..], &active[..], &chain_len.to_le_bytes()[..]].concat()
}

/// The checks of the store read the keys of a chain, which a connection or `verify_nak` verified before.
fn build_chain_identity(keys: &[[u8; 32]]) -> PublisherChain {
    let (genesis, links) = keys.split_first().unwrap();
    let chain: Vec<u8> = (links.iter()).flat_map(|key| [&key[..], &[0; 64]].concat()).collect();
    let chain = [&genesis[..], &chain].concat();
    let active = *keys.last().unwrap();
    PublisherChain::from_chain(active, (!links.is_empty()).then_some(&chain[..]))
}

fn build_app_image(genesis: [u8; 32], app_id: [u8; 16], app_version: u32) -> Vec<u8> {
    let header = NakHeader {
        pubkey: genesis,
        app_id,
        app_version,
        ..test_header(4, 0, 0)
    };
    [bytemuck::bytes_of(&header), &[0; 4]].concat()
}

fn encode_record(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut record = Vec::new();
    write_record(&mut record, kind, payload);
    record
}

fn encode_file(records: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let records: Vec<u8> = (records.iter())
        .flat_map(|(kind, payload)| encode_record(*kind, payload))
        .collect();
    encode_file_with(READER_VERSION, WRITER_VERSION, &records)
}

fn encode_file_with(min_reader_version: u16, writer_version: u16, records: &[u8]) -> Vec<u8> {
    let mut bytes = [
        &MAGIC[..],
        &min_reader_version.to_le_bytes(),
        &writer_version.to_le_bytes(),
        &[0; 4],
        records,
    ]
    .concat();
    let checksum: [u8; 32] = Sha256::digest(&bytes).into();
    bytes.extend_from_slice(&checksum);
    bytes
}
