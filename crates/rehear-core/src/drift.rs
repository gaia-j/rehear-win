//! Keeps a source locked to the host clock.
//!
//! For every incoming record the pipeline computes the timing error in frames:
//! `expected position from the host timestamp - frames actually produced`.
//! Small errors (device clock vs. host clock drift, typically < 200 ppm) are absorbed
//! by duplicating or dropping a single sample per record once the smoothed error
//! (exponential moving average, alpha = 0.05) exceeds half a millisecond. Large jumps
//! (dropouts, loopback silence, device hiccups) are corrected at once by inserting
//! silence or discarding audio; very large jumps start a new run.

/// What to do with the current record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    None,
    DuplicateSample,
    DropSample,
    /// Insert this many frames of silence before the record.
    InsertSilence(usize),
    /// Discard this many frames from the start of the record.
    Discard(usize),
    /// The jump is too large to bridge: begin a new run at this record.
    Restart,
}

#[derive(Debug, Clone)]
pub struct DriftCorrector {
    /// 0.5 ms at 48 kHz.
    pub tolerance: f64,
    /// 50 ms.
    pub gap_threshold: f64,
    /// 5 s of silence at most; beyond that a new run starts.
    pub maximum_fill: f64,
    pub smoothing: f64,
    smoothed_error: f64,
    primed: bool,
}

impl Default for DriftCorrector {
    fn default() -> Self {
        Self {
            tolerance: 24.0,
            gap_threshold: 2_400.0,
            maximum_fill: 5.0 * 48_000.0,
            smoothing: 0.05,
            smoothed_error: 0.0,
            primed: false,
        }
    }
}

impl DriftCorrector {
    pub fn smoothed_error(&self) -> f64 {
        self.smoothed_error
    }

    pub fn reset(&mut self) {
        self.smoothed_error = 0.0;
        self.primed = false;
    }

    pub fn evaluate(&mut self, error: f64, record_frames: usize) -> Decision {
        if error.abs() >= self.gap_threshold {
            self.smoothed_error = 0.0;
            self.primed = false;
            if error > self.maximum_fill || error < -self.maximum_fill {
                return Decision::Restart;
            }
            if error > 0.0 {
                return Decision::InsertSilence(error.round() as usize);
            }
            return Decision::Discard((-error).round() as usize);
        }
        if !self.primed {
            self.smoothed_error = error;
            self.primed = true;
        } else {
            self.smoothed_error += self.smoothing * (error - self.smoothed_error);
        }
        if record_frames <= 1 {
            return Decision::None;
        }
        if self.smoothed_error > self.tolerance {
            self.smoothed_error -= 1.0;
            return Decision::DuplicateSample;
        }
        if self.smoothed_error < -self.tolerance {
            self.smoothed_error += 1.0;
            return Decision::DropSample;
        }
        Decision::None
    }
}
