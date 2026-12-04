//! Media Foundation: AAC encoder/decoder MFTs (raw AAC packets for the rolling buffer)
//! and the M4A writer (`IMFSinkWriter`) used for exports.
//!
//! Threading: every thread that touches these objects is initialised for the MTA
//! (`CoInitializeEx(COINIT_MULTITHREADED)`). The Microsoft AAC MFTs use the "Both"
//! threading model, so an encoder created on the control thread can be driven by the
//! processing thread. The wrappers below are `Send` for that reason only; they are
//! never used by two threads at once.

use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::Arc;

use rehear_core::codec::{measure_delay, AudioDecoder, AudioEncoder, Codec};
use rehear_core::constants::SAMPLE_RATE_HZ;
use rehear_core::export::{wav_sink, AudioFileSink, ExportFormat, SinkFactory};
use rehear_core::{Error, Result};
use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

use crate::log;
use crate::util::path_to_wide;

const FRAMES_PER_PACKET: usize = 1024;
/// 100 ns units per frame at 48 kHz.
const HNS_PER_SECOND: i64 = 10_000_000;

fn codec_err(context: &str, e: windows::core::Error) -> Error {
    Error::Codec(format!("{context}: {}", crate::util::error_message(&e)))
}

/// `MFStartup` with `MFSTARTUP_LITE` (no socket library: nothing here uses the network).
pub fn startup() -> windows::core::Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
}

pub fn shutdown() {
    unsafe {
        let _ = MFShutdown();
    }
}

fn audio_type(subtype: &GUID, channels: usize, bits: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE_HZ)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)?;
        if bits > 0 {
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits)?;
        }
        Ok(t)
    }
}

fn pcm16_type(channels: usize) -> windows::core::Result<IMFMediaType> {
    let t = audio_type(&MFAudioFormat_PCM, channels, 16)?;
    unsafe {
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels as u32 * 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SAMPLE_RATE_HZ * channels as u32 * 2)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    }
    Ok(t)
}

/// Raw AAC-LC output type. The Microsoft encoder accepts 96, 128, 160 and 192 kbit/s
/// (12000 / 16000 / 20000 / 24000 bytes per second).
fn aac_type(channels: usize, bit_rate: u32) -> windows::core::Result<IMFMediaType> {
    let t = audio_type(&MFAudioFormat_AAC, channels, 16)?;
    let bytes = match bit_rate {
        0..=111_999 => 12_000,
        112_000..=143_999 => 16_000,
        144_000..=175_999 => 20_000,
        _ => 24_000,
    };
    unsafe {
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
        // 0 = raw AAC (no ADTS headers); 0x29 = AAC profile, level 2.
        t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
    }
    Ok(t)
}

fn get_blob(attributes: &IMFMediaType, key: &GUID) -> Option<Vec<u8>> {
    unsafe {
        let size = attributes.GetBlobSize(key).ok()?;
        let mut buf = vec![0u8; size as usize];
        attributes.GetBlob(key, &mut buf, None).ok()?;
        Some(buf)
    }
}

/// Creates an MFT by CLSID, falling back to `MFTEnumEx` for the category.
fn create_transform(clsid: &GUID, category: GUID, input: &GUID, output: &GUID) -> windows::core::Result<IMFTransform> {
    unsafe {
        if let Ok(t) = CoCreateInstance::<_, IMFTransform>(clsid, None, CLSCTX_INPROC_SERVER) {
            return Ok(t);
        }
        let in_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: *input };
        let out_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: *output };
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            category,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&in_info),
            Some(&out_info),
            &mut activates,
            &mut count,
        )?;
        let list = std::slice::from_raw_parts_mut(activates, count as usize);
        let mut result = Err(windows::core::Error::from(MF_E_TOPO_CODEC_NOT_FOUND));
        for a in list.iter_mut() {
            if let Some(activate) = a.take() {
                if result.is_err() {
                    result = activate.ActivateObject::<IMFTransform>();
                }
            }
        }
        CoTaskMemFree(Some(activates as *const _));
        result
    }
}

/// Reusable output sample for MFTs that do not allocate their own.
struct OutputSlot {
    /// Subtype negotiated at creation; kept across stream changes.
    subtype: GUID,
    provides_samples: bool,
    sample: Option<IMFSample>,
    buffer: Option<IMFMediaBuffer>,
}

