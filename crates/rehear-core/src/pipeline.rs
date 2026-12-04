//! Turns the raw real-time stream of one source into a rolling buffer of encoded
//! segments.
//!
//! Threading:
//!  - the capture thread only writes into a [`RingProducer`] (lock free);
//!  - everything else (draining, resampling to 48 kHz, drift correction, encoding,
//!    segmenting, expiry) runs in [`SourcePipeline::process_pending`], which the app
//!    calls from one processing thread about once per second (a coalescable timer on
//!    Windows), and which tests call directly;
//!  - disk writes run on a [`DiskWriter`] thread;
//!  - exports read immutable [`Segment`] snapshots and never block capture.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::clock::HostClock;
use crate::codec::{AudioEncoder, Codec};
use crate::constants::{packets_per_segment, SourceKind, RING_SECONDS, SAMPLE_RATE, SEGMENT_SECONDS};
use crate::drift::{Decision, DriftCorrector};
use crate::resampler::Resampler;
use crate::ring::{AudioRing, ReadOutcome, RecordHeader, RingConsumer, RingProducer};
use crate::segment::{PacketStore, Segment, StorageMode};
use crate::util::Planes;

/// Snapshot of a pipeline, safe to read from any thread.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PipelineStatus {
    pub is_running: bool,
    pub earliest_host: Option<u64>,
    pub latest_host: Option<u64>,
    pub segment_count: usize,
    pub stored_bytes: usize,
    pub dropped_records: u64,
    pub peak_level: f32,
    pub last_error: Option<String>,
}

// MARK: - Disk writer

enum Job {
    Write(Arc<Segment>, PathBuf),
    Barrier(mpsc::SyncSender<()>),
}

/// Background thread that moves finished segments to disk.
pub struct DiskWriter {
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl DiskWriter {
    pub fn new() -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("rehear-disk-writer".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Write(segment, path) => {
                            // Already expired: nobody else holds it, skip the write.
                            if Arc::strong_count(&segment) == 1 {
                                continue;
                            }
                            if let Err(e) = segment.store.move_to_disk(&path) {
                                log::error(&format!("disk write failed: {e}"));
                            }
                        }
                        Job::Barrier(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("spawn disk writer");
        Arc::new(Self { tx: Mutex::new(Some(tx)), thread: Mutex::new(Some(thread)) })
    }

    fn submit(&self, segment: Arc<Segment>, path: PathBuf) {
        if let Some(tx) = &*self.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            let _ = tx.send(Job::Write(segment, path));
        }
    }

    /// Waits until every queued write is done.
    pub fn flush(&self) {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let sent = self.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|tx| tx.send(Job::Barrier(done_tx)).is_ok());
        if sent == Some(true) {
            let _ = done_rx.recv();
        }
    }

    /// Finishes pending writes and stops the thread.
    pub fn shutdown(&self) {
        self.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(t) = self.thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            let _ = t.join();
        }
    }
}

/// Minimal logging that works everywhere (stderr in debug builds, nothing in release).
pub mod log {
    pub fn error(message: &str) {
        if cfg!(debug_assertions) {
            eprintln!("[rehear] {message}");
        }
    }
}

// MARK: - Pipeline

struct Inner {
    buffer_seconds: f64,
    storage_mode: StorageMode,
    consumer: Option<RingConsumer>,
    run: Option<RunState>,
    next_run_id: u64,
    segments: VecDeque<Arc<Segment>>,
    /// Audio before this host time was already saved and is no longer exportable.
    floor_host: u64,
    peak_since_status: f32,
    last_error: Option<String>,
}

pub struct SourcePipeline {
    pub kind: SourceKind,
    pub clock: HostClock,
    codec: Arc<dyn Codec>,
    writer: Arc<DiskWriter>,
    directory: Option<PathBuf>,
    inner: Mutex<Inner>,
    status: Mutex<PipelineStatus>,
}

impl SourcePipeline {
    pub fn new(
        kind: SourceKind,
        clock: HostClock,
        codec: Arc<dyn Codec>,
        buffer_seconds: f64,
        storage_mode: StorageMode,
        directory: Option<PathBuf>,
        writer: Arc<DiskWriter>,
    ) -> Self {
        if let Some(d) = &directory {
            let _ = std::fs::create_dir_all(d);
        }
        Self {
            kind,
            clock,
            codec,
            writer,
            directory,
            inner: Mutex::new(Inner {
                buffer_seconds,
                storage_mode,
                consumer: None,
                run: None,
                next_run_id: 1,
                segments: VecDeque::new(),
                floor_host: 0,
                peak_since_status: 0.0,
                last_error: None,
            }),
            status: Mutex::new(PipelineStatus::default()),
        }
    }

