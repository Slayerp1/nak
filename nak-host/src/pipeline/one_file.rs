use std::env;
use std::fs::{self, File};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;

use sha2::{Digest, Sha256};

use super::{FNV_OFFSET, FNV_PRIME, STATIC_STREAM_BYTES, build_guests, read_guest_elf};
use crate::data_dir::tests::TempDir;
use crate::glyphs::HostFonts;
use crate::gpu_primitive::GpuPrimitive;
use crate::layout::{ClipRect, PIXELS_LEAF};
use crate::local_files::LocalSource;
use crate::net::test_support::{LOAD_WAIT, LocalServer, connect_client, wait_for_event};
use crate::net::{CallRequest, NetClient, NetEvent, NetEventKind, Transports, WakeProxy};
use crate::pins::tests::build_memory_pins;
use crate::renderer::ImageTable;
use crate::sandbox::test_support::TEST_KEY;
use crate::view::path_images::CopyHeader;
use crate::view::tests::build_image_table;
use crate::view::{FrameTimings, INDEX_ROW_OP, PICTURE_ROW_OP, ROOT_ROUTE, View};
use nak_abi::element::LEAF_KIND_MASK;
use nak_abi::frame::FrameContext;
use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, OP_QUERY, OP_STREAM_OPEN};
use nak_abi::wire::{
    TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND, WIRE_OP_ACTION, WIRE_OP_QUERY,
};
use nak_pack::asset_index::AssetIndex;
use nak_pack::one_file::{NakFileError, read_nak_file, read_nak_from_file};
use nakd::{BackendOptions, Reply, Router, Server, ServerLimits};

const PICTURE_PATH: &str = "photos/pattern.png";
const PICTURE_SIZE: [i32; 2] = [6, 4];
const NOTE_PATH: &str = "notes.txt";
const NOTE: &[u8] = b"plain text";
const DECOY_NOTE: &[u8] = b"a file of the folder beside the app";
const DATA_PATH: &str = "data/world.bin";
const APP_SLUG: &str = "gallery";
const INTEGRITY_TEXT: &str = "file differs from its signed hash";
const NO_ORIGIN_TEXT: &str = "no network origin";
const UNSERVED_FRAMES: usize = 4;
const VIEWPORT: [u16; 2] = [640, 480];
const STAGING_BYTES: usize = 64 * 1024;
const PAGE_BYTES: usize = 4096;
const PRIMITIVES: usize = 256;

/// A one file that the real `nak-pack` wrote, beside the bare `.nak` and the folder it packed.
struct PackedApp {
    dir: TempDir,
    picture: Vec<u8>,
    data: Vec<u8>,
}

impl PackedApp {
    fn one_file(&self) -> PathBuf {
        self.dir.path.join("site.nak")
    }

    fn bare(&self) -> PathBuf {
        self.dir.path.join("app.nak")
    }

    // A folder `apps` under `root` that holds `one_file` as the app of `APP_SLUG`, and a file at the path of its note in
    // the folder of that slug, which a server of the folder serves for the slug when the one file does not answer
    fn write_folder_with_app(&self, root: &Path, one_file: &Path) -> PathBuf {
        let folder = root.join("apps");
        fs::create_dir_all(folder.join(APP_SLUG)).unwrap();
        fs::copy(one_file, folder.join(format!("{APP_SLUG}.nak"))).unwrap();
        fs::write(folder.join(APP_SLUG).join(NOTE_PATH), DECOY_NOTE).unwrap();
        folder
    }

