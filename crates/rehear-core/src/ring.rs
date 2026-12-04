//! Lock-free single-producer / single-consumer ring buffer that moves audio out of
//! real-time capture threads.
//!
//! The producer (the WASAPI capture thread) never allocates, never locks and never
//! blocks: when the ring is full the record is dropped and a counter is incremented.
//! Each record is a [`RecordHeader`] (with the timestamp of its first frame) followed
//! by interleaved `f32` samples. Records flagged [`FLAG_SILENCE`] carry no samples.
//!
//! [`AudioRing::new`] returns a [`RingProducer`] / [`RingConsumer`] pair; each half can
//! move to its own thread but cannot be cloned, which enforces the SPSC contract.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Header stored in front of every record.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecordHeader {
    /// Host time (see [`crate::HostClock`]) of the first frame of the record.
    pub host_time: u64,
    /// Sample rate of the record.
    pub sample_rate: f64,
    /// Frames in the record.
    pub frame_count: u32,
    /// Channels stored (1 or 2).
    pub channel_count: u32,
    /// Producer flags (`FLAG_*`).
    pub flags: u32,
    pub reserved: u32,
}

/// The timestamp was estimated (the device did not report a valid one).
pub const FLAG_HOST_TIME_ESTIMATED: u32 = 1 << 0;
/// `frame_count` frames of digital silence; no samples follow the header.
pub const FLAG_SILENCE: u32 = 1 << 1;
/// The device reported a discontinuity before this record (informational).
pub const FLAG_DISCONTINUITY: u32 = 1 << 2;

const HEADER_BYTES: usize = std::mem::size_of::<RecordHeader>();
const CHUNK_FRAMES: usize = 256;

#[repr(align(64))]
struct Padded(AtomicU64);

struct Shared {
    storage: Box<[UnsafeCell<u8>]>,
    capacity: usize,
    channels: usize,
    write: Padded,
    read: Padded,
    dropped: AtomicU64,
}

// SAFETY: the producer only writes bytes in the free region `[write, read + capacity)`
// and publishes them with a release store of `write`; the consumer only reads bytes in
// `[read, write)` after an acquire load of `write` and frees them with a release store of
// `read`. The two regions never overlap, and each index has exactly one writer.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

impl Shared {
    #[inline]
    fn base(&self) -> *mut u8 {
        // `UnsafeCell<u8>` has the same layout as `u8`.
        self.storage.as_ptr() as *mut u8
    }

    /// Copies `src` into the ring at absolute byte `position` (wrapping).
    ///
    /// # Safety
    /// The region must be owned by the producer (free space).
    #[inline]
    unsafe fn copy_in(&self, position: u64, src: &[u8]) {
        let offset = (position % self.capacity as u64) as usize;
        let first = self.capacity - offset;
        if first >= src.len() {
            std::ptr::copy_nonoverlapping(src.as_ptr(), self.base().add(offset), src.len());
        } else {
            std::ptr::copy_nonoverlapping(src.as_ptr(), self.base().add(offset), first);
            std::ptr::copy_nonoverlapping(src.as_ptr().add(first), self.base(), src.len() - first);
        }
    }

    /// # Safety
    /// The region must be readable by the consumer.
    #[inline]
    unsafe fn copy_out(&self, position: u64, dst: &mut [u8]) {
        let offset = (position % self.capacity as u64) as usize;
        let first = self.capacity - offset;
        if first >= dst.len() {
            std::ptr::copy_nonoverlapping(self.base().add(offset), dst.as_mut_ptr(), dst.len());
        } else {
            std::ptr::copy_nonoverlapping(self.base().add(offset), dst.as_mut_ptr(), first);
            std::ptr::copy_nonoverlapping(self.base(), dst.as_mut_ptr().add(first), dst.len() - first);
        }
    }
}