    pub fn status(&self) -> PipelineStatus {
        self.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub fn codec(&self) -> &Arc<dyn Codec> {
        &self.codec
    }

    pub fn configure(&self, buffer_seconds: f64, storage_mode: StorageMode) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.buffer_seconds = buffer_seconds;
        inner.storage_mode = storage_mode;
        self.evict_expired(&mut inner);
        self.publish_status(&mut inner, None, None);
    }

    /// Starts a new capture run and returns the ring the real-time producer writes to.
    /// `latency_seconds` is subtracted from every timestamp.
    pub fn begin_run(&self, sample_rate: f64, latency_seconds: f64) -> Result<RingProducer, String> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.finish_run_locked(&mut inner);
        let Some((producer, consumer)) = AudioRing::new(sample_rate, self.kind.channels, RING_SECONDS) else {
            inner.last_error = Some("Falha ao alocar buffer de áudio".into());
            return Err("ring".into());
        };
        let run_id = inner.next_run_id;
        match RunState::new(self.kind, &*self.codec, sample_rate, latency_seconds, run_id) {
            Ok(run) => {
                inner.next_run_id += 1;
                inner.run = Some(run);
                inner.consumer = Some(consumer);
                inner.last_error = None;
                self.publish_status(&mut inner, Some(true), None);
                Ok(producer)
            }
            Err(e) => {
                let msg = format!("Falha ao criar codificador: {e}");
                log::error(&format!("{}: {msg}", self.kind.id));
                inner.last_error = Some(msg.clone());
                self.publish_status(&mut inner, Some(false), None);
                Err(msg)
            }
        }
    }

    /// Ends the current run: drains the ring, flushes the encoder and closes the segment.
    pub fn end_run(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.finish_run_locked(&mut inner);
        self.publish_status(&mut inner, Some(false), None);
    }

    /// Drains the ring now (the processing timer, tests, and before exporting).
    pub fn process_pending(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.process_locked(&mut inner);
    }

    /// Every stored segment plus a partial segment with the audio encoded so far.
    pub fn snapshot(&self) -> Vec<Arc<Segment>> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.process_locked(&mut inner);
        let fpp = self.codec.frames_per_packet();
        let delay = self.codec.delay_frames();
        let mut result: Vec<Arc<Segment>> = inner.segments.iter().cloned().collect();
        if let Some(run) = inner.run.as_mut() {
            run.out.flush_staging();
            if let Some(partial) = run.partial_segment(fpp, delay) {
                result.push(Arc::new(partial));
            }
        }
        result
    }

    /// Drops all stored audio.
    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.segments.clear();
        self.publish_status(&mut inner, None, None);
    }

    /// Discards audio before `host` (used after a save). Whole segments that end before
    /// it are dropped; the rest is hidden from exports through [`Self::discard_floor`].
    pub fn discard_before(&self, host: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.floor_host = inner.floor_host.max(host);
        self.evict_expired(&mut inner);
        self.publish_status(&mut inner, None, None);
    }

    /// Earliest host time that may still be exported (0 when nothing was discarded).
    pub fn discard_floor(&self) -> u64 {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).floor_host
    }

    // MARK: Processing

    fn finish_run_locked(&self, inner: &mut Inner) {
        self.process_locked(inner);
        let fpp = self.codec.frames_per_packet();
        let delay = self.codec.delay_frames();
        if let Some(mut run) = inner.run.take() {
            run.finish();
            if let Some(segment) = run.take_segment(fpp, delay, false, None) {
                self.append_segment(inner, segment);
            }
        }
        inner.consumer = None;
    }

    fn process_locked(&self, inner: &mut Inner) {
        if inner.run.is_none() || inner.consumer.is_none() {
            return;
        }
        let channels = self.kind.channels as u32;
        loop {
            if inner.run.is_none() {
                break;
            }
            let Some(header) = inner.consumer.as_ref().unwrap().peek_header() else { break };
            let run = inner.run.as_mut().unwrap();
            if header.sample_rate != run.source_rate || header.channel_count != channels {
                // Producer format changed without a new run: discard the record.
                inner.consumer.as_mut().unwrap().skip();
                continue;
            }
            let outcome = inner.consumer.as_mut().unwrap().read(&mut run.input);
            match outcome {
                Some(ReadOutcome::Data(h)) => {
                    let decision = run.ingest(h.host_time, h.frame_count as usize, &self.clock);
                    if decision == Decision::Restart {
                        self.restart_run(inner, h, h.frame_count as usize);
                    }
                }
                Some(ReadOutcome::Silence(h)) => {
                    // Header-only record (e.g. loopback idle): feed zeros in chunks.
                    let capacity = run.input[0].len();
                    let mut done = 0usize;
                    let total = h.frame_count as usize;
                    while done < total {
                        let n = (total - done).min(capacity);
                        let Some(run) = inner.run.as_mut() else { break };
                        for p in run.input.iter_mut() {
                            p[..n].fill(0.0);
                        }
                        let host = self.clock.adding(done as f64 / h.sample_rate, h.host_time);
                        if run.ingest(host, n, &self.clock) == Decision::Restart {
                            let mut sub = h;
                            sub.host_time = host;
                            self.restart_run(inner, sub, n);
                        }
                        done += n;
                    }
                }
                Some(ReadOutcome::Skipped(_)) => continue,
                None => break,
            }
            if let Some(run) = inner.run.as_ref() {
                inner.peak_since_status = inner.peak_since_status.max(run.last_peak);
            }
        }
        let fpp = self.codec.frames_per_packet();
        let delay = self.codec.delay_frames();
        if let Some(run) = inner.run.as_mut() {
            // Encode once per batch to minimise codec calls.
            run.out.flush_staging();
        }
        while let Some(segment) = inner.run.as_mut().and_then(|r| r.take_segment_if_full(fpp, delay)) {
            self.append_segment(inner, segment);
        }
        if inner.run.as_ref().is_some_and(|r| r.out.encoder_failed) {
            inner.last_error = Some("Falha na codificação de áudio".into());
        }
        let dropped = inner.consumer.as_ref().map(|c| c.dropped_records());
        self.publish_status(inner, Some(true), dropped);
    }

    /// A timestamp jump too large to bridge: close the run and start another anchored at
    /// the record still held in the old run's input planes.
    fn restart_run(&self, inner: &mut Inner, header: RecordHeader, frames: usize) {
        let Some(mut old) = inner.run.take() else { return };
        let fpp = self.codec.frames_per_packet();
        let delay = self.codec.delay_frames();
        old.finish();
        if let Some(segment) = old.take_segment(fpp, delay, false, None) {
            self.append_segment(inner, segment);
        }
        let run_id = inner.next_run_id;
        match RunState::new(self.kind, &*self.codec, old.source_rate, old.latency_seconds, run_id) {
            Ok(mut fresh) => {
                inner.next_run_id += 1;
                std::mem::swap(&mut fresh.input, &mut old.input);
                fresh.ingest(header.host_time, frames, &self.clock);
                inner.run = Some(fresh);
            }
            Err(_) => {
                inner.last_error = Some("Falha ao reiniciar codificador".into());
            }
        }
    }

    fn append_segment(&self, inner: &mut Inner, segment: Segment) {
        let segment = Arc::new(segment);
        inner.segments.push_back(segment.clone());
        if inner.storage_mode.resolved(inner.buffer_seconds) == StorageMode::Disk {
            if let Some(dir) = &self.directory {
                let path = dir.join(format!("{}-{}.seg", segment.run_id, segment.first_packet));
                self.writer.submit(segment, path);
            }
        }
        self.evict_expired(inner);
    }

    fn evict_expired(&self, inner: &mut Inner) {
        let Some(newest) = inner.segments.back().map(|s| s.end_host(&self.clock)) else { return };
        let limit = self.clock.adding(-inner.buffer_seconds, newest).max(inner.floor_host);
        // Keep every segment that still overlaps the window plus one older segment,
        // used as decoder pre-roll for the first kept one.
        let first_needed = inner
            .segments
            .iter()
            .position(|s| s.end_host(&self.clock) > limit)
            .unwrap_or(inner.segments.len());
        let remove = first_needed.saturating_sub(1);
        inner.segments.drain(..remove);
    }

    fn publish_status(&self, inner: &mut Inner, running: Option<bool>, dropped: Option<u64>) {
        let peak = inner.peak_since_status;
        let latest = inner
            .run
            .as_ref()
            .and_then(|r| r.current_end_host(&self.clock))
            .or_else(|| inner.segments.back().map(|s| s.end_host(&self.clock)));
        let earliest = self.available_start(inner, latest);
        let count = inner.segments.len();
        let bytes = inner.segments.iter().map(|s| s.byte_count()).sum();
        let error = inner.last_error.clone();
        {
            let mut s = self.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(r) = running {
                s.is_running = r;
            }
            if let Some(d) = dropped {
                s.dropped_records = d;
            }
            s.earliest_host = earliest;
            if latest.is_some() {
                s.latest_host = latest;
            }
            s.segment_count = count;
            s.stored_bytes = bytes;
            s.peak_level = (s.peak_level * 0.5).max(peak);
            s.last_error = error;
        }
        inner.peak_since_status = 0.0;
    }

    /// Earliest host time inside the configured buffer duration.
    fn available_start(&self, inner: &Inner, latest: Option<u64>) -> Option<u64> {
        let latest = latest?;
        let first = inner
            .segments
            .front()
            .map(|s| s.start_host(&self.clock))
            .or_else(|| inner.run.as_ref().and_then(|r| r.anchor_host))?;
        let limit = self.clock.adding(-inner.buffer_seconds, latest);
        Some(first.max(limit).max(inner.floor_host).min(latest))
    }
}

