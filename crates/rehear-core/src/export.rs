//! Builds export files from immutable segment snapshots.
//!
//! Runs on its own thread and never touches the capture pipelines, so exporting never
//! interrupts capture. The container writer is pluggable ([`SinkFactory`]): the core
//! writes WAV itself; `rehear-windows` adds M4A through Media Foundation's
//! `IMFSinkWriter`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clock::HostClock;
use crate::codec::Codec;
use crate::constants::{SourceKind, SAMPLE_RATE, SAMPLE_RATE_HZ};
use crate::error::{Error, Result};
use crate::limiter::Limiter;
use crate::segment::Segment;
use crate::timeline::TimelineReader;
use crate::util::random_uuid;
use crate::wav::WavWriter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    #[default]
    M4a,
    Wav,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 2] = [ExportFormat::M4a, ExportFormat::Wav];

    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::M4a => "m4a",
            ExportFormat::Wav => "wav",
        }
    }

    pub fn id(self) -> &'static str {
        self.extension()
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ExportFormat::M4a => "M4A (AAC)",
            ExportFormat::Wav => "WAV (PCM 24 bits)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportContent {
    #[default]
    Mixed,
    Separate,
    Both,
}

impl ExportContent {
    pub const ALL: [ExportContent; 3] = [ExportContent::Mixed, ExportContent::Separate, ExportContent::Both];

