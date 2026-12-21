//! Local origin serving requests from an opened folder, a one-file `.nak`, or a bundled app on a background thread.
//! Folder paths follow `nak_pack::site`, and bundled or one-file assets must match the SHA-256 in the signed index.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::collections::VecDeque;
use std::fs::{self, File, Metadata};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use sha2::{Digest, Sha256};

use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8};
use nak_abi::route::split_route;
use nak_abi::wire::{
    CONTENT_BYTES, MAX_RESPONSE_BYTES, MAX_STREAM_CHUNK_BYTES, TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_NOT_FOUND,
    TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_RESET_OR_TRUNCATED, WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_pack::asset_index::read_asset_index_file;
use nak_pack::includes::{ExpandedPage, MAX_PAGE_BYTES, expand_includes};
use nak_pack::one_file::{NakFile, NakFileError, OneFileAssets, read_nak_file};
use nak_pack::pages::{FolderPage, MENU_FILE_NAME, build_menu, list_documents};
use nak_pack::site::{
    ROOT_STEM, SiteRoute, decode_file_path, find_app_slug, find_site_route, open_regular_file, resolve_site_file,
};

use crate::bundle::BundleApp;
use crate::console::ConsoleLog;
use crate::net::{CallRequest, CallResult, CatalogLink, LoadError, NetEvent, NetEventKind, WakeProxy, notify};
use crate::sandbox::{NakVerifyError, verify_nak};
use crate::view::is_document_path;
use watch::FileWatch;

mod watch;

const HOME_PAGE_NAME: &str = "index.md";

/// Apps in a folder without `index.nak` (ordered by slug), top-level Markdown documents beside them, and the count of
/// apps requiring a newer nak.
pub struct FolderCatalog {
    pub apps: Vec<CatalogLink>,
    pub documents: Vec<CatalogLink>,
    pub hidden_apps: u32,
}

/// The files that answer the requests of an app opened from the disk, a folder or the assets of a one file.
#[derive(Clone, Debug)]
pub enum LocalSource {
    Folder(Arc<Path>),
    /// Files of a folder served to the Markdown viewer, with percent-encoded route paths. When `/SUMMARY.md` is absent
    /// on disk, it returns a generated menu if `generates_menu` is set, or an empty body otherwise.
    Pages {
        folder: Arc<Path>,
        generates_menu: bool,
    },
    OneFile(Arc<OneFileAssets>),
}

/// The handle to the thread that reads the files of the opened folders and one files, started by the first request and
/// stopped when the last clone drops, and the app of a bundle that every View of the bundle opens from memory.
#[derive(Clone)]
pub struct LocalFiles {
    results: Sender<NetEvent>,
    wake: WakeProxy,
    worker: Arc<OnceLock<Option<LocalWorker>>>,
    bundle: Arc<OnceLock<Arc<BundleApp>>>,
}

impl LocalFiles {
    pub fn new(results: Sender<NetEvent>, wake: WakeProxy) -> Self {
        Self {
            results,
            wake,
            worker: Arc::new(OnceLock::new()),
            bundle: Arc::new(OnceLock::new()),
        }
    }

    /// Holds the app of the bundle for every clone of these files. The first app held stays.
    pub fn hold_bundle(&self, app: Arc<BundleApp>) {
        let _ = self.bundle.set(app);
    }

    pub fn bundle(&self) -> Option<&BundleApp> {
        self.bundle.get().map(|app| &**app)
    }

    /// Answers a `QUERY`, an `ACTION` or a `STREAM` of the app `request.slug` from the files of `source` with the result
    /// of `ticket`.
    pub fn call(&self, source: &LocalSource, request: CallRequest, ticket: u64) {
        self.send_call(source, request, ticket, false);
    }

    /// Answers the fetch of a picture by path as `call` answers a `QUERY`, without the `CQE_UTF8` flag the network thread
    /// leaves off a picture.
    pub fn fetch_picture(&self, source: &LocalSource, request: CallRequest, ticket: u64) {
        self.send_call(source, request, ticket, true);
    }

    /// Reads up to `max_len` bytes for the next chunk of the stream `ticket`, and pauses it when `max_len` is `0`.
    pub fn read_stream(&self, ticket: u64, max_len: u32) {
        self.send_if_running(LocalCommand::ReadStream { ticket, max_len });
    }

    pub fn cancel(&self, ticket: u64) {
        self.send_if_running(LocalCommand::Cancel { ticket });
    }

    pub fn cancel_instance(&self, instance: u64) {
        self.send_if_running(LocalCommand::CancelInstance { instance });
    }

    /// Pauses file polling for `instance` while its View is hidden, spawning the worker if needed because a View can hide
    /// before its first call.
    pub fn set_hidden(&self, instance: u64, is_hidden: bool) {
        self.send(LocalCommand::SetHidden { instance, is_hidden });
    }

    fn send_call(&self, source: &LocalSource, request: CallRequest, ticket: u64, is_picture: bool) {
        let command = LocalCommand::Call {
            ticket,
            source: source.clone(),
            request: Box::new(request),
            is_picture,
        };
        if !self.send(command) {
            let failure = CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
            notify(&self.results, &self.wake, build_event(ticket, failure));
        }
    }

    fn send(&self, command: LocalCommand) -> bool {
        let worker = (self.worker).get_or_init(|| LocalWorker::spawn(self.results.clone(), Arc::clone(&self.wake)));
        (worker.as_ref()).is_some_and(|worker| worker.commands.send(command).is_ok())
    }

    fn send_if_running(&self, command: LocalCommand) {
        if let Some(Some(worker)) = self.worker.get() {
            let _ = worker.commands.send(command);
        }
    }
}

/// Whether `folder` holds the app file of `slug`, `index.nak` for the root app of an empty slug, by its name alone.
/// The open of the app verifies the file.
pub fn has_folder_app(folder: &Path, slug: &str) -> bool {
    let stem = if slug.is_empty() { ROOT_STEM } else { slug };
    find_app_slug(stem) == Ok(slug) && build_app_image_path(folder, slug).is_file()
}

/// Whether `route` in `folder` opens the app `slug` by the names of the files of the folder, whose instance then takes
/// the route.
pub fn opens_same_app(folder: &Path, route: &str, slug: &str) -> bool {
    let path = split_route(route).path;
    match find_site_route(path, |app| has_folder_app(folder, app)) {
        SiteRoute::App(found) => found == slug,
        SiteRoute::Catalog | SiteRoute::NotFound => slug.is_empty() && opens_in_viewer(folder),
    }
}

/// Returns whether a route in `folder` that does not match an app opens the Markdown viewer: true when `folder` has a
/// `SUMMARY.md` or `index.md`, or contains no `.nak` file at its root.
pub fn opens_in_viewer(folder: &Path) -> bool {
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    let mut has_app = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == MENU_FILE_NAME || name == HOME_PAGE_NAME {
            return true;
        }
        has_app |= name.as_encoded_bytes().ends_with(NAK_FILE_SUFFIX.as_bytes());
    }
    !has_app
}

