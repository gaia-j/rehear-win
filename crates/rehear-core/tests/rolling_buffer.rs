//! Rolling buffer: segments, expiry, storage modes, session clean-up, overflow
//! (port of `RollingBufferTests.swift`).

mod common;


use common::*;
use rehear_core::codec::{measure_delay, Codec, TestCodec};
use rehear_core::constants::packets_per_segment;
use rehear_core::pipeline::DiskWriter;
use rehear_core::segment::StorageMode;
use rehear_core::session::SessionStorage;
use rehear_core::SourceKind;

#[test]
fn codec_delay_is_measured() {
    let codec = TestCodec { frames_per_packet: 1024, delay: 2112 };
    let delay = measure_delay(&|| codec.new_encoder(1, 96_000), &|c| codec.new_decoder(1, c));
    assert_eq!(delay, Some(2112));
    let odd = TestCodec { frames_per_packet: 960, delay: 312 };
    assert_eq!(measure_delay(&|| odd.new_encoder(1, 96_000), &|c| odd.new_decoder(1, c)), Some(312));
}

#[test]
fn segments_are_ten_seconds_and_contiguous() {
    let pipeline = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(35.0, |n, _| 0.2 * (n as f32 * 0.05).sin());
    let segments = pipeline.snapshot();
    let complete: Vec<_> = segments.iter().filter(|s| !s.is_partial).collect();
    assert_eq!(complete.len(), 3);
    for s in &complete {
        assert_eq!(s.packet_count(), packets_per_segment(1024));
        assert_eq!(s.packet_count(), 469);
        assert_close(s.duration(), 10.0, 0.01, "segment duration");
    }
    for pair in segments.windows(2) {
        assert!(pair[0].is_continued_by(&pair[1]), "segments must be contiguous inside a run");
    }
    assert!(segments.last().unwrap().is_partial);
}

#[test]
fn expired_segments_are_dropped() {
    let pipeline = make_pipeline(SourceKind::MICROPHONE, 30.0);
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(95.0, |_, _| 0.1);
    let segments: Vec<_> = pipeline.snapshot().into_iter().filter(|s| !s.is_partial).collect();
    // 30 s window + one pre-roll segment, each 10 s: at most 4 complete segments.
    assert!(segments.len() <= 4 && segments.len() >= 3, "{}", segments.len());
    let newest = segments.last().unwrap().end_host(&CLOCK);
    let oldest = segments.first().unwrap().start_host(&CLOCK);
    let span = CLOCK.interval(newest, oldest);
    assert!((30.0..=41.0).contains(&span), "span {span}");
    let status = pipeline.status();
    let available = CLOCK.interval(status.latest_host.unwrap(), status.earliest_host.unwrap());
    assert_close(available, 30.0, 0.1, "available");
}

#[test]
fn shrinking_buffer_evicts_immediately() {
    let pipeline = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(90.0, |_, _| 0.1);
    assert!(pipeline.snapshot().iter().filter(|s| !s.is_partial).count() >= 8);
    pipeline.configure(30.0, StorageMode::Memory);
    assert!(pipeline.snapshot().iter().filter(|s| !s.is_partial).count() <= 4);
}

#[test]
fn disk_mode_writes_files_and_deletes_expired_ones() {
    let dir = TempDir::new();
    let writer = DiskWriter::new();
    let pipeline = make_disk_pipeline(SourceKind::SYSTEM, 30.0, dir.path(), writer.clone());
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(80.0, |_, ch| if ch == 0 { 0.1 } else { -0.1 });
    writer.flush();
    let segments: Vec<_> = pipeline.snapshot().into_iter().filter(|s| !s.is_partial).collect();
    assert!(segments.iter().all(|s| s.store.is_on_disk()));
    let files = std::fs::read_dir(dir.path()).unwrap().count();
    // Only retained segments still have files; expired ones were deleted.
    assert_eq!(files, segments.len());
    for s in &segments {
        assert_eq!(s.store.data().unwrap().len(), s.byte_count());
    }
}

