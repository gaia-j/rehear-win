//! Peak limiter used after mixing / applying gain so exports never clip.
//!
//! Instant attack (the gain drops at once to keep the peak under the ceiling), 150 ms
//! exponential release, ceiling -1 dBFS (0.891), followed by a hard clamp.

use crate::constants::SAMPLE_RATE;

#[derive(Debug, Clone)]
pub struct Limiter {
    pub ceiling: f32,
    gain: f32,
    release_coefficient: f32,
    engaged_frames: usize,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(0.891, 0.15, SAMPLE_RATE)
    }
}

impl Limiter {
    pub fn new(ceiling: f32, release_seconds: f64, sample_rate: f64) -> Self {
        Self {
            ceiling,
            gain: 1.0,
            release_coefficient: (1.0 - (-1.0 / (release_seconds * sample_rate)).exp()) as f32,
            engaged_frames: 0,
        }
    }

    pub fn engaged_frames(&self) -> usize {
        self.engaged_frames
    }

    /// Processes the first `frames` samples of each plane in place.
    pub fn process(&mut self, planes: &mut [Vec<f32>], frames: usize) {
        for i in 0..frames {
            let mut peak = 0f32;
            for p in planes.iter() {
                peak = peak.max(p[i].abs());
            }
            let target = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };
            if target < self.gain {
                self.gain = target;
            } else {
                self.gain += (target - self.gain) * self.release_coefficient;
            }
            if self.gain < 0.999 {
                self.engaged_frames += 1;
            }
            for p in planes.iter_mut() {
                let v = p[i] * self.gain;
                p[i] = if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
            }
        }
    }
}