    fn write_origins(&self, label: &str, data: &[u8]) -> [(PathBuf, String); 4] {
        let root = self.dir.path.join(label);
        let folder = root.join("folder");
        copy_folder(&self.dir.path.join("dist"), &folder);
        fs::write(folder.join(DATA_PATH), data).unwrap();
        fs::copy(self.bare(), folder.join("index.nak")).unwrap();
        fs::copy(self.dir.path.join("app.nakidx"), folder.join("index.nakidx")).unwrap();
        let bare_apps = root.join("bare-apps");
        copy_folder(&self.dir.path.join("dist"), &bare_apps.join(APP_SLUG));
        fs::write(bare_apps.join(APP_SLUG).join(DATA_PATH), data).unwrap();
        fs::copy(self.bare(), bare_apps.join(format!("{APP_SLUG}.nak"))).unwrap();
        fs::copy(
            self.dir.path.join("app.nakidx"),
            bare_apps.join(format!("{APP_SLUG}.nakidx")),
        )
        .unwrap();
        let mut one = fs::read(self.one_file()).unwrap();
        let index_bytes = fs::read(self.dir.path.join("app.nakidx")).unwrap();
        let index = AssetIndex::parse(&index_bytes).unwrap();
        let mut offset = one.len() - index.assets_total_bytes() as usize;
        for entry in index.entries() {
            let end = offset + entry.len as usize;
            if entry.path.strip_prefix('/') == Some(DATA_PATH) {
                one[offset..end].copy_from_slice(data);
            }
            offset = end;
        }
        let one_file = root.join("site.nak");
        fs::write(&one_file, one).unwrap();
        let apps = self.write_folder_with_app(&root, &one_file);
        [
            (folder, ROOT_ROUTE.to_owned()),
            (one_file, ROOT_ROUTE.to_owned()),
            (apps, format!("/{APP_SLUG}")),
            (bare_apps, format!("/{APP_SLUG}")),
        ]
    }

    fn change_data(&self) -> Vec<u8> {
        let mut changed = self.data.clone();
        let middle = changed.len() / 2;
        changed[middle] ^= 1;
        changed
    }

    fn format_served_texts(&self) -> [String; 5] {
        [
            format!("note {} {}", NOTE.len(), sum(NOTE)),
            format!("data {} {}", self.data.len(), sum(&self.data)),
            "data end 1".to_owned(),
            format!("small {} {}", NOTE.len(), sum(NOTE)),
            "small end 1".to_owned(),
        ]
    }

    // The long stream hands out every byte of the changed file before its last result fails, and the stream that fits
    // its first chunk fails with that chunk
    fn format_refused_texts(&self) -> [String; 5] {
        let changed = self.change_data();
        [
            format!("note error {INTEGRITY_TEXT}"),
            format!("data {} {}", changed.len(), sum(&changed)),
            format!("data error {INTEGRITY_TEXT}"),
            format!("small 0 {FNV_OFFSET}"),
            format!("small error {INTEGRITY_TEXT}"),
        ]
    }

    fn format_changed_data_texts(&self, changed: &[u8]) -> [String; 5] {
        [
            format!("note {} {}", NOTE.len(), sum(NOTE)),
            format!("data {} {}", changed.len(), sum(changed)),
            format!("data error {INTEGRITY_TEXT}"),
            format!("small {} {}", NOTE.len(), sum(NOTE)),
            "small end 1".to_owned(),
        ]
    }
}

#[rustfmt::skip]
struct Reading {
    image       : Vec<u8>,
    first_sizes : Vec<[i32; 2]>,
    sizes       : Vec<[i32; 2]>,
    picture     : Vec<u8>,
    /// The rows of the Network log other than the row of the index, sorted.
    rows        : Vec<Row>,
    index_rows  : Vec<(u8, u64)>,
}

#[rustfmt::skip]
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    op      : u16,
    path    : String,
    outcome : u8,
    code    : u32,
    bytes   : u64,
}

/// The image table and the buffers that a frame of the window lends to the placement of the pictures of a View.
#[rustfmt::skip]
struct Placement {
    images     : ImageTable,
    staging    : Vec<u8>,
    primitives : Vec<GpuPrimitive>,
    fonts      : HostFonts,
    frame      : u64,
}

impl Placement {
    fn new() -> Self {
        Self {
            images: build_image_table(),
            staging: vec![0; STAGING_BYTES],
            primitives: vec![GpuPrimitive::default(); PRIMITIVES],
            fonts: HostFonts::new(),
            frame: 0,
        }
    }

