//! Codec abstraction.
//!
//! The rolling buffer stores compressed packets. On Windows the codec is the Media
//! Foundation AAC encoder/decoder (in `rehear-windows`); a Linux port would plug Opus
//! in here. The pipeline only relies on:
//!
//! - a fixed number of frames per packet;
//! - a *continuous* encoder per run (segment boundaries add no priming silence);
//! - a cold-started decoder fed from packet `q` produces, after
//!   [`Codec::delay_frames`], the audio of run frame `q * frames_per_packet`
//!   (decoders need a few pre-roll packets to warm up, see `timeline`).
//!
//! [`TestCodec`] implements the same contract without any OS dependency, so the whole
//! buffer / export path is tested with `cargo test` and no hardware.

use std::sync::Arc;

use crate::error::{Error, Result};

/// Continuous encoder of planar `f32` PCM at 48 kHz.
pub trait AudioEncoder: Send {
    /// Encodes `planes` (one slice per channel). `emit` is called once per packet.
    fn encode(&mut self, planes: &[&[f32]], emit: &mut dyn FnMut(&[u8])) -> Result<()>;
    /// Flushes the packets still held by the encoder. The encoder is unusable afterwards.
    fn finish(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<()>;
    /// Codec configuration the decoder needs (e.g. AAC AudioSpecificConfig).
    fn magic_cookie(&self) -> Option<Arc<[u8]>>;
}

/// Decoder of stored packets. A new instance is a cold start.
pub trait AudioDecoder {
    /// Decodes `sizes.len()` packets stored back to back in `data`. `emit` receives
    /// planar PCM (valid only during the call).
    fn decode(&mut self, data: &[u8], sizes: &[u32], emit: &mut dyn FnMut(&[&[f32]])) -> Result<()>;
}

/// A codec family.
pub trait Codec: Send + Sync {
    fn name(&self) -> &str;
    fn frames_per_packet(&self) -> usize;
    /// Frames between a PCM frame entering a fresh encoder and the same frame leaving a
    /// cold-started decoder (measured once with an impulse, see [`measure_delay`]).
    fn delay_frames(&self) -> usize;
    fn new_encoder(&self, channels: usize, bit_rate: u32) -> Result<Box<dyn AudioEncoder>>;
    fn new_decoder(&self, channels: usize, magic_cookie: Option<&[u8]>) -> Result<Box<dyn AudioDecoder>>;
}

/// Measures the end-to-end latency of an encoder/decoder pair with an impulse, exactly
/// like `AACCodec.measureDelay()` in the macOS version. Returns `None` if the result is
/// not plausible.
pub fn measure_delay(
    new_encoder: &dyn Fn() -> Result<Box<dyn AudioEncoder>>,
    new_decoder: &dyn Fn(Option<&[u8]>) -> Result<Box<dyn AudioDecoder>>,
) -> Option<usize> {
    const IMPULSE_FRAME: usize = 20_000;
    const TOTAL_FRAMES: usize = 48_000;
    let mut encoder = new_encoder().ok()?;
    let mut samples = vec![0f32; TOTAL_FRAMES];
    samples[IMPULSE_FRAME] = 0.9;
    let mut data = Vec::new();
    let mut sizes = Vec::new();
    {
        let mut collect = |p: &[u8]| {
            data.extend_from_slice(p);
            sizes.push(p.len() as u32);
        };
        encoder.encode(&[&samples], &mut collect).ok()?;
        encoder.finish(&mut collect).ok()?;
    }
    let cookie = encoder.magic_cookie();
    let mut decoder = new_decoder(cookie.as_deref()).ok()?;
    let mut decoded: Vec<f32> = Vec::with_capacity(TOTAL_FRAMES + 8192);
    decoder
        .decode(&data, &sizes, &mut |pcm: &[&[f32]]| decoded.extend_from_slice(pcm[0]))
        .ok()?;
    let (peak, _) = decoded
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal))?;
    let delay = peak as i64 - IMPULSE_FRAME as i64;
    (0..8192).contains(&delay).then_some(delay as usize)
}

// MARK: - Test codec

