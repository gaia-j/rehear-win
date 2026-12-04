//! WASAPI capture: system audio (process loopback, or endpoint loopback as a fallback)
//! and microphone.
//!
//! The capture thread is the real-time part: it only copies samples into the
//! lock-free ring of the source's pipeline (no allocation, no lock, no disk, no codec).
//! It runs with MMCSS "Pro Audio" priority and polls the stream every
//! [`POLL_INTERVAL_MS`] with a 1 s WASAPI buffer, which means ~10 wake-ups per second
//! instead of the 100 an event-driven 10 ms stream would cost.
//!
//! Timestamps are the `pu64QPCPosition` values returned by
//! `IAudioCaptureClient::GetBuffer` (100 ns units), the common host clock of both sources.

use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;

use rehear_core::pipeline::SourcePipeline;
use rehear_core::ring::{RingProducer, FLAG_DISCONTINUITY, FLAG_HOST_TIME_ESTIMATED};
use rehear_core::SourceKind;
use windows::core::{implement, Interface, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentProcessId, SetEvent, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;

use crate::devices::DeviceEnumerator;
use crate::log;
use crate::util::{error_message, qpc_now_100ns};

/// Poll period of the capture threads.
pub const POLL_INTERVAL_MS: u32 = 100;
/// WASAPI buffer: several poll periods.
const BUFFER_DURATION_HNS: i64 = 10_000_000; // 1 s
const TICKS_PER_SECOND: f64 = 10_000_000.0;
/// Loopback idle handling: after this much time without packets, silence is recorded...
const IDLE_THRESHOLD_TICKS: u64 = 2_000_000; // 200 ms
/// ...up to this long before "now", so a late packet does not overlap the padding.
const IDLE_MARGIN_TICKS: u64 = 1_000_000; // 100 ms

/// Which stream to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Everything the computer plays.
    SystemAudio { allow_process_loopback: bool },
    /// A microphone (`None` = Windows default input).
    Microphone { device_id: Option<String> },
}

/// Why a capture could not start.
#[derive(Debug, Clone)]
pub enum CaptureError {
    /// Windows privacy settings block microphone access for desktop apps.
    AccessDenied,
    /// No device (e.g. no microphone connected).
    NoDevice,
    Failed(String),
}

impl CaptureError {
    pub fn message(&self) -> String {
        match self {
            CaptureError::AccessDenied => "Acesso ao microfone bloqueado nas configurações de privacidade".into(),
            CaptureError::NoDevice => "Nenhum dispositivo disponível".into(),
            CaptureError::Failed(m) => m.clone(),
        }
    }
}

fn classify(e: &windows::core::Error) -> CaptureError {
    let code = e.code();
    if code == E_ACCESSDENIED {
        CaptureError::AccessDenied
    } else if code == HRESULT(0x80070490u32 as i32) /* E_NOTFOUND */ || code == AUDCLNT_E_DEVICE_INVALIDATED {
        CaptureError::NoDevice
    } else {
        CaptureError::Failed(error_message(e))
    }
}

/// Events the capture threads report to the controller.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// The device went away or the stream broke; the controller restarts the source.
    StreamLost { source: &'static str, reason: String },
}

/// What was opened.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub process_loopback: bool,
    pub device_id: Option<String>,
}

/// A running capture thread.
pub struct CaptureHandle {
    stop_event: OwnedEvent,
    thread: Option<JoinHandle<()>>,
    pub info: StreamInfo,
}

