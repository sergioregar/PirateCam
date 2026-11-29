//! Deterministic phase-locked frame-rate limiter shared across PirateCam crates.

/// Phase-locked nanosecond frame-rate gate.
///
/// Limits an incoming high-rate frame stream (e.g. 120 FPS or 60 FPS sensor output)
/// cleanly down to `target_fps` (e.g. 24, 30, 60, 120 FPS) with zero drift and a
/// small jitter tolerance so minor frame-interval variance at equal FPS never causes
/// false drops.
#[derive(Debug, Clone)]
pub struct FrameRateGate {
    target_fps: u32,
    step_ns: u64,
    tol_ns: u64,
    initialized: bool,
    last_ts_ns: u64,
    next_due_ns: u64,
}

impl FrameRateGate {
    pub fn new(target_fps: u32) -> Self {
        let clamped = target_fps.clamp(1, 240);
        let step_ns = 1_000_000_000u64 / (clamped as u64);
        let tol_ns = (step_ns / 6).min(2_000_000);
        Self {
            target_fps: clamped,
            step_ns,
            tol_ns,
            initialized: false,
            last_ts_ns: 0,
            next_due_ns: 0,
        }
    }

    pub fn target_fps(&self) -> u32 {
        self.target_fps
    }

    pub fn set_target_fps(&mut self, fps: u32) {
        let clamped = fps.clamp(1, 240);
        if clamped != self.target_fps {
            self.target_fps = clamped;
            self.step_ns = 1_000_000_000u64 / (clamped as u64);
            self.tol_ns = (self.step_ns / 6).min(2_000_000);
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.initialized = false;
        self.last_ts_ns = 0;
        self.next_due_ns = 0;
    }

    /// Evaluates whether a frame at `ts_us` microseconds should be emitted.
    pub fn should_emit_us(&mut self, ts_us: u64) -> bool {
        let ts_ns = ts_us.saturating_mul(1_000);
        if !self.initialized
            || ts_ns < self.last_ts_ns
            || ts_ns.saturating_sub(self.last_ts_ns) > 500_000_000
        {
            self.initialized = true;
            self.last_ts_ns = ts_ns;
            self.next_due_ns = ts_ns.saturating_add(self.step_ns);
            return true;
        }

        self.last_ts_ns = ts_ns;
        if ts_ns.saturating_add(self.tol_ns) >= self.next_due_ns {
            self.next_due_ns = self.next_due_ns.saturating_add(self.step_ns);
            // Prevent debt accumulation when upstream source runs slower than target_fps.
            if self.next_due_ns < ts_ns {
                self.next_due_ns = ts_ns.saturating_add(self.step_ns);
            }
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FrameRateGate;

    fn run_stream(src_fps: u32, target_fps: u32, secs: u32) -> usize {
        let mut gate = FrameRateGate::new(target_fps);
        let total_frames = src_fps * secs;
        let mut accepted = 0usize;
        for i in 0..total_frames {
            let ts_us = ((i as u64) * 1_000_000) / (src_fps as u64);
            if gate.should_emit_us(ts_us) {
                accepted += 1;
            }
        }
        accepted
    }

    #[test]
    fn exact_120_to_targets_over_10_seconds() {
        assert_eq!(run_stream(120, 60, 10), 600);
        assert_eq!(run_stream(120, 30, 10), 300);
        assert_eq!(run_stream(120, 24, 10), 240);
        assert_eq!(run_stream(120, 120, 10), 1200);
    }

    #[test]
    fn jittery_60_to_60_never_drops_frames() {
        let mut gate = FrameRateGate::new(60);
        let mut accepted = 0usize;
        for i in 0..600u64 {
            let base_us = (i * 1_000_000) / 60;
            // +/- 1.8 ms alternating jitter (within 2ms tol_ns)
            let jitter: i64 = if i == 0 {
                0
            } else if i % 2 == 0 {
                1_800
            } else {
                -1_800
            };
            let ts_us = (base_us as i64 + jitter).max(0) as u64;
            if gate.should_emit_us(ts_us) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, 600);
    }

    #[test]
    fn regular_30_to_targets_over_10_seconds() {
        assert_eq!(run_stream(30, 24, 10), 240);
        assert_eq!(run_stream(30, 30, 10), 300);
        assert_eq!(run_stream(30, 60, 10), 300);
    }

    #[test]
    fn backward_discontinuity_and_mid_stream_retune() {
        let mut gate = FrameRateGate::new(30);
        assert!(gate.should_emit_us(100_000));
        // Next frame within 33ms should be skipped
        assert!(!gate.should_emit_us(110_000));
        // Backward timestamp resets gate and emits immediately
        assert!(gate.should_emit_us(50_000));
        // Large >500ms jump resets gate and emits immediately
        assert!(gate.should_emit_us(700_000));

        // Mid-stream retune resets cleanly
        gate.set_target_fps(60);
        assert_eq!(gate.target_fps(), 60);
        assert!(gate.should_emit_us(705_000));
        assert!(!gate.should_emit_us(710_000));
        assert!(gate.should_emit_us(722_000));
    }
}
