#![allow(dead_code)]
//! Shared helpers for the integration tests (port of `RehearTests/TestSupport.swift`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rehear_core::codec::{Codec, TestCodec};
use rehear_core::export::{ExportRequest, ExportResult, Exporter, WavOnlySinks};
use rehear_core::pipeline::{DiskWriter, SourcePipeline};
use rehear_core::ring::RingProducer;
use rehear_core::segment::{Segment, StorageMode};
use rehear_core::{HostClock, SourceKind};

pub const CLOCK: HostClock = HostClock::NANOSECONDS;

pub fn codec() -> Arc<dyn Codec> {
    Arc::new(TestCodec::default())
}

pub fn make_pipeline(kind: SourceKind, buffer_seconds: f64) -> SourcePipeline {
    SourcePipeline::new(kind, CLOCK, codec(), buffer_seconds, StorageMode::Memory, None, DiskWriter::new())
}

pub fn make_disk_pipeline(kind: SourceKind, buffer_seconds: f64, directory: &Path, writer: Arc<DiskWriter>) -> SourcePipeline {
    SourcePipeline::new(kind, CLOCK, codec(), buffer_seconds, StorageMode::Disk, Some(directory.to_path_buf()), writer)
}

/// Feeds a synthetic source into a pipeline the way a real-time producer would: fixed
/// size records with host timestamps derived from the device's *true* rate, which may
/// differ from its nominal rate (clock drift).
pub struct SignalFeeder<'a> {
    pub pipeline: &'a SourcePipeline,
    pub ring: RingProducer,
    pub nominal_rate: f64,
    pub true_rate: f64,
    pub start_host: u64,
    pub chunk_frames: usize,
    pub channels: usize,
    pub frames_written: usize,
    since_process: usize,
    /// Extra host offset added to timestamps (simulates jumps / dropouts).
    pub host_offset_seconds: f64,
}

impl<'a> SignalFeeder<'a> {
    pub fn new(pipeline: &'a SourcePipeline, nominal_rate: f64) -> Self {
        Self::with(pipeline, nominal_rate, 0.0, 1.0, 512)
    }

    pub fn with(pipeline: &'a SourcePipeline, nominal_rate: f64, ppm: f64, start_seconds: f64, chunk_frames: usize) -> Self {
        let ring = pipeline.begin_run(nominal_rate, 0.0).expect("begin run");
        Self {
            pipeline,
            ring,
            nominal_rate,
            true_rate: nominal_rate * (1.0 + ppm / 1_000_000.0),
            start_host: (start_seconds * 1e9) as u64,
            chunk_frames,
            channels: pipeline.kind.channels,
            frames_written: 0,
            since_process: 0,
            host_offset_seconds: 0.0,
        }
    }

    /// Host time (seconds on the test clock) of source frame `n`.
    pub fn host_seconds(&self, n: usize) -> f64 {
        self.start_host as f64 / 1e9 + n as f64 / self.true_rate + self.host_offset_seconds
    }

    /// Source frame index whose host time is `seconds`.
    pub fn frame_at(&self, seconds: f64) -> usize {
        ((seconds - self.start_host as f64 / 1e9 - self.host_offset_seconds) * self.true_rate).round() as usize
    }

    /// Writes `seconds` of audio produced by `sample(frame_index, channel)`.
    pub fn feed(&mut self, seconds: f64, mut sample: impl FnMut(usize, usize) -> f32) {
        let total = (seconds * self.nominal_rate) as usize;
        let mut done = 0;
        let mut planes = vec![vec![0f32; self.chunk_frames]; self.channels];
        while done < total {
            let n = self.chunk_frames.min(total - done);
            for i in 0..n {
                for (ch, plane) in planes.iter_mut().enumerate() {
                    plane[i] = sample(self.frames_written + i, ch);
                }
            }
            let host = (self.host_seconds(self.frames_written) * 1e9).round() as u64;
            let refs: Vec<&[f32]> = planes.iter().map(|p| &p[..n]).collect();
            assert!(self.ring.write_planar(host, self.nominal_rate, &refs, 0), "ring overflow in test feeder");
            self.frames_written += n;
            done += n;
            self.since_process += n;
            if self.since_process as f64 >= self.nominal_rate {
                self.pipeline.process_pending();
                self.since_process = 0;
            }
        }
        self.pipeline.process_pending();
    }

    pub fn feed_silence(&mut self, seconds: f64) {
        self.feed(seconds, |_, _| 0.0);
    }
}

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let p = std::env::temp_dir().join(format!("rehear-tests-{}", rehear_core::util::random_uuid()));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn export(system: &[Arc<Segment>], mic: &[Arc<Segment>], request: &ExportRequest) -> rehear_core::Result<ExportResult> {
    let codec = TestCodec::default();
    Exporter::export(system, mic, request, &CLOCK, &codec, &WavOnlySinks)
}

pub fn read_planes(path: &Path) -> Vec<Vec<f32>> {
    let w = rehear_core::wav::read_wav(path).expect("read wav");
    assert_eq!(w.sample_rate, 48_000);
    w.planes
}

/// Index of the largest absolute sample in `range`.
pub fn peak_index(samples: &[f32], range: std::ops::Range<usize>) -> usize {
    let mut best = range.start;
    let mut best_value = -1f32;
    for i in range {
        if samples[i].abs() > best_value {
            best_value = samples[i].abs();
            best = i;
        }
    }
    best
}

/// Earliest start host (seconds) of the snapshots — the export window start for `All`.
pub fn window_start_seconds(snapshots: &[&[Arc<Segment>]]) -> f64 {
    let starts = snapshots.iter().filter_map(|s| s.first().map(|x| x.start_host(&CLOCK)));
    starts.min().unwrap() as f64 / 1e9
}

pub fn assert_close(a: f64, b: f64, accuracy: f64, what: &str) {
    assert!((a - b).abs() <= accuracy, "{what}: {a} vs {b} (±{accuracy})");
}