    // Solves and places the pictures, and decodes on this thread the ones the placement asks for, as `--screenshot` does.
    // Gives the boxes of the pictures
    fn draw(&mut self, view: &mut View) -> Vec<[i32; 2]> {
        let view_rect = ClipRect::from_viewport(0, 0, VIEWPORT[0].into(), VIEWPORT[1].into());
        self.frame += 1;
        self.images.start_frame(self.frame);
        loop {
            view.solve(view_rect, -1, -1, &mut self.fonts, &mut self.primitives);
            view.place_images(&mut self.images, &mut self.staging, &mut self.primitives);
            if !view.decode_requested_pictures() {
                break;
            }
        }
        view.place_images(&mut self.images, &mut self.staging, &mut self.primitives);
        view.stage_decoded_images(&mut self.images, &mut self.staging, &mut self.primitives);
        let solver = view.solver();
        (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].layout_flags & LEAF_KIND_MASK == PIXELS_LEAF)
            .map(|index| solver.node_rect(index))
            .map(|rect| [rect.w, rect.h])
            .collect()
    }
}

// Catches a one file whose image differs from the bare `.nak`, a picture that lays out at another size at Frame 0 or
// waits for its bytes to get its size, a `Query` or a `Stream` that reads past or short of its asset, a one file app of a
// folder that the files of the folder answer, a Reload or a copy of the View that loses its assets, a changed asset byte
// that reaches the guest or fails the View, a bare `.nak` beside its index that reads its assets, and a cut file, bytes
// after the assets or a changed signed length that the Host opens
#[test]
fn a_one_file_opens_with_its_picture_sizes_and_serves_each_asset_checked_against_its_index() {
    let app = pack_one_file("one-file-host");
    let bare = fs::read(app.bare()).unwrap();
    let one = fs::read(app.one_file()).unwrap();
    let folder = app.write_folder_with_app(&app.dir.path, &app.one_file());
    let (net, loads) = build_local_client();
    let mut pins = build_memory_pins();
    let first = View::open_file(&app.one_file(), ROOT_ROUTE, &net).expect("the one file opens");
    let copy = first.clone_fresh(&net, &mut pins).expect("the one file opens again");
    let mut reloaded = View::open_file(&app.one_file(), ROOT_ROUTE, &net).expect("the one file opens");
    assert!(reloaded.reload(&net, &mut pins));
    let opened = [
        first,
        View::open_folder(&folder, &format!("/{APP_SLUG}"), &net).expect("the folder opens its app"),
        copy,
        reloaded,
    ];
    for mut view in opened {
        let image = view.guest().expect("a guest runs").image();
        assert_eq!(Sha256::digest(image), Sha256::digest(&bare));
        view.render(build_context(), &mut FrameTimings::default());
        let mut placement = Placement::new();
        assert_eq!(placement.draw(&mut view), [PICTURE_SIZE]);
        let picture = run_until_answered(&mut view, &mut placement, &app.format_served_texts(), &loads);
        assert_eq!(picture, app.picture);
        assert_eq!(placement.draw(&mut view), [PICTURE_SIZE]);
        assert_eq!(placement.images.count_view_images(view.serial()), 1);
    }

    let index_bytes = fs::read(app.dir.path.join("app.nakidx")).unwrap();
    let index = AssetIndex::parse(&index_bytes).unwrap();
    let mut changed = one.clone();
    let mut offset = one.len() - index.assets_total_bytes() as usize;
    for entry in index.entries() {
        changed[offset + entry.len as usize / 2] ^= 1;
        offset += entry.len as usize;
    }
    let changed_path = app.dir.path.join("changed.nak");
    fs::write(&changed_path, &changed).unwrap();
    let mut view = View::open_file(&changed_path, ROOT_ROUTE, &net).expect("a changed asset leaves the image intact");
    view.render(build_context(), &mut FrameTimings::default());
    let mut placement = Placement::new();
    assert_eq!(placement.draw(&mut view), [PICTURE_SIZE]);
    run_until_answered(&mut view, &mut placement, &app.format_refused_texts(), &loads);
    assert_eq!(placement.draw(&mut view), [[0, 0]]);
    assert_eq!(placement.images.count_view_images(view.serial()), 0);
    assert!(view.is_running() && view.build_banner().is_none());
    let rows = view.guest().expect("a guest runs").requests().rows();
    let integrity_rows: Vec<(u16, &str)> = (rows.iter())
        .filter(|row| row.outcome == CQE_OUTCOME_TRANSPORT_ERROR && row.code == TRANSPORT_ERR_INTEGRITY)
        .map(|row| (row.op, row.path.as_str()))
        .collect();
    let refused = [
        (OP_QUERY, "/notes.txt"),
        (OP_STREAM_OPEN, "/data/world.bin"),
        (OP_STREAM_OPEN, "/notes.txt"),
        (PICTURE_ROW_OP, "/photos/pattern.png"),
    ];
    for row in refused {
        assert!(integrity_rows.contains(&row), "{row:?} {integrity_rows:?}");
    }

    while loads.try_recv().is_ok() {}
    let mut view = View::open_file(&app.bare(), ROOT_ROUTE, &net).expect("the bare file opens");
    let mut placement = Placement::new();
    let unserved = [
        format!("note error {NO_ORIGIN_TEXT}"),
        format!("data error {NO_ORIGIN_TEXT}"),
        format!("small error {NO_ORIGIN_TEXT}"),
    ];
    for _ in 0..UNSERVED_FRAMES {
        view.render(build_context(), &mut FrameTimings::default());
        placement.draw(&mut view);
        view.start_picture_fetches(Instant::now(), true);
    }
    let solver = view.solver();
    for text in &unserved {
        assert!(
            (0..solver.elements().len()).any(|index| solver.element_text(index) == *text),
            "{text}"
        );
    }
    let rows = view.guest().expect("a guest runs").requests().rows();
    let unserved_rows: Vec<(u16, &str)> = (rows.iter())
        .filter(|row| row.outcome == CQE_OUTCOME_TRANSPORT_ERROR && row.code == TRANSPORT_ERR_NO_NETWORK_ORIGIN)
        .map(|row| (row.op, row.path.as_str()))
        .collect();
    for row in refused {
        assert!(unserved_rows.contains(&row), "{row:?} {unserved_rows:?}");
    }
    assert!(
        loads.try_recv().is_err(),
        "a bare file starts no read of the files beside it"
    );

    let hash_at = (one.windows(32))
        .position(|window| window == Sha256::digest(&index_bytes).as_slice())
        .unwrap();
    let mut longer_record = one.clone();
    longer_record[hash_at - 16] += 1;
    let refusals = [
        (one[..one.len() - 1].to_vec(), "ends before byte"),
        ([&one[..], b"x"].concat(), "1 bytes follow byte"),
        (longer_record, "a record after its code is cut short"),
    ];
    for (file, reason) in refusals {
        fs::write(&changed_path, file).unwrap();
        let refused = View::open_file(&changed_path, ROOT_ROUTE, &net)
            .err()
            .expect("the Host refuses the file");
        assert!(refused.contains(reason), "{refused}");
    }
}

