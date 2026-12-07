use super::*;
use crate::net::RemoteAddress;

const GENESIS: [u8; 32] = [3; 32];
const OTHER_GENESIS: [u8; 32] = [4; 32];

// Catches a route that finds the root app ahead of the app of its first segment, a query or a path inside that segment,
// and an entry found on another host or port
#[test]
fn a_route_finds_the_app_of_its_first_segment_ahead_of_the_root_app_on_its_own_host_and_port() {
    let host = read_host("nak://127.0.0.1:9/");
    let other = read_host("nak://127.0.0.2:9/");
    let mut cache = ImageCache::default();
    insert(&mut cache, &host, "", b"root");
    insert(&mut cache, &host, "a", b"app a");
    assert_eq!(find_slug(&mut cache, &host, 9, "/a/x").as_deref(), Some("a"));
    assert_eq!(find_slug(&mut cache, &host, 9, "/a?q=1").as_deref(), Some("a"));
    assert_eq!(find_slug(&mut cache, &host, 9, "/").as_deref(), Some(""));
    assert_eq!(find_slug(&mut cache, &host, 9, "/b").as_deref(), Some(""));
    assert_eq!(find_slug(&mut cache, &host, 9, "/ab").as_deref(), Some(""));
    assert_eq!(find_slug(&mut cache, &host, 10, "/a"), None);
    assert_eq!(find_slug(&mut cache, &other, 9, "/a"), None);
}

// Catches an entry of a slug the server dropped, which its route would find on every load while the root app answers it
#[test]
fn an_image_that_answers_a_route_of_another_segment_replaces_the_entry_of_that_segment() {
    let host = read_host("nak://127.0.0.1:9/");
    let mut cache = ImageCache::default();
    insert(&mut cache, &host, "a", b"app a");
    cache.insert(&host, 9, "/a/x", "", GENESIS, b"root");
    assert_eq!(find_slug(&mut cache, &host, 9, "/a/x").as_deref(), Some(""));
    assert_eq!(cache.entries.len(), 1);
}

// Catches a pinned load that sends the hash of an image of another publisher at the same host and port, and a keyless
// load that skips the cache
#[test]
fn a_load_that_expects_a_genesis_key_finds_only_an_image_of_that_publisher() {
    let host = read_host("nak://127.0.0.1:9/");
    let mut cache = ImageCache::default();
    insert(&mut cache, &host, "a", b"app a");
    assert!(cache.find(&host, 9, "/a", &[]).is_some());
    assert!(cache.find(&host, 9, "/a", &[Some(GENESIS)]).is_some());
    assert!(
        cache
            .find(&host, 9, "/a", &[Some(GENESIS), Some(OTHER_GENESIS)])
            .is_none()
    );
    assert!(cache.find(&host, 9, "/a", &[Some(OTHER_GENESIS)]).is_none());
}

// Catches an entry hashed over its payload, whose hash a new key chain leaves as it was
#[test]
fn an_entry_holds_the_sha256_of_the_whole_image() {
    let host = read_host("nak://127.0.0.1:9/");
    let mut cache = ImageCache::default();
    insert(&mut cache, &host, "a", b"whole image");
    let entry = cache.find(&host, 9, "/a", &[]).unwrap();
    assert_eq!(entry.sha256, <[u8; 32]>::from(Sha256::digest(b"whole image")));
    assert_eq!(&entry.image[..], b"whole image");
}

// Catches an eviction of a recently found entry, a list past its count or 32 MiB, and a kept image above 32 MiB
#[test]
fn the_list_evicts_its_least_recently_used_entry_past_its_count_and_at_32_mib() {
    let host = read_host("nak://127.0.0.1:9/");
    let mut cache = ImageCache::default();
    for at in 0..=MAX_IMAGES {
        if at == MAX_IMAGES {
            assert!(cache.find(&host, 9, "/s0", &[]).is_some());
        }
        insert(&mut cache, &host, &format!("s{at}"), b"image");
    }
    assert_eq!(cache.entries.len(), MAX_IMAGES);
    assert!(
        cache.find(&host, 9, "/s0", &[]).is_some(),
        "the found entry is the newest"
    );
    assert_eq!(find_slug(&mut cache, &host, 9, "/s1"), None, "the oldest entry goes");

    let mut cache = ImageCache::default();
    let half = vec![1; MAX_TOTAL_BYTES / 2];
    insert(&mut cache, &host, "a", &half);
    insert(&mut cache, &host, "b", &half);
    insert(
        &mut cache,
        &host,
        "c",
        b"a third image past the 32 MiB of the first two",
    );
    assert_eq!(find_slug(&mut cache, &host, 9, "/a"), None);
    assert!(cache.find(&host, 9, "/b", &[]).is_some());
    assert!(cache.find(&host, 9, "/c", &[]).is_some());

    insert(&mut cache, &host, "b", &vec![1; MAX_TOTAL_BYTES + 1]);
    assert_eq!(
        find_slug(&mut cache, &host, 9, "/b"),
        None,
        "an image above 32 MiB also drops the old build"
    );
    assert_eq!(cache.entries.len(), 1);
}

// Catches a second image of one app kept beside the first
#[test]
fn a_second_image_of_one_app_replaces_the_first() {
    let host = read_host("nak://127.0.0.1:9/");
    let mut cache = ImageCache::default();
    insert(&mut cache, &host, "a", b"first");
    insert(&mut cache, &host, "a", b"second");
    assert_eq!(cache.entries.len(), 1);
    assert_eq!(&cache.find(&host, 9, "/a", &[]).unwrap().image[..], b"second");
}

fn read_host(link: &str) -> Host {
    RemoteAddress::parse(link).unwrap().host().clone()
}

fn insert(cache: &mut ImageCache, host: &Host, slug: &str, image: &[u8]) {
    cache.insert(host, 9, &format!("/{slug}"), slug, GENESIS, image);
}

fn find_slug(cache: &mut ImageCache, host: &Host, port: u16, route: &str) -> Option<String> {
    cache.find(host, port, route, &[]).map(|entry| entry.slug.clone())
}