/// The path of the app file of `slug` in `folder`, `index.nak` for an empty slug.
pub fn build_app_image_path(folder: &Path, slug: &str) -> PathBuf {
    let stem = if slug.is_empty() { ROOT_STEM } else { slug };
    folder.join(format!("{stem}{NAK_FILE_SUFFIX}"))
}

/// Reads and verifies every `.nak` app in `folder` other than `index.nak` (ordered by stem) and lists its top-level
/// Markdown documents. Files that `nakd` would skip are omitted and logged to `console` with the same message.
pub fn read_folder_catalog(folder: &Path, console: &mut ConsoleLog) -> Result<FolderCatalog, LoadError> {
    let entries = fs::read_dir(folder).map_err(|error| LoadError::Folder(error.to_string()))?;
    let mut files: Vec<(String, PathBuf)> = (entries.flatten())
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let stem = path.file_name()?.to_str()?.strip_suffix(NAK_FILE_SUFFIX)?.to_owned();
            Some((stem, path))
        })
        .collect();
    files.sort();
    let mut apps = Vec::new();
    let mut hidden_apps = 0;
    for (stem, path) in files {
        let slug = match find_app_slug(&stem) {
            Ok("") => continue,
            Ok(slug) => slug,
            Err(error) => {
                console.push_host(&format!("Skipped {stem}{NAK_FILE_SUFFIX} ({error})"));
                continue;
            }
        };
        let (image, is_one_file) = match read_app_file(&path) {
            Ok(NakFile { image, assets }) => (image, assets.is_some()),
            Err(error) => {
                hidden_apps += u32::from(error.needs_newer_nak());
                console.push_host(&format!("Skipped {stem}{NAK_FILE_SUFFIX} ({error})"));
                continue;
            }
        };
        // The index of a one file is inside it, and a bare image that signs one needs it beside
        match verify_nak(&image) {
            Ok(verified)
                if !is_one_file
                    && let Some(Err(reason)) =
                        (verified.asset_index()).map(|record| read_asset_index_file(&path, &record)) =>
            {
                console.push_host(&format!("Skipped {stem}{NAK_FILE_SUFFIX} ({reason})"));
            }
            Ok(verified) => apps.push(CatalogLink::new(
                slug.to_owned(),
                verified.title().unwrap_or(slug).to_owned(),
                verified.description().unwrap_or_default().to_owned(),
                image.len() as u32,
            )),
            Err(error) => {
                hidden_apps += u32::from(error.needs_newer_nak());
                console.push_host(&format!(
                    "Skipped {stem}{NAK_FILE_SUFFIX} ({})",
                    LoadError::Verify(error)
                ));
            }
        }
    }
    Ok(FolderCatalog {
        apps,
        documents: list_documents(folder).into_iter().map(build_document_link).collect(),
        hidden_apps,
    })
}

