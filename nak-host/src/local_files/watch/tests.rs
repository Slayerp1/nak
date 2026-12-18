use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::data_dir::tests::TempDir;
use crate::local_files::tests::build_request_of;
use nak_abi::wire::WIRE_OP_QUERY;

const INSTANCE: u64 = 7;

struct Watched {
    dir: TempDir,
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
        Self { dir, watch, now }
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir.path.join(name), text).unwrap();
    }

    fn files(&self) -> &[WatchedFile] {
        &self.watch.instances[&INSTANCE].files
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
    let source = watched.watch.instances[&INSTANCE].files[0].source.clone();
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