impl CaptureHandle {
    /// Stops the thread and waits for it (bounded by the poll interval).
    pub fn stop(mut self) {
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        if self.thread.is_some() {
            unsafe {
                let _ = SetEvent(self.stop_event.0);
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

struct OwnedEvent(HANDLE);
unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}
impl Drop for OwnedEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Sample layout of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleType {
    F32,
    I16,
    I24,
    I32,
}

#[derive(Debug, Clone, Copy)]
struct Format {
    rate: f64,
    channels: usize,
    sample: SampleType,
    block_align: usize,
}

fn float_format(channels: usize) -> WAVEFORMATEXTENSIBLE {
    let block = (channels * 4) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels as u16,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * block as u32,
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: if channels == 1 { 0x4 } else { 0x3 },
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

fn pcm16_format(channels: usize) -> WAVEFORMATEX {
    let block = (channels * 2) as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels as u16,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// Interprets a `WAVEFORMATEX` (possibly extensible).
///
/// # Safety
/// `p` must point to a valid format block.
unsafe fn describe(p: *const WAVEFORMATEX) -> Option<Format> {
    let f = std::ptr::read_unaligned(p);
    let tag = f.wFormatTag as u32;
    let bits = f.wBitsPerSample;
    let float = if tag == WAVE_FORMAT_EXTENSIBLE && f.cbSize >= 22 {
        let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
            false
        } else {
            return None;
        }
    } else if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_PCM {
        false
    } else {
        return None;
    };
    let sample = match (float, bits) {
        (true, 32) => SampleType::F32,
        (false, 16) => SampleType::I16,
        (false, 24) => SampleType::I24,
        (false, 32) => SampleType::I32,
        _ => return None,
    };
    Some(Format { rate: f.nSamplesPerSec as f64, channels: f.nChannels as usize, sample, block_align: f.nBlockAlign as usize })
}

// MARK: - Process loopback activation

// `#[implement]` objects are agile (IAgileObject), as ActivateAudioInterfaceAsync requires.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    done: HANDLE,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(&self, _op: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        unsafe { SetEvent(self.done) }
    }
}

/// Activates an `IAudioClient` that captures every process except this one (Windows 10
/// build 20348+ / Windows 11). Returns an error on older systems.
fn activate_process_loopback() -> windows::core::Result<IAudioClient> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: GetCurrentProcessId(),
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let prop = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: &mut params as *mut _ as *mut u8,
                        },
                    },
                }),
            },
        };
        let done = CreateEventW(None, true, false, PCWSTR::null())?;
        let done_guard = OwnedEvent(done);
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler { done }.into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler)?;
        if WaitForSingleObject(done_guard.0, 5_000) != WAIT_OBJECT_0 {
            return Err(windows::core::Error::from(HRESULT(0x800705B4u32 as i32))); // ERROR_TIMEOUT
        }
        let mut hr = HRESULT(0);
        let mut unknown: Option<windows::core::IUnknown> = None;
        op.GetActivateResult(&mut hr, &mut unknown)?;
        hr.ok()?;
        let unknown = unknown.ok_or_else(|| windows::core::Error::from(HRESULT(0x80004003u32 as i32)))?;
        unknown.cast::<IAudioClient>()
    }
}

// MARK: - Opening streams

struct OpenedStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: Format,
    loopback: bool,
    process_loopback: bool,
    device_id: Option<String>,
}

/// # Safety
/// COM must be initialised on the calling thread.
unsafe fn initialize(client: &IAudioClient, flags: u32, channels: usize, allow_mix_format: bool) -> windows::core::Result<Format> {
    // 1) 48 kHz float with Windows doing any rate/channel conversion.
    let float = float_format(channels);
    let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    let first = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags | convert,
        BUFFER_DURATION_HNS,
        0,
        &float as *const _ as *const WAVEFORMATEX,
        None,
    );
    match first {
        Ok(()) => return Ok(describe(&float as *const _ as *const WAVEFORMATEX).unwrap()),
        Err(e) if e.code() == E_ACCESSDENIED => return Err(e),
        Err(e) => log::warning!("48 kHz float stream refused ({}); trying other formats", error_message(&e)),
    }
    // 2) 48 kHz 16-bit PCM (some process-loopback builds only take PCM).
    let pcm = pcm16_format(channels);
    if client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags | convert, BUFFER_DURATION_HNS, 0, &pcm, None).is_ok() {
        return Ok(describe(&pcm).unwrap());
    }
    if !allow_mix_format {
        return Err(windows::core::Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT));
    }
    // 3) The device mix format, resampled to 48 kHz by rehear-core.
    let mix = client.GetMixFormat()?;
    let format = describe(mix);
    let result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_DURATION_HNS, 0, mix, None);
    CoTaskMemFree(Some(mix as *const _));
    result?;
    format.ok_or_else(|| windows::core::Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT))
}