// Catches a one file that finds an asset under another case than the folder it was packed from, which serves a file
// only under the case of its names
#[test]
fn a_one_file_and_its_folder_answer_a_path_only_under_the_case_of_its_names() {
    let app = pack_one_file("one-file-case");
    let assets = read_nak_file(&app.one_file())
        .unwrap()
        .assets
        .expect("the one file holds its assets");
    let sources = [
        LocalSource::OneFile(Arc::new(assets)),
        LocalSource::Folder(Arc::from(app.dir.path.join("dist").as_path())),
    ];
    let (net, loads) = build_local_client();
    let paths = [
        ("/notes.txt", Some(NOTE)),
        ("/NOTES.TXT", None),
        ("/Notes.txt", None),
        ("/Photos/pattern.png", None),
    ];
    for source in &sources {
        for (ticket, (path, expected)) in (1..).zip(paths) {
            net.local_files().call(source, build_query(path), ticket);
            let event = loads.recv_timeout(LOAD_WAIT).expect("the files answer");
            let NetEventKind::Call(result) = event.kind else {
                panic!("the files answer a call");
            };
            match expected {
                Some(bytes) => assert_eq!(
                    (result.outcome, result.body.as_slice()),
                    (CQE_OUTCOME_OK, bytes),
                    "{source:?} {path}"
                ),
                None => assert_eq!(
                    (result.outcome, result.code),
                    (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_NOT_FOUND),
                    "{source:?} {path}"
                ),
            }
        }
    }
}

