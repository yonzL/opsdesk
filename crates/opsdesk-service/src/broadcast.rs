//! Shared-encoder broadcast coordination.
//!
//! A [`BroadcastHost`] owns several accepted [`HostSession`]s and one
//! [`ViewerSet`]. Video is encoded once for the active plan and the resulting
//! payload is delivered to every viewer selected by its own ledger.

use aerlyn_wire::FrameAck;
use opsdesk_net::Transport;

use crate::viewers::{SharedVideoPlan, ViewerConfig, ViewerId, ViewerSet};
use crate::{HostSession, ServiceError};

/// Several host sessions sharing one encoder and one viewer plan.
pub struct BroadcastHost<C: Transport> {
    sessions: Vec<HostSession<C>>,
    viewers: ViewerSet,
}

impl<C: Transport> BroadcastHost<C> {
    /// Build a coordinator. Viewer ids are session indices; the first session
    /// is the foreground viewer and the rest start as background viewers.
    pub fn new(sessions: Vec<HostSession<C>>) -> Self {
        let mut viewers = ViewerSet::new();
        for (index, session) in sessions.iter().enumerate() {
            let id = index as ViewerId;
            viewers.insert(
                ViewerConfig::new(
                    id,
                    index == 0,
                    session.selected.max_fps,
                    session.selected.max_kbps,
                )
                .with_codec(session.selected.codec)
                .with_resolution(1920, 1080),
            );
        }
        Self { sessions, viewers }
    }

    pub fn sessions(&self) -> &[HostSession<C>] {
        &self.sessions
    }

    pub fn sessions_mut(&mut self) -> &mut [HostSession<C>] {
        &mut self.sessions
    }

    pub fn viewers(&self) -> &ViewerSet {
        &self.viewers
    }

    pub fn viewers_mut(&mut self) -> &mut ViewerSet {
        &mut self.viewers
    }

    /// Apply one viewer's cumulative frame ack to its private ledger.
    ///
    /// The coordinator deliberately does not read from sessions itself; the
    /// caller owns the per-session receive loop and forwards the ack with the
    /// matching viewer id (session index).
    pub fn on_ack(&mut self, viewer: ViewerId, ack: &FrameAck, now_us: u64) -> bool {
        let Some(ledger) = self.viewers.get_mut(viewer) else {
            return false;
        };
        ledger.on_ack(ack, now_us);
        true
    }

    /// Encode one frame once and send it to every selected viewer.
    ///
    /// Returns the number of sessions that received the frame. A codec mismatch
    /// is rejected before encoding so a viewer never receives an undecodable
    /// payload.
    pub fn broadcast_video<F>(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        key: bool,
        now_us: u64,
        encode: F,
    ) -> Result<usize, ServiceError>
    where
        F: FnOnce(&SharedVideoPlan) -> Result<Vec<u8>, ServiceError>,
    {
        let Some(plan) = self.viewers.plan() else {
            return Ok(0);
        };
        let Some(shared) = self
            .viewers
            .encode_and_select(frame_id, key, pts_us, now_us, encode)?
        else {
            return Ok(0);
        };
        let mut count = 0;
        for id in &shared.recipients {
            let Some(session) = self.sessions.get_mut(*id as usize) else {
                continue;
            };
            // One shared encoder produces one codec. A background viewer that
            // negotiated a different codec is skipped for this frame instead
            // of blocking the foreground viewers.
            if session.selected.codec != plan.codec {
                continue;
            }
            session.send_video(
                shared.frame_id,
                shared.pts_us,
                shared.key,
                shared.payload.as_ref(),
            )?;
            count += 1;
        }
        Ok(count)
    }
}