impl OutputSlot {
    fn new(mft: &IMFTransform) -> windows::core::Result<Self> {
        unsafe {
            let info = mft.GetOutputStreamInfo(0)?;
            let subtype = mft.GetOutputCurrentType(0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).unwrap_or_default();
            let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            if provides {
                return Ok(Self { subtype, provides_samples: true, sample: None, buffer: None });
            }
            let size = info.cbSize.max(64 * 1024);
            let buffer = MFCreateMemoryBuffer(size)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            Ok(Self { subtype, provides_samples: false, sample: Some(sample), buffer: Some(buffer) })
        }
    }
}

/// Pulls every available output sample out of `mft`, calling `emit` with its bytes.
/// Returns `Ok(())` when the MFT needs more input.
fn drain_output(mft: &IMFTransform, slot: &mut OutputSlot, emit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
    loop {
        if let Some(b) = &slot.buffer {
            unsafe { b.SetCurrentLength(0).map_err(|e| codec_err("SetCurrentLength", e))? };
        }
        let mut out = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(if slot.provides_samples { None } else { slot.sample.clone() }),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let result = unsafe { mft.ProcessOutput(0, &mut out, &mut status) };
        let sample = unsafe { ManuallyDrop::take(&mut out[0].pSample) };
        let _events = unsafe { ManuallyDrop::take(&mut out[0].pEvents) };
        match result {
            Ok(()) => {
                // Success without a sample: nothing more to collect for now.
                let Some(sample) = sample else { return Ok(()) };
                unsafe {
                    let buffer = sample.ConvertToContiguousBuffer().map_err(|e| codec_err("ConvertToContiguousBuffer", e))?;
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut len = 0u32;
                    buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| codec_err("Lock", e))?;
                    let bytes = std::slice::from_raw_parts(ptr, len as usize);
                    let r = if len > 0 { emit(bytes) } else { Ok(()) };
                    let _ = buffer.Unlock();
                    r?;
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // Re-select an output type with the same subtype (float stays float).
                unsafe {
                    let mut chosen = None;
                    let mut i = 0;
                    while let Ok(t) = mft.GetOutputAvailableType(0, i) {
                        i += 1;
                        if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(slot.subtype) {
                            chosen = Some(t);
                            break;
                        }
                    }
                    let t = chosen.ok_or_else(|| Error::Codec("formato de saída mudou".into()))?;
                    mft.SetOutputType(0, &t, 0).map_err(|e| codec_err("SetOutputType", e))?;
                }
                *slot = OutputSlot::new(mft).map_err(|e| codec_err("GetOutputStreamInfo", e))?;
            }
            Err(e) => return Err(codec_err("ProcessOutput", e)),
        }
    }
}

fn make_input_sample(bytes: &[u8], time: i64, duration: i64) -> windows::core::Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len().max(1) as u32)?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

fn feed(mft: &IMFTransform, sample: &IMFSample, slot: &mut OutputSlot, emit: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
    loop {
        match unsafe { mft.ProcessInput(0, sample, 0) } {
            Ok(()) => return drain_output(mft, slot, emit),
            Err(e) if e.code() == MF_E_NOTACCEPTING => drain_output(mft, slot, emit)?,
            Err(e) => return Err(codec_err("ProcessInput", e)),
        }
    }
}

fn to_pcm16_interleaved(planes: &[&[f32]], channels: usize, out: &mut Vec<u8>) {
    let frames = planes.first().map_or(0, |p| p.len());
    out.clear();
    out.reserve(frames * channels * 2);
    for i in 0..frames {
        for ch in 0..channels {
            let v = planes[ch.min(planes.len() - 1)][i].clamp(-1.0, 1.0);
            let s = (v * 32_767.0).round() as i16;
            out.extend_from_slice(&s.to_le_bytes());
        }
    }
}

// MARK: - Encoder

pub struct MfAacEncoder {
    mft: IMFTransform,
    slot: OutputSlot,
    channels: usize,
    cookie: Option<Arc<[u8]>>,
    time: i64,
    frames_in: i64,
    scratch: Vec<u8>,
    finished: bool,
}

// SAFETY: see the module documentation (MTA, one user at a time).
unsafe impl Send for MfAacEncoder {}