/// Reads the image of the `.nak` file at `path`, and for a one file its asset index, with the reader of `nak-pack` that
/// checks every length against the signed numbers of the image.
pub(crate) fn read_app_file(path: &Path) -> Result<NakFile, LoadError> {
    read_nak_file(path).map_err(|error| match error {
        NakFileError::Read(error) => LoadError::File(error.to_string()),
        NakFileError::Envelope(error) => LoadError::Verify(NakVerifyError::Envelope(error)),
        error => LoadError::File(error.to_string()),
    })
}

fn build_document_link(page: FolderPage) -> CatalogLink {
    let name = decode_file_path(&page.path).unwrap_or_default();
    let size = u32::try_from(page.size).unwrap_or(u32::MAX);
    CatalogLink {
        path: page.path,
        ..CatalogLink::new(name.clone(), page.title, name, size)
    }
}

enum LocalCommand {
    Call {
        ticket: u64,
        source: LocalSource,
        request: Box<CallRequest>,
        is_picture: bool,
    },
    ReadStream {
        ticket: u64,
        max_len: u32,
    },
    Cancel {
        ticket: u64,
    },
    CancelInstance {
        instance: u64,
    },
    SetHidden {
        instance: u64,
        is_hidden: bool,
    },
    Stop,
}

impl LocalCommand {
    /// Whether this command is a call or a read that `cancel`, a `Cancel` or a `CancelInstance`, stops.
    fn is_stopped_by(&self, cancel: &Self, streams: &[FileStream]) -> bool {
        let (ticket, instance) = match self {
            Self::Call { ticket, request, .. } => (Some(*ticket), Some(request.instance)),
            Self::ReadStream { ticket, .. } => {
                let stream = streams.iter().find(|stream| stream.ticket == *ticket);
                (Some(*ticket), stream.map(|stream| stream.instance))
            }
            Self::SetHidden { instance, .. } => (None, Some(*instance)),
            Self::Cancel { .. } | Self::CancelInstance { .. } | Self::Stop => return false,
        };
        match cancel {
            Self::Cancel { ticket: cancelled } => ticket == Some(*cancelled),
            Self::CancelInstance { instance: cancelled } => instance == Some(*cancelled),
            _ => false,
        }
    }
}

struct LocalWorker {
    commands: Sender<LocalCommand>,
    thread: Option<JoinHandle<()>>,
}

impl LocalWorker {
    fn spawn(results: Sender<NetEvent>, wake: WakeProxy) -> Option<Self> {
        let (commands, received) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("nak-local-files".to_owned())
            .spawn(move || run_local_loop(&received, &results, &wake))
            .ok()?;
        Some(Self {
            commands,
            thread: Some(thread),
        })
    }
}

