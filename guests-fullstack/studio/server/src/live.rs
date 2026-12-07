use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nakd::{AppError, Bytes, CONTENT_UTF8, SendError, StreamWriter};

use crate::filter::Filter;
use crate::limits::WriteBuckets;
use crate::proto::{
    CODE_BAD_REQUEST, CODE_RATE_LIMITED, CODE_REFUSED, MESSAGE_BOT_REFUSED, MESSAGE_COMPUTED, MESSAGE_PHASE,
    MESSAGE_SNAPSHOT, MESSAGE_VALUE, MESSAGE_VISITORS, PHASE_CALM, Reader,
};
use crate::studio::Studio;

const STATE_FILE: &str = "studio.bin";
const STATE_TEMP_FILE: &str = "studio.bin.tmp";
const RESET_FILE: &str = "reset.request";
const STATE_MAGIC: &[u8] = b"NAKS3\0";

pub(crate) struct Live {
    inner: Mutex<Inner>,
    filter: Filter,
    data_dir: PathBuf,
    studios_per_ip: usize,
}

impl Live {
    pub(crate) fn open(data_dir: PathBuf, filter: Filter, limits: Limits) -> io::Result<Live> {
        fs::create_dir_all(&data_dir)?;
        let _ = fs::remove_file(data_dir.join(RESET_FILE));
        let studio = read_state(&data_dir.join(STATE_FILE), &filter).unwrap_or_else(Studio::new);
        let inner = Inner {
            studio,
            visitors: Vec::new(),
            writes: WriteBuckets::new(limits.writes_per_second),
            phase: PHASE_CALM,
            phase_ends: None,
            is_dirty: false,
        };
        Ok(Live {
            inner: Mutex::new(inner),
            filter,
            data_dir,
            studios_per_ip: limits.studios_per_ip,
        })
    }

    pub(crate) fn create_snapshot(&self) -> Bytes {
        let inner = self.inner.lock().unwrap();
        Bytes::from(inner.create_snapshot())
    }

    pub(crate) fn subscribe(&self, ip: IpAddr, writer: StreamWriter) -> Result<(), AppError> {
        let mut inner = self.inner.lock().unwrap();
        inner.drop_closed_visitors();
        let from_ip = inner.visitors.iter().filter(|v| v.ip == ip).count();
        if from_ip >= self.studios_per_ip {
            return Err(refusal(CODE_RATE_LIMITED, "Too many open studios from this address"));
        }
        let snapshot = inner.create_snapshot();
        writer
            .try_send_message(snapshot)
            .map_err(|_| refusal(CODE_RATE_LIMITED, "The server is busy, try again"))?;
        inner.visitors.push(Visitor { writer, ip });
        inner.broadcast_visitors();
        Ok(())
    }

    pub(crate) fn write_from_visitor(&self, ip: IpAddr, body: &[u8]) -> Result<(), AppError> {
        let mut inner = self.inner.lock().unwrap();
        if !inner.writes.take(ip, Instant::now()) {
            return Err(refusal(CODE_RATE_LIMITED, "Too many writes, slow down"));
        }
        let Some((&slot, payload)) = body.split_first() else {
            return Err(refusal(CODE_BAD_REQUEST, "Empty write"));
        };
        inner
            .apply(slot, payload, &self.filter)
            .map_err(|reason| refusal(CODE_REFUSED, &reason))
    }

    pub(crate) fn write_from_bot(&self, slot: u8, payload: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        if let Err(reason) = inner.apply(slot, payload, &self.filter) {
            let mut message = vec![MESSAGE_BOT_REFUSED, slot];
            message.extend_from_slice(reason.as_bytes());
            inner.broadcast(message);
        }
    }

    pub(crate) fn read_slider(&self, index: usize) -> u16 {
        self.inner.lock().unwrap().studio.read_slider(index)
    }

    pub(crate) fn set_phase(&self, phase: u8, ends: Option<Instant>) {
        let mut inner = self.inner.lock().unwrap();
        inner.phase = phase;
        inner.phase_ends = ends;
        let message = inner.create_phase_message();
        inner.broadcast(message);
    }

    pub(crate) fn sweep(&self) {
        let mut inner = self.inner.lock().unwrap();
        let before = inner.visitors.len();
        inner.drop_closed_visitors();
        if inner.visitors.len() != before {
            inner.broadcast_visitors();
        }
        inner.writes.remove_idle(Instant::now());
    }