impl MfAacEncoder {
    pub fn new(channels: usize, bit_rate: u32) -> Result<Self> {
        unsafe {
            let mft = create_transform(&AACMFTEncoder, MFT_CATEGORY_AUDIO_ENCODER, &MFAudioFormat_PCM, &MFAudioFormat_AAC)
                .map_err(|e| codec_err("criar codificador AAC", e))?;
            let output = aac_type(channels, bit_rate).map_err(|e| codec_err("tipo AAC", e))?;
            let input = pcm16_type(channels).map_err(|e| codec_err("tipo PCM", e))?;
            // The AAC encoder wants the output type first; try the other order if not.
            if mft.SetOutputType(0, &output, 0).is_ok() {
                mft.SetInputType(0, &input, 0).map_err(|e| codec_err("SetInputType", e))?;
            } else {
                mft.SetInputType(0, &input, 0).map_err(|e| codec_err("SetInputType", e))?;
                mft.SetOutputType(0, &output, 0).map_err(|e| codec_err("SetOutputType", e))?;
            }
            let cookie = mft
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|t| get_blob(&t, &MF_MT_USER_DATA))
                .map(|v| Arc::from(v.into_boxed_slice()));
            let slot = OutputSlot::new(&mft).map_err(|e| codec_err("GetOutputStreamInfo", e))?;
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Ok(Self { mft, slot, channels, cookie, time: 0, frames_in: 0, scratch: Vec::new(), finished: false })
        }
    }
}

impl AudioEncoder for MfAacEncoder {
    fn encode(&mut self, planes: &[&[f32]], emit: &mut dyn FnMut(&[u8])) -> Result<()> {
        if self.finished {
            return Err(Error::Codec("encoder finished".into()));
        }
        let frames = planes.first().map_or(0, |p| p.len());
        if frames == 0 {
            return Ok(());
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        to_pcm16_interleaved(planes, self.channels, &mut scratch);
        let duration = frames as i64 * HNS_PER_SECOND / SAMPLE_RATE_HZ as i64;
        let sample = make_input_sample(&scratch, self.time, duration).map_err(|e| codec_err("amostra", e));
        self.scratch = scratch;
        let sample = sample?;
        self.time += duration;
        self.frames_in += frames as i64;
        // Each output sample of the Microsoft AAC encoder is one raw AAC access unit
        // (1024 frames), which is exactly one stored packet.
        feed(&self.mft, &sample, &mut self.slot, &mut |bytes| {
            emit(bytes);
            Ok(())
        })
    }

    fn finish(&mut self, emit: &mut dyn FnMut(&[u8])) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| codec_err("drain", e))?;
        }
        drain_output(&self.mft, &mut self.slot, &mut |bytes| {
            emit(bytes);
            Ok(())
        })
    }

    fn magic_cookie(&self) -> Option<Arc<[u8]>> {
        self.cookie.clone()
    }
}

// MARK: - Decoder

enum SampleFormat {
    Float,
    Pcm16,
}

pub struct MfAacDecoder {
    mft: IMFTransform,
    slot: OutputSlot,
    channels: usize,
    /// Channels the decoder actually outputs (the Microsoft decoder may upmix mono to
    /// stereo); mapped to `channels` when emitting.
    out_channels: usize,
    format: SampleFormat,
    time: i64,
    planes: Vec<Vec<f32>>,
}

impl MfAacDecoder {
    pub fn new(channels: usize, cookie: Option<&[u8]>) -> Result<Self> {
        unsafe {
            let mft = create_transform(&CLSID_MSAACDecMFT, MFT_CATEGORY_AUDIO_DECODER, &MFAudioFormat_AAC, &MFAudioFormat_Float)
                .map_err(|e| codec_err("criar decodificador AAC", e))?;
            let input = audio_type(&MFAudioFormat_AAC, channels, 16).map_err(|e| codec_err("tipo AAC", e))?;
            input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| codec_err("payload", e))?;
            input.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29).map_err(|e| codec_err("profile", e))?;
            if let Some(c) = cookie {
                input.SetBlob(&MF_MT_USER_DATA, c).map_err(|e| codec_err("MF_MT_USER_DATA", e))?;
            }
            mft.SetInputType(0, &input, 0).map_err(|e| codec_err("SetInputType", e))?;