    pub fn id(self) -> &'static str {
        match self {
            ExportContent::Mixed => "mixed",
            ExportContent::Separate => "separate",
            ExportContent::Both => "both",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ExportContent::Mixed => "Mixado",
            ExportContent::Separate => "Fontes separadas",
            ExportContent::Both => "Mixado + separadas",
        }
    }

    pub fn includes_mix(self) -> bool {
        self != ExportContent::Separate
    }

    pub fn includes_separate(self) -> bool {
        self != ExportContent::Mixed
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExportRange {
    Last(f64),
    All,
}

impl ExportRange {
    pub const PRESETS: [ExportRange; 4] =
        [ExportRange::Last(30.0), ExportRange::Last(60.0), ExportRange::Last(300.0), ExportRange::All];

    pub fn display_name(self) -> String {
        match self {
            ExportRange::All => "Todo o buffer".into(),
            ExportRange::Last(s) if s < 60.0 => format!("Últimos {} s", s as i64),
            ExportRange::Last(s) => {
                let m = (s / 60.0) as i64;
                if m == 1 {
                    "Último 1 min".into()
                } else {
                    format!("Últimos {m} min")
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub range: ExportRange,
    pub format: ExportFormat,
    pub content: ExportContent,
    pub system_gain: f32,
    pub microphone_gain: f32,
    /// Configured buffer length; `All` exports at most this much.
    pub buffer_seconds: f64,
    pub destination: PathBuf,
    pub base_name: String,
    /// Audio before this host time is never exported (already saved and discarded).
    pub not_before: Option<u64>,
}

impl ExportRequest {
    pub fn new(range: ExportRange, format: ExportFormat, content: ExportContent, buffer_seconds: f64, destination: impl Into<PathBuf>, base_name: impl Into<String>) -> Self {
        Self {
            range,
            format,
            content,
            system_gain: 1.0,
            microphone_gain: 1.0,
            buffer_seconds,
            destination: destination.into(),
            base_name: base_name.into(),
            not_before: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub files: Vec<PathBuf>,
    pub duration: f64,
    /// Host time of the end of the exported window.
    pub window_end: u64,
}

/// An audio file being written (planar 48 kHz `f32` in, already limited to [-1, 1]).
pub trait AudioFileSink {
    fn write(&mut self, planes: &[&[f32]]) -> Result<()>;
    fn finish(self: Box<Self>) -> Result<()>;
}

/// Creates file sinks for a format.
pub trait SinkFactory: Sync {
    fn create(&self, format: ExportFormat, path: &Path, channels: usize, bit_rate: u32) -> Result<Box<dyn AudioFileSink>>;
}

struct WavSink(WavWriter);

impl AudioFileSink for WavSink {
    fn write(&mut self, planes: &[&[f32]]) -> Result<()> {
        self.0.write(planes)
    }
    fn finish(self: Box<Self>) -> Result<()> {
        self.0.finish()
    }
}

/// Writes WAV only; M4A needs a platform encoder.
pub struct WavOnlySinks;

impl SinkFactory for WavOnlySinks {
    fn create(&self, format: ExportFormat, path: &Path, channels: usize, _bit_rate: u32) -> Result<Box<dyn AudioFileSink>> {
        match format {
            ExportFormat::Wav => Ok(Box::new(WavSink(WavWriter::create(path, SAMPLE_RATE_HZ, channels)?))),
            ExportFormat::M4a => Err(Error::Unsupported("M4A".into())),
        }
    }
}

/// Creates a WAV sink (for platform factories that handle the other formats).
pub fn wav_sink(path: &Path, channels: usize) -> Result<Box<dyn AudioFileSink>> {
    Ok(Box::new(WavSink(WavWriter::create(path, SAMPLE_RATE_HZ, channels)?)))
}

pub const BLOCK_FRAMES: usize = 65_536;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    Mix,
    System,
    Microphone,
}

impl OutputKind {
    fn suffix(self) -> &'static str {
        match self {
            OutputKind::Mix => "Mix",
            OutputKind::System => "Sistema",
            OutputKind::Microphone => "Microfone",
        }
    }
}

struct Output {
    kind: OutputKind,
    sink: Option<Box<dyn AudioFileSink>>,
    buffer: Vec<Vec<f32>>,
    limiter: Limiter,
    temporary: PathBuf,
    destination: PathBuf,
    name: String,
    ext: &'static str,
}

impl Output {
    fn new(kind: OutputKind, channels: usize, request: &ExportRequest, sinks: &dyn SinkFactory) -> Result<Self> {
        std::fs::create_dir_all(&request.destination).map_err(|e| Error::CannotCreateFile(e.to_string()))?;
        let ext = request.format.extension();
        let temporary = request.destination.join(format!(".rehear-{}.{ext}", random_uuid()));
        let bit_rate = if channels == 1 { SourceKind::MICROPHONE.bit_rate } else { SourceKind::SYSTEM.bit_rate };
        let sink = sinks.create(request.format, &temporary, channels, bit_rate)?;
        Ok(Self {
            kind,
            sink: Some(sink),
            buffer: vec![vec![0.0; BLOCK_FRAMES]; channels],
            limiter: Limiter::default(),
            temporary,
            destination: request.destination.clone(),
            name: format!("{} - {}", request.base_name, kind.suffix()),
            ext,
        })
    }

    fn write(&mut self, sys_l: &[f32], sys_r: &[f32], mic: &[f32], frames: usize, sys_gain: f32, mic_gain: f32) -> Result<()> {
        match self.kind {
            OutputKind::Mix => {
                let (l, r) = self.buffer.split_at_mut(1);
                for i in 0..frames {
                    let m = mic[i] * mic_gain;
                    l[0][i] = sys_l[i] * sys_gain + m;
                    r[0][i] = sys_r[i] * sys_gain + m;
                }
            }
            OutputKind::System => {
                for i in 0..frames {
                    self.buffer[0][i] = sys_l[i] * sys_gain;
                    self.buffer[1][i] = sys_r[i] * sys_gain;
                }
            }
            OutputKind::Microphone => {
                for i in 0..frames {
                    self.buffer[0][i] = mic[i] * mic_gain;
                }
            }
        }
        self.limiter.process(&mut self.buffer, frames);
        let planes: Vec<&[f32]> = self.buffer.iter().map(|p| &p[..frames]).collect();
        self.sink.as_mut().expect("sink").write(&planes)
    }

    fn finish(mut self) -> Result<PathBuf> {
        let sink = self.sink.take().expect("sink");
        let result = sink.finish();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&self.temporary);
            return Err(e);
        }
        let target = unique_path(&self.destination, &self.name, self.ext);
        if let Err(e) = std::fs::rename(&self.temporary, &target) {
            let _ = std::fs::remove_file(&self.temporary);
            return Err(Error::CannotCreateFile(e.to_string()));
        }
        Ok(target)
    }

    fn cancel(mut self) {
        if let Some(sink) = self.sink.take() {
            let _ = sink.finish();
        }
        let _ = std::fs::remove_file(&self.temporary);
    }
}

/// `name.ext`, or `name (2).ext`, `name (3).ext`... if taken.
pub fn unique_path(directory: &Path, name: &str, ext: &str) -> PathBuf {
    let mut candidate = directory.join(format!("{name}.{ext}"));
    let mut index = 2;
    while candidate.exists() {
        candidate = directory.join(format!("{name} ({index}).{ext}"));
        index += 1;
    }
    candidate
}

pub struct Exporter;

impl Exporter {
    pub fn export(
        system: &[Arc<Segment>],
        microphone: &[Arc<Segment>],
        request: &ExportRequest,
        clock: &HostClock,
        codec: &dyn Codec,
        sinks: &dyn SinkFactory,
    ) -> Result<ExportResult> {
        let sources: Vec<&[Arc<Segment>]> = [system, microphone].into_iter().filter(|s| !s.is_empty()).collect();
        if sources.is_empty() {
            return Err(Error::NothingToExport);
        }
        // Window: ends at the newest captured audio, starts `seconds` earlier but never
        // before the oldest audio inside the buffer or the post-save floor.
        let latest = sources.iter().filter_map(|s| s.last().map(|x| x.end_host(clock))).max().unwrap();
        let seconds = match request.range {
            ExportRange::All => request.buffer_seconds,
            ExportRange::Last(s) => s.min(request.buffer_seconds),
        };
        let requested_start = clock.adding(-seconds, latest);
        let earliest = sources.iter().filter_map(|s| s.first().map(|x| x.start_host(clock))).min().unwrap();
        let window_start = requested_start.max(earliest).max(request.not_before.unwrap_or(0));
        if window_start >= latest {
            return Err(Error::NothingToExport);
        }
        let total_frames = (clock.interval(latest, window_start) * SAMPLE_RATE).round() as i64;
        if total_frames <= 0 {
            return Err(Error::NothingToExport);
        }

        let mut system_reader = (!system.is_empty()).then(|| TimelineReader::new(codec, system, window_start, clock, 2));
        let mut mic_reader = (!microphone.is_empty()).then(|| TimelineReader::new(codec, microphone, window_start, clock, 1));

        let mut outputs: Vec<Output> = Vec::new();
        let result = (|| -> Result<()> {
            if request.content.includes_mix() {
                outputs.push(Output::new(OutputKind::Mix, 2, request, sinks)?);
            }
            if request.content.includes_separate() {
                if system_reader.is_some() {
                    outputs.push(Output::new(OutputKind::System, 2, request, sinks)?);
                }
                if mic_reader.is_some() {
                    outputs.push(Output::new(OutputKind::Microphone, 1, request, sinks)?);
                }
            }
            let mut sys = vec![vec![0f32; BLOCK_FRAMES]; 2];
            let mut mic = vec![vec![0f32; BLOCK_FRAMES]; 1];
            let mut position: i64 = 0;
            while position < total_frames {
                let frames = (BLOCK_FRAMES as i64).min(total_frames - position) as usize;
                match system_reader.as_mut() {
                    Some(r) => r.read(&mut sys, position, frames)?,
                    None => sys.iter_mut().for_each(|p| p[..frames].fill(0.0)),
                }
                match mic_reader.as_mut() {
                    Some(r) => r.read(&mut mic, position, frames)?,
                    None => mic[0][..frames].fill(0.0),
                }
                for output in outputs.iter_mut() {
                    output.write(&sys[0], &sys[1], &mic[0], frames, request.system_gain, request.microphone_gain)?;
                }
                position += frames as i64;
            }
            Ok(())
        })();

        if let Err(e) = result {
            outputs.into_iter().for_each(Output::cancel);
            return Err(e);
        }
        let mut files = Vec::new();
        let mut outputs = outputs.into_iter();
        while let Some(output) = outputs.next() {
            match output.finish() {
                Ok(path) => files.push(path),
                Err(e) => {
                    outputs.for_each(Output::cancel);
                    for f in &files {
                        let _ = std::fs::remove_file(f);
                    }
                    return Err(e);
                }
            }
        }
        Ok(ExportResult { files, duration: total_frames as f64 / SAMPLE_RATE, window_end: latest })
    }
}