// Catches an origin of one site that gives the guest other bytes, another picture size or other rows in the Network log
// than the other origins give, before and after one file changes on the disk and in the one file. The origins are the
// folder and the one file, the one file as an app of a folder of apps, which reads its assets from the file and leaves the
// folder of its slug out, and the bare app with its index in such a folder. Each opens from the disk and through a real
// `nakd` over QUIC and TCP, without an upstream and behind an upstream of its app without a prefix, which takes an
// unindexed path and an `Action` of the app and leaves its indexed paths to the files
#[test]
fn one_site_reads_the_same_from_its_folder_and_its_one_file_on_the_disk_and_through_nakd() {
    let app = pack_one_file("one-file-origins");
    let image = Sha256::digest(fs::read(app.bare()).unwrap()).to_vec();
    let index_len = fs::read(app.dir.path.join("app.nakidx")).unwrap().len() as u64;
    let changed_data = app.change_data();
    let backend_router = Router::new()
        .query("/*rest", |request| Ok(Reply::text(format!("query {}", request.path()))))
        .action("/*rest", |request| {
            Ok(Reply::text(format!("action {}", request.path())))
        });
    let backend =
        Server::start_backend(&BackendOptions::new("127.0.0.1:0"), backend_router).expect("a Router as a backend");
    let backend_address = SocketAddr::from((Ipv4Addr::LOCALHOST, backend.port()));
    let rounds = [
        (app.write_origins("served", &app.data), app.format_served_texts()),
        (
            app.write_origins("changed", &changed_data),
            app.format_changed_data_texts(&changed_data),
        ),
    ];
    let mut round_rows = Vec::new();
    for (origins, texts) in rounds {
        let mut readings = Vec::new();
        for (target, route) in &origins {
            let reading = read_from_disk(target, route, &texts);
            assert_eq!(reading.first_sizes, [PICTURE_SIZE], "{}", target.display());
            assert_eq!(reading.index_rows, [], "{}", target.display());
            readings.push((format!("disk {}", target.display()), reading));
            let slug = route.trim_start_matches('/');
            let upstream = match slug {
                "" => backend_address.to_string(),
                slug => format!("{slug}={backend_address}"),
            };
            let limits = ServerLimits::default();
            let servers = [
                ("nakd", LocalServer::start(target, &TEST_KEY)),
                (
                    "nakd --upstream",
                    LocalServer::start_with_upstream(target, &TEST_KEY, limits, &upstream),
                ),
            ];
            for (name, server) in &servers {
                for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
                    let reading = read_through_nakd(server, route, transports, &texts);
                    let label = format!("{name} {transports:?} {}", target.display());
                    assert_eq!(reading.index_rows, [(CQE_OUTCOME_OK, index_len)], "{label}");
                    readings.push((label, reading));
                }
            }
            for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
                let answers = read_backend_answers(&servers[1].1, route, transports);
                let expected = ["query /feed", "action /notes.txt"];
                assert_eq!(answers, expected, "{transports:?} {}", target.display());
            }
        }
        for (label, reading) in &readings {
            let found = (&reading.image, &reading.sizes, &reading.picture, &reading.rows);
            let expected = (&image, &vec![PICTURE_SIZE], &app.picture, &readings[0].1.rows);
            assert_eq!(found, expected, "{label} against {}", readings[0].0);
        }
        round_rows.push(readings.swap_remove(0).1.rows);
    }
    let refused: Vec<(u16, &str)> = (round_rows.iter().flatten())
        .filter(|row| (row.outcome, row.code) == (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_INTEGRITY))
        .map(|row| (row.op, row.path.as_str()))
        .collect();
    assert_eq!(refused, [(OP_STREAM_OPEN, "/data/world.bin")]);
}