            // Prefer 32-bit float with the same channel count; accept any channel count
            // (mono is often offered only as stereo) and 16-bit PCM as fallbacks.
            let mut best: Option<(u32, IMFMediaType, SampleFormat, usize)> = None;
            let mut index = 0;
            while let Ok(t) = mft.GetOutputAvailableType(0, index) {
                index += 1;
                let subtype = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                let ch = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0) as usize;
                let bits = t.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0);
                let format = if subtype == MFAudioFormat_Float && bits == 32 {
                    SampleFormat::Float
                } else if subtype == MFAudioFormat_PCM && bits == 16 {
                    SampleFormat::Pcm16
                } else {
                    continue;
                };
                if ch == 0 {
                    continue;
                }
                let score = (ch == channels) as u32 * 2 + matches!(format, SampleFormat::Float) as u32;
                if best.as_ref().map_or(true, |b| score > b.0) {
                    best = Some((score, t, format, ch));
                }
            }
            let (_, output, format, out_channels) = best.ok_or_else(|| Error::Codec("decodificador AAC sem saída PCM".into()))?;
            log::info!("AAC decoder: {channels} ch in, {out_channels} ch out, {}", if matches!(format, SampleFormat::Float) { "float" } else { "pcm16" });
            mft.SetOutputType(0, &output, 0).map_err(|e| codec_err("SetOutputType", e))?;
            let slot = OutputSlot::new(&mft).map_err(|e| codec_err("GetOutputStreamInfo", e))?;
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            Ok(Self { mft, slot, channels, out_channels, format, time: 0, planes: vec![Vec::new(); channels] })
        }
    }
}

impl AudioDecoder for MfAacDecoder {
    fn decode(&mut self, data: &[u8], sizes: &[u32], emit: &mut dyn FnMut(&[&[f32]])) -> Result<()> {
        let duration = FRAMES_PER_PACKET as i64 * HNS_PER_SECOND / SAMPLE_RATE_HZ as i64;
        let mut offset = 0usize;
        let channels = self.channels;
        let out_channels = self.out_channels;
        for &size in sizes {
            let size = size as usize;
            if offset + size > data.len() {
                return Err(Error::Codec("pacote AAC truncado".into()));
            }
            let sample = make_input_sample(&data[offset..offset + size], self.time, duration).map_err(|e| codec_err("amostra", e))?;
            offset += size;
            self.time += duration;
            let planes = &mut self.planes;
            let format = &self.format;
            feed(&self.mft, &sample, &mut self.slot, &mut |bytes| {
                let bps = match format {
                    SampleFormat::Float => 4,
                    SampleFormat::Pcm16 => 2,
                };
                let frames = bytes.len() / (bps * out_channels);
                for p in planes.iter_mut() {
                    p.clear();
                }
                let read = |f: usize, c: usize| -> f32 {
                    let o = (f * out_channels + c) * bps;
                    match format {
                        SampleFormat::Float => f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]),
                        SampleFormat::Pcm16 => i16::from_le_bytes([bytes[o], bytes[o + 1]]) as f32 / 32_768.0,
                    }
                };
                for f in 0..frames {
                    for (ch, plane) in planes.iter_mut().enumerate() {
                        let v = if channels == 1 && out_channels >= 2 {
                            // Upmixed mono: both channels carry the same signal.
                            read(f, 0)
                        } else {
                            read(f, ch.min(out_channels - 1))
                        };
                        plane.push(v);
                    }
                }
                let refs: Vec<&[f32]> = planes.iter().map(|p| p.as_slice()).collect();
                emit(&refs);
                Ok(())
            })?;
        }
        Ok(())
    }
}

// MARK: - Codec

/// The Media Foundation AAC-LC codec, with its end-to-end delay measured once.
pub struct MfAacCodec {
    delay: usize,
}

