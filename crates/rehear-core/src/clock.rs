//! The monotonic host clock shared by every source.
//!
//! On Windows the capture timestamps come from `IAudioCaptureClient::GetBuffer`
//! (`pu64QPCPosition`), which is the performance counter converted to 100 ns units,
//! so [`HostClock::HUNDRED_NANOSECONDS`] is the clock used at run time. It plays the
//! role of `mach_absolute_time` in the macOS version. Tests use nanoseconds.

/// Conversions for a monotonic tick counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostClock {
    pub ticks_per_second: u64,
}

impl HostClock {
    /// QPC position in 100 ns units (Windows audio timestamps).
    pub const HUNDRED_NANOSECONDS: HostClock = HostClock { ticks_per_second: 10_000_000 };
    /// Nanoseconds (unit tests, Linux `CLOCK_MONOTONIC`).
    pub const NANOSECONDS: HostClock = HostClock { ticks_per_second: 1_000_000_000 };

    pub fn seconds(&self, ticks: i64) -> f64 {
        ticks as f64 / self.ticks_per_second as f64
    }

    pub fn ticks(&self, seconds: f64) -> i64 {
        (seconds * self.ticks_per_second as f64).round() as i64
    }

    /// Signed difference `a - b` in seconds.
    pub fn interval(&self, a: u64, b: u64) -> f64 {
        if a >= b {
            self.seconds((a - b).min(i64::MAX as u64) as i64)
        } else {
            -self.seconds((b - a).min(i64::MAX as u64) as i64)
        }
    }

    /// `host + seconds`, saturating at 0.
    pub fn adding(&self, seconds: f64, host: u64) -> u64 {
        let delta = self.ticks(seconds);
        if delta >= 0 {
            host.wrapping_add(delta as u64)
        } else {
            host.saturating_sub(delta.unsigned_abs())
        }
    }
}
