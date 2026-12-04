use std::collections::VecDeque;
use std::fmt;

use nak_abi::queue::{
    CQE_OUTCOME_CANCELLED, CQE_OUTCOME_TRANSPORT_ERROR, Cqe, MAX_WAITING_CQES, OP_CANCEL,
    OP_STREAM_READ, Sqe,
};
use nak_abi::wire::{TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN};

/// Per-instance network request state and FIFO queue of unread `Cqe` completions for a `Guest`. Created lazily on the
/// instance's first network submission and dropped with the instance on reload, cross-app navigation, failure, or close.
#[derive(Debug, Default)]
pub struct GuestNet {
    completions: VecDeque<Cqe>,
}

impl GuestNet {
    pub fn completions_mut(&mut self) -> &mut VecDeque<Cqe> {
        &mut self.completions
    }

    pub fn has_completions(&self) -> bool {
        !self.completions.is_empty()
    }

    /// Submits a network request or an `OP_CANCEL` for this guest instance. Without an attached network transport,
    /// `OP_QUERY`, `OP_ACTION`, and `OP_STREAM_OPEN` complete immediately with `TRANSPORT_ERR_NO_NETWORK_ORIGIN`, while
    /// `OP_STREAM_READ` completes with `TRANSPORT_ERR_INVALID_ARG` because the instance holds zero open streams.
    // @INVARIANT Reject duplicate open `user_data` tokens before checking `MAX_WAITING_CQES` so every accepted request maps
    // to a unique completion and a guest that stops draining completions cannot grow Host memory past `MAX_WAITING_CQES`
    pub fn submit(&mut self, sqe: &Sqe) -> Result<(), RequestError> {
        if sqe.op == OP_CANCEL {
            if sqe.user_data != 0 {
                self.cancel(sqe.user_data);
            }
            return Ok(());
        }
        if self.find_open(sqe.user_data).is_some() {
            return Err(RequestError::DuplicateUserData(sqe.user_data));
        }
        if self.completions.len() == MAX_WAITING_CQES {
            return Err(RequestError::TooManyCompletions);
        }
        let code = if sqe.op == OP_STREAM_READ {
            TRANSPORT_ERR_INVALID_ARG
        } else {
            TRANSPORT_ERR_NO_NETWORK_ORIGIN
        };
        self.completions.push_back(Cqe {
            user_data: sqe.user_data,
            op: sqe.op,
            outcome: CQE_OUTCOME_TRANSPORT_ERROR,
            code,
            body_len_hint: u32::MAX,
            ..Cqe::default()
        });
        Ok(())
    }

    // Overwrite an undelivered completion in place with `CQE_OUTCOME_CANCELLED` so cancelling an already-completed request
    // still produces a single `Cancelled` completion without duplicating `Cqe` entries
    fn cancel(&mut self, user_data: u64) {
        if let Some(at) = self.find_open(user_data) {
            let completion = &mut self.completions[at];
            *completion = Cqe {
                user_data,
                op: completion.op,
                outcome: CQE_OUTCOME_CANCELLED,
                body_len_hint: u32::MAX,
                ..Cqe::default()
            };
        }
    }

    fn find_open(&self, user_data: u64) -> Option<usize> {
        (self.completions.iter()).position(|completion| {
            completion.user_data == user_data && completion.outcome != CQE_OUTCOME_CANCELLED
        })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    DuplicateUserData(u64),
    TooManyCompletions,
}

impl fmt::Display for RequestError {
    #[cold]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::DuplicateUserData(user_data) => write!(
                f,
                "the guest submitted user_data {user_data:#x} while a request with that user_data is still open"
            ),
            Self::TooManyCompletions => write!(
                f,
                "the guest submitted a request with {MAX_WAITING_CQES} unread completions already queued"
            ),
        }
    }
}

#[cfg(test)]
impl GuestNet {
    pub fn completions(&self) -> &VecDeque<Cqe> {
        &self.completions
    }
}
