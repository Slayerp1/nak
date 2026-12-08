//! The `StreamWriter` of a `.stream` route, which an app pushes into from any thread, and the queue that the I/O thread
//! of its stream drains. A push that finds the queue drained sends one `StreamReady`, so a burst of pushes costs one.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;

use nak_abi::wire::MAX_STREAM_CHUNK_BYTES;

use crate::core::{Completion, CompletionSender, ExchangeId, RESPONSE_CHUNK_BYTES};
use crate::limits::MemoryGuard;

const MAX_QUEUE_BYTES: usize = MAX_STREAM_CHUNK_BYTES as usize;
const MESSAGE_PREFIX_BYTES: usize = size_of::<u32>();
const COPY_LIMIT: usize = 4 * 1024;
const MAX_TAIL_BYTES: usize = RESPONSE_CHUNK_BYTES;

/// The sending end of a stream, owned by the app and both `Send` and `Sync` so a shared hub can store and write to it
/// through `&self` from any thread. Every send returns at once, and dropping the writer finishes the stream with a
/// `FIN` after its queued chunks drain.
pub struct StreamWriter(Arc<StreamQueue>);

impl StreamWriter {
    /// Queues `chunk` as raw bytes of the stream. A chunk of `0 B` returns `Ok` and does not wake the I/O thread.
    pub fn try_send_chunk(&self, chunk: impl Into<Bytes>) -> Result<(), SendError> {
        self.0.push(chunk.into(), false)
    }

    /// Queues `message` behind its length as 4 bytes in little endian, so the client reads it back as one message.
    pub fn try_send_message(&self, message: impl Into<Bytes>) -> Result<(), SendError> {
        self.0.push(message.into(), true)
    }

    /// Reads `true` once the client stopped the stream or left, or the handler failed, so a hub learns of a closed
    /// stream without a push and drops such a writer.
    pub fn is_closed(&self) -> bool {
        self.0.lock().is_cancelled
    }
}

impl Drop for StreamWriter {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.is_writer_gone = true;
        let should_notify = !state.is_cancelled && !mem::replace(&mut state.is_notified, true);
        drop(state);
        if should_notify {
            self.0.notify();
        }
    }
}

/// The reason a send did not queue its bytes, with the bytes given back.
#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// The queue of the stream holds `512 KiB` until its client reads.
    Full(Bytes),
    /// The memory of the server past its gates sits at its cap, on the whole server or on the share of the client IP.
    Busy(Bytes),
    /// A chunk past `512 KiB`, or a message past `512 KiB` with its prefix, which does not fit any queue.
    Oversized(Bytes),
    /// The client stopped the stream or left, or the handler returned an error.
    Closed,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full(_) => "the stream queue is full",
            Self::Busy(_) => "the server memory is at its cap",
            Self::Oversized(_) => "the chunk does not fit a stream queue",
            Self::Closed => "the stream is closed",
        })
    }
}

impl Error for SendError {}

/// The hold of the I/O thread on the queue of its stream. Dropping it cancels the stream, frees the queued chunks with
/// their memory, and turns every later send into `Closed`.
pub(crate) struct StreamFeed(Arc<StreamQueue>);

impl StreamFeed {
    /// Takes the oldest queued chunk, the tail once the chunks before it left. A drained queue of a live writer returns
    /// `None` and clears the flag under the lock, so the next push sends a `StreamReady`.
    pub(crate) fn take_chunk(&self) -> Option<DrainedChunk> {
        let mut state = self.0.lock();
        let bytes = match state.chunks.pop_front() {
            Some(chunk) => chunk,
            None if !state.tail.is_empty() => Bytes::from(mem::take(&mut state.tail)),
            None if state.is_writer_gone => Bytes::new(),
            None => {
                state.is_notified = false;
                return None;
            }
        };
        let memory = state.memory.split_off(bytes.len());
        let is_last = state.chunks.is_empty() && state.tail.is_empty() && state.is_writer_gone;
        Some(DrainedChunk { bytes, memory, is_last })
    }

    pub(crate) fn queued_len(&self) -> usize {
        self.0.lock().memory.len()
    }
}

