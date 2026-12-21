use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::data_dir::tests::TempDir;
use crate::local_files::answer_query;
use crate::local_files::tests::build_request_of;
use nak_abi::queue::CQE_OUTCOME_OK;
use nak_abi::wire::WIRE_OP_QUERY;

const INSTANCE: u64 = 7;

struct Watched {
    dir: TempDir,
    source: LocalSource,
    watch: FileWatch,
    now: Instant,
}

impl Watched {
    fn create(name: &str, generates_menu: bool, paths: &[&str]) -> Self {
        let dir = TempDir::create(name);
        fs::write(dir.path.join("a.md"), "one").unwrap();
        let now = Instant::now();
        let source = LocalSource::Pages {
            folder: Arc::from(Path::new(&dir.path)),
            generates_menu,
        };
        let mut watch = FileWatch::new(now);
        for path in paths {
            watch.add(&source, &build_request_of(WIRE_OP_QUERY, path, 1024, INSTANCE), false);
        }
        Self {
            dir,
            source,
            watch,
            now,
        }
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir.path.join(name), text).unwrap();
    }

    fn read(&mut self, path: &str, is_picture: bool) -> u8 {
        let request = build_request_of(WIRE_OP_QUERY, path, 1024, INSTANCE);
        answer_query(&self.source, &request, is_picture, &mut self.watch).outcome
    }

    fn files(&self) -> &[WatchedFile] {
        &self.watch.instances[&INSTANCE].files
    }

    fn paths(&self) -> Vec<&str> {
        let mut paths: Vec<&str> = self.files().iter().map(|file| &*file.path).collect();
        paths.sort_unstable();
        paths
    }

    fn poll_after(&mut self, wait: Duration) -> Vec<String> {
        self.now += wait;
        let mut changed = self.watch.poll(self.now);
        changed.remove(&INSTANCE).unwrap_or_default()
    }
}

#[test]
fn two_part_save_and_created_file_report_once_after_settling() {
    let mut watched = Watched::create("watch-settle", false, &["/a.md?x=1", "/new.md"]);
    assert!(watched.poll_after(Duration::ZERO).is_empty());
    watched.write("a.md", "");
    assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    watched.write("a.md", "the second text");
    watched.write("new.md", "new");
    assert!(watched.poll_after(SETTLE_INTERVAL).is_empty());
    assert!(watched.poll_after(SETTLE_INTERVAL / 2).is_empty());
    assert_eq!(watched.poll_after(SETTLE_INTERVAL / 2), ["/a.md?x=1", "/new.md"]);
    assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    fs::remove_file(watched.dir.path.join("a.md")).unwrap();
    assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    assert_eq!(watched.poll_after(SETTLE_INTERVAL), ["/a.md?x=1"]);
}

#[test]
fn continuously_growing_file_reports_at_settle_cap() {
    let mut watched = Watched::create("watch-log", false, &["/a.md"]);
    watched.poll_after(Duration::ZERO);
    let reports = (1..=2 * MAX_SETTLE_CHECKS as usize).filter(|&check| {
        watched.write("a.md", &"line\n".repeat(check));
        !watched.poll_after(POLL_INTERVAL).is_empty()
    });
    assert_eq!(reports.count(), 2);
}

#[test]
fn hidden_instance_skips_polling_until_shown_again() {
    let mut watched = Watched::create("watch-hidden", false, &["/a.md"]);
    watched.poll_after(Duration::ZERO);
    watched.watch.set_hidden(INSTANCE, true, watched.now);
    assert!(watched.watch.find_next_poll().is_none());
    watched.write("a.md", "the second text");
    assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    watched.watch.set_hidden(INSTANCE, false, watched.now);
    assert_eq!(watched.watch.find_next_poll(), Some(watched.now));
    assert!(watched.poll_after(Duration::ZERO).is_empty());
    assert_eq!(watched.poll_after(SETTLE_INTERVAL), ["/a.md"]);
    watched.watch.remove(INSTANCE);
    assert!(watched.watch.find_next_poll().is_none());
}

