use std::time::{Duration, Instant};

pub const FALLBACK_DELAY: Duration = Duration::from_millis(300);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    Quic,
    Tcp,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RacerAction {
    StartTcp,
    AbortTcp,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ConnectRacer {
    QuicOnly { started_at: Instant },
    RacingBoth,
    WaitingOn(Transport),
    Won(Transport),
    Lost,
}

impl ConnectRacer {
    pub fn new(now: Instant) -> Self {
        Self::QuicOnly { started_at: now }
    }

    pub fn poll_timeout(&self) -> Option<Instant> {
        match *self {
            Self::QuicOnly { started_at } => Some(started_at + FALLBACK_DELAY),
            _ => None,
        }
    }

    pub fn handle_timeout(&mut self, now: Instant) -> Option<RacerAction> {
        match *self {
            Self::QuicOnly { started_at } if now >= started_at + FALLBACK_DELAY => {
                *self = Self::RacingBoth;
                Some(RacerAction::StartTcp)
            }
            _ => None,
        }
    }

    /// Records a terminal QUIC failure (such as ICMP port unreachable or a rejected handshake).
    pub fn on_quic_terminal_error(&mut self) -> Option<RacerAction> {
        match *self {
            Self::QuicOnly { .. } => {
                *self = Self::WaitingOn(Transport::Tcp);
                Some(RacerAction::StartTcp)
            }
            Self::RacingBoth => {
                *self = Self::WaitingOn(Transport::Tcp);
                None
            }
            Self::WaitingOn(Transport::Quic) => {
                *self = Self::Lost;
                None
            }
            Self::WaitingOn(Transport::Tcp) | Self::Won(_) | Self::Lost => None,
        }
    }

    pub fn on_tcp_terminal_error(&mut self) {
        *self = match *self {
            Self::RacingBoth => Self::WaitingOn(Transport::Quic),
            Self::WaitingOn(Transport::Tcp) => Self::Lost,
            state => state,
        };
    }

    pub fn on_quic_connected(&mut self) -> Option<RacerAction> {
        match *self {
            Self::QuicOnly { .. } | Self::WaitingOn(Transport::Quic) => {
                *self = Self::Won(Transport::Quic);
                None
            }
            Self::RacingBoth => {
                *self = Self::Won(Transport::Quic);
                Some(RacerAction::AbortTcp)
            }
            Self::WaitingOn(Transport::Tcp) | Self::Won(_) | Self::Lost => None,
        }
    }

    /// A TCP win leaves a QUIC attempt still in its handshake running, so the caller can move the origin onto QUIC
    /// once that handshake completes.
    pub fn on_tcp_connected(&mut self) -> Option<RacerAction> {
        match *self {
            Self::WaitingOn(Transport::Tcp) | Self::RacingBoth => {
                *self = Self::Won(Transport::Tcp);
                None
            }
            Self::QuicOnly { .. }
            | Self::WaitingOn(Transport::Quic)
            | Self::Won(_)
            | Self::Lost => None,
        }
    }
}

#[cfg(test)]
mod tests;