/// # Safety
/// COM must be initialised on the calling thread.
unsafe fn open(target: &CaptureTarget, devices: &DeviceEnumerator) -> Result<OpenedStream, CaptureError> {
    match target {
        CaptureTarget::SystemAudio { allow_process_loopback } => {
            if *allow_process_loopback {
                log::info!("system: activating process loopback");
                match activate_process_loopback() {
                    Ok(client) => match {
                        log::info!("system: process loopback activated; initializing");
                        initialize(&client, AUDCLNT_STREAMFLAGS_LOOPBACK, 2, false)
                    } {
                        Ok(format) => {
                            let capture: IAudioCaptureClient = client.GetService().map_err(|e| classify(&e))?;
                            return Ok(OpenedStream { client, capture, format, loopback: true, process_loopback: true, device_id: None });
                        }
                        Err(e) => log::warning!("process loopback initialize failed: {}", error_message(&e)),
                    },
                    Err(e) => log::info!("process loopback unavailable ({}); using endpoint loopback", error_message(&e)),
                }
            }
            log::info!("system: opening endpoint loopback");
            let device = devices.default_device(eRender).map_err(|e| classify(&e))?;
            let id = DeviceEnumerator::device_id(&device);
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| classify(&e))?;
            let format = initialize(&client, AUDCLNT_STREAMFLAGS_LOOPBACK, 2, true).map_err(|e| classify(&e))?;
            let capture: IAudioCaptureClient = client.GetService().map_err(|e| classify(&e))?;
            Ok(OpenedStream { client, capture, format, loopback: true, process_loopback: false, device_id: id })
        }
        CaptureTarget::Microphone { device_id } => {
            log::info!("mic: opening {}", device_id.as_deref().unwrap_or("default device"));
            let device = match device_id {
                Some(id) => devices.device(id).map_err(|e| classify(&e))?,
                None => devices.default_device(eCapture).map_err(|e| classify(&e))?,
            };
            let id = DeviceEnumerator::device_id(&device);
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| classify(&e))?;
            let format = initialize(&client, 0, 1, true).map_err(|e| classify(&e))?;
            let capture: IAudioCaptureClient = client.GetService().map_err(|e| classify(&e))?;
            Ok(OpenedStream { client, capture, format, loopback: false, process_loopback: false, device_id: id })
        }
    }
}

/// Opens the stream, begins a pipeline run and starts the capture thread.
/// Must be called on an MTA thread.
pub fn start(
    target: &CaptureTarget,
    devices: &DeviceEnumerator,
    pipeline: Arc<SourcePipeline>,
    events: Sender<CaptureEvent>,
) -> Result<CaptureHandle, CaptureError> {
    let stream = unsafe { open(target, devices)? };
    log::info!("stream opened ({:?}); beginning run", stream.format);
    let kind = pipeline.kind;
    let producer = pipeline.begin_run(stream.format.rate, 0.0).map_err(CaptureError::Failed)?;
    unsafe { stream.client.Start().map_err(|e| classify(&e))? };
    let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| classify(&e))?;
    let stop_event = OwnedEvent(stop);
    let info = StreamInfo {
        process_loopback: stream.process_loopback,
        device_id: stream.device_id.clone(),
    };
    log::info!(
        "{}: capture started ({} Hz, {} ch, {:?}{})",
        kind.id,
        stream.format.rate,
        stream.format.channels,
        stream.format.sample,
        if stream.process_loopback { ", process loopback" } else { "" }
    );
    let worker = Worker { stream: SendStream(stream), producer, kind, stop: stop_event.0, events };
    let thread = std::thread::Builder::new()
        .name(format!("rehear-capture-{}", kind.id))
        .spawn(move || worker.run())
        .map_err(|e| CaptureError::Failed(e.to_string()))?;
    Ok(CaptureHandle { stop_event, thread: Some(thread), info })
}

// MARK: - Capture thread

struct SendStream(OpenedStream);
// SAFETY: the stream objects are created on an MTA thread and then used only by the
// capture thread (also MTA). WASAPI interfaces are free-threaded.
unsafe impl Send for SendStream {}

struct Worker {
    stream: SendStream,
    producer: RingProducer,
    kind: SourceKind,
    stop: HANDLE,
    events: Sender<CaptureEvent>,
}
unsafe impl Send for Worker {}