fn header_bytes(h: &RecordHeader) -> [u8; HEADER_BYTES] {
    let mut out = [0u8; HEADER_BYTES];
    out[0..8].copy_from_slice(&h.host_time.to_ne_bytes());
    out[8..16].copy_from_slice(&h.sample_rate.to_ne_bytes());
    out[16..20].copy_from_slice(&h.frame_count.to_ne_bytes());
    out[20..24].copy_from_slice(&h.channel_count.to_ne_bytes());
    out[24..28].copy_from_slice(&h.flags.to_ne_bytes());
    out[28..32].copy_from_slice(&h.reserved.to_ne_bytes());
    out
}

fn header_from(b: &[u8; HEADER_BYTES]) -> RecordHeader {
    RecordHeader {
        host_time: u64::from_ne_bytes(b[0..8].try_into().unwrap()),
        sample_rate: f64::from_ne_bytes(b[8..16].try_into().unwrap()),
        frame_count: u32::from_ne_bytes(b[16..20].try_into().unwrap()),
        channel_count: u32::from_ne_bytes(b[20..24].try_into().unwrap()),
        flags: u32::from_ne_bytes(b[24..28].try_into().unwrap()),
        reserved: u32::from_ne_bytes(b[28..32].try_into().unwrap()),
    }
}

/// Constructor namespace for the ring.
pub struct AudioRing;

impl AudioRing {
    /// Creates a ring of `capacity_bytes` storing records with `channels` (1 or 2).
    pub fn with_capacity(capacity_bytes: usize, channels: usize) -> Option<(RingProducer, RingConsumer)> {
        if capacity_bytes < HEADER_BYTES * 4 || !(1..=2).contains(&channels) {
            return None;
        }
        let storage: Box<[UnsafeCell<u8>]> = (0..capacity_bytes).map(|_| UnsafeCell::new(0)).collect();
        let shared = Arc::new(Shared {
            storage,
            capacity: capacity_bytes,
            channels,
            write: Padded(AtomicU64::new(0)),
            read: Padded(AtomicU64::new(0)),
            dropped: AtomicU64::new(0),
        });
        Some((RingProducer { shared: shared.clone() }, RingConsumer { shared }))
    }

    /// Creates a ring sized for `seconds` of audio at `sample_rate` (same budget as the
    /// macOS version: a pessimistic 64-frame record size for header overhead).
    pub fn new(sample_rate: f64, channels: usize, seconds: f64) -> Option<(RingProducer, RingConsumer)> {
        let per_frame = (channels * 4) as f64 + HEADER_BYTES as f64 / 64.0;
        let bytes = (sample_rate * seconds * per_frame).clamp(65_536.0, (u32::MAX / 2) as f64);
        Self::with_capacity(bytes as usize, channels)
    }
}

/// Producer half. Every method is real-time safe (no allocation, no lock, no syscall).
pub struct RingProducer {
    shared: Arc<Shared>,
}

impl RingProducer {
    pub fn channels(&self) -> usize {
        self.shared.channels
    }