impl Drop for LocalWorker {
    fn drop(&mut self) {
        let _ = self.commands.send(LocalCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A stream of a file past its first chunk, read one chunk per read of the guest.
#[rustfmt::skip]
struct FileStream {
    ticket    : u64,
    instance  : u64,
    reader    : AssetReader,
    remaining : u64,
    total_len : u32,
}

// The commands that wait behind the next one are taken before its file is read, so a stop returns at once and a cancel
// drops the calls and the reads it names ahead of their reads. Without any watched files in a visible View, the thread
// blocks until the next command
fn run_local_loop(received: &Receiver<LocalCommand>, results: &Sender<NetEvent>, wake: &WakeProxy) {
    let mut streams: Vec<FileStream> = Vec::new();
    let mut waiting: VecDeque<LocalCommand> = VecDeque::new();
    let mut watch = FileWatch::new(Instant::now());
    let send = |ticket: u64, result: CallResult| notify(results, wake, build_event(ticket, result));
    loop {
        let now = Instant::now();
        for (instance, paths) in watch.poll(now) {
            let kind = NetEventKind::FilesChanged { instance, paths };
            notify(results, wake, NetEvent { ticket: 0, kind });
        }
        let received_next = || match watch.find_next_poll() {
            Some(at) => received.recv_timeout(at.saturating_duration_since(now)),
            None => received.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let mut next = match waiting.pop_front().map_or_else(received_next, Ok) {
            Ok(next) => next,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        while let Ok(command) = received.try_recv() {
            match command {
                LocalCommand::Stop => return,
                cancel @ (LocalCommand::Cancel { .. } | LocalCommand::CancelInstance { .. }) => {
                    waiting.retain(|command| !command.is_stopped_by(&cancel, &streams));
                    if next.is_stopped_by(&cancel, &streams) {
                        next = cancel;
                    } else {
                        waiting.push_back(cancel);
                    }
                }
                command => waiting.push_back(command),
            }
        }
        match next {
            LocalCommand::Call {
                ticket,
                source,
                request,
                is_picture,
            } => match request.wire_op {
                WIRE_OP_QUERY => send(ticket, answer_query(&source, &request, is_picture, &mut watch)),
                WIRE_OP_STREAM => {
                    let (head, stream) = open_stream(&source, &request, ticket);
                    streams.extend(stream);
                    send(ticket, head);
                }
                _ => send(ticket, build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            },
            LocalCommand::ReadStream { ticket, max_len } => {
                let found = streams.iter().position(|stream| stream.ticket == ticket);
                let Some((at, stream)) = found
                    .filter(|_| max_len > 0)
                    .and_then(|at| Some((at, streams.get_mut(at)?)))
                else {
                    continue;
                };
                let chunk = read_next_chunk(stream, max_len);
                let is_failed = chunk.outcome != CQE_OUTCOME_OK;
                let is_last = stream.remaining == 0;
                send(ticket, chunk);
                if is_failed || is_last {
                    let stream = streams.swap_remove(at);
                    if !is_failed {
                        send(ticket, build_stream_end(stream));
                    }
                }
            }
            LocalCommand::Cancel { ticket } => streams.retain(|stream| stream.ticket != ticket),
            LocalCommand::CancelInstance { instance } => {
                streams.retain(|stream| stream.instance != instance);
                watch.remove(instance);
            }
            LocalCommand::SetHidden { instance, is_hidden } => watch.set_hidden(instance, is_hidden, now),
            LocalCommand::Stop => return,
        }
    }
}

/// Answers a `QUERY` for a static file using the network thread's reply limits. `watch` tracks the file before reading
/// and any expanded page includes afterward.
fn answer_query(source: &LocalSource, request: &CallRequest, is_picture: bool, watch: &mut FileWatch) -> CallResult {
    watch.add(source, request, is_picture);
    let OpenAsset {
        mut reader,
        total_len,
        includes,
    } = match open_asset(source, request, is_picture) {
        Ok(opened) => opened,
        Err(failure) => return failure,
    };
    if total_len > request.recv_len {
        return CallResult {
            body_len_hint: total_len,
            ..CallResult::fail(TRANSPORT_ERR_OVERSIZED)
        };
    }
    let Some(body) = reader.read(u64::from(total_len)) else {
        return CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
    };
    if is_picture {
        let answer = CallResult {
            outcome: CQE_OUTCOME_OK,
            content_type: CONTENT_BYTES,
            body_len_hint: total_len,
            body,
            ..CallResult::default()
        };
        return reader.finish_answer(answer);
    }
    watch.follow_page(request, includes);
    reader.finish_answer(build_answer(total_len, body, 0))
}

/// The head of a stream of a static file with its first chunk, and the stream that goes on when the file holds more.
fn open_stream(source: &LocalSource, request: &CallRequest, ticket: u64) -> (CallResult, Option<FileStream>) {
    let OpenAsset {
        mut reader, total_len, ..
    } = match open_asset(source, request, false) {
        Ok(opened) => opened,
        Err(failure) => return (failure, None),
    };
    let demand = request.recv_len.min(MAX_STREAM_CHUNK_BYTES).min(total_len);
    let Some(chunk) = reader.read(u64::from(demand)) else {
        return (CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED), None);
    };
    if demand == total_len {
        return (reader.finish_answer(build_answer(total_len, chunk, 0)), None);
    }
    let stream = FileStream {
        ticket,
        instance: request.instance,
        reader,
        remaining: u64::from(total_len - demand),
        total_len,
    };
    (build_answer(total_len, chunk, CQE_MORE), Some(stream))
}

/// The next chunk of `stream` up to `max_len` bytes as the network thread hands it over.
fn read_next_chunk(stream: &mut FileStream, max_len: u32) -> CallResult {
    let len = stream.remaining.min(u64::from(max_len));
    let Some(chunk) = stream.reader.read(len) else {
        return CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
    };
    stream.remaining -= len;
    build_answer(stream.total_len, chunk, CQE_MORE)
}

/// The end of a stream after its last chunk, with the SHA-256 of the stream.
fn build_stream_end(stream: FileStream) -> CallResult {
    stream
        .reader
        .finish_answer(build_answer(stream.total_len, Vec::new(), 0))
}

struct OpenAsset {
    reader: AssetReader,
    total_len: u32,
    /// Files read while expanding a book page, matching [`ExpandedPage::files`].
    includes: Vec<(PathBuf, Option<Metadata>)>,
}

/// Opens a folder file or one-file asset for `request`, returning a gateway error when unavailable.
fn open_asset(source: &LocalSource, request: &CallRequest, is_picture: bool) -> Result<OpenAsset, CallResult> {
    let not_found = || build_gateway_error(TRANSPORT_ERR_NOT_FOUND);
    let route = str::from_utf8(&request.path).map_err(|_| not_found())?;
    let open_file = || {
        let path = find_folder_file(source, &request.slug, route).ok_or_else(not_found)?;
        let (file, metadata) = open_regular_file(&path).map_err(|_| not_found())?;
        Ok((path, file, metadata.len()))
    };
    let read_file = |file| AssetReader::File {
        file,
        digest: request.takes_digest.then(Sha256::new),
    };
    let mut includes = Vec::new();
    let (reader, len) = match source {
        LocalSource::Folder(_) => {
            let (_, file, len) = open_file()?;
            (read_file(file), len)
        }
        LocalSource::Pages { folder, generates_menu } => match open_file() {
            Err(_) if is_menu_path(route) => {
                let menu = if *generates_menu {
                    build_menu(folder)
                } else {
                    String::new()
                };
                AssetReader::from_text(menu.into_bytes())
            }
            Err(failure) => return Err(failure),
            Ok((path, mut file, len)) if !is_picture && len <= MAX_PAGE_BYTES && is_document_path(&path) => {
                let bytes =
                    read_bytes(&mut file, len).ok_or_else(|| CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED))?;
                let expanded = (str::from_utf8(&bytes).ok()).and_then(|text| expand_includes(&path, text));
                match expanded {
                    Some(ExpandedPage { text, files, .. }) => {
                        includes = files;
                        AssetReader::from_text(text.into_bytes())
                    }
                    None => AssetReader::from_text(bytes),
                }
            }
            Ok((_, file, len)) => (read_file(file), len),
        },
        LocalSource::OneFile(assets) => {
            let asset = assets.find(strip_query(route)).ok_or_else(not_found)?;
            let reader = AssetReader::OneFile {
                assets: Arc::clone(assets),
                offset: asset.offset,
                sha256: asset.sha256,
                hasher: Sha256::new(),
            };
            (reader, asset.len)
        }
    };
    match u32::try_from(len) {
        Ok(total_len) if total_len <= MAX_RESPONSE_BYTES => Ok(OpenAsset {
            reader,
            total_len,
            includes,
        }),
        _ => Err(build_gateway_error(TRANSPORT_ERR_OVERSIZED)),
    }
}

fn find_folder_file(source: &LocalSource, slug: &str, route: &str) -> Option<PathBuf> {
    let raw_path = strip_query(route);
    let site_file = match source {
        LocalSource::Folder(folder) => resolve_site_file(folder, slug, raw_path),
        LocalSource::Pages { folder, .. } => resolve_site_file(folder, slug, &decode_file_path(raw_path)?),
        LocalSource::OneFile(_) => None,
    };
    site_file.map(|site_file| site_file.canon_file)
}

fn strip_query(route: &str) -> &str {
    route.split_once('?').map_or(route, |(path, _)| path)
}

fn is_menu_path(route: &str) -> bool {
    strip_query(route).strip_prefix('/') == Some(MENU_FILE_NAME)
}

// A folder file reads from disk and optionally hashes its bytes for digest checks, a page or menu reads from memory,
// and a one-file asset reads at its offset and verifies its SHA-256 against the index on the final read.
enum AssetReader {
    File {
        file: File,
        digest: Option<Sha256>,
    },
    Text(Cursor<Vec<u8>>),
    OneFile {
        assets: Arc<OneFileAssets>,
        offset: u64,
        sha256: [u8; 32],
        hasher: Sha256,
    },
}

impl AssetReader {
    fn from_text(text: Vec<u8>) -> (Self, u64) {
        let len = text.len() as u64;
        (Self::Text(Cursor::new(text)), len)
    }

    fn read(&mut self, len: u64) -> Option<Vec<u8>> {
        let (bytes, hasher) = match self {
            Self::File { file, digest } => (read_bytes(file, len)?, digest.as_mut()),
            Self::Text(text) => (read_bytes(text, len)?, None),
            Self::OneFile {
                assets, offset, hasher, ..
            } => {
                let mut bytes = vec![0; usize::try_from(len).ok()?];
                assets.read_exact_at(*offset, &mut bytes).ok()?;
                *offset += len;
                (bytes, Some(hasher))
            }
        };
        if let Some(hasher) = hasher {
            hasher.update(&bytes);
        }
        Some(bytes)
    }

    /// `answer` with the SHA-256 of the bytes read, the last result of the asset.
    // @SECURITY The bytes of an asset of a one file count as the app's only when their hash is the one the publisher
    // signed, so this thread checks them as it reads and the View compares the same hash with the index it holds
    fn finish_answer(self, answer: CallResult) -> CallResult {
        let (digest, signed) = match self {
            Self::File { digest, .. } => (digest, None),
            Self::Text(_) => (None, None),
            Self::OneFile { sha256, hasher, .. } => (Some(hasher), Some(sha256)),
        };
        let sha256: Option<[u8; 32]> = digest.map(|digest| digest.finalize().into());
        if signed.is_some() && sha256 != signed {
            return CallResult::fail(TRANSPORT_ERR_INTEGRITY);
        }
        CallResult { sha256, ..answer }
    }
}

fn read_bytes(file: &mut impl Read, len: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == len).then_some(bytes)
}

fn build_answer(total_len: u32, body: Vec<u8>, flags: u16) -> CallResult {
    let utf8 = if str::from_utf8(&body).is_ok() { CQE_UTF8 } else { 0 };
    CallResult {
        outcome: CQE_OUTCOME_OK,
        content_type: CONTENT_BYTES,
        body_len_hint: total_len,
        flags: flags | utf8,
        body,
        ..CallResult::default()
    }
}

/// The result the network thread gives a reply of `nakd` with an error of the gateway.
fn build_gateway_error(code: u32) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_TRANSPORT_ERROR,
        code,
        ..CallResult::default()
    }
}

fn build_event(ticket: u64, result: CallResult) -> NetEvent {
    NetEvent {
        ticket,
        kind: NetEventKind::Call(result),
    }
}

#[cfg(test)]
mod tests;