// MARK: - Run state

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    None,
    Duplicate,
    Drop,
}

/// Encoder side of a run: staging buffer, continuous encoder and the segment being built.
struct Output {
    channels: usize,
    staging: Planes,
    staging_len: usize,
    encoder: Box<dyn AudioEncoder>,
    encoder_failed: bool,
    packet_data: Vec<u8>,
    packet_sizes: Vec<u32>,
    segment_first_packet: i64,
    total_packets: i64,
    reserve_bytes: usize,
}

impl Output {
    fn capacity(&self) -> usize {
        self.staging[0].len()
    }

    fn append(&mut self, planes: &[Vec<f32>], start: usize, count: usize) {
        let mut copied = 0;
        while copied < count {
            if self.staging_len == self.capacity() {
                self.flush_staging();
            }
            let n = (self.capacity() - self.staging_len).min(count - copied);
            for ch in 0..self.channels {
                let src = &planes[ch.min(planes.len() - 1)][start + copied..start + copied + n];
                self.staging[ch][self.staging_len..self.staging_len + n].copy_from_slice(src);
            }
            self.staging_len += n;
            copied += n;
        }
    }

    fn append_silence(&mut self, frames: usize) {
        let mut remaining = frames;
        while remaining > 0 {
            if self.staging_len == self.capacity() {
                self.flush_staging();
            }
            let n = (self.capacity() - self.staging_len).min(remaining);
            for plane in &mut self.staging {
                plane[self.staging_len..self.staging_len + n].fill(0.0);
            }
            self.staging_len += n;
            remaining -= n;
        }
    }