// Catches a reader of a range that reads before its start or past its end, as the start of a bundle with a signature
// after its app would, an asset offset that counts from the range in place of the file, a range shorter than a header
// that passes, and an end of a range that wraps
#[test]
fn a_one_file_inside_a_larger_file_reads_only_from_its_range() {
    let app = pack_one_file("one-file-range");
    let one_file = fs::read(app.one_file()).unwrap();
    let whole = read_nak_file(&app.one_file()).unwrap();
    let head = vec![0x5A; 4096];
    let tail = b"bytes after the app, such as the certificate table of a signature".repeat(8);
    let path = app.dir.path.join("bundle.bin");
    fs::write(&path, [&head[..], &one_file, &tail].concat()).unwrap();
    let read_range = |offset: u64, len: u64| read_nak_from_file(File::open(&path).unwrap(), offset, len);
    let [start, len] = [head.len() as u64, one_file.len() as u64];
    let ranged = read_range(start, len).unwrap();
    assert_eq!(ranged.image, whole.image);
    let (whole_assets, ranged_assets) = (whole.assets.unwrap(), ranged.assets.unwrap());
    assert_eq!(ranged_assets.index_bytes(), whole_assets.index_bytes());
    for ((name, asset), (_, ranged_asset)) in whole_assets.assets().zip(ranged_assets.assets()) {
        assert_eq!(ranged_asset.offset, asset.offset + start, "{name}");
        let mut bytes = vec![0; asset.len as usize];
        ranged_assets.read_exact_at(ranged_asset.offset, &mut bytes).unwrap();
        assert_eq!(Sha256::digest(&bytes)[..], asset.sha256[..], "{name}");
    }
    let refusals = [
        (read_range(start, 16), "a range shorter than a header"),
        (read_range(start, len - 1), "a range one byte short"),
        (read_range(start, len + 1), "a range with the first byte after the app"),
        (
            read_range(start, len + tail.len() as u64 + 1),
            "a range past the end of the file",
        ),
        (read_range(u64::MAX, 2), "a range whose end wraps"),
    ];
    for (read, case) in refusals {
        let error = read.expect_err(case);
        let is_expected = match case {
            "a range shorter than a header" => matches!(error, NakFileError::Envelope(_)),
            "a range one byte short" | "a range past the end of the file" => matches!(error, NakFileError::Cut { .. }),
            "a range with the first byte after the app" => matches!(error, NakFileError::Trailing { .. }),
            _ => matches!(error, NakFileError::TotalOverflow),
        };
        assert!(is_expected, "{case} gives {error:?}");
    }
}

// Catches a reader that keeps the window it read past the records, up to the cap of the records, as spare room of the
// image for as long as the app runs
#[test]
fn a_one_file_read_from_the_disk_holds_its_image_without_the_room_of_the_read() {
    let app = pack_one_file("one-file-spare");
    let one_file = fs::read(app.one_file()).unwrap();
    let path = app.dir.path.join("bundle.bin");
    fs::write(&path, [&[0x5A; PAGE_BYTES][..], &one_file].concat()).unwrap();
    let whole = read_nak_file(&app.one_file()).unwrap();
    let ranged = read_nak_from_file(File::open(&path).unwrap(), PAGE_BYTES as u64, one_file.len() as u64).unwrap();
    for image in [whole.image, ranged.image] {
        assert!(
            image.capacity() - image.len() < PAGE_BYTES,
            "{} of {}",
            image.capacity(),
            image.len()
        );
    }
}

