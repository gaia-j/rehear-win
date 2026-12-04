//! WAV files: 24-bit PCM writer (`WAVE_FORMAT_EXTENSIBLE`, as Microsoft recommends for
//! more than 16 bits) and a small reader used by tests.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{Error, Result};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// KSDATAFORMAT_SUBTYPE_PCM {00000001-0000-0010-8000-00aa00389b71}
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

pub struct WavWriter {
    file: BufWriter<File>,
    channels: usize,
    data_bytes: u64,
    scratch: Vec<u8>,
}

impl WavWriter {
    pub fn create(path: &Path, sample_rate: u32, channels: usize) -> Result<Self> {
        let file = File::create(path).map_err(|e| Error::CannotCreateFile(e.to_string()))?;
        let mut w = Self { file: BufWriter::with_capacity(256 * 1024, file), channels, data_bytes: 0, scratch: Vec::new() };
        w.write_header(sample_rate, 0)?;
        Ok(w)
    }

    fn write_header(&mut self, sample_rate: u32, data_bytes: u32) -> Result<()> {
        let ch = self.channels as u16;
        let block_align = ch * 3;
        let mut h = Vec::with_capacity(68);
        h.extend_from_slice(b"RIFF");
        h.extend_from_slice(&(60u32.wrapping_add(data_bytes)).to_le_bytes());
        h.extend_from_slice(b"WAVE");
        h.extend_from_slice(b"fmt ");
        h.extend_from_slice(&40u32.to_le_bytes());
        h.extend_from_slice(&WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
        h.extend_from_slice(&ch.to_le_bytes());
        h.extend_from_slice(&sample_rate.to_le_bytes());
        h.extend_from_slice(&(sample_rate * block_align as u32).to_le_bytes());
        h.extend_from_slice(&block_align.to_le_bytes());
        h.extend_from_slice(&24u16.to_le_bytes());
        h.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        h.extend_from_slice(&24u16.to_le_bytes()); // wValidBitsPerSample
        let mask: u32 = if ch == 1 { 0x4 } else { 0x3 }; // FRONT_CENTER / FRONT_LEFT|RIGHT
        h.extend_from_slice(&mask.to_le_bytes());
        h.extend_from_slice(&SUBTYPE_PCM);
        h.extend_from_slice(b"data");
        h.extend_from_slice(&data_bytes.to_le_bytes());
        self.file.write_all(&h)?;
        Ok(())
    }

    /// Appends planar samples (values are clamped to [-1, 1]).
    pub fn write(&mut self, planes: &[&[f32]]) -> Result<()> {
        let frames = planes.first().map_or(0, |p| p.len());
        self.scratch.clear();
        self.scratch.reserve(frames * self.channels * 3);
        for i in 0..frames {
            for ch in 0..self.channels {
                let v = planes[ch.min(planes.len() - 1)][i].clamp(-1.0, 1.0);
                let s = (v as f64 * 8_388_607.0).round() as i32;
                let b = s.to_le_bytes();
                self.scratch.extend_from_slice(&b[..3]);
            }
        }
        self.file.write_all(&self.scratch)?;
        self.data_bytes += self.scratch.len() as u64;
        Ok(())
    }

    /// Patches the sizes and closes the file.
    pub fn finish(mut self) -> Result<()> {
        if self.data_bytes > u32::MAX as u64 - 60 {
            return Err(Error::CannotCreateFile("arquivo WAV maior que 4 GB".into()));
        }
        let data = self.data_bytes as u32;
        let pad = data % 2 == 1;
        if pad {
            self.file.write_all(&[0])?;
        }
        self.file.flush()?;
        let mut f = self.file.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        f.seek(SeekFrom::Start(4))?;
        f.write_all(&(60 + data + pad as u32).to_le_bytes())?;
        f.seek(SeekFrom::Start(64))?;
        f.write_all(&data.to_le_bytes())?;
        f.sync_all()?;
        Ok(())
    }
}

/// Decoded WAV content.
#[derive(Debug, Clone)]
pub struct WavData {
    pub sample_rate: u32,
    pub channels: usize,
    pub bits_per_sample: u16,
    pub planes: Vec<Vec<f32>>,
}

/// Reads a PCM (16/24/32-bit) or float WAV file into planar `f32`.
pub fn read_wav(path: &Path) -> Result<WavData> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(Error::Codec("not a WAV file".into()));
    }
    let mut pos = 12;
    let mut fmt: Option<(u16, usize, u32, u16)> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = &bytes[pos + 8..(pos + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            let mut tag = u16::from_le_bytes([body[0], body[1]]);
            let channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            let bits = u16::from_le_bytes([body[14], body[15]]);
            if tag == WAVE_FORMAT_EXTENSIBLE && body.len() >= 26 {
                tag = u16::from_le_bytes([body[24], body[25]]);
            }
            fmt = Some((tag, channels, rate, bits));
        } else if id == b"data" {
            let (tag, channels, rate, bits) = fmt.ok_or_else(|| Error::Codec("missing fmt".into()))?;
            let bps = bits as usize / 8;
            let frames = body.len() / (bps * channels);
            let mut planes = vec![Vec::with_capacity(frames); channels];
            for f in 0..frames {
                for (ch, plane) in planes.iter_mut().enumerate() {
                    let o = (f * channels + ch) * bps;
                    let s = &body[o..o + bps];
                    let v = match (tag, bits) {
                        (WAVE_FORMAT_PCM, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32_768.0,
                        (WAVE_FORMAT_PCM, 24) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0,
                        (WAVE_FORMAT_PCM, 32) => i32::from_le_bytes(s.try_into().unwrap()) as f32 / 2_147_483_648.0,
                        (3, 32) => f32::from_le_bytes(s.try_into().unwrap()),
                        _ => return Err(Error::Codec("unsupported WAV encoding".into())),
                    };
                    plane.push(v);
                }
            }
            return Ok(WavData { sample_rate: rate, channels, bits_per_sample: bits, planes });
        }
        pos += 8 + size + (size & 1);
    }
    Err(Error::Codec("missing data chunk".into()))
}