    fn flush_staging(&mut self) {
        if self.staging_len == 0 {
            return;
        }
        let len = self.staging_len;
        let planes: Vec<&[f32]> = self.staging.iter().map(|p| &p[..len]).collect();
        let data = &mut self.packet_data;
        let sizes = &mut self.packet_sizes;
        let total = &mut self.total_packets;
        let result = self.encoder.encode(&planes, &mut |packet| {
            data.extend_from_slice(packet);
            sizes.push(packet.len() as u32);
            *total += 1;
        });
        if result.is_err() {
            self.encoder_failed = true;
        }
        self.staging_len = 0;
    }

    fn finish(&mut self) {
        self.flush_staging();
        let data = &mut self.packet_data;
        let sizes = &mut self.packet_sizes;
        let total = &mut self.total_packets;
        if self
            .encoder
            .finish(&mut |packet| {
                data.extend_from_slice(packet);
                sizes.push(packet.len() as u32);
                *total += 1;
            })
            .is_err()
        {
            self.encoder_failed = true;
        }
    }
}

/// Everything that belongs to one continuous capture run.
struct RunState {
    kind: SourceKind,
    run_id: u64,
    source_rate: f64,
    latency_seconds: f64,
    /// Records read from the ring land here (one plane per channel, 1 s capacity).
    input: Planes,
    resampler: Option<Resampler>,
    resampled: Planes,
    out: Output,
    drift: DriftCorrector,
    anchor_host: Option<u64>,
    /// In source frames.
    consumed_source_frames: f64,
    /// Inserted (+) / removed (-) frames at 48 kHz.
    correction_frames: f64,
    /// Overlap (48 kHz frames) still to discard after a backwards jump larger than one
    /// record. The macOS version stopped discarding as soon as the error fell under the
    /// 50 ms gap threshold and left the rest (up to 50 ms) to the 1-sample-per-record
    /// correction, which takes tens of seconds; here the whole overlap is dropped.
    pending_discard: f64,
    last_peak: f32,
}