// Packs the `one_file` guest with a folder of a picture, a note and a file past three stream chunks through the real
// `nak-pack`, once with `app.nakidx` beside `app.nak` and once into the one file `site.nak`
fn pack_one_file(name: &str) -> PackedApp {
    build_guests();
    let dir = TempDir::create(name);
    let nak_pack = find_nak_pack();
    fs::write(dir.path.join("one_file.elf"), read_guest_elf("one_file")).unwrap();
    fs::write(dir.path.join("dev.key"), TEST_KEY).unwrap();
    let dist = dir.path.join("dist");
    let picture = fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("test-images/pattern.png")).unwrap();
    let data: Vec<u8> = (0..STATIC_STREAM_BYTES).map(|at| (at * 7 + at / 251) as u8).collect();
    for (path, bytes) in [(PICTURE_PATH, &picture[..]), (NOTE_PATH, NOTE), (DATA_PATH, &data)] {
        let path = dist.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    let pack = [
        "pack",
        "one_file.elf",
        "--key",
        "dev.key",
        "--out",
        "app.nak",
        "--assets",
        "dist",
    ];
    run_nak_pack(nak_pack, &dir.path, &pack);
    let one_file = [
        "pack",
        "one_file.elf",
        "--key",
        "dev.key",
        "--out",
        "site.nak",
        "--assets",
        "dist",
        "--one-file",
    ];
    run_nak_pack(nak_pack, &dir.path, &one_file);
    PackedApp { dir, picture, data }
}

// A client whose local files answer through the returned receiver, with the network thread left out
fn build_local_client() -> (NetClient, Receiver<NetEvent>) {
    let (results, loads) = mpsc::channel();
    (NetClient::idle(results, WakeProxy::default()), loads)
}

// Renders `view` with the answers of `loads` until it shows `texts` and its picture ended, and gives the bytes its
// picture got
fn run_until_answered(
    view: &mut View,
    placement: &mut Placement,
    texts: &[String],
    loads: &Receiver<NetEvent>,
) -> Vec<u8> {
    let mut picture = Vec::new();
    loop {
        placement.draw(view);
        view.start_picture_fetches(Instant::now(), true);
        for job in view.take_path_headers(usize::MAX) {
            view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
            picture = job.bytes.to_vec();
        }
        let solver = view.solver();
        let shows = |text: &String| (0..solver.elements().len()).any(|index| solver.element_text(index) == *text);
        let has_picture_ended = !view.waits_for_network() || !picture.is_empty();
        if texts.iter().all(shows) && has_picture_ended {
            return picture;
        }
        let event = loads.recv_timeout(LOAD_WAIT).expect("the files or the server answer");
        match event.kind {
            NetEventKind::Call(call) => {
                view.complete_call(event.ticket, call);
            }
            NetEventKind::PicturePrefix(prefix) => {
                view.complete_picture_prefix(event.ticket, &prefix);
            }
            NetEventKind::Load(_) | NetEventKind::Symbols(_) => panic!("a running guest gets calls"),
        }
        view.render(build_context(), &mut FrameTimings::default());
    }
}

fn read_from_disk(target: &Path, route: &str, texts: &[String]) -> Reading {
    let (net, loads) = build_local_client();
    let opened = match target.is_file() {
        true => View::open_file(target, route, &net),
        false => View::open_folder(target, route, &net),
    };
    let view = opened.expect("the origin opens");
    read_guest(view, texts, &loads)
}

fn read_through_nakd(server: &LocalServer, route: &str, transports: Transports, texts: &[String]) -> Reading {
    let (net, loads) = connect_client(transports);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link(route), &net, &mut pins);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    assert!(view.complete_load(outcome, &mut pins, false));
    read_guest(view, texts, &loads)
}