    pub(crate) fn save_if_dirty(&self) -> io::Result<()> {
        let bytes = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.is_dirty || self.data_dir.join(RESET_FILE).exists() {
                return Ok(());
            }
            inner.is_dirty = false;
            let mut bytes = STATE_MAGIC.to_vec();
            inner.studio.encode_slots(&mut bytes);
            bytes
        };
        let temp = self.data_dir.join(STATE_TEMP_FILE);
        fs::write(&temp, bytes)?;
        fs::rename(temp, self.data_dir.join(STATE_FILE))
    }

    pub(crate) fn apply_reset_request(&self) -> bool {
        let request = self.data_dir.join(RESET_FILE);
        if !request.exists() {
            return false;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.studio = Studio::new();
        inner.is_dirty = false;
        let _ = fs::remove_file(self.data_dir.join(STATE_FILE));
        let _ = fs::remove_file(&request);
        let snapshot = inner.create_snapshot();
        inner.broadcast(snapshot);
        true
    }
}

pub(crate) struct Limits {
    pub(crate) studios_per_ip: usize,
    pub(crate) writes_per_second: u32,
}

pub(crate) fn request_reset(data_dir: &Path) -> io::Result<bool> {
    fs::create_dir_all(data_dir)?;
    let request = data_dir.join(RESET_FILE);
    fs::write(&request, b"reset")?;
    let _ = fs::remove_file(data_dir.join(STATE_FILE));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !request.exists() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = fs::remove_file(&request);
    Ok(false)
}

#[rustfmt::skip]
struct Inner {
    studio     : Studio,
    visitors   : Vec<Visitor>,
    writes     : WriteBuckets,
    phase      : u8,
    phase_ends : Option<Instant>,
    is_dirty   : bool,
}

impl Inner {
    fn apply(&mut self, slot: u8, payload: &[u8], filter: &Filter) -> Result<(), String> {
        let change = self.studio.apply(slot, payload, filter)?;
        self.is_dirty = true;
        let mut message = vec![MESSAGE_VALUE];
        message.extend_from_slice(&change.value);
        self.broadcast(message);
        if change.changes_computed {
            let mut message = vec![MESSAGE_COMPUTED];
            self.studio.encode_computed(&mut message);
            self.broadcast(message);
        }
        Ok(())
    }

    fn create_snapshot(&self) -> Vec<u8> {
        let mut out = vec![MESSAGE_SNAPSHOT];
        out.extend_from_slice(&(self.visitors.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.create_phase_message()[1..]);
        self.studio.encode_slots(&mut out);
        self.studio.encode_computed(&mut out);
        out
    }

    fn create_phase_message(&self) -> Vec<u8> {
        let left = self.phase_ends.map_or(0, |ends| {
            ends.saturating_duration_since(Instant::now()).as_millis() as u32
        });
        let mut message = vec![MESSAGE_PHASE, self.phase];
        message.extend_from_slice(&left.to_le_bytes());
        message
    }

    fn broadcast_visitors(&mut self) {
        let mut message = vec![MESSAGE_VISITORS];
        message.extend_from_slice(&(self.visitors.len() as u16).to_le_bytes());
        self.broadcast(message);
    }

    fn broadcast(&mut self, message: Vec<u8>) {
        let message = Bytes::from(message);
        let before = self.visitors.len();
        self.visitors
            .retain(|visitor| !matches!(visitor.writer.try_send_message(message.clone()), Err(SendError::Closed)));
        if self.visitors.len() != before {
            self.broadcast_visitors();
        }
    }

    fn drop_closed_visitors(&mut self) {
        self.visitors.retain(|visitor| !visitor.writer.is_closed());
    }
}

struct Visitor {
    writer: StreamWriter,
    ip: IpAddr,
}

fn read_state(path: &Path, filter: &Filter) -> Option<Studio> {
    let bytes = fs::read(path).ok()?;
    let body = bytes.strip_prefix(STATE_MAGIC)?;
    let mut reader = Reader::new(body);
    let studio = Studio::decode_slots(&mut reader, filter)?;
    reader.is_done().then_some(studio)
}

fn refusal(code: u32, reason: &str) -> AppError {
    AppError::new(code).with_body(CONTENT_UTF8, reason.to_string())
}
