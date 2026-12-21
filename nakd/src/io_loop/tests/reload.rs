use std::fs;

use nak_abi::wire::{FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader};
use nak_pack::asset_index::ASSET_INDEX_ROUTE;
use nak_pack::one_file::read_nak_file;
use sha2::{Digest, Sha256};

use super::*;
use crate::test_support::{OTHER_KEY, build_cached_open, build_large_image, build_one_file};

#[cfg(target_os = "linux")]
mod process;

const DOWNLOAD_BYTES: usize = 8 << 20;
const RESPONSE_HEAD_BYTES: usize = size_of::<ResponseHeader>();

// Catches a reload that closes a connection, cuts a download or a stream that is on its way, or answers a later request
// from the old catalog
#[test]
fn a_reload_serves_the_new_apps_while_the_downloads_and_the_streams_of_the_old_go_on() {
    let old_image = build_large_image(&PUBLISHER_KEY, DOWNLOAD_BYTES);
    let new_image = build_large_image(&PUBLISHER_KEY, 64);
    let dir = TempDir::create("reload");
    dir.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    dir.write("large.nak", &old_image);
    let removed = dir.write("removed.nak", &build_image(&PUBLISHER_KEY, Some("removed")));
    let keys = TempDir::create("reload-keys");
    let (hub_tx, hub_rx) = mpsc::channel();
    let router = Router::new()
        .router_workers(1)
        .stream("/room", CONTENT_BYTES, move |_, writer| {
            let _ = hub_tx.send(writer);
            Ok(())
        });
    let server = start_server(&dir, &keys, router);
    let mut client = RealClient::connect(server.port());
    let mut viewer = RealClient::connect(server.port());
    let room = viewer.open(build_request(WIRE_OP_STREAM, b"", b"/room", b"", 0));
    viewer.read_reply(room, RESPONSE_HEAD_BYTES);
    let writer = hub_rx.recv().unwrap();
    let download = client.open(build_open(b"/large", 0));
    let mut downloaded = client.read_reply(download, 1);
    let mut quic = RealQuicClient::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port()));
    step_until(&mut quic, |quic| !quic.reply.is_empty());
    assert!(downloaded.len() < old_image.len() && !quic.is_done);

    dir.write("large.nak", &new_image);
    dir.write("added.nak", &build_image(&PUBLISHER_KEY, Some("added")));
    dir.write("broken.nak", b"half a file");
    fs::remove_file(removed).unwrap();
    let lines = server.reload_catalog().unwrap();
    assert_eq!(lines[0], "Reloaded 3 apps, 1 changed, 1 added, 1 removed");
    assert!(lines[1].starts_with("Skipped broken.nak ("), "{lines:?}");

    assert_eq!(writer.try_send_chunk(&b"after"[..]), Ok(()));
    drop(writer);
    assert_eq!(viewer.read_reply(room, usize::MAX), b"after");
    downloaded.extend(client.read_reply(download, usize::MAX));
    step_until(&mut quic, |quic| quic.is_done);
    for reply in [&downloaded, &quic.reply] {
        assert!(*reply == build_flight1("large", &old_image), "{} bytes", reply.len());
    }
    let cached = build_cached_open(b"/large", 0, Sha256::digest(&old_image).into());
    assert!(client.ask(cached) == build_flight1("large", &new_image));
    let list = client.ask(build_request(WIRE_OP_LIST_APPS, b"", b"", b"", 0));
    assert_eq!(list[RESPONSE_HEAD_BYTES..][..4], 3u32.to_le_bytes());
}

