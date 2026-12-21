//! Per-request access log formatting (`--log-requests`) and per-second rate limiting.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use quinn_proto::VarInt;

use nak_abi::wire::{
    ERR_PREFETCH_UNUSED, FLIGHT1_NOT_FOUND, Flight1ResponseHeader, OUTCOME_APP_ERROR, OUTCOME_OK, OUTCOME_RETRY_1RTT,
    ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_RATE_LIMITED,
    TRANSPORT_ERR_REQUEST_TOO_LARGE, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
    TRANSPORT_ERR_TOO_MANY_OPS, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
};

use crate::limits::SharedLimits;
use crate::log::Log;

const MAX_LINES_PER_SECOND: u32 = 200;
/// Reserves the remaining per-second budget for non-`ok` outcomes.
const MAX_OK_LINES_PER_SECOND: u32 = 150;
const MAX_PATH_BYTES: usize = 256;
const RESULT_OK: &str = "ok";
const RESULT_NOT_FOUND: &str = "not_found";

pub(crate) struct RequestLog {
    log: Arc<Log>,
    shared: Arc<SharedLimits>,
    /// Elapsed seconds since server startup in the upper 32 bits and emitted lines in the lower 32 bits.
    rate_window: AtomicU64,
}

impl RequestLog {
    pub(crate) fn new(log: Arc<Log>, shared: Arc<SharedLimits>) -> Self {
        Self {
            log,
            shared,
            rate_window: AtomicU64::new(0),
        }
    }

    fn try_admit(&self, is_ok: bool, now: Instant) -> bool {
        let limit = if is_ok {
            MAX_OK_LINES_PER_SECOND
        } else {
            MAX_LINES_PER_SECOND
        };
        let second = now.saturating_duration_since(self.shared.started()).as_secs() << 32;
        let taken = self
            .rate_window
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |window| {
                let window = window.max(second);
                ((window as u32) < limit).then_some(window + 1)
            });
        if taken.is_err() {
            self.shared.record_skipped_request_line(now);
        }
        taken.is_ok()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SendEnd {
    Finished,
    Cancelled(VarInt),
    TooSlow,
    FileError,
    UpstreamLost,
    Lost,
}

/// Active request log state that emits one formatted line on drop.
#[rustfmt::skip]
pub(crate) struct RequestRecord {
    log              : Arc<RequestLog>,
    prefix           : String,
    path             : String,
    is_open_app      : bool,
    started_at       : Instant,
    body_received_at : Option<Instant>,
    first_byte_at    : Option<Instant>,
    sent_bytes       : usize,
    head_result      : Cow<'static, str>,
    end              : SendEnd,
}

impl RequestRecord {
    pub(crate) fn new(
        log: Arc<RequestLog>,
        prefix: String,
        path: &str,
        is_open_app: bool,
        now: Instant,
        body_received_at: Option<Instant>,
    ) -> Self {
        Self {
            log,
            prefix,
            path: cut_path(path),
            is_open_app,
            started_at: now,
            body_received_at,
            first_byte_at: None,
            sent_bytes: 0,
            head_result: RESULT_OK.into(),
            end: SendEnd::Lost,
        }
    }

    pub(crate) fn record_body(&mut self, now: Instant) {
        self.body_received_at = Some(now);
    }

    /// Decodes the outgoing response header, treating the initial header of `OPEN_APP` as `Flight1ResponseHeader`.
    pub(crate) fn record_head(&mut self, head: &[u8], now: Instant) {
        if self.is_open_app && self.first_byte_at.is_none() {
            if let Some(head) = head.first_chunk()
                && Flight1ResponseHeader::from_le_bytes(head).status == FLIGHT1_NOT_FOUND
            {
                self.head_result = RESULT_NOT_FOUND.into();
            }
        } else if let Some(head) = head.first_chunk() {
            self.head_result = format_header_result(&ResponseHeader::from_le_bytes(head));
        }
        self.first_byte_at.get_or_insert(now);
    }

    pub(crate) fn record_sent_bytes(&mut self, len: usize) {
        self.sent_bytes += len;
    }

    pub(crate) fn record_end(&mut self, end: SendEnd) {
        self.end = end;
    }

    fn result_label(&self) -> &str {
        match self.end {
            SendEnd::Finished => &self.head_result,
            // The client received the app image and discarded the prefetched route reply
            SendEnd::Cancelled(code)
                if self.is_open_app
                    && self.first_byte_at.is_some()
                    && code == VarInt::from_u32(ERR_PREFETCH_UNUSED) =>
            {
                &self.head_result
            }
            SendEnd::Cancelled(_) => "cancelled",
            SendEnd::TooSlow => "too_slow",
            SendEnd::FileError => "file_error",
            SendEnd::UpstreamLost => "upstream_lost",
            SendEnd::Lost => "lost",
        }
    }
}

impl Drop for RequestRecord {
    fn drop(&mut self) {
        let now = Instant::now();
        let result = self.result_label();
        if !self.log.try_admit(result == RESULT_OK, now) {
            return;
        }
        let recv = self
            .body_received_at
            .map(|at| at.saturating_duration_since(self.started_at));
        let first =
            (self.first_byte_at.zip(self.body_received_at)).map(|(first, body)| first.saturating_duration_since(body));
        let line = format!(
            "{} result={result} bytes={} recv_ms={} first_ms={} total_ms={} path={}",
            self.prefix,
            self.sent_bytes,
            format_millis(recv),
            format_millis(first),
            now.saturating_duration_since(self.started_at).as_millis(),
            self.path
        );
        self.log.log.push_request(line);
    }
}

// @SECURITY A client picks a path of up to 4 KiB for each open request, and `--max-memory` does not count this copy
fn cut_path(path: &str) -> String {
    if path.len() <= MAX_PATH_BYTES {
        return path.to_owned();
    }
    let (kept, _) = path.split_at(path.floor_char_boundary(MAX_PATH_BYTES));
    format!("{kept}...")
}

fn format_header_result(header: &ResponseHeader) -> Cow<'static, str> {
    let code = header.code;
    let name = match (header.outcome, code) {
        (OUTCOME_OK, _) => RESULT_OK,
        (OUTCOME_APP_ERROR, _) => return format!("app_error:{code}").into(),
        (OUTCOME_RETRY_1RTT, _) => "retry_1rtt",
        (_, TRANSPORT_ERR_INVALID_ARG) => "invalid_arg",
        (_, TRANSPORT_ERR_TOO_MANY_OPS) => "too_many_ops",
        (_, TRANSPORT_ERR_BUSY) => "busy",
        (_, TRANSPORT_ERR_CONNECT_FAILED) => "connect_failed",
        (_, TRANSPORT_ERR_TIMEOUT) => "timeout",
        (_, TRANSPORT_ERR_OVERSIZED) => "oversized",
        (_, TRANSPORT_ERR_RESET_OR_TRUNCATED) => "reset_or_truncated",
        (_, TRANSPORT_ERR_NOT_FOUND) => RESULT_NOT_FOUND,
        (_, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE) => "upstream_unavailable",
        (_, TRANSPORT_ERR_RATE_LIMITED) => "rate_limited",
        (_, TRANSPORT_ERR_PROTOCOL_ERROR) => "protocol_error",
        (_, TRANSPORT_ERR_REQUEST_TOO_LARGE) => "request_too_large",
        _ => return format!("error:{code}").into(),
    };
    name.into()
}

fn format_millis(time: Option<Duration>) -> String {
    time.map_or_else(|| "-".to_owned(), |time| time.as_millis().to_string())
}

#[cfg(test)]
#[cfg(not(loom))]
mod tests;