impl MfAacCodec {
    /// Measures the encoder + decoder latency with an impulse (like
    /// `AACCodec.codecDelayFrames` on macOS). Must run on an MTA thread after
    /// [`startup`].
    pub fn new() -> Result<Self> {
        // Fail early with a useful message if the MFTs are missing (e.g. Windows "N"
        // editions without the Media Feature Pack).
        let probe = MfAacEncoder::new(1, 96_000)?;
        drop(MfAacDecoder::new(1, probe.magic_cookie().as_deref())?);
        drop(probe);
        let delay = measure_delay(
            &|| Ok(Box::new(MfAacEncoder::new(1, 96_000)?) as Box<dyn AudioEncoder>),
            &|cookie| Ok(Box::new(MfAacDecoder::new(1, cookie)?) as Box<dyn AudioDecoder>),
        );
        let delay = match delay {
            Some(d) => d,
            None => {
                log::warning!("could not measure the AAC codec delay; assuming 2112 frames");
                2112
            }
        };
        log::info!("Media Foundation AAC codec delay: {delay} frames");
        Ok(Self { delay })
    }
}

impl Codec for MfAacCodec {
    fn name(&self) -> &str {
        "Media Foundation AAC-LC"
    }

    fn frames_per_packet(&self) -> usize {
        FRAMES_PER_PACKET
    }

    fn delay_frames(&self) -> usize {
        self.delay
    }

    fn new_encoder(&self, channels: usize, bit_rate: u32) -> Result<Box<dyn AudioEncoder>> {
        Ok(Box::new(MfAacEncoder::new(channels, bit_rate)?))
    }

    fn new_decoder(&self, channels: usize, magic_cookie: Option<&[u8]>) -> Result<Box<dyn AudioDecoder>> {
        Ok(Box::new(MfAacDecoder::new(channels, magic_cookie)?))
    }
}

// MARK: - M4A writer

pub struct M4aSink {
    writer: IMFSinkWriter,
    stream: u32,
    channels: usize,
    time: i64,
    frames: i64,
    scratch: Vec<u8>,
}

impl M4aSink {
    pub fn create(path: &Path, channels: usize, bit_rate: u32) -> Result<Self> {
        let err = |c: &str, e: windows::core::Error| Error::CannotCreateFile(format!("{c}: {}", crate::util::error_message(&e)));
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 2).map_err(|e| err("MFCreateAttributes", e))?;
            let attributes = attributes.ok_or_else(|| Error::CannotCreateFile("MFCreateAttributes".into()))?;
            attributes
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                .map_err(|e| err("container", e))?;
            let wide = path_to_wide(path);
            let writer = MFCreateSinkWriterFromURL(wide.pcwstr(), None, &attributes).map_err(|e| err("MFCreateSinkWriterFromURL", e))?;
            let out = aac_type(channels, bit_rate).map_err(|e| err("tipo AAC", e))?;
            let stream = writer.AddStream(&out).map_err(|e| err("AddStream", e))?;
            let input = pcm16_type(channels).map_err(|e| err("tipo PCM", e))?;
            writer.SetInputMediaType(stream, &input, None).map_err(|e| err("SetInputMediaType", e))?;
            writer.BeginWriting().map_err(|e| err("BeginWriting", e))?;
            Ok(Self { writer, stream, channels, time: 0, frames: 0, scratch: Vec::new() })
        }
    }
}

impl AudioFileSink for M4aSink {
    fn write(&mut self, planes: &[&[f32]]) -> Result<()> {
        let frames = planes.first().map_or(0, |p| p.len());
        if frames == 0 {
            return Ok(());
        }
        to_pcm16_interleaved(planes, self.channels, &mut self.scratch);
        // Exact timestamps from the frame count (no accumulated rounding).
        let start = self.frames * HNS_PER_SECOND / SAMPLE_RATE_HZ as i64;
        self.frames += frames as i64;
        let end = self.frames * HNS_PER_SECOND / SAMPLE_RATE_HZ as i64;
        self.time = end;
        let sample = make_input_sample(&self.scratch, start, end - start).map_err(|e| Error::CannotCreateFile(crate::util::error_message(&e)))?;
        unsafe { self.writer.WriteSample(self.stream, &sample) }.map_err(|e| Error::CannotCreateFile(format!("WriteSample: {}", crate::util::error_message(&e))))
    }

    fn finish(self: Box<Self>) -> Result<()> {
        unsafe { self.writer.Finalize() }.map_err(|e| Error::CannotCreateFile(format!("Finalize: {}", crate::util::error_message(&e))))
    }
}

/// WAV from the core, M4A through Media Foundation.
pub struct MfSinks;