#[test]
fn generated_menu_watches_folder_and_single_file_empty_menu_is_unwatched() {
    let generated = Watched::create("watch-menu", true, &["/SUMMARY.md"]);
    assert_eq!(generated.files()[0].disk_path.as_deref(), Some(&*generated.dir.path));
    let single = Watched::create("watch-single", false, &["/SUMMARY.md"]);
    assert_eq!(single.files()[0].disk_path, None);
}

#[test]
fn evicts_oldest_picture_at_limit_while_keeping_page_and_other_instances() {
    let mut watched = Watched::create("watch-limit", false, &["/a.md"]);
    let source = watched.source.clone();
    let other = build_request_of(WIRE_OP_QUERY, "/a.md", 1024, INSTANCE + 1);
    watched.watch.add(&source, &other, false);
    for picture in 0..MAX_INSTANCE_FILES {
        let request = build_request_of(WIRE_OP_QUERY, &format!("/{picture}.png"), 1024, INSTANCE);
        watched.watch.add(&source, &request, true);
    }
    let page = build_request_of(WIRE_OP_QUERY, "/a.md", 1024, INSTANCE);
    let read_paths = |watched: &Watched| watched.files().iter().map(|file| file.path.clone()).collect::<Vec<_>>();
    let paths = read_paths(&watched);
    assert_eq!(
        (paths.len(), &*paths[0], &*paths[1]),
        (MAX_INSTANCE_FILES, "/a.md", "/1.png")
    );
    watched.watch.add(&source, &page, false);
    let paths = read_paths(&watched);
    assert_eq!(
        (paths.len(), paths.iter().filter(|path| *path == "/a.md").count()),
        (MAX_INSTANCE_FILES, 1)
    );
    assert_eq!(watched.watch.instances[&(INSTANCE + 1)].files.len(), 1);
}

// Catches endless refreshes on missing or directory includes, dropped includes after menu, picture, or 404 answers,
// stale includes after navigating, and pictures losing their flag when opened as a page.
#[test]
fn includes_refresh_page_on_change_and_drop_on_navigation() {
    let mut watched = Watched::create("watch-includes", false, &["/SUMMARY.md"]);
    fs::create_dir(watched.dir.path.join("listings")).unwrap();
    watched.write("book.toml", "[book]\nsrc = \".\"\n");
    watched.write("one.rs", "one");
    watched.write("p.md", "{{#include one.rs}}");
    watched.write("b.txt", "{{#include one.rs}}");
    let includes = ["one.rs", "one.rs:gone", "missing.rs", "listings"];
    watched.write(
        "a.md",
        &includes.map(|path| format!("{{{{#include {path}}}}}\n")).concat(),
    );
    assert_eq!(watched.read("/a.md", false), CQE_OUTCOME_OK);
    assert_eq!(watched.paths(), ["/SUMMARY.md", "/a.md", "/a.md", "/a.md", "/a.md"]);
    for _ in 0..3 {
        assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    }

    watched.read("/SUMMARY.md", false);
    watched.read("/p.md", true);
    assert_ne!(watched.read("/gone.md", false), CQE_OUTCOME_OK);
    watched.write("one.rs", "the second text");
    watched.write("missing.rs", "new");
    assert!(watched.poll_after(POLL_INTERVAL).is_empty());
    assert_eq!(watched.poll_after(SETTLE_INTERVAL), ["/a.md"]);

    for path in ["/p.md", "/b.txt"] {
        assert_eq!(watched.read(path, false), CQE_OUTCOME_OK);
    }
    assert_eq!(watched.paths(), ["/SUMMARY.md", "/b.txt", "/p.md"]);
}

// Catches app files being dropped from the watch when the same app reads another file.
#[test]
fn app_files_stay_watched_together() {
    let mut watched = Watched::create("watch-app", false, &[]);
    watched.source = LocalSource::Folder(Arc::from(watched.dir.path.as_path()));
    watched.write("b.txt", "text b");
    for path in ["/a.md", "/b.txt"] {
        assert_eq!(watched.read(path, false), CQE_OUTCOME_OK);
    }
    assert_eq!(watched.paths(), ["/a.md", "/b.txt"]);
}