#[test]
fn expired_segment_survives_while_referenced() {
    let dir = TempDir::new();
    let writer = DiskWriter::new();
    let pipeline = make_disk_pipeline(SourceKind::MICROPHONE, 30.0, dir.path(), writer.clone());
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(25.0, |_, _| 0.1);
    writer.flush();
    let held = pipeline.snapshot().into_iter().find(|s| !s.is_partial).unwrap();
    let path = held.store.file_path().expect("on disk");
    feeder.feed(80.0, |_, _| 0.1); // `held` expires from the pipeline
    writer.flush();
    assert!(path.exists(), "file must live while an export holds it");
    assert!(held.store.data().is_ok());
    drop(held);
    assert!(!path.exists(), "file is deleted with the last reference");
}

#[test]
fn storage_mode_resolution() {
    assert_eq!(StorageMode::Automatic.resolved(60.0), StorageMode::Memory);
    assert_eq!(StorageMode::Automatic.resolved(600.0), StorageMode::Memory);
    assert_eq!(StorageMode::Automatic.resolved(601.0), StorageMode::Disk);
    assert_eq!(StorageMode::Disk.resolved(30.0), StorageMode::Disk);
    assert_eq!(StorageMode::Memory.resolved(3600.0), StorageMode::Memory);
}

#[test]
fn stale_session_folders_are_removed() {
    let root = TempDir::new();
    let old1 = root.path().join("old-1");
    let old2 = root.path().join("old-2");
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::create_dir_all(&old2).unwrap();
    std::fs::write(old1.join("1-0.seg"), [1, 2, 3]).unwrap();
    let session = SessionStorage::make(root.path());
    assert_eq!(session.remove_stale_sessions(), 2);
    let remaining: Vec<_> = std::fs::read_dir(root.path()).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(remaining, vec![session.current.clone()]);
    session.remove_current();
    assert!(!session.current.exists());
}

#[test]
fn realtime_overflow_is_reported_not_fatal() {
    let pipeline = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut ring = pipeline.begin_run(48_000.0, 0.0).unwrap();
    let chunk = vec![0f32; 4800];
    let mut host: u64 = 1_000_000_000;
    // Write far more than the ring holds without processing.
    for _ in 0..200 {
        ring.write_planar(host, 48_000.0, &[&chunk], 0);
        host += 100_000_000;
    }
    assert!(ring.dropped_records() > 0);
    pipeline.process_pending();
    assert!(pipeline.status().dropped_records > 0);
    assert!(!pipeline.snapshot().is_empty());
}

#[test]
fn loopback_silence_records_fill_time() {
    // WASAPI loopback delivers nothing while no sound plays; the capture thread then
    // writes header-only silence records. Time must keep advancing without a new run.
    let pipeline = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(5.0, |_, _| 0.1);
    let host = (feeder.host_seconds(feeder.frames_written) * 1e9).round() as u64;
    assert!(feeder.ring.write_silence(host, 48_000.0, 48_000 * 20, 0));
    feeder.frames_written += 48_000 * 20;
    feeder.feed(5.0, |_, _| 0.1);
    let segments = pipeline.snapshot();
    assert!(segments.iter().all(|s| s.run_id == segments[0].run_id), "one run");
    let status = pipeline.status();
    assert_close(CLOCK.interval(status.latest_host.unwrap(), status.earliest_host.unwrap()), 30.0, 0.05, "30 s");
}

#[test]
fn long_gap_starts_a_new_run() {
    let pipeline = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut feeder = SignalFeeder::new(&pipeline, 48_000.0);
    feeder.feed(12.0, |_, _| 0.1);
    feeder.host_offset_seconds = 8.0; // > 5 s: cannot be bridged with silence
    feeder.feed(12.0, |_, _| 0.1);
    let segments = pipeline.snapshot();
    let runs: std::collections::BTreeSet<_> = segments.iter().map(|s| s.run_id).collect();
    assert_eq!(runs.len(), 2);
}