// Catches a reload that swaps the image of an app and leaves the index or the assets of the build before it, and one that
// takes the open file from an asset on its way
#[test]
fn a_reload_changes_the_image_the_index_and_the_assets_of_a_one_file_app_together() {
    let old_asset = vec![1; DOWNLOAD_BYTES];
    let old_file = build_one_file(&PUBLISHER_KEY, "photos", &[("/a.bin", &old_asset)]);
    let new_file = build_one_file(&PUBLISHER_KEY, "photos", &[("/a.bin", b"new asset")]);
    let dir = TempDir::create("reload-one-file");
    let path = dir.write("photos.nak", &old_file);
    let keys = TempDir::create("reload-one-file-keys");
    let server = start_server(&dir, &keys, Router::new());
    let mut client = RealClient::connect(server.port());
    let query = |route: &str| build_request(WIRE_OP_QUERY, b"photos", route.as_bytes(), b"", 0);
    let download = client.open(query("/a.bin"));
    let mut downloaded = client.read_reply(download, 1);
    assert!(downloaded.len() < old_asset.len());

    fs::rename(dir.write(".photos.partial", &new_file), &path).unwrap();
    assert_eq!(server.reload_catalog().unwrap(), ["Reloaded 1 app, 1 changed"]);

    downloaded.extend(client.read_reply(download, usize::MAX));
    assert!(downloaded[RESPONSE_HEAD_BYTES..] == old_asset);
    let new_app = read_nak_file(&path).unwrap();
    let new_index = new_app.assets.unwrap().index_bytes().to_vec();
    assert!(client.ask(build_open(b"/photos", 0)) == build_flight1("photos", &new_app.image));
    assert_eq!(client.ask(query(ASSET_INDEX_ROUTE))[RESPONSE_HEAD_BYTES..], new_index);
    assert_eq!(client.ask(query("/a.bin"))[RESPONSE_HEAD_BYTES..], *b"new asset");
}

// Catches a reload that takes a served app away for a deploy that is not finished, or that leaves a mount or an upstream
// without its app
#[test]
fn a_reload_that_a_folder_does_not_pass_gives_its_reason_and_keeps_the_served_apps() {
    let hello = build_image(&PUBLISHER_KEY, Some("hello"));
    let half = hello[..hello.len() / 2].to_vec();
    type Change = Box<dyn Fn(&TempDir)>;
    let replace_hello = |bytes: Vec<u8>| -> Change { Box::new(move |dir| drop(dir.write("hello.nak", &bytes))) };
    let remove =
        |name: &'static str| -> Change { Box::new(move |dir| fs::remove_file(dir.path().join(name)).unwrap()) };
    let rows: [(Change, &str); 5] = [
        (
            replace_hello(half),
            "hello.nak is currently served and its new version failed to load: ",
        ),
        (
            Box::new(|dir| {
                fs::remove_file(dir.path().join("hello.nak")).unwrap();
                fs::create_dir(dir.path().join("hello.nak")).unwrap();
            }),
            "hello.nak is currently served and its new version failed to load: it is a directory or a broken symlink",
        ),
        (
            replace_hello(build_image(&OTHER_KEY, Some("hello"))),
            "hello.nak is signed by a different publisher key than the server delegation",
        ),
        (
            remove("mounted.nak"),
            "the routes of the app 'mounted' need mounted.nak",
        ),
        (remove("dialed.nak"), "--upstream 'dialed=127.0.0.1:9' sends requests"),
    ];
    for (change, reason) in rows {
        let dir = TempDir::create("reload-refused");
        dir.write("hello.nak", &hello);
        for name in ["mounted", "dialed"] {
            dir.write(&format!("{name}.nak"), &build_image(&PUBLISHER_KEY, Some(name)));
        }
        let keys = TempDir::create("reload-refused-keys");
        let router = Router::new().app("mounted", Router::new().query("/ok", |_| Ok(Reply::text("ok"))));
        let server = start_server_with_upstreams(&dir, &keys, router, vec!["dialed=127.0.0.1:9".to_owned()]);
        let mut client = RealClient::connect(server.port());
        change(&dir);
        let error = server.reload_catalog().unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(
            client.ask(build_open(b"/hello", 0)),
            build_flight1("hello", &hello),
            "{reason}"
        );
    }
}

fn step_until(client: &mut RealQuicClient, is_met: impl Fn(&RealQuicClient) -> bool) {
    let request = build_open(b"/large", 0);
    let bound = Instant::now() + WAIT_BOUND;
    while !is_met(client) {
        assert!(Instant::now() < bound, "the client got {} bytes", client.reply.len());
        client.step(&request);
        thread::yield_now();
    }
}

fn build_flight1(slug: &str, image: &[u8]) -> Vec<u8> {
    let head = Flight1ResponseHeader {
        status: FLIGHT1_NAK_FOLLOWS,
        flags: 0,
        slug_len: slug.len() as u16,
        nak_len: image.len() as u32,
    };
    [&head.to_le_bytes()[..], slug.as_bytes(), image].concat()
}