    pub fn dropped_records(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Reserves space for a record of `frames` and returns the write index, or counts a drop.
    #[inline]
    fn reserve(&self, data_bytes: u64) -> Option<u64> {
        let s = &*self.shared;
        let total = HEADER_BYTES as u64 + data_bytes;
        let w = s.write.0.load(Ordering::Relaxed);
        let r = s.read.0.load(Ordering::Acquire);
        if total > s.capacity as u64 - (w - r) {
            s.dropped.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(w)
    }

    /// Writes a record whose sample at (`frame`, output `channel`) is `sample(frame, channel)`.
    ///
    /// This is the generic entry point: the closure can read interleaved or planar data
    /// of any sample type and do the channel mapping, and it is inlined into the copy loop.
    #[inline]
    pub fn write_with<F>(&mut self, host_time: u64, sample_rate: f64, frames: u32, flags: u32, mut sample: F) -> bool
    where
        F: FnMut(usize, usize) -> f32,
    {
        if frames == 0 {
            return false;
        }
        let s = &*self.shared;
        let ch = s.channels;
        let data_bytes = frames as u64 * ch as u64 * 4;
        let Some(w) = self.reserve(data_bytes) else { return false };
        let header = RecordHeader {
            host_time,
            sample_rate,
            frame_count: frames,
            channel_count: ch as u32,
            flags: flags & !FLAG_SILENCE,
            reserved: 0,
        };
        // SAFETY: `reserve` guaranteed the region is free and owned by the producer.
        unsafe { s.copy_in(w, &header_bytes(&header)) };
        let mut chunk = [0f32; CHUNK_FRAMES * 2];
        let mut position = w + HEADER_BYTES as u64;
        let mut frame = 0usize;
        let frames = frames as usize;
        while frame < frames {
            let n = (frames - frame).min(CHUNK_FRAMES);
            for i in 0..n {
                for c in 0..ch {
                    chunk[i * ch + c] = sample(frame + i, c);
                }
            }
            let bytes = n * ch * 4;
            // SAFETY: plain-old-data f32 viewed as bytes; region owned by the producer.
            unsafe {
                let raw = std::slice::from_raw_parts(chunk.as_ptr() as *const u8, bytes);
                s.copy_in(position, raw);
            }
            position += bytes as u64;
            frame += n;
        }
        s.write.0.store(w + HEADER_BYTES as u64 + data_bytes, Ordering::Release);
        true
    }

    /// Writes interleaved input with `in_channels` channels.
    ///
    /// Channel mapping (same as the macOS ring): to mono, channels 0 and 1 are averaged;
    /// to stereo, a mono input is duplicated, otherwise channels 0 and 1 are used
    /// (front left / front right for multichannel layouts).
    pub fn write_interleaved(&mut self, host_time: u64, sample_rate: f64, data: &[f32], in_channels: usize, flags: u32) -> bool {
        if in_channels == 0 {
            return false;
        }
        let frames = data.len() / in_channels;
        let out = self.shared.channels;
        let right = if in_channels >= 2 { 1 } else { 0 };
        self.write_with(host_time, sample_rate, frames as u32, flags, |f, c| {
            let base = f * in_channels;
            if out == 1 {
                if in_channels >= 2 {
                    0.5 * (data[base] + data[base + 1])
                } else {
                    data[base]
                }
            } else if c == 0 {
                data[base]
            } else {
                data[base + right]
            }
        })
    }

    /// Writes planar input (one slice per channel, equal lengths), with the same mapping
    /// as [`Self::write_interleaved`].
    pub fn write_planar(&mut self, host_time: u64, sample_rate: f64, planes: &[&[f32]], flags: u32) -> bool {
        let Some(first) = planes.first() else { return false };
        let frames = first.len();
        let out = self.shared.channels;
        let n = planes.len();
        self.write_with(host_time, sample_rate, frames as u32, flags, |f, c| {
            if out == 1 {
                if n >= 2 {
                    0.5 * (planes[0][f] + planes[1][f])
                } else {
                    planes[0][f]
                }
            } else {
                planes[if n >= 2 { c } else { 0 }][f]
            }
        })
    }

    /// Writes a header-only record meaning `frames` frames of silence.
    pub fn write_silence(&mut self, host_time: u64, sample_rate: f64, frames: u32, flags: u32) -> bool {
        if frames == 0 {
            return false;
        }
        let s = &*self.shared;
        let Some(w) = self.reserve(0) else { return false };
        let header = RecordHeader {
            host_time,
            sample_rate,
            frame_count: frames,
            channel_count: s.channels as u32,
            flags: flags | FLAG_SILENCE,
            reserved: 0,
        };
        // SAFETY: region reserved for the producer.
        unsafe { s.copy_in(w, &header_bytes(&header)) };
        s.write.0.store(w + HEADER_BYTES as u64, Ordering::Release);
        true
    }
}

/// Consumer half.
pub struct RingConsumer {
    shared: Arc<Shared>,
}

/// Outcome of [`RingConsumer::read`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReadOutcome {
    /// Samples were de-interleaved into the destination planes.
    Data(RecordHeader),
    /// A silence record (nothing copied).
    Silence(RecordHeader),
    /// The record did not fit the destination and was skipped.
    Skipped(RecordHeader),
}

impl RingConsumer {
    pub fn channels(&self) -> usize {
        self.shared.channels
    }

