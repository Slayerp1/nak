//! The answer a handle slot holds in its receive block, which changes only through the methods of [`PayloadState`].

use nak_abi::queue::{CQE_DEGRADED, CQE_OUTCOME_APP_ERROR, CQE_UTF8, Cqe};

use super::payload::Payload;
use crate::locate;

pub(super) const HOLDS_EMPTY: u8 = 0;
pub(super) const HOLDS_DATA: u8 = 1;
pub(super) const HOLDS_ERROR_BODY: u8 = 2;
const PAYLOAD_UTF8: u8 = 1 << 0;
const PAYLOAD_DEGRADED: u8 = 1 << 1;
/// Held data arrived or was cleared since the last `take_changed`.
const PAYLOAD_CHANGED: u8 = 1 << 2;

/// Length, code, content type and marks of the answer in the receive block of a slot.
#[rustfmt::skip]
#[derive(Clone, Copy)]
pub(super) struct PayloadState {
    len          : u32,
    code         : u32,
    content_type : u16,
    holds        : u8,
    flags        : u8,
}

impl PayloadState {
    pub(super) const EMPTY: Self = Self {
        len: 0,
        code: 0,
        content_type: 0,
        holds: HOLDS_EMPTY,
        flags: 0,
    };

    pub(super) fn holds(&self) -> u8 {
        self.holds
    }

    pub(super) fn len(&self) -> u32 {
        self.len
    }

    pub(super) fn is_utf8(&self) -> bool {
        self.flags & PAYLOAD_UTF8 != 0
    }

    pub(super) fn is_degraded(&self) -> bool {
        self.flags & PAYLOAD_DEGRADED != 0
    }

    pub(super) fn read_bytes<'a>(&self, block: u32, at: u32, len: u32, is_utf8: bool) -> Payload<'a> {
        let bytes = if len == 0 {
            &[]
        } else {
            // @SAFETY the Host wrote the bytes `at..at + len` of `block`, which stay in place through the end of the frame
            unsafe { core::slice::from_raw_parts(locate(block + at), len as usize) }
        };
        Payload {
            bytes,
            content_type: self.content_type,
            code: self.code,
            is_utf8,
        }
    }

    /// Replaces the held answer with the answer of `cqe`, which `holds` names.
    pub(super) fn set_payload(&mut self, holds: u8, cqe: &Cqe) {
        let changed = if holds == HOLDS_DATA || self.holds == HOLDS_DATA {
            PAYLOAD_CHANGED
        } else {
            self.flags & PAYLOAD_CHANGED
        };
        *self = Self {
            len: cqe.bytes_written,
            code: cqe.code,
            content_type: cqe.content_type,
            holds,
            flags: to_payload_flags(cqe, CQE_UTF8 | CQE_DEGRADED) | changed,
        };
    }

    pub(super) fn clear_payload(&mut self) {
        let changed = if self.holds == HOLDS_DATA {
            PAYLOAD_CHANGED
        } else {
            self.flags & PAYLOAD_CHANGED
        };
        *self = Self {
            flags: changed,
            ..Self::EMPTY
        };
    }

    pub(super) fn take_changed(&mut self) -> bool {
        let is_changed = self.flags & PAYLOAD_CHANGED != 0;
        self.flags &= !PAYLOAD_CHANGED;
        is_changed
    }

    /// Takes the code, content type and transport of the head of a stream, whose bytes are its error body after an app
    /// error.
    pub(super) fn set_stream_head(&mut self, cqe: &Cqe) {
        self.code = cqe.code;
        self.content_type = cqe.content_type;
        self.flags = (self.flags & PAYLOAD_UTF8) | to_payload_flags(cqe, CQE_DEGRADED);
        if cqe.outcome == CQE_OUTCOME_APP_ERROR {
            self.holds = HOLDS_ERROR_BODY;
        }
    }

    /// Counts the `written` bytes the Host put after the held ones and moves every byte past `read_pos` to the start of
    /// `block`. The bytes read as text when every held byte was read before they came.
    pub(super) fn append_stream_bytes(&mut self, block: u32, read_pos: u32, written: u32, is_utf8: bool) {
        let is_text = is_utf8 && self.len == read_pos;
        self.len += written;
        self.shift_stream_bytes(block, read_pos);
        if is_text {
            self.flags |= PAYLOAD_UTF8;
        }
    }

    /// Moves the bytes past `at` to the start of `block`. A message can end inside a code point, so the bytes left stop
    /// reading as text.
    pub(super) fn shift_stream_bytes(&mut self, block: u32, at: u32) {
        if at != 0 {
            // @SAFETY both ranges lie inside `block`, whose `len` bytes the Host wrote, and `copy` allows the overlap
            unsafe { core::ptr::copy(locate(block + at), locate(block), (self.len - at) as usize) };
            self.len -= at;
        }
        self.flags &= !PAYLOAD_UTF8;
    }

    pub(super) fn clear_stream_bytes(&mut self) {
        self.len = 0;
        self.flags &= !PAYLOAD_UTF8;
    }
}

fn to_payload_flags(cqe: &Cqe, mask: u16) -> u8 {
    let flags = cqe.flags & mask;
    let mut payload_flags = 0;
    if flags & CQE_UTF8 != 0 {
        payload_flags |= PAYLOAD_UTF8;
    }
    if flags & CQE_DEGRADED != 0 {
        payload_flags |= PAYLOAD_DEGRADED;
    }
    payload_flags
}