impl RunState {
    fn new(kind: SourceKind, codec: &dyn Codec, source_rate: f64, latency_seconds: f64, run_id: u64) -> crate::Result<Self> {
        let encoder = codec.new_encoder(kind.channels, kind.bit_rate)?;
        let capacity = source_rate.ceil() as usize;
        let resampler = (source_rate != SAMPLE_RATE).then(|| Resampler::new(source_rate, SAMPLE_RATE, kind.channels));
        let reserve_bytes = kind.bit_rate as usize / 8 * SEGMENT_SECONDS as usize + 16_384;
        Ok(Self {
            kind,
            run_id,
            source_rate,
            latency_seconds,
            input: vec![vec![0.0; capacity]; kind.channels],
            resampler,
            resampled: vec![Vec::with_capacity((SAMPLE_RATE * 1.1) as usize + 64); kind.channels],
            out: Output {
                channels: kind.channels,
                staging: vec![vec![0.0; (SAMPLE_RATE * 2.0) as usize]; kind.channels],
                staging_len: 0,
                encoder,
                encoder_failed: false,
                packet_data: Vec::with_capacity(reserve_bytes),
                packet_sizes: Vec::with_capacity(packets_per_segment(codec.frames_per_packet())),
                segment_first_packet: 0,
                total_packets: 0,
                reserve_bytes,
            },
            drift: DriftCorrector::default(),
            anchor_host: None,
            consumed_source_frames: 0.0,
            correction_frames: 0.0,
            pending_discard: 0.0,
            last_peak: 0.0,
        })
    }

    /// Processes the first `frames` frames currently held in `input`.
    fn ingest(&mut self, host_time: u64, frames: usize, clock: &HostClock) -> Decision {
        let host = clock.adding(-self.latency_seconds, host_time);
        let Some(anchor) = self.anchor_host else {
            self.anchor_host = Some(host);
            self.consumed_source_frames = 0.0;
            self.append_input(0, frames, Edit::None);
            return Decision::None;
        };
        let rate_ratio = SAMPLE_RATE / self.source_rate;
        if self.pending_discard >= 1.0 {
            let decision = Decision::Discard(self.pending_discard.round() as usize);
            self.discard(frames, self.pending_discard, rate_ratio);
            return decision;
        }
        let expected = clock.interval(host, anchor) * SAMPLE_RATE;
        let produced = self.consumed_source_frames * rate_ratio + self.correction_frames;
        let decision = self.drift.evaluate(expected - produced, frames);
        match decision {
            Decision::Restart => {}
            Decision::InsertSilence(count) => {
                // Emit what the resampler still owes for earlier input first, so the
                // silence lands after it.
                self.flush_resampler();
                self.out.append_silence(count);
                self.correction_frames += count as f64;
                self.append_input(0, frames, Edit::None);
            }
            Decision::Discard(count) => self.discard(frames, count as f64, rate_ratio),
            Decision::DuplicateSample => {
                self.append_input(0, frames, Edit::Duplicate);
                self.correction_frames += 1.0;
            }
            Decision::DropSample => {
                self.append_input(0, frames, Edit::Drop);
                self.correction_frames -= 1.0;
            }
            Decision::None => self.append_input(0, frames, Edit::None),
        }
        decision
    }

    /// Drops the overlapping part (`count` 48 kHz frames) of the record in `input`;
    /// whatever does not fit in this record is dropped from the next ones.
    fn discard(&mut self, frames: usize, count: f64, rate_ratio: f64) {
        let drop_source = frames.min((count / rate_ratio).round() as usize);
        self.consumed_source_frames += drop_source as f64;
        self.correction_frames -= drop_source as f64 * rate_ratio;
        self.pending_discard = (count - drop_source as f64 * rate_ratio).max(0.0);
        if drop_source < frames {
            self.append_input(drop_source, frames - drop_source, Edit::None);
        }
    }

