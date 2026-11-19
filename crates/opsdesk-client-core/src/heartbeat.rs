//! R3 application-level heartbeat.
//!
//! The transport may keep a QUIC connection alive (or silently black-hole it)
//! without telling the session layer. This monitor sends a control-plane
//! `Ping` every interval and declares the peer dead after `max_misses`
//! consecutive missing `Pong`s. The default 5 s / 3 misses yields a 15 s
//! detection bound, independent of QUIC idle handling.

use aerlyn_wire::{ControlMessage, Ping};

/// Default heartbeat interval.
pub const DEFAULT_INTERVAL_MS: u64 = 5_000;
/// Default number of consecutive missed pongs before declaring death.
pub const DEFAULT_MAX_MISSES: u32 = 3;

/// What the caller should do after polling the monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeartbeatAction {
    /// Nothing due yet.
    Idle,
    /// Send this ping now.
    SendPing(Ping),
    /// The peer missed too many pongs; tear the session down.
    Dead { misses: u32, last_seq: Option<u32> },
}

/// Deterministic, time-injected heartbeat state.
#[derive(Clone, Debug)]
pub struct Heartbeat {
    interval_ms: u64,
    max_misses: u32,
    next_ping_ms: u64,
    outstanding: Option<(u32, u64)>,
    misses: u32,
    seq: u32,
    dead: bool,
    last_rtt_ms: Option<u32>,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self::new(DEFAULT_INTERVAL_MS, DEFAULT_MAX_MISSES)
    }
}

impl Heartbeat {
    pub fn new(interval_ms: u64, max_misses: u32) -> Self {
        assert!(interval_ms > 0, "heartbeat interval must be positive");
        assert!(max_misses > 0, "max_misses must be positive");
        Self {
            interval_ms,
            max_misses,
            next_ping_ms: 0,
            outstanding: None,
            misses: 0,
            seq: 0,
            dead: false,
            last_rtt_ms: None,
        }
    }

    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    pub fn max_misses(&self) -> u32 {
        self.max_misses
    }

    pub fn misses(&self) -> u32 {
        self.misses
    }

    /// Total time from the first ping to death, with no pongs.
    pub fn detection_bound_ms(&self) -> u64 {
        self.interval_ms.saturating_mul(self.max_misses as u64)
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// RTT measured from the matching ping's send time to this pong.
    pub fn last_rtt_ms(&self) -> Option<u32> {
        self.last_rtt_ms
    }

    /// Poll at `now_ms`. The first call sends a ping immediately.
    pub fn poll(&mut self, now_ms: u64) -> HeartbeatAction {
        if self.dead {
            return HeartbeatAction::Dead {
                misses: self.misses,
                last_seq: self.outstanding.map(|(s, _)| s),
            };
        }

        if let Some((seq, sent_ms)) = self.outstanding {
            if now_ms.saturating_sub(sent_ms) >= self.interval_ms {
                self.misses = self.misses.saturating_add(1);
                self.outstanding = None;
                if self.misses >= self.max_misses {
                    self.dead = true;
                    return HeartbeatAction::Dead {
                        misses: self.misses,
                        last_seq: Some(seq),
                    };
                }
            }
        }

        if now_ms < self.next_ping_ms {
            return HeartbeatAction::Idle;
        }

        self.seq = self.seq.wrapping_add(1);
        let ping = Ping {
            seq: self.seq,
            ts_ms: now_ms,
        };
        self.outstanding = Some((ping.seq, now_ms));
        self.next_ping_ms = now_ms.saturating_add(self.interval_ms);
        HeartbeatAction::SendPing(ping)
    }

    /// Record a pong. Returns true when it matches the outstanding ping.
    pub fn on_pong(&mut self, pong: &aerlyn_wire::Pong, now_ms: u64) -> bool {
        if self.dead {
            return false;
        }
        if let Some((seq, sent_ms)) = self.outstanding {
            if seq == pong.seq {
                self.last_rtt_ms =
                    Some(now_ms.saturating_sub(sent_ms).min(u64::from(u32::MAX)) as u32);
                self.outstanding = None;
                self.misses = 0;
                self.next_ping_ms = now_ms.saturating_add(self.interval_ms);
                return true;
            }
            false
        } else {
            false
        }
    }

    /// Convenience: convert an action into the control message to send.
    pub fn into_control(action: HeartbeatAction) -> Option<ControlMessage> {
        match action {
            HeartbeatAction::SendPing(ping) => Some(ControlMessage::Ping(ping)),
            _ => None,
        }
    }

    #[cfg(test)]
    fn outstanding_seq(&self) -> Option<u32> {
        self.outstanding.map(|(seq, _)| seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aerlyn_wire::Pong;

    fn pong(seq: u32) -> Pong {
        Pong {
            seq,
            rtt_ms: 0,
            ts_ms: 0,
        }
    }

    #[test]
    fn no_pong_declares_dead_at_detection_bound() {
        let mut hb = Heartbeat::new(5_000, 3);
        assert!(matches!(
            hb.poll(0),
            HeartbeatAction::SendPing(Ping { seq: 1, .. })
        ));
        assert!(matches!(
            hb.poll(5_000),
            HeartbeatAction::SendPing(Ping { seq: 2, .. })
        ));
        assert_eq!(hb.misses(), 1);
        assert!(matches!(
            hb.poll(10_000),
            HeartbeatAction::SendPing(Ping { seq: 3, .. })
        ));
        assert_eq!(hb.misses(), 2);
        assert_eq!(
            hb.poll(15_000),
            HeartbeatAction::Dead {
                misses: 3,
                last_seq: Some(3)
            }
        );
        assert!(hb.is_dead());
        assert_eq!(hb.detection_bound_ms(), 15_000);
    }

    #[test]
    fn matching_pong_resets_misses_and_defers_next_ping() {
        let mut hb = Heartbeat::new(5_000, 3);
        assert!(matches!(hb.poll(0), HeartbeatAction::SendPing(_)));
        assert!(hb.on_pong(&pong(1), 4_000));
        assert_eq!(hb.misses(), 0);
        assert_eq!(hb.poll(8_999), HeartbeatAction::Idle);
        assert!(matches!(
            hb.poll(9_000),
            HeartbeatAction::SendPing(Ping { seq: 2, .. })
        ));
    }

    #[test]
    fn matching_pong_records_local_rtt() {
        let mut hb = Heartbeat::new(5_000, 3);
        assert!(matches!(hb.poll(1_000), HeartbeatAction::SendPing(_)));
        assert_eq!(hb.last_rtt_ms(), None);
        assert!(hb.on_pong(&pong(1), 1_042));
        assert_eq!(hb.last_rtt_ms(), Some(42));
    }

    #[test]
    fn stale_or_unknown_pong_is_ignored() {
        let mut hb = Heartbeat::new(5_000, 3);
        assert!(matches!(hb.poll(0), HeartbeatAction::SendPing(_)));
        assert!(!hb.on_pong(&pong(99), 1_000));
        assert_eq!(hb.outstanding_seq(), Some(1));
        assert!(hb.on_pong(&pong(1), 1_000));
    }

    #[test]
    fn after_death_every_poll_is_dead() {
        let mut hb = Heartbeat::new(100, 1);
        assert!(matches!(hb.poll(0), HeartbeatAction::SendPing(_)));
        assert!(matches!(hb.poll(100), HeartbeatAction::Dead { .. }));
        assert!(matches!(hb.poll(200), HeartbeatAction::Dead { .. }));
    }
}