impl SinkFactory for MfSinks {
    fn create(&self, format: ExportFormat, path: &Path, channels: usize, bit_rate: u32) -> Result<Box<dyn AudioFileSink>> {
        match format {
            ExportFormat::Wav => wav_sink(path, channels),
            ExportFormat::M4a => Ok(Box::new(M4aSink::create(path, channels, bit_rate)?)),
        }
    }
}

// MARK: - Tests (run on Windows: `cargo test -p rehear-windows`)

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rehear_core::codec::Codec;
    use rehear_core::export::{ExportContent, ExportFormat, ExportRange, ExportRequest, Exporter};
    use rehear_core::pipeline::{DiskWriter, SourcePipeline};
    use rehear_core::segment::StorageMode;
    use rehear_core::{HostClock, SourceKind};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    use super::*;

    fn init() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        startup().expect("MFStartup");
    }

    fn temp_dir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("rehear-win-tests-{}", rehear_core::util::random_uuid()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn codec_delay_is_measured() {
        init();
        let codec = match MfAacCodec::new() {
            Ok(c) => c,
            Err(e) => panic!("MfAacCodec::new failed: {e}"),
        };
        let d = codec.delay_frames();
        println!("Media Foundation AAC delay: {d} frames");
        // 0 is valid: the Microsoft encoder/decoder pair compensates the AAC priming
        // itself (AVAudioConverter on macOS reports ~2112). What matters is that the
        // value is consistent, which the alignment test below checks end to end.
        assert!(d < 8192, "implausible delay {d}");
    }

    #[test]
    fn encoder_emits_one_packet_per_1024_frames_and_round_trips() {
        init();
        let mut encoder = MfAacEncoder::new(2, 192_000).unwrap();
        let n = 48_000 * 3;
        let l: Vec<f32> = (0..n).map(|i| 0.5 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin()).collect();
        let mut data = Vec::new();
        let mut sizes = Vec::new();
        for chunk in (0..n).step_by(4800) {
            let end = (chunk + 4800).min(n);
            encoder
                .encode(&[&l[chunk..end], &l[chunk..end]], &mut |p| {
                    data.extend_from_slice(p);
                    sizes.push(p.len() as u32);
                })
                .unwrap();
        }
        encoder.finish(&mut |p| {
            data.extend_from_slice(p);
            sizes.push(p.len() as u32);
        })
        .unwrap();
        // 3 s = 140.6 packets of 1024 frames, plus the codec's priming / flush packets.
        assert!(sizes.len() >= 141 && sizes.len() <= 150, "{} packets", sizes.len());
        assert!(sizes.iter().all(|&s| s > 0 && s < 768 * 2 * 2), "AAC packet sizes");
        let mut decoder = MfAacDecoder::new(2, encoder.magic_cookie().as_deref()).unwrap();
        // Mono must work too (the decoder may only offer stereo output for it).
        let mut mono = MfAacEncoder::new(1, 96_000).unwrap();
        let mut mono_data = Vec::new();
        let mut mono_sizes = Vec::new();
        mono.encode(&[&l[..48_000]], &mut |p| {
            mono_data.extend_from_slice(p);
            mono_sizes.push(p.len() as u32);
        })
        .unwrap();
        let mut mono_out = Vec::new();
        MfAacDecoder::new(1, mono.magic_cookie().as_deref())
            .unwrap()
            .decode(&mono_data, &mono_sizes, &mut |pcm| {
                assert_eq!(pcm.len(), 1);
                mono_out.extend_from_slice(pcm[0]);
            })
            .unwrap();
        assert!(mono_out.len() > 30_000, "mono decoded {} frames", mono_out.len());
        let mut out = Vec::new();
        decoder.decode(&data, &sizes, &mut |pcm| out.extend_from_slice(pcm[0])).unwrap();
        let body = &out[10_000..out.len().min(n) - 10_000];
        let rms = (body.iter().map(|v| v * v).sum::<f32>() / body.len() as f32).sqrt();
        assert!((rms - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {rms}");
    }

    fn feed(pipeline: &SourcePipeline, seconds: f64, start_host: u64, click: Option<usize>) {
        let mut ring = pipeline.begin_run(48_000.0, 0.0).unwrap();
        let channels = pipeline.kind.channels;
        let total = (seconds * 48_000.0) as usize;
        let mut done = 0;
        while done < total {
            let n = 480.min(total - done);
            let mut planes = vec![vec![0f32; n]; channels];
            if let Some(c) = click {
                if c >= done && c < done + n {
                    for p in planes.iter_mut() {
                        p[c - done] = 0.9;
                    }
                }
            }
            let host = start_host + (done as u64 * 10_000_000 / 48_000);
            let refs: Vec<&[f32]> = planes.iter().map(|p| p.as_slice()).collect();
            assert!(ring.write_planar(host, 48_000.0, &refs, 0));
            done += n;
            if done % 48_000 == 0 {
                pipeline.process_pending();
            }
        }
        pipeline.process_pending();
    }

    #[test]
    fn real_aac_buffer_keeps_sample_accurate_timing_and_writes_m4a() {
        init();
        let codec: Arc<dyn Codec> = Arc::new(MfAacCodec::new().unwrap());
        let clock = HostClock::HUNDRED_NANOSECONDS;
        let writer = DiskWriter::new();
        let mk = |kind| SourcePipeline::new(kind, clock, codec.clone(), 120.0, StorageMode::Memory, None, writer.clone());
        let system = mk(SourceKind::SYSTEM);
        let mic = mk(SourceKind::MICROPHONE);
        // Clicks at the same host time (t = 13.25 s) in both sources; mic starts 0.37 s later.
        let t0 = 10_000_000u64;
        let click_host = t0 + 132_500_000;
        feed(&system, 25.0, t0, Some(((click_host - t0) * 48_000 / 10_000_000) as usize));
        let mic_start = t0 + 3_700_000;
        feed(&mic, 25.0, mic_start, Some(((click_host - mic_start) * 48_000 / 10_000_000) as usize));

        let dir = temp_dir();
        let wav = ExportRequest::new(ExportRange::All, ExportFormat::Wav, ExportContent::Separate, 3600.0, &dir, "sync");
        let result = Exporter::export(&system.snapshot(), &mic.snapshot(), &wav, &clock, &*codec, &MfSinks).unwrap();
        let window_start = system.snapshot()[0].start_host(&clock).min(mic.snapshot()[0].start_host(&clock));
        let expected = ((click_host - window_start) as f64 / 10_000_000.0 * 48_000.0).round() as i64;
        for f in &result.files {
            let samples = &rehear_core::wav::read_wav(f).unwrap().planes[0];
            let (peak, _) = samples.iter().enumerate().fold((0, 0f32), |b, (i, v)| if v.abs() > b.1 { (i, v.abs()) } else { b });
            assert!((peak as i64 - expected).abs() <= 48, "{}: peak {peak} expected {expected}", f.display());
        }

        let m4a = ExportRequest::new(ExportRange::Last(10.0), ExportFormat::M4a, ExportContent::Both, 3600.0, &dir, "m4a");
        let result = Exporter::export(&system.snapshot(), &mic.snapshot(), &m4a, &clock, &*codec, &MfSinks).unwrap();
        assert_eq!(result.files.len(), 3);
        for f in &result.files {
            assert_eq!(f.extension().unwrap(), "m4a");
            let frames = decoded_frames(f);
            assert!((frames as f64 / 48_000.0 - 10.0).abs() < 0.1, "{}: {frames} frames", f.display());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Decodes an audio file with `IMFSourceReader` and counts PCM frames.
    fn decoded_frames(path: &std::path::Path) -> usize {
        unsafe {
            let url = path_to_wide(path);
            let reader = MFCreateSourceReaderFromURL(url.pcwstr(), None).unwrap();
            let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
            let pcm = audio_type(&MFAudioFormat_Float, 2, 32).unwrap();
            let _ = pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 0);
            let t = MFCreateMediaType().unwrap();
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).unwrap();
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).unwrap();
            reader.SetCurrentMediaType(stream, None, &t).unwrap();
            let out = reader.GetCurrentMediaType(stream).unwrap();
            let channels = out.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap() as usize;
            let mut frames = 0;
            loop {
                let mut flags = 0u32;
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)).unwrap();
                if let Some(s) = sample {
                    let b = s.ConvertToContiguousBuffer().unwrap();
                    frames += b.GetCurrentLength().unwrap() as usize / (4 * channels);
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
            frames
        }
    }
}
