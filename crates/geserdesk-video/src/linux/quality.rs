// SPDX-License-Identifier: GPL-3.0-or-later
//! Holding a bitrate with an encoder that only knows a constant quality.

use std::time::{Duration, Instant};

/// H.264 quantizers, each about half as large a picture as the one two before it.
const BEST: u32 = 20;
const WORST: u32 = 44;
const STEP: u32 = 4;
const FIRST: u32 = 26;
/// A change opens the encoder again and costs a key frame, so not more often than this.
const WORSE_AFTER: Duration = Duration::from_millis(500);
const BETTER_AFTER: Duration = Duration::from_secs(4);

/// Which quantizer to use, judged by how much the pictures took lately.
#[derive(Debug)]
pub struct Quality {
    qp: u32,
    /// Bits a second to stay under.
    bps: u32,
    /// Bits a second lately.
    rate: f64,
    last: Instant,
    changed: Instant,
}

impl Quality {
    pub fn new(bps: u32, now: Instant) -> Self {
        Self {
            qp: FIRST,
            bps,
            rate: 0.0,
            last: now,
            changed: now,
        }
    }

    pub fn qp(&self) -> u32 {
        self.qp
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        self.bps = bps;
    }

    /// A picture of so many bytes was made. True when the encoder has to be opened again
    /// with another [`Self::qp`]. The key frame a change costs is left out of the count.
    pub fn made(&mut self, bytes: usize, key: bool, now: Instant) -> bool {
        let passed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        // Forgets in about half a second.
        self.rate *= (-passed / 0.5).exp();
        if !key {
            self.rate += bytes as f64 * 8.0 / 0.5;
        }
        let since = now.duration_since(self.changed);
        let bps = f64::from(self.bps);
        let qp = if self.rate > bps && since >= WORSE_AFTER {
            // Far too much goes down two steps at once.
            let steps = if self.rate > bps * 2.0 { 2 } else { 1 };
            (self.qp + STEP * steps).min(WORST)
        } else if self.rate < bps * 0.4 && since >= BETTER_AFTER {
            (self.qp - STEP).max(BEST)
        } else {
            self.qp
        };
        if qp == self.qp {
            return false;
        }
        self.qp = qp;
        self.changed = now;
        // What was counted belongs to the old one.
        self.rate = 0.0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures of `bytes(qp)`, 30 a second, for so many seconds; how often it changed.
    fn run(q: &mut Quality, now: &mut Instant, seconds: u32, bytes: impl Fn(u32) -> f64) -> u32 {
        let mut changes = 0;
        for _ in 0..seconds * 30 {
            *now += Duration::from_millis(33);
            changes += u32::from(q.made(bytes(q.qp()) as usize, false, *now));
        }
        changes
    }

    /// Halves every six steps, as H.264 does.
    fn film(at_26: f64) -> impl Fn(u32) -> f64 {
        move |qp| at_26 * 2f64.powf((26.0 - f64::from(qp)) / 6.0)
    }

    #[test]
    fn too_much_for_the_network_gets_coarser_and_settles() {
        let mut now = Instant::now();
        let mut q = Quality::new(8_000_000, now);
        // 100 KB a picture is 24 Mbit/s.
        run(&mut q, &mut now, 5, film(100_000.0));
        let rate = film(100_000.0)(q.qp()) * 8.0 * 30.0;
        assert!(rate <= 8_800_000.0, "{rate} at {}", q.qp());
        assert_eq!(run(&mut q, &mut now, 30, film(100_000.0)), 0);
    }

    #[test]
    fn a_quiet_screen_gets_as_sharp_as_it_can_and_stays() {
        let mut now = Instant::now();
        let mut q = Quality::new(20_000_000, now);
        run(&mut q, &mut now, 30, film(3_000.0));
        assert_eq!(q.qp(), BEST);
        assert_eq!(run(&mut q, &mut now, 30, film(3_000.0)), 0);
    }

    #[test]
    fn a_slower_network_and_a_key_frame() {
        let mut now = Instant::now();
        let mut q = Quality::new(20_000_000, now);
        run(&mut q, &mut now, 1, film(50_000.0));
        assert_eq!(q.qp(), FIRST);
        now += Duration::from_millis(33);
        assert!(!q.made(5_000_000, true, now), "a key frame is no trend");
        q.set_bitrate(2_000_000);
        run(&mut q, &mut now, 5, film(50_000.0));
        assert!(q.qp() > FIRST);
        // However bad it gets, it stays within what the encoder takes.
        q.set_bitrate(1);
        run(&mut q, &mut now, 20, film(50_000.0));
        assert_eq!(q.qp(), WORST);
    }
}
