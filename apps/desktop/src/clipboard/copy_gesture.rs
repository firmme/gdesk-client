//! Correlate a deliberate remote copy with a new clipboard generation, never pre-session data.
use super::{Request, cancel_bulk, queue_bulk};
use crate::tools::Panel;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct CopyFlow {
    pub negotiated: bool,
    pub offers: bool,
    pub mirrored: Option<u32>,
    pub viewer_focused: bool,
    pub(super) offered: Option<u32>,
    serial: u64,
    watch: Option<(u64, u32, Instant)>,
    pub active: Option<u32>,
    pub remote_origin: Option<u32>,
    pub local_target: bool,
    pub deferred: bool,
    pub notice: Option<(String, Instant)>,
}

impl CopyFlow {
    pub(crate) fn watch(&mut self, ticket: u64, source: u32) {
        self.watch = Some((ticket, source, Instant::now()));
    }

    pub(super) fn watched(&self, ticket: u64) -> Option<u32> {
        self.watch
            .filter(|(id, _, at)| *id == ticket && at.elapsed() < Duration::from_secs(5))
            .map(|(_, seq, _)| seq)
    }

    pub fn already_remote(&self, local_seq: u32) -> bool {
        self.active == Some(local_seq) || self.remote_origin == Some(local_seq)
    }

    pub(super) fn clear(&mut self) {
        self.active = None;
        self.mirrored = None;
        self.offered = None;
        self.watch = None;
        self.deferred = false;
        self.local_target = false;
        self.remote_origin = None;
        self.notice = None;
    }
}

// Only new OS clipboard generations after consent enter this path. An explicit
// user transfer wins over auto replication, and a newer copy replaces an old auto job.
pub(super) fn queue_change(p: &mut Panel, local: u32, remote: Option<u32>) -> bool {
    if !p.clip_copy.offers
        || !p.can_share_clipboard()
        || !p.clip_bulk
        || !p.clip_lazy
        || p.clipboard & super::TEXT == 0
        || p.clip_closed
        || p.view_only
        || p.app_window
    {
        return false;
    }
    if p.clip_bulk_busy {
        if p.clip_copy.active.is_none() && p.clip_copy.mirrored.is_none() {
            return false;
        }
        cancel_bulk(p);
    }
    let request = match remote {
        Some(source) => Request::Changed { source, local },
        None => Request::Mirror(local),
    };
    if !queue_bulk(p, request) {
        return false;
    }
    p.clip_copy.active = remote.map(|_| local);
    p.clip_copy.mirrored = remote.is_none().then_some(local);
    p.clip_copy.remote_origin = None;
    p.clip_copy.local_target = !p.clip_copy.viewer_focused;
    p.clip_copy.notice = None;
    true
}

pub(crate) fn begin_remote_copy(p: &mut Panel, local: u32) -> Option<u64> {
    if p.clip_copy.offers
        || !p.clip_copy.negotiated
        || !p.clip_bulk
        || !p.clip_lazy
        || p.clipboard & super::TEXT == 0
        || p.clip_closed
        || p.view_only
        || p.app_window
        || !p.can_share_clipboard()
        || (p.clip_bulk_busy && p.clip_copy.active.is_none())
    {
        return None;
    }
    if p.clip_copy.active.is_some() {
        cancel_bulk(p);
    }
    p.clip_copy.serial = p.clip_copy.serial.wrapping_add(1).max(1);
    let ticket = p.clip_copy.serial;
    if !queue_bulk(p, Request::CopySelection { ticket, local }) {
        return None;
    }
    p.clip_copy.active = Some(local);
    p.clip_copy.local_target = false;
    p.clip_copy.deferred = false;
    p.clip_copy.notice = None;
    Some(ticket)
}