/// Lossless stand-in for AAC used by the unit tests (and handy for debugging).
///
/// - packets of `frames_per_packet` frames of little-endian `f32`;
/// - the encoder delays the signal by `delay` frames (like AAC priming);
/// - a cold-started decoder outputs *silence* for its first packet, like an MDCT
///   decoder whose overlap-add state is not warm yet, so pre-roll is required for a
///   correct result when decoding from the middle of the buffer.
#[derive(Debug, Clone)]
pub struct TestCodec {
    pub frames_per_packet: usize,
    pub delay: usize,
}

impl Default for TestCodec {
    fn default() -> Self {
        // Same packet size and a typical AAC-LC delay.
        Self { frames_per_packet: 1024, delay: 2112 }
    }
}

struct TestEncoder {
    channels: usize,
    fpp: usize,
    pending: Vec<f32>, // interleaved
    cookie: Arc<[u8]>,
}

impl TestEncoder {
    fn drain(&mut self, emit: &mut dyn FnMut(&[u8]), pad: bool) {
        let packet_samples = self.fpp * self.channels;
        let mut bytes = Vec::with_capacity(packet_samples * 4);
        let mut offset = 0;
        loop {
            let remaining = self.pending.len().saturating_sub(offset);
            if remaining < packet_samples && !(pad && remaining > 0) {
                break;
            }
            bytes.clear();
            for i in 0..packet_samples {
                let v = self.pending.get(offset + i).copied().unwrap_or(0.0);
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            emit(&bytes);
            offset += packet_samples;
        }
        let consumed = offset.min(self.pending.len());
        self.pending.drain(..consumed);
    }
}

impl AudioEncoder for TestEncoder {
    fn encode(&mut self, planes: &[&[f32]], emit: &mut dyn FnMut(&[u8])) -> Result<()> {
        if planes.len() != self.channels {
            return Err(Error::Codec("channel count".into()));
        }
        let n = planes[0].len();
        self.pending.reserve(n * self.channels);
        for i in 0..n {
            for p in planes {
                self.pending.push(p[i]);
            }
        }
        self.drain(emit, false);
        Ok(())
    }

    fn finish(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<()> {
        self.drain(emit, true);
        Ok(())
    }

    fn magic_cookie(&self) -> Option<Arc<[u8]>> {
        Some(self.cookie.clone())
    }
}

struct TestDecoder {
    channels: usize,
    fpp: usize,
    warm: bool,
    planes: Vec<Vec<f32>>,
}

impl AudioDecoder for TestDecoder {
    fn decode(&mut self, data: &[u8], sizes: &[u32], emit: &mut dyn FnMut(&[&[f32]])) -> Result<()> {
        let mut offset = 0usize;
        for &size in sizes {
            let size = size as usize;
            if size != self.fpp * self.channels * 4 || offset + size > data.len() {
                return Err(Error::Codec("bad test packet".into()));
            }
            let packet = &data[offset..offset + size];
            for (ch, plane) in self.planes.iter_mut().enumerate() {
                plane.clear();
                for f in 0..self.fpp {
                    let i = (f * self.channels + ch) * 4;
                    let v = f32::from_le_bytes(packet[i..i + 4].try_into().unwrap());
                    plane.push(if self.warm { v } else { 0.0 });
                }
            }
            self.warm = true;
            let refs: Vec<&[f32]> = self.planes.iter().map(|p| p.as_slice()).collect();
            emit(&refs);
            offset += size;
        }
        Ok(())
    }
}

impl Codec for TestCodec {
    fn name(&self) -> &str {
        "test-pcm"
    }

    fn frames_per_packet(&self) -> usize {
        self.frames_per_packet
    }

    fn delay_frames(&self) -> usize {
        self.delay
    }

    fn new_encoder(&self, channels: usize, _bit_rate: u32) -> Result<Box<dyn AudioEncoder>> {
        Ok(Box::new(TestEncoder {
            channels,
            fpp: self.frames_per_packet,
            pending: vec![0.0; self.delay * channels],
            cookie: Arc::from(vec![channels as u8].into_boxed_slice()),
        }))
    }

    fn new_decoder(&self, channels: usize, _magic_cookie: Option<&[u8]>) -> Result<Box<dyn AudioDecoder>> {
        Ok(Box::new(TestDecoder {
            channels,
            fpp: self.frames_per_packet,
            warm: false,
            planes: vec![Vec::with_capacity(self.frames_per_packet); channels],
        }))
    }
}
