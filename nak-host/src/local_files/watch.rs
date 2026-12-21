//! Polls files read from an opened folder for changes on disk by checking their modified time and length.

use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use super::{LocalSource, find_folder_file, is_menu_path};
use crate::net::CallRequest;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const SETTLE_INTERVAL: Duration = Duration::from_millis(100);
/// Maximum consecutive differing checks before reporting a continuously changing file, such as a growing log.
const MAX_SETTLE_CHECKS: u32 = 5;
const MAX_INSTANCE_FILES: usize = 512;

/// Modified time and byte length of a file, or `None` when missing.
type Stamp = Option<(Option<SystemTime>, u64)>;

pub(super) struct FileWatch {
    instances: BTreeMap<u64, WatchedInstance>,
    next_poll: Instant,
}

impl FileWatch {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            instances: BTreeMap::new(),
            next_poll: now,
        }
    }

    /// Registers the file for `request` or refreshes its stamp. Called before reading so a save during the read is not
    /// missed.
    pub(super) fn add(&mut self, source: &LocalSource, request: &CallRequest, is_picture: bool) {
        let Ok(path) = str::from_utf8(&request.path) else {
            return;
        };
        if matches!(source, LocalSource::OneFile(_)) {
            return;
        }
        let files = &mut self.instances.entry(request.instance).or_default().files;
        // Keep the picture flag when opening a picture directly so Back still watches it for the original page.
        let is_picture = is_picture || files.iter().any(|file| file.is_picture && file.path == path);
        files.retain(|file| file.path != path);
        let mut file = WatchedFile {
            source: source.clone(),
            slug: request.slug.clone(),
            path: path.to_owned(),
            is_picture,
            disk_path: None,
            stamp: None,
            last_seen: None,
            settle_checks: 0,
        };
        file.stamp = file.read_stamp();
        file.last_seen = file.stamp;
        push_file(files, file);
    }

    /// Watches `includes` for the page read by `request` using their pre-open metadata and drops the previous page.
    /// The menu and pictures stay watched.
    pub(super) fn follow_page(&mut self, request: &CallRequest, includes: Vec<(PathBuf, Option<Metadata>)>) {
        let Some(WatchedInstance { files, .. }) = self.instances.get_mut(&request.instance) else {
            return;
        };
        let is_page = |file: &WatchedFile| file.path.as_bytes() == &*request.path;
        let Some(page) = files.iter().find(|file| is_page(file)).cloned() else {
            return;
        };
        if !matches!(page.source, LocalSource::Pages { .. }) || is_menu_path(&page.path) {
            return;
        }
        files.retain(|file| file.is_picture || is_page(file) || is_menu_path(&file.path));
        for (disk_path, metadata) in includes {
            let stamp = metadata.as_ref().map(to_stamp);
            let include = WatchedFile {
                is_picture: false,
                disk_path: Some(disk_path),
                stamp,
                last_seen: stamp,
                ..page.clone()
            };
            push_file(files, include);
        }
    }

    pub(super) fn remove(&mut self, instance: u64) {
        self.instances.remove(&instance);
    }

    pub(super) fn set_hidden(&mut self, instance: u64, is_hidden: bool, now: Instant) {
        self.instances.entry(instance).or_default().is_hidden = is_hidden;
        if !is_hidden {
            self.next_poll = now;
        }
    }

    pub(super) fn find_next_poll(&self) -> Option<Instant> {
        let is_watched = |instance: &WatchedInstance| !instance.is_hidden && !instance.files.is_empty();
        self.instances.values().any(is_watched).then_some(self.next_poll)
    }

    /// Returns changed request paths per instance once a new stamp settles across two checks, or empty before `next_poll`.
    pub(super) fn poll(&mut self, now: Instant) -> BTreeMap<u64, Vec<String>> {
        let mut changed: BTreeMap<u64, Vec<String>> = BTreeMap::new();
        if now < self.next_poll {
            return changed;
        }
        let mut is_settling = false;
        for (&instance, watched) in self.instances.iter_mut().filter(|(_, watched)| !watched.is_hidden) {
            for file in &mut watched.files {
                let seen = file.read_stamp();
                let is_settled = seen == file.last_seen || file.settle_checks + 1 >= MAX_SETTLE_CHECKS;
                file.last_seen = seen;
                if !is_settled {
                    file.settle_checks += 1;
                    is_settling = true;
                    continue;
                }
                file.settle_checks = 0;
                if file.stamp != seen {
                    file.stamp = seen;
                    let paths = changed.entry(instance).or_default();
                    if !paths.contains(&file.path) {
                        paths.push(file.path.clone());
                    }
                }
            }
        }
        self.next_poll = now + if is_settling { SETTLE_INTERVAL } else { POLL_INTERVAL };
        changed
    }
}

#[derive(Default)]
struct WatchedInstance {
    is_hidden: bool,
    /// Oldest first.
    files: Vec<WatchedFile>,
}

/// Included files carry the request path of the page that pulled them in.
#[rustfmt::skip]
#[derive(Clone)]
struct WatchedFile {
    source        : LocalSource,
    slug          : String,
    /// Request path, including any `?query`.
    path          : String,
    is_picture    : bool,
    /// Resolved file on disk, the folder for a generated menu, or `None` while missing.
    disk_path     : Option<PathBuf>,
    stamp         : Stamp,
    last_seen     : Stamp,
    settle_checks : u32,
}

impl WatchedFile {
    fn read_stamp(&mut self) -> Stamp {
        if self.disk_path.is_none() {
            self.disk_path = self.find_file();
        }
        fs::metadata(self.disk_path.as_ref()?).ok().as_ref().map(to_stamp)
    }

    fn find_file(&self) -> Option<PathBuf> {
        find_folder_file(&self.source, &self.slug, &self.path).or_else(|| match &self.source {
            LocalSource::Pages {
                folder,
                generates_menu: true,
            } if is_menu_path(&self.path) => Some(folder.to_path_buf()),
            _ => None,
        })
    }
}

/// Appends `file` as the newest entry, evicting the oldest picture first so a large gallery does not drop its page.
fn push_file(files: &mut Vec<WatchedFile>, file: WatchedFile) {
    if files.len() >= MAX_INSTANCE_FILES {
        let oldest = files.iter().position(|file| file.is_picture).unwrap_or(0);
        files.remove(oldest);
    }
    files.push(file);
}

fn to_stamp(metadata: &Metadata) -> (Option<SystemTime>, u64) {
    (metadata.modified().ok(), metadata.len())
}

#[cfg(test)]
mod tests;