// Sends a `Query` of a path outside the index and an `Action` of an indexed path to the app of `route`, and gives the
// texts of their answers
fn read_backend_answers(server: &LocalServer, route: &str, transports: Transports) -> Vec<String> {
    let (net, loads) = connect_client(transports);
    let remote = server.parse_link(route);
    let calls = [
        (WIRE_OP_QUERY, "/feed".to_owned()),
        (WIRE_OP_ACTION, format!("/{NOTE_PATH}")),
    ];
    (1..)
        .zip(calls)
        .map(|(ticket, (wire_op, path))| {
            let request = CallRequest {
                wire_op,
                slug: route.trim_start_matches('/').to_owned(),
                timeout: LOAD_WAIT,
                deadline: Instant::now() + LOAD_WAIT,
                ..build_query(&path)
            };
            net.call(&remote, None, request, ticket);
            let (_, kind) = wait_for_event(&loads);
            let NetEventKind::Call(result) = kind else {
                panic!("a call ends with the result of a call");
            };
            assert_eq!(result.outcome, CQE_OUTCOME_OK, "{path}");
            String::from_utf8_lossy(&result.body).into_owned()
        })
        .collect()
}

fn read_guest(mut view: View, texts: &[String], loads: &Receiver<NetEvent>) -> Reading {
    view.render(build_context(), &mut FrameTimings::default());
    let mut placement = Placement::new();
    let first_sizes = placement.draw(&mut view);
    let picture = run_until_answered(&mut view, &mut placement, texts, loads);
    let sizes = placement.draw(&mut view);
    let guest = view.guest().expect("a guest runs");
    let (index_rows, rows): (Vec<_>, Vec<_>) = (guest.requests().rows().iter()).partition(|row| row.op == INDEX_ROW_OP);
    let mut rows: Vec<Row> = (rows.into_iter())
        .map(|row| Row {
            op: row.op,
            path: row.path.clone(),
            outcome: row.outcome,
            code: row.code,
            bytes: row.bytes,
        })
        .collect();
    rows.sort();
    Reading {
        image: Sha256::digest(guest.image()).to_vec(),
        first_sizes,
        sizes,
        picture,
        rows,
        index_rows: index_rows.iter().map(|row| (row.outcome, row.bytes)).collect(),
    }
}

fn build_query(path: &str) -> CallRequest {
    CallRequest {
        wire_op: WIRE_OP_QUERY,
        flags: 0,
        instance: 1,
        slug: String::new(),
        path: Bytes::copy_from_slice(path.as_bytes()),
        meta: Vec::new(),
        body: Bytes::new(),
        content_type: 0,
        recv_len: 1024,
        timeout: Duration::from_secs(1),
        deadline: Instant::now(),
        takes_digest: false,
        renews_deadline: false,
    }
}

fn build_context() -> FrameContext {
    FrameContext {
        viewport_width: VIEWPORT[0],
        viewport_height: VIEWPORT[1],
        ..FrameContext::default()
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn sum(bytes: &[u8]) -> u32 {
    (bytes.iter()).fold(FNV_OFFSET, |sum, &byte| (sum ^ u32::from(byte)).wrapping_mul(FNV_PRIME))
}

fn run_nak_pack(nak_pack: &Path, folder: &Path, args: &[&str]) {
    let output = Command::new(nak_pack).current_dir(folder).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "nak-pack {args:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// The binary builds once per run into `nak-pack-tests` of the target folder, since the folder of the test binary stays
// locked while the tests run, and the next run builds only what changed
fn find_nak_pack() -> &'static Path {
    static NAK_PACK: OnceLock<PathBuf> = OnceLock::new();
    NAK_PACK.get_or_init(|| {
        let test_binary = env::current_exe().unwrap();
        let target = (test_binary.ancestors().nth(3)).expect("the test binary sits in deps of a profile folder");
        let target = target.join("nak-pack-tests");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let status = Command::new(env!("CARGO"))
            .current_dir(workspace)
            .args(["build", "--offline", "-p", "nak-pack", "--bin", "nak-pack"])
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .status()
            .unwrap();
        assert!(status.success(), "the build of nak-pack failed");
        target
            .join("debug")
            .join(format!("nak-pack{}", env::consts::EXE_SUFFIX))
    })
}
