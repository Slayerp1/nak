use sha2::{Digest, Sha256};

use super::*;
use crate::net::MAX_IMAGES;
use crate::sandbox::test_support::{build_rotated_key, rotate_image};

const OTHER_ADDRESS: &str = "nak://example.net/";
const KEPT_ADDRESS: &str = "nak://example.org/app/other";

// Catches an image whose pin fails that enters the cache, and an image that passes and stays out of it
#[test]
fn only_an_image_that_passes_its_pin_enters_the_cache() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let fetched = build_fetched_app(publisher, "app");
    let sha256 = hash(&fetched.body);
    let (net, sent) = build_recording_client();
    let mut pinned = build_memory_pins();
    record(
        &mut pinned,
        &parse_public_remote(),
        nak_pack::derive_pubkey(&OTHER_KEY),
        1,
    );
    let mut refused = View::open_remote(parse_public_remote(), &net, &mut pinned);
    assert_eq!(sent.take_cached_sha256(), None);
    refused.complete_load(Ok(Fetched::App(fetched)), &mut pinned, false);
    assert!(refused.find_running_guest().is_none());

    let mut pins = build_memory_pins();
    let mut passed = View::open_remote(parse_public_remote(), &net, &mut pins);
    assert_eq!(sent.take_cached_sha256(), None, "the refused image stays out");
    passed.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    assert!(passed.find_running_guest().is_some());
    let _next = View::open_remote(parse_public_remote(), &net, &mut pins);
    assert_eq!(sent.take_cached_sha256(), Some(sha256));
}

// Catches a full answer that keeps the instance and leaves its image out of the cache after an eviction, and a cached
// answer of the same build that starts a new instance
#[test]
fn an_answer_that_keeps_the_instance_puts_its_image_back_into_the_cache_and_a_cached_one_keeps_it_too() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let sha256 = hash(&build_fetched_app(publisher, "app").body);
    let (net, sent) = build_recording_client();
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    sent.take_cached_sha256();
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    let serial = view.serial();
    let other = RemoteAddress::parse(OTHER_ADDRESS).unwrap();
    for at in 0..MAX_IMAGES {
        net.insert_image(&other, &format!("s{at}"), [0; 32], b"image");
    }
    assert!(!view.start_load(build_kept_request(), &net, &mut pins));
    assert_eq!(sent.take_cached_sha256(), None, "the image is evicted");
    assert!(!view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false));
    assert_eq!(view.serial(), serial);

    assert!(!view.start_load(build_kept_request(), &net, &mut pins));
    assert_eq!(
        sent.take_cached_sha256(),
        Some(sha256),
        "the kept answer puts the image back"
    );
    let mut cached = build_fetched_app(publisher, "app");
    cached.load.is_cached = true;
    assert!(!view.complete_load(Ok(Fetched::App(cached)), &mut pins, false));
    assert_eq!(view.serial(), serial);
}

// Catches a cached image that skips the floor of the key position, which refuses the same image in a full answer
#[test]
fn a_cached_answer_whose_signing_key_is_below_the_floor_fails_as_a_full_answer_does() {
    let saved = build_rotated_key(1);
    let genesis = build_rotated_key(0);
    let refusals = [false, true].map(|is_cached| {
        let mut pins = build_memory_pins();
        let remote = parse_public_remote();
        pins.record_load(&remote, &rotate_image(&counted_loop_image(1), &saved))
            .unwrap();
        let (net, _sent) = build_recording_client();
        let mut view = View::open_remote(remote, &net, &mut pins);
        let Fetched::App(mut fetched) = build_rotated_app(&genesis) else {
            panic!("an app answer");
        };
        fetched.load.is_cached = is_cached;
        view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false);
        view.find_pin_failure().map(|(_, error)| error.clone())
    });
    assert!(matches!(refusals[0], Some(LoadError::KeyPositionConflict { .. })));
    assert_eq!(refusals[0], refusals[1]);
}

fn hash(image: &[u8]) -> [u8; 32] {
    Sha256::digest(image).into()
}

fn build_kept_request() -> LoadRequest {
    LoadRequest {
        remote: RemoteAddress::parse(KEPT_ADDRESS).unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: true,
        stays_in_app: false,
        typed_host: None,
    }
}
