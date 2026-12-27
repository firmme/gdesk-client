//! Some AMD H.264 transforms report the requested rate but emit nearly
//! twice as much at 60 Hz. Confirm this on the compressed stream itself.
//! This is independent of QUIC, receiver timing and transport adaptation.
use std::time::Duration;

pub(super) struct RateProbe {
    target: u32,
    start: Option<Duration>,
    bits: u64,
    frames: u32,
    high: bool,
}

impl RateProbe {
    pub(super) fn new(vendor: u32, fps: u32, mbps: u32) -> Option<Self> {
        if vendor != 0x1002 || fps != 60 || !(2..=150).contains(&mbps) {
            return None;
        }
        Some(Self {
            target: mbps * 1_000_000,
            start: None,
            bits: 0,
            frames: 0,
            high: false,
        })
    }

    // Timestamps are relative to this encoder generation, not arrival times.
    // Require two consecutive busy seconds and bound the contribution of
    // keyframes. Never infer overshoot from an idle desktop or an ACK burst.
    pub(super) fn observe(&mut self, pts: Duration, bytes: usize) -> Option<u32> {
        let start = *self.start.get_or_insert(pts);
        let elapsed = pts.checked_sub(start)?;
        if elapsed.is_zero() {
            return None;
        }
        let target = u64::from(self.target);
        self.bits += (bytes as u64 * 8).min(target / 12);
        self.frames += 1;
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let high = elapsed <= Duration::from_millis(1100)
            && self.frames >= 48
            && self.bits * 1_000_000 >= target * elapsed.as_micros() as u64 * 8 / 5;
        let confirmed = high && self.high;
        self.high = high;
        self.start = Some(pts);
        self.bits = 0;
        self.frames = 0;
        confirmed.then_some(self.target / 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correct_only_sustained_amd_60hz_overshoot() {
        for (vendor, fps, rate) in [
            (0x8086, 60, 12),
            (0x10de, 60, 12),
            (0x1002, 30, 12),
            (0x1002, 60, 1),
        ] {
            assert!(RateProbe::new(vendor, fps, rate).is_none());
        }
        let mut probe = RateProbe::new(0x1002, 60, 12).unwrap();
        let mut frame =
            |i: u64, size| probe.observe(Duration::from_nanos(i * 1_000_000_000 / 60), size);
        for i in 0..=240 {
            let size = match i {
                0 | 65 => 4_194_304,
                1..=60 | 121..=180 => 50_000,
                _ => 25_000,
            };
            assert_eq!(frame(i, size), None);
        }
        for i in 241..360 {
            assert_eq!(frame(i, 50_000), None);
        }
        assert_eq!(frame(360, 50_000), Some(6_000_000));
    }

    #[test]
    fn idle_gaps_and_low_fps_break_confirmation() {
        let mut probe = RateProbe::new(0x1002, 60, 4).unwrap();
        for i in (0..=60)
            .chain((61..=120).step_by(2))
            .chain(121..=180)
            .chain(300..=360)
        {
            assert_eq!(
                probe.observe(Duration::from_nanos(i * 1_000_000_000 / 60), 40_000),
                None
            );
        }
    }
}
