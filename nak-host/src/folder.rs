//! The origin of a folder that a person opened from the disk, whose files answer the requests of its apps on one thread.
//! A path reaches a file by the rules of `nak_pack::site`, the rules `nakd` serves the same folder with.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{MAX_IMAGE_BYTES, NAK_FILE_SUFFIX};
use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, CQE_UTF8};
use nak_abi::wire::{
    CONTENT_BYTES, MAX_RESPONSE_BYTES, MAX_STREAM_CHUNK_BYTES, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, WIRE_OP_QUERY, WIRE_OP_STREAM,
};
use nak_pack::asset_index::read_asset_index_file;
use nak_pack::site::{ROOT_STEM, find_app_slug, open_regular_file, resolve_site_file};

use crate::console::ConsoleLog;
use crate::net::{CallRequest, CallResult, CatalogApp, LoadError, NetEvent, NetEventKind, WakeProxy, notify};
use crate::sandbox::verify_nak;

/// The apps of a folder without a root app in the order of their slugs, and the count of apps that need a newer nak.
pub struct FolderCatalog {
    pub apps: Vec<CatalogApp>,
    pub hidden_apps: u32,
}

/// The handle to the thread that reads the files of the opened folders, started by the first request and stopped when
/// the last clone drops.
#[derive(Clone)]
pub struct FolderClient {
    results: Sender<NetEvent>,
    wake: WakeProxy,
    worker: Arc<OnceLock<Option<FolderWorker>>>,
}

impl FolderClient {
    pub fn new(results: Sender<NetEvent>, wake: WakeProxy) -> Self {
        Self {
            results,
            wake,
            worker: Arc::new(OnceLock::new()),
        }
    }

    /// Answers a `QUERY`, an `ACTION` or a `STREAM` of the app `request.slug` from the files of `folder` with the result
    /// of `ticket`.
    pub fn call(&self, folder: &Arc<Path>, request: CallRequest, ticket: u64) {
        self.send_call(folder, request, ticket, false);
    }

    /// Answers the fetch of a picture by path as `call` answers a `QUERY`, without the `CQE_UTF8` flag the network thread
    /// leaves off a picture.
    pub fn fetch_picture(&self, folder: &Arc<Path>, request: CallRequest, ticket: u64) {
        self.send_call(folder, request, ticket, true);
    }

    /// Reads up to `max_len` bytes for the next chunk of the stream `ticket`, and pauses it when `max_len` is `0`.
    pub fn read_stream(&self, ticket: u64, max_len: u32) {
        self.send_if_running(FolderCommand::ReadStream { ticket, max_len });
    }

    pub fn cancel(&self, ticket: u64) {
        self.send_if_running(FolderCommand::Cancel { ticket });
    }

    pub fn cancel_instance(&self, instance: u64) {
        self.send_if_running(FolderCommand::CancelInstance { instance });
    }

    fn send_call(&self, folder: &Arc<Path>, request: CallRequest, ticket: u64, is_picture: bool) {
        let command = FolderCommand::Call {
            ticket,
            folder: Arc::clone(folder),
            request: Box::new(request),
            is_picture,
        };
        let worker = (self.worker).get_or_init(|| FolderWorker::spawn(self.results.clone(), Arc::clone(&self.wake)));
        let is_sent = worker
            .as_ref()
            .is_some_and(|worker| worker.commands.send(command).is_ok());
        if !is_sent {
            let failure = CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
            notify(&self.results, &self.wake, build_event(ticket, failure));
        }
    }