    /// Host time just after the last frame written in this run.
    fn current_end_host(&self, clock: &HostClock) -> Option<u64> {
        let anchor = self.anchor_host?;
        let frames = self.consumed_source_frames * SAMPLE_RATE / self.source_rate + self.correction_frames;
        Some(clock.adding(frames / SAMPLE_RATE, anchor))
    }

    fn flush_resampler(&mut self) {
        if let Some(r) = self.resampler.as_mut() {
            for p in &mut self.resampled {
                p.clear();
            }
            r.flush(&mut self.resampled);
            let n = self.resampled[0].len();
            if n > 0 {
                self.out.append(&self.resampled, 0, n);
            }
        }
    }

    fn append_input(&mut self, start: usize, frames: usize, edit: Edit) {
        self.consumed_source_frames += frames as f64;
        let mut peak = 0f32;
        for p in &self.input {
            for &v in &p[start..start + frames] {
                peak = peak.max(v.abs());
            }
        }
        self.last_peak = peak;

        let (planes, offset, mut count): (&Planes, usize, usize) = if let Some(r) = self.resampler.as_mut() {
            for p in &mut self.resampled {
                p.clear();
            }
            let slices: Vec<&[f32]> = self.input.iter().map(|p| &p[start..start + frames]).collect();
            r.process(&slices, &mut self.resampled);
            let n = self.resampled[0].len();
            (&self.resampled, 0, n)
        } else {
            (&self.input, start, frames)
        };
        if count == 0 {
            return;
        }
        let mut first = offset;
        match edit {
            Edit::None => {}
            Edit::Drop => {
                first += 1;
                count -= 1;
            }
            Edit::Duplicate => self.out.append(planes, offset, 1),
        }
        self.out.append(planes, first, count);
    }

    fn finish(&mut self) {
        self.flush_resampler();
        self.out.finish();
    }

    fn take_segment_if_full(&mut self, fpp: usize, delay: usize) -> Option<Segment> {
        let per = packets_per_segment(fpp);
        if self.out.packet_sizes.len() < per {
            return None;
        }
        self.take_segment(fpp, delay, false, Some(per))
    }

    fn take_segment(&mut self, fpp: usize, delay: usize, partial: bool, limit: Option<usize>) -> Option<Segment> {
        let anchor = self.anchor_host?;
        if self.out.packet_sizes.is_empty() {
            return None;
        }
        let count = limit.unwrap_or(usize::MAX).min(self.out.packet_sizes.len());
        let sizes: Vec<u32> = self.out.packet_sizes.drain(..count).collect();
        let bytes: usize = sizes.iter().map(|&s| s as usize).sum();
        let data: Vec<u8> = self.out.packet_data.drain(..bytes).collect();
        if self.out.packet_data.capacity() < self.out.reserve_bytes {
            self.out.packet_data.reserve(self.out.reserve_bytes - self.out.packet_data.len());
        }
        let segment = Segment {
            source: self.kind,
            run_id: self.run_id,
            run_anchor_host: anchor,
            first_packet: self.out.segment_first_packet,
            packet_sizes: sizes,
            frames_per_packet: fpp,
            codec_delay: delay,
            magic_cookie: self.out.encoder.magic_cookie(),
            store: PacketStore::new(data),
            is_partial: partial,
        };
        self.out.segment_first_packet += count as i64;
        Some(segment)
    }

    /// A copy of the packets of the segment being built (not removed).
    fn partial_segment(&self, fpp: usize, delay: usize) -> Option<Segment> {
        let anchor = self.anchor_host?;
        if self.out.packet_sizes.is_empty() {
            return None;
        }
        Some(Segment {
            source: self.kind,
            run_id: self.run_id,
            run_anchor_host: anchor,
            first_packet: self.out.segment_first_packet,
            packet_sizes: self.out.packet_sizes.clone(),
            frames_per_packet: fpp,
            codec_delay: delay,
            magic_cookie: self.out.encoder.magic_cookie(),
            store: PacketStore::new(self.out.packet_data.clone()),
            is_partial: true,
        })
    }
}