    pub fn dropped_records(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    pub fn readable_bytes(&self) -> usize {
        let s = &*self.shared;
        let r = s.read.0.load(Ordering::Relaxed);
        let w = s.write.0.load(Ordering::Acquire);
        (w - r) as usize
    }

    pub fn capacity(&self) -> usize {
        self.shared.capacity
    }

    /// Header of the next complete record, if any.
    pub fn peek_header(&self) -> Option<RecordHeader> {
        let s = &*self.shared;
        let r = s.read.0.load(Ordering::Relaxed);
        let w = s.write.0.load(Ordering::Acquire);
        if w - r < HEADER_BYTES as u64 {
            return None;
        }
        let mut b = [0u8; HEADER_BYTES];
        // SAFETY: bytes in [r, w) are published by the producer.
        unsafe { s.copy_out(r, &mut b) };
        Some(header_from(&b))
    }

    fn record_bytes(h: &RecordHeader) -> u64 {
        if h.flags & FLAG_SILENCE != 0 {
            HEADER_BYTES as u64
        } else {
            HEADER_BYTES as u64 + h.frame_count as u64 * h.channel_count as u64 * 4
        }
    }

    /// Discards the next record.
    pub fn skip(&mut self) -> Option<RecordHeader> {
        let h = self.peek_header()?;
        let s = &*self.shared;
        let r = s.read.0.load(Ordering::Relaxed);
        s.read.0.store(r + Self::record_bytes(&h), Ordering::Release);
        Some(h)
    }

    /// Reads the next record, de-interleaving its samples into `dst` (one plane per
    /// channel, each at least `frame_count` long). Returns `None` when the ring is empty.
    pub fn read(&mut self, dst: &mut [Vec<f32>]) -> Option<ReadOutcome> {
        let h = self.peek_header()?;
        let s = &*self.shared;
        let r = s.read.0.load(Ordering::Relaxed);
        let total = Self::record_bytes(&h);
        if h.flags & FLAG_SILENCE != 0 {
            s.read.0.store(r + total, Ordering::Release);
            return Some(ReadOutcome::Silence(h));
        }
        let ch = h.channel_count as usize;
        let frames = h.frame_count as usize;
        if dst.len() < ch || dst.iter().take(ch).any(|p| p.len() < frames) {
            s.read.0.store(r + total, Ordering::Release);
            return Some(ReadOutcome::Skipped(h));
        }
        let mut chunk = [0f32; CHUNK_FRAMES * 2];
        let mut position = r + HEADER_BYTES as u64;
        let mut frame = 0usize;
        while frame < frames {
            let n = (frames - frame).min(CHUNK_FRAMES);
            let bytes = n * ch * 4;
            // SAFETY: published region; chunk is large enough for `bytes`.
            unsafe {
                let raw = std::slice::from_raw_parts_mut(chunk.as_mut_ptr() as *mut u8, bytes);
                s.copy_out(position, raw);
            }
            if ch == 1 {
                dst[0][frame..frame + n].copy_from_slice(&chunk[..n]);
            } else {
                for i in 0..n {
                    dst[0][frame + i] = chunk[2 * i];
                    dst[1][frame + i] = chunk[2 * i + 1];
                }
            }
            position += bytes as u64;
            frame += n;
        }
        s.read.0.store(r + total, Ordering::Release);
        Some(ReadOutcome::Data(h))
    }

    /// Discards everything currently readable.
    pub fn reset(&mut self) {
        let s = &*self.shared;
        let w = s.write.0.load(Ordering::Acquire);
        s.read.0.store(w, Ordering::Release);
    }
}