    fn send_if_running(&self, command: FolderCommand) {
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

/// The path of the app file of `slug` in `folder`, `index.nak` for an empty slug.
pub fn build_app_image_path(folder: &Path, slug: &str) -> PathBuf {
    let stem = if slug.is_empty() { ROOT_STEM } else { slug };
    folder.join(format!("{stem}{NAK_FILE_SUFFIX}"))
}

/// Reads and verifies every app file of `folder` other than `index.nak`, in the order of their stems. A file that
/// `nakd` serving the folder skips stays out of the list with the line `nakd` writes for it in `console`.
pub fn read_folder_catalog(folder: &Path, console: &mut ConsoleLog) -> Result<FolderCatalog, LoadError> {
    let entries = fs::read_dir(folder).map_err(|error| LoadError::Folder(format!("{}: {error}", folder.display())))?;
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
        let image = match read_image_file(&path) {
            Ok(image) => image,
            Err(error) => {
                console.push_host(&format!("Skipped {stem}{NAK_FILE_SUFFIX} ({error})"));
                continue;
            }
        };
        match verify_nak(&image) {
            Ok(verified)
                if let Some(Err(reason)) =
                    (verified.asset_index()).map(|record| read_asset_index_file(&path, &record)) =>
            {
                console.push_host(&format!("Skipped {stem}{NAK_FILE_SUFFIX} ({reason})"));
            }
            Ok(verified) => apps.push(CatalogApp::new(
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
    Ok(FolderCatalog { apps, hidden_apps })
}

pub(crate) fn read_image_file(path: &Path) -> Result<Vec<u8>, LoadError> {
    let cannot_read = |error: io::Error| LoadError::File(error.to_string());
    let file = File::open(path).map_err(cannot_read)?;
    let size = file.metadata().map_err(cannot_read)?.len();
    if size > MAX_IMAGE_BYTES {
        return Err(LoadError::TooLarge(size));
    }
    let mut image = Vec::new();
    (&file)
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut image)
        .map_err(cannot_read)?;
    if image.len() as u64 > MAX_IMAGE_BYTES {
        return Err(LoadError::TooLarge(image.len() as u64));
    }
    Ok(image)
}

enum FolderCommand {
    Call {
        ticket: u64,
        folder: Arc<Path>,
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
    Stop,
}

impl FolderCommand {
    /// Whether this command is a call or a read that `cancel`, a `Cancel` or a `CancelInstance`, stops.
    fn is_stopped_by(&self, cancel: &Self, streams: &[FileStream]) -> bool {
        let (ticket, instance) = match self {
            Self::Call { ticket, request, .. } => (*ticket, Some(request.instance)),
            Self::ReadStream { ticket, .. } => {
                let stream = streams.iter().find(|stream| stream.ticket == *ticket);
                (*ticket, stream.map(|stream| stream.instance))
            }
            Self::Cancel { .. } | Self::CancelInstance { .. } | Self::Stop => return false,
        };
        match cancel {
            Self::Cancel { ticket: cancelled } => *cancelled == ticket,
            Self::CancelInstance { instance: cancelled } => instance == Some(*cancelled),
            _ => false,
        }
    }
}

struct FolderWorker {
    commands: Sender<FolderCommand>,
    thread: Option<JoinHandle<()>>,
}

impl FolderWorker {
    fn spawn(results: Sender<NetEvent>, wake: WakeProxy) -> Option<Self> {
        let (commands, received) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("nak-folder".to_owned())
            .spawn(move || run_folder_loop(&received, &results, &wake))
            .ok()?;
        Some(Self {
            commands,
            thread: Some(thread),
        })
    }
}

impl Drop for FolderWorker {
    fn drop(&mut self) {
        let _ = self.commands.send(FolderCommand::Stop);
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
    file      : File,
    remaining : u64,
    total_len : u32,
    /// The hash of the chunks read so far, for a request that takes a digest.
    digest    : Option<Sha256>,
}

// The commands that wait behind the next one are taken before its file is read, so a stop returns at once and a cancel
// drops the calls and the reads it names ahead of their reads
fn run_folder_loop(received: &Receiver<FolderCommand>, results: &Sender<NetEvent>, wake: &WakeProxy) {
    let mut streams: Vec<FileStream> = Vec::new();
    let mut waiting: VecDeque<FolderCommand> = VecDeque::new();
    let send = |ticket: u64, result: CallResult| notify(results, wake, build_event(ticket, result));
    loop {
        let Some(mut next) = waiting.pop_front().or_else(|| received.recv().ok()) else {
            return;
        };
        while let Ok(command) = received.try_recv() {
            match command {
                FolderCommand::Stop => return,
                cancel @ (FolderCommand::Cancel { .. } | FolderCommand::CancelInstance { .. }) => {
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
            FolderCommand::Call {
                ticket,
                folder,
                request,
                is_picture,
            } => match request.wire_op {
                WIRE_OP_QUERY => send(ticket, answer_query(&folder, &request, is_picture)),
                WIRE_OP_STREAM => {
                    let (head, stream) = open_stream(&folder, &request, ticket);
                    streams.extend(stream);
                    send(ticket, head);
                }
                _ => send(ticket, build_gateway_error(TRANSPORT_ERR_NOT_FOUND)),
            },
            FolderCommand::ReadStream { ticket, max_len } => {
                let found = streams.iter_mut().find(|stream| stream.ticket == ticket);
                let Some(stream) = found.filter(|_| max_len > 0) else {
                    continue;
                };
                let answers = read_next_chunk(stream, max_len);
                let is_ended = answers.last().is_some_and(|result| result.flags & CQE_MORE == 0);
                for result in answers {
                    send(ticket, result);
                }
                if is_ended {
                    streams.retain(|stream| stream.ticket != ticket);
                }
            }
            FolderCommand::Cancel { ticket } => streams.retain(|stream| stream.ticket != ticket),
            FolderCommand::CancelInstance { instance } => streams.retain(|stream| stream.instance != instance),
            FolderCommand::Stop => return,
        }
    }
}

/// The answer of `nakd` to a `QUERY` of a static file, with the limits the network thread puts on the reply.
fn answer_query(folder: &Path, request: &CallRequest, is_picture: bool) -> CallResult {
    let (mut file, total_len) = match open_site_file(folder, request) {
        Ok(opened) => opened,
        Err(failure) => return failure,
    };
    if total_len > request.recv_len {
        return CallResult {
            body_len_hint: total_len,
            ..CallResult::fail(TRANSPORT_ERR_OVERSIZED)
        };
    }
    let Some(body) = read_bytes(&mut file, u64::from(total_len)) else {
        return CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED);
    };
    let sha256 = request.takes_digest.then(|| Sha256::digest(&body).into());
    if is_picture {
        return CallResult {
            outcome: CQE_OUTCOME_OK,
            content_type: CONTENT_BYTES,
            body_len_hint: total_len,
            body,
            sha256,
            ..CallResult::default()
        };
    }
    CallResult {
        sha256,
        ..build_answer(total_len, body, 0)
    }
}

/// The head of a stream of a static file with its first chunk, and the stream that goes on when the file holds more.
fn open_stream(folder: &Path, request: &CallRequest, ticket: u64) -> (CallResult, Option<FileStream>) {
    let (mut file, total_len) = match open_site_file(folder, request) {
        Ok(opened) => opened,
        Err(failure) => return (failure, None),
    };
    let demand = request.recv_len.min(MAX_STREAM_CHUNK_BYTES).min(total_len);
    let Some(chunk) = read_bytes(&mut file, u64::from(demand)) else {
        return (CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED), None);
    };
    let mut digest = request.takes_digest.then(Sha256::new);
    if let Some(digest) = &mut digest {
        digest.update(&chunk);
    }
    if demand == total_len {
        let sha256 = digest.map(|digest| digest.finalize().into());
        return (
            CallResult {
                sha256,
                ..build_answer(total_len, chunk, 0)
            },
            None,
        );
    }
    let stream = FileStream {
        ticket,
        instance: request.instance,
        file,
        remaining: u64::from(total_len - demand),
        total_len,
        digest,
    };
    (build_answer(total_len, chunk, CQE_MORE), Some(stream))
}

/// The next chunk of `stream` up to `max_len` bytes, and after the last chunk the end of the stream, as the network
/// thread hands them over.
fn read_next_chunk(stream: &mut FileStream, max_len: u32) -> Vec<CallResult> {
    let len = stream.remaining.min(u64::from(max_len));
    let Some(chunk) = read_bytes(&mut stream.file, len) else {
        return vec![CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED)];
    };
    stream.remaining -= len;
    if let Some(digest) = &mut stream.digest {
        digest.update(&chunk);
    }
    let chunk = build_answer(stream.total_len, chunk, CQE_MORE);
    if stream.remaining > 0 {
        return vec![chunk];
    }
    let sha256 = stream.digest.take().map(|digest| digest.finalize().into());
    vec![
        chunk,
        CallResult {
            sha256,
            ..build_answer(stream.total_len, Vec::new(), 0)
        },
    ]
}

/// The file the path of `request` names and its length, or the answer of `nakd` when it does not serve one.
fn open_site_file(folder: &Path, request: &CallRequest) -> Result<(File, u32), CallResult> {
    let not_found = || build_gateway_error(TRANSPORT_ERR_NOT_FOUND);
    let route = str::from_utf8(&request.path).map_err(|_| not_found())?;
    let raw_path = route.split_once('?').map_or(route, |(path, _)| path);
    let site_file = resolve_site_file(folder, &request.slug, raw_path).ok_or_else(not_found)?;
    let (file, metadata) = open_regular_file(&site_file.canon_file).map_err(|_| not_found())?;
    match u32::try_from(metadata.len()) {
        Ok(total_len) if total_len <= MAX_RESPONSE_BYTES => Ok((file, total_len)),
        _ => Err(build_gateway_error(TRANSPORT_ERR_OVERSIZED)),
    }
}

fn read_bytes(file: &mut File, len: u64) -> Option<Vec<u8>> {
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