impl Drop for StreamFeed {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.is_cancelled = true;
        state.chunks = VecDeque::new();
        state.tail = Vec::new();
        let queued = state.memory.len();
        let released = state.memory.split_off(queued);
        drop(state);
        drop(released);
    }
}

pub(crate) struct DrainedChunk {
    pub(crate) bytes: Bytes,
    pub(crate) memory: MemoryGuard,
    pub(crate) is_last: bool,
}

/// Opens the queue of a stream on the scopes of `memory`. Its flag starts set, so the pushes of the handler and of a
/// hub before the handler returns send their `StreamReady` only after the I/O thread drains the queue once.
pub(crate) fn open_stream(
    memory: MemoryGuard,
    exchange_id: ExchangeId,
    ready: CompletionSender,
) -> (StreamWriter, StreamFeed) {
    let queue = Arc::new(StreamQueue {
        state: Mutex::new(QueueState {
            chunks: VecDeque::new(),
            tail: Vec::new(),
            memory,
            is_notified: true,
            is_writer_gone: false,
            is_cancelled: false,
        }),
        exchange_id,
        ready,
    });
    (StreamWriter(queue.clone()), StreamFeed(queue))
}

struct StreamQueue {
    state: Mutex<QueueState>,
    exchange_id: ExchangeId,
    ready: CompletionSender,
}

impl StreamQueue {
    #[expect(
        clippy::expect_used,
        reason = "a holder that panicked between its writes leaves the queued memory off the queued chunks"
    )]
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().expect("stream queue poisoned")
    }

    fn notify(&self) {
        self.ready.send(Completion::StreamReady(self.exchange_id));
    }

    fn push(&self, payload: Bytes, is_message: bool) -> Result<(), SendError> {
        let len = payload.len() + if is_message { MESSAGE_PREFIX_BYTES } else { 0 };
        let mut state = self.lock();
        if state.is_cancelled {
            return Err(SendError::Closed);
        }
        if len > MAX_QUEUE_BYTES {
            return Err(SendError::Oversized(payload));
        }
        if len == 0 {
            return Ok(());
        }
        if state.memory.len() + len > MAX_QUEUE_BYTES {
            return Err(SendError::Full(payload));
        }
        if !state.memory.passes_gates() {
            return Err(SendError::Busy(payload));
        }
        state.memory.grow(len);
        if is_message {
            state.append_tail(&(payload.len() as u32).to_le_bytes());
        }
        if payload.len() < COPY_LIMIT {
            state.append_tail(&payload);
        } else {
            state.roll_tail();
            state.chunks.push_back(payload);
        }
        // @INVARIANT The flag turns under the lock that the drain clears it under, so a push after a drain to empty
        // sends a `StreamReady` and a push into a queue that the I/O thread still drains does not
        let should_notify = !mem::replace(&mut state.is_notified, true);
        drop(state);
        if should_notify {
            self.notify();
        }
        Ok(())
    }
}

/// The bytes of a stream in order, `chunks` then `tail`. Small pushes share the tail, so an item does not cost a slot
/// of the deque for each byte.
#[rustfmt::skip]
struct QueueState {
    chunks         : VecDeque<Bytes>,
    tail           : Vec<u8>,
    memory         : MemoryGuard,
    is_notified    : bool,
    is_writer_gone : bool,
    is_cancelled   : bool,
}

impl QueueState {
    // The tail grows by exact steps up to `MAX_TAIL_BYTES` and moves into `chunks` before it would pass it, so a rolled
    // part fits one response chunk and its allocation stays within `MAX_TAIL_BYTES`
    fn append_tail(&mut self, bytes: &[u8]) {
        if self.tail.len() + bytes.len() > MAX_TAIL_BYTES {
            self.roll_tail();
        }
        let needed = self.tail.len() + bytes.len();
        if needed > self.tail.capacity() {
            let target = needed.max(self.tail.capacity() * 2).min(MAX_TAIL_BYTES);
            self.tail.reserve_exact(target - self.tail.len());
        }
        self.tail.extend_from_slice(bytes);
    }

    fn roll_tail(&mut self) {
        if !self.tail.is_empty() {
            let tail = Bytes::from(mem::take(&mut self.tail));
            self.chunks.push_back(tail);
        }
    }
}

#[cfg(test)]
#[cfg(not(loom))]
mod tests;