impl Worker {
    fn run(mut self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut task_index = 0u32;
            let mmcss = AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut task_index).ok();
            if let Err(reason) = self.capture_loop() {
                log::warning!("{}: stream lost: {reason}", self.kind.id);
                let _ = self.events.send(CaptureEvent::StreamLost { source: self.kind.id, reason });
            }
            let _ = self.stream.0.client.Stop();
            if let Some(h) = mmcss {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
            CoUninitialize();
        }
    }

    unsafe fn capture_loop(&mut self) -> Result<(), String> {
        let s = &self.stream.0;
        let format = s.format;
        let rate = format.rate;
        let ticks_per_frame = TICKS_PER_SECOND / rate;
        let mut next_host: Option<u64> = if s.loopback { Some(qpc_now_100ns()) } else { None };
        let mut idle = false;
        loop {
            if WaitForSingleObject(self.stop, POLL_INTERVAL_MS) == WAIT_OBJECT_0 {
                return Ok(());
            }
            let mut got_packet = false;
            loop {
                let size = match s.capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => return Err(error_message(&e)),
                };
                if size == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                if let Err(e) = s.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) {
                    return Err(error_message(&e));
                }
                if frames == 0 {
                    // AUDCLNT_S_BUFFER_EMPTY: nothing to release.
                    break;
                }
                {
                    got_packet = true;
                    let duration = (frames as f64 * ticks_per_frame).round() as u64;
                    let mut record_flags = 0;
                    if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                        record_flags |= FLAG_DISCONTINUITY;
                    }
                    let host = if qpc == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                        record_flags |= FLAG_HOST_TIME_ESTIMATED;
                        next_host.unwrap_or_else(|| qpc_now_100ns().saturating_sub(duration))
                    } else {
                        qpc
                    };
                    // Coming back from loopback idle: bridge the exact gap with silence
                    // so the drift corrector does not have to absorb it slowly.
                    if idle {
                        if let Some(expected) = next_host {
                            if host > expected + 10_000 {
                                let gap = ((host - expected) as f64 / ticks_per_frame).round() as u32;
                                self.producer.write_silence(expected, rate, gap, 0);
                            }
                        }
                        idle = false;
                    }
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        self.producer.write_silence(host, rate, frames, record_flags);
                    } else {
                        let bytes = std::slice::from_raw_parts(data, frames as usize * format.block_align);
                        write_packet(&mut self.producer, host, format, bytes, frames, record_flags);
                    }
                    next_host = Some(host + duration);
                }
                if let Err(e) = s.capture.ReleaseBuffer(frames) {
                    return Err(error_message(&e));
                }
            }
            // Loopback streams deliver nothing while no sound plays: record silence up
            // to shortly before "now" so the buffer keeps covering real time.
            if s.loopback && !got_packet {
                let now = qpc_now_100ns();
                if let Some(expected) = next_host {
                    if now > expected + IDLE_THRESHOLD_TICKS {
                        let end = now - IDLE_MARGIN_TICKS;
                        let frames = ((end - expected) as f64 / ticks_per_frame).floor() as u32;
                        if frames > 0 && self.producer.write_silence(expected, rate, frames, 0) {
                            next_host = Some(expected + (frames as f64 * ticks_per_frame).round() as u64);
                            idle = true;
                        }
                    }
                }
            }
        }
    }
}

/// Copies one WASAPI packet into the ring, converting the sample type and mapping
/// channels (real-time safe: the conversion closure runs inside the ring's copy loop).
fn write_packet(producer: &mut RingProducer, host: u64, format: Format, bytes: &[u8], frames: u32, flags: u32) {
    let in_ch = format.channels.max(1);
    let out_ch = producer.channels();
    let right = if in_ch >= 2 { 1 } else { 0 };
    let read = |frame: usize, ch: usize| -> f32 {
        let i = frame * format.block_align;
        match format.sample {
            SampleType::F32 => {
                let o = i + ch * 4;
                f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
            }
            SampleType::I16 => {
                let o = i + ch * 2;
                i16::from_le_bytes([bytes[o], bytes[o + 1]]) as f32 / 32_768.0
            }
            SampleType::I24 => {
                let o = i + ch * 3;
                (i32::from_le_bytes([0, bytes[o], bytes[o + 1], bytes[o + 2]]) >> 8) as f32 / 8_388_608.0
            }
            SampleType::I32 => {
                let o = i + ch * 4;
                i32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as f32 / 2_147_483_648.0
            }
        }
    };
    producer.write_with(host, format.rate, frames, flags, |f, c| {
        if out_ch == 1 {
            if in_ch >= 2 {
                0.5 * (read(f, 0) + read(f, 1))
            } else {
                read(f, 0)
            }
        } else if c == 0 {
            read(f, 0)
        } else {
            read(f, right)
        }
    });
}
