use std::time::{Duration, Instant};

use crate::net::{AssetIndexFailure, CallResult, MAX_INDEX_ATTEMPTS};
use nak_abi::nak_file::AssetIndexRecord;
use nak_abi::queue::{CQE_MORE, CQE_OUTCOME_APP_ERROR, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR};
use nak_abi::route::split_route;
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_RATE_LIMITED,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
};
use nak_pack::asset_index::VerifiedAssetIndex;

pub(crate) const INDEX_TIMEOUT: Duration = Duration::from_secs(30);
/// The waits before each query of the index after the first, as long as `MAX_INDEX_ATTEMPTS` lets one more go out.
const RETRY_WAITS: [Duration; MAX_INDEX_ATTEMPTS - 1] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// The asset index that the image of a View signs, from the first `QUERY` of its route to its check.
pub(crate) enum AssetIndexState {
    /// The image does not sign an index, or the View does not have an origin to fetch it from.
    Absent,
    Pending(PendingIndex),
    Verified(Box<VerifiedAssetIndex>),
}

#[rustfmt::skip]
pub(crate) struct PendingIndex {
    pub(crate) record     : AssetIndexRecord,
    /// The ticket of the query on the network thread, 0 while a retry waits for `retry_at`.
    pub(crate) ticket     : u64,
    pub(crate) retry_at   : Option<Instant>,
    /// The DevTools row of the query out, or of the last one.
    pub(crate) request_id : u64,
    /// The `OK` results of the `Query` and `Stream` ops and of the route reply that arrived before the index, in their
    /// order.
    pub(crate) held       : Vec<HeldResult>,
    failures : usize,
}

impl PendingIndex {
    pub(crate) fn new(record: AssetIndexRecord) -> Self {
        Self {
            record,
            ticket: 0,
            retry_at: None,
            request_id: 0,
            held: Vec::new(),
            failures: 0,
        }
    }

    /// Checks the answer of the query of the index with the SHA-256 its reader took. A transient transport error sets the
    /// time of the next query and gives `Err(None)` until the fifth one in a row, and any other answer that is not the
    /// signed index gives the failure.
    pub(crate) fn judge(
        &mut self,
        result: CallResult,
        now: Instant,
    ) -> Result<VerifiedAssetIndex, Option<AssetIndexFailure>> {
        self.ticket = 0;
        match (result.outcome, result.code) {
            (CQE_OUTCOME_OK, _) => {
                let sha256 = result.sha256.unwrap_or_default();
                VerifiedAssetIndex::verify_hashed(&self.record, result.body, sha256)
                    .map_err(|error| Some(AssetIndexFailure::Index(error)))
            }
            (CQE_OUTCOME_APP_ERROR, code) => Err(Some(AssetIndexFailure::AppError(code))),
            (CQE_OUTCOME_TRANSPORT_ERROR, code) if is_transient(code) => {
                let Some(&wait) = RETRY_WAITS.get(self.failures) else {
                    return Err(Some(AssetIndexFailure::Unreachable));
                };
                self.failures += 1;
                self.retry_at = Some(now + wait);
                Err(None)
            }
            (_, code) => Err(Some(AssetIndexFailure::Transport(code))),
        }
    }
}

/// A result of the network thread that waits for the index, with the ticket it came for.
pub(crate) struct HeldResult {
    pub(crate) ticket: u64,
    pub(crate) result: CallResult,
}

/// What the answer of the query of the index does to its View.
pub(crate) enum IndexArrival {
    Verified,
    Retry,
    Failed(AssetIndexFailure),
}

/// The length and the SHA-256 that the signed asset index lists for the path of a file, and the size of its picture.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssetCheck {
    pub(crate) len: u64,
    pub(crate) sha256: [u8; 32],
    /// The width and the height of the picture after its EXIF orientation, 0 by 0 where the index does not size it.
    pub(crate) size: [u16; 2],
}

impl AssetCheck {
    /// The check of the request path `path`, whose `?query` and `#fragment` the lookup cuts.
    pub(crate) fn find(index: &VerifiedAssetIndex, path: &str) -> Option<Self> {
        let entry = index.index().find(split_route(path).path)?;
        Some(Self {
            len: entry.len,
            sha256: entry.sha256,
            size: entry.size,
        })
    }

    /// The result of a `Query` of the file, which ends with `TRANSPORT_ERR_INTEGRITY` when its length or the SHA-256 its
    /// reader took differs from the entry.
    pub(crate) fn check_answer(&self, result: CallResult) -> CallResult {
        let is_intact = result.body.len() as u64 == self.len && result.sha256 == Some(self.sha256);
        match result.outcome == CQE_OUTCOME_OK && !is_intact {
            true => build_integrity_failure(&result),
            false => result,
        }
    }
}

/// The count of the bytes of a stream of an indexed file, whose reader hashes them as they arrive, so the file is not held
/// whole.
pub(crate) struct StreamCheck {
    check: AssetCheck,
    len: u64,
}

impl StreamCheck {
    pub(crate) fn new(check: AssetCheck) -> Self {
        Self { check, len: 0 }
    }

    /// Counts the bytes of a result of the stream. A result that carries a byte past the length of the entry or a length
    /// of the file other than it, or a last result whose SHA-256 differs, ends the stream with `TRANSPORT_ERR_INTEGRITY`
    /// and without `CQE_MORE`.
    pub(crate) fn take(&mut self, result: CallResult) -> CallResult {
        if result.outcome != CQE_OUTCOME_OK {
            return result;
        }
        self.len += result.body.len() as u64;
        let hint = u64::from(result.body_len_hint);
        let is_hint_wrong = result.body_len_hint != u32::MAX && hint != self.check.len;
        let is_last = result.flags & CQE_MORE == 0;
        let is_digest_wrong = is_last && (self.len != self.check.len || result.sha256 != Some(self.check.sha256));
        match self.len > self.check.len || is_hint_wrong || is_digest_wrong {
            true => build_integrity_failure(&result),
            false => result,
        }
    }
}

// A failure keeps the round trip of the answer it replaces, without its bytes
fn build_integrity_failure(result: &CallResult) -> CallResult {
    CallResult {
        rtt_us: result.rtt_us,
        ..CallResult::fail(TRANSPORT_ERR_INTEGRITY)
    }
}

// The codes that a server or a network ends by itself, those `PathImages::finish` retries and `RATE_LIMITED`
fn is_transient(code: u32) -> bool {
    matches!(
        code,
        TRANSPORT_ERR_BUSY
            | TRANSPORT_ERR_RATE_LIMITED
            | TRANSPORT_ERR_TIMEOUT
            | TRANSPORT_ERR_RESET_OR_TRUNCATED
            | TRANSPORT_ERR_CONNECT_FAILED
    )
}
