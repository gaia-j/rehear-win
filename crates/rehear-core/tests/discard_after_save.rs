//! After a save, audio up to 3 s before the end of the saved clip is discarded so the
//! next save does not repeat it (port of `DiscardAfterSaveTests.swift`).

mod common;

use common::*;
use rehear_core::constants::POST_SAVE_OVERLAP_SECONDS;
use rehear_core::export::{ExportContent, ExportFormat, ExportRange, ExportRequest, ExportResult};
use rehear_core::pipeline::SourcePipeline;
use rehear_core::SourceKind;

/// Same steps as the Windows controller: export with the floor, then discard.
fn save(dir: &TempDir, pipelines: &[&SourcePipeline], range: ExportRange) -> ExportResult {
    let floor = pipelines.iter().map(|p| p.discard_floor()).max().unwrap_or(0);
    let mut request = ExportRequest::new(range, ExportFormat::Wav, ExportContent::Separate, 3600.0, dir.path(), "save");
    request.not_before = Some(floor);
    let system = pipelines[0].snapshot();
    let mic = if pipelines.len() > 1 { pipelines[1].snapshot() } else { Vec::new() };
    let result = export(&system, &mic, &request).unwrap();
    let cutoff = CLOCK.adding(-POST_SAVE_OVERLAP_SECONDS, result.window_end);
    for p in pipelines {
        p.discard_before(cutoff);
    }
    result
}

#[test]
fn buffer_keeps_only_the_overlap_after_saving() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    SignalFeeder::new(&system, 48_000.0).feed(45.0, |n, _| 0.2 * (n as f32 * 0.03).sin());
    let first = save(&dir, &[&system], ExportRange::All);
    assert_close(first.duration, 45.0, 0.1, "first save");
    let s = system.status();
    assert_close(CLOCK.interval(s.latest_host.unwrap(), s.earliest_host.unwrap()), POST_SAVE_OVERLAP_SECONDS, 0.1, "overlap");
    // Saved segments are released (one pre-roll segment may remain, plus the partial).
    assert!(system.snapshot().len() <= 3);
}

#[test]
fn next_save_starts_three_seconds_before_the_previous_end() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 3600.0);
    let mut a = SignalFeeder::new(&system, 48_000.0);
    let mut b = SignalFeeder::new(&mic, 48_000.0);
    a.feed_silence(30.0);
    b.feed_silence(30.0);
    save(&dir, &[&system, &mic], ExportRange::All);
    a.feed_silence(12.0);
    b.feed_silence(12.0);
    let second = save(&dir, &[&system, &mic], ExportRange::All);
    assert_close(second.duration, 12.0 + POST_SAVE_OVERLAP_SECONDS, 0.1, "second save");
}

#[test]
fn overlap_audio_is_aligned_in_the_next_save() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    let mut feeder = SignalFeeder::new(&system, 48_000.0);
    // Click at t = 29.0 s on the test clock (feeder starts at 1.0 s, so 28 s in).
    let click_seconds = 29.0;
    let click = feeder.frame_at(click_seconds);
    feeder.feed(30.0, |n, _| if n == click { 0.9 } else { 0.0 });
    let first = save(&dir, &[&system], ExportRange::All);
    feeder.feed_silence(10.0);
    let second = save(&dir, &[&system], ExportRange::All);
    let samples = &read_planes(&second.files[0])[0];
    let window_start = first.window_end as f64 / 1e9 - POST_SAVE_OVERLAP_SECONDS;
    let expected = ((click_seconds - window_start) * 48_000.0).round() as i64;
    let peak = peak_index(samples, 0..samples.len().min(4 * 48_000)) as i64;
    assert!((peak - expected).abs() <= 48, "peak {peak} expected {expected}");
}

#[test]
fn saving_twice_with_nothing_new_only_gets_the_overlap() {
    let dir = TempDir::new();
    let mic = make_pipeline(SourceKind::MICROPHONE, 3600.0);
    SignalFeeder::new(&mic, 48_000.0).feed(20.0, |n, _| 0.2 * (n as f32 * 0.02).sin());
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    save(&dir, &[&system, &mic], ExportRange::All);
    let again = save(&dir, &[&system, &mic], ExportRange::All);
    assert_close(again.duration, POST_SAVE_OVERLAP_SECONDS, 0.1, "overlap only");
}

#[test]
fn export_before_the_floor_fails() {
    let dir = TempDir::new();
    let mic = make_pipeline(SourceKind::MICROPHONE, 3600.0);
    SignalFeeder::new(&mic, 48_000.0).feed(15.0, |_, _| 0.1);
    let latest = mic.status().latest_host.unwrap();
    mic.discard_before(CLOCK.adding(1.0, latest));
    let mut request = ExportRequest::new(ExportRange::All, ExportFormat::Wav, ExportContent::Separate, 3600.0, dir.path(), "none");
    request.not_before = Some(mic.discard_floor());
    assert!(export(&[], &mic.snapshot(), &request).is_err());
}
