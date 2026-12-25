use std::time::{Duration, Instant};

// No remote connection, clock, OS calls or UI side effects here: every transition is testable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Environment {
    NotGranted,
    NoDesktop,
    Ready(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenStatus {
    Checking,
    Verified,
    Denied,
    NoDesktop,
    Unverified,
}

impl ScreenStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Checking => "屏幕直接采集 · 正在验证首帧",
            Self::Verified => "屏幕直接采集 · 首帧已验证",
            Self::Denied => "屏幕直接采集 · 未授权或系统拒绝",
            Self::NoDesktop => "屏幕直接采集 · 等待解锁或显示器唤醒",
            Self::Unverified => "屏幕直接采集 · 暂未取得画面",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResultKind {
    Frame,
    Denied,
    Unavailable,
    YieldToSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ticket {
    generation: u64,
    pub(crate) display: u32,
}

pub(super) struct Monitor {
    pub(super) status: ScreenStatus,
    condition: Option<Environment>,
    generation: u64,
    running: Option<Ticket>,
    next: Option<Instant>,
    attempts: usize,
}

// A temporary SCStream error is not a denial. Retry twice, then wait for
// an environment transition or an explicit local "retry" instead of polling pixels.
const RETRIES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];

impl Monitor {
    pub(super) const fn new() -> Self {
        Self { status: ScreenStatus::Checking, condition: None, generation: 0,
            running: None, next: None, attempts: 0 }
    }

    pub(super) fn observe(&mut self, condition: Environment, now: Instant, refresh: bool) -> bool {
        if self.condition == Some(condition) && !refresh { return false; }
        self.condition = Some(condition);
        self.generation = self.generation.wrapping_add(1);
        self.attempts = 0;
        self.next = None;
        self.status = match condition {
            Environment::NotGranted => ScreenStatus::Denied,
            Environment::NoDesktop => ScreenStatus::NoDesktop,
            Environment::Ready(_) => {
                self.next = Some(now);
                ScreenStatus::Checking
            }
        };
        true
    }

    pub(super) fn begin(&mut self, now: Instant, live: bool) -> Option<Ticket> {
        let Some(Environment::Ready(display)) = self.condition else { return None; };
        if live || self.running.is_some() || self.next.is_none_or(|t| t > now) { return None; }
        let ticket = Ticket { generation: self.generation, display };
        self.running = Some(ticket);
        self.next = None;
        self.attempts += 1;
        self.status = ScreenStatus::Checking;
        Some(ticket)
    }

    pub(super) fn current(&self, ticket: Ticket) -> bool {
        self.running == Some(ticket) && ticket.generation == self.generation
    }

    pub(super) fn finish(&mut self, ticket: Ticket, result: ResultKind, now: Instant) {
        if self.running != Some(ticket) { return; }
        self.running = None;
        if ticket.generation != self.generation { return; }
        self.status = match result {
            ResultKind::Frame => ScreenStatus::Verified,
            ResultKind::Denied => ScreenStatus::Denied,
            ResultKind::YieldToSession => {
                self.attempts = self.attempts.saturating_sub(1);
                self.next = Some(now + Duration::from_secs(1));
                ScreenStatus::Checking
            }
            ResultKind::Unavailable => {
                self.next = RETRIES.get(self.attempts - 1).map(|delay| now + *delay);
                ScreenStatus::Unverified
            }
        };
    }

    pub(super) fn real_capture(&mut self, success: bool) {
        if !matches!(self.condition, Some(Environment::Ready(_)) | None) { return; }
        // A late callback from an expired diagnostic stream must never undo this observation.
        self.generation = self.generation.wrapping_add(1);
        self.next = None;
        self.status = if success { ScreenStatus::Verified } else { ScreenStatus::Denied };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_checks_exactly_once_after_grant_not_on_every_repaint() {
        let now = Instant::now();
        let mut m = Monitor::new();
        m.observe(Environment::NotGranted, now, false);
        assert_eq!(m.status, ScreenStatus::Denied);
        assert!(m.begin(now, false).is_none());
        m.observe(Environment::Ready(1), now, false);
        let t = m.begin(now, false).unwrap();
        assert!(m.begin(now, false).is_none());
        m.finish(t, ResultKind::Frame, now);
        m.observe(Environment::Ready(1), now + Duration::from_secs(999), false);
        assert_eq!(m.status, ScreenStatus::Verified);
        assert!(m.begin(now + Duration::from_secs(999), false).is_none());
    }

    #[test]
    fn transient_and_locked_are_not_denied_and_recover_after_wake() {
        let mut now = Instant::now();
        let mut m = Monitor::new();
        m.observe(Environment::Ready(1), now, false);
        for delay in [2, 8, 999] {
            let t = m.begin(now, false).unwrap();
            m.finish(t, ResultKind::Unavailable, now);
            assert_eq!(m.status, ScreenStatus::Unverified);
            assert!(m.begin(now, false).is_none());
            now += Duration::from_secs(delay);
        }
        assert!(m.begin(now, false).is_none());
        m.observe(Environment::NoDesktop, now, false);
        assert_eq!(m.status, ScreenStatus::NoDesktop);
        assert!(m.begin(now, false).is_none());
        m.observe(Environment::Ready(2), now, false);
        let t = m.begin(now, false).unwrap();
        assert_eq!(t.display, 2);
        m.finish(t, ResultKind::Frame, now);
        assert_eq!(m.status, ScreenStatus::Verified);
    }

    #[test]
    fn actual_rejection_stops_until_grant_changes_or_explicit_retest() {
        let now = Instant::now();
        let mut m = Monitor::new();
        m.observe(Environment::Ready(1), now, false);
        let t = m.begin(now, false).unwrap();
        m.finish(t, ResultKind::Denied, now);
        assert_eq!(m.status, ScreenStatus::Denied);
        assert!(m.begin(now + Duration::from_secs(999), false).is_none());
        m.observe(Environment::NotGranted, now, false);
        m.observe(Environment::Ready(1), now, false);
        let t = m.begin(now, false).unwrap();
        m.finish(t, ResultKind::Denied, now);
        m.observe(Environment::Ready(1), now, true); // Explicit retry
        assert!(m.begin(now, false).is_some());
    }

    #[test]
    fn a_real_stream_preempts_and_late_probe_results_cannot_overwrite_it() {
        let now = Instant::now();
        let mut m = Monitor::new();
        m.observe(Environment::Ready(1), now, false);
        assert!(m.begin(now, true).is_none());
        let t = m.begin(now, false).unwrap();
        m.real_capture(true);
        m.finish(t, ResultKind::Denied, now);
        assert_eq!(m.status, ScreenStatus::Verified);
        m.observe(Environment::Ready(1), now, true);
        let t = m.begin(now, false).unwrap();
        m.observe(Environment::NoDesktop, now, false);
        m.finish(t, ResultKind::Frame, now);
        assert_eq!(m.status, ScreenStatus::NoDesktop);
    }
}
