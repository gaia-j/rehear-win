//! Small helpers that would otherwise pull in a dependency.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// A random 128-bit identifier formatted like a UUID v4
/// (`xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`).
///
/// Uses the randomly keyed SipHash state of `std` (seeded from the OS RNG), mixed with
/// a process-wide counter, so no `uuid`/`rand` crate is needed. Only used for folder
/// and temporary file names, never for security.
pub fn random_uuid() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut a = RandomState::new().build_hasher();
    a.write_u64(n);
    a.write_u128(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0));
    let mut b = RandomState::new().build_hasher();
    b.write_u64(n ^ 0x9E37_79B9_7F4A_7C15);
    let hi = a.finish();
    let lo = b.finish();
    let hi = (hi & 0xFFFF_FFFF_FFFF_0FFF) | 0x0000_0000_0000_4000;
    let lo = (lo & 0x3FFF_FFFF_FFFF_FFFF) | 0x8000_0000_0000_0000;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        hi >> 32,
        (hi >> 16) & 0xFFFF,
        hi & 0xFFFF,
        lo >> 48,
        lo & 0xFFFF_FFFF_FFFF
    )
}

/// Planar audio: one `Vec<f32>` per channel.
pub type Planes = Vec<Vec<f32>>;

/// Borrows each plane of `planes` as a slice of `frames` samples starting at `start`.
pub fn plane_slices(planes: &[Vec<f32>], start: usize, frames: usize) -> Vec<&[f32]> {
    planes.iter().map(|p| &p[start..start + frames]).collect()
}
