//! Export: durations, layouts, gain, limiter, continuity across segments, concurrency
//! (port of `ExportTests.swift`; M4A is covered by the Windows tests).

mod common;

use std::f32::consts::PI;

use common::*;
use rehear_core::export::{ExportContent, ExportFormat, ExportRange, ExportRequest};
use rehear_core::limiter::Limiter;
use rehear_core::pipeline::SourcePipeline;
use rehear_core::SourceKind;

fn sources(seconds: f64, sys_amp: f32, mic_amp: f32) -> (SourcePipeline, SourcePipeline) {
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 3600.0);
    {
        let mut a = SignalFeeder::new(&system, 48_000.0);
        let mut b = SignalFeeder::new(&mic, 48_000.0);
        a.feed(seconds, |n, _| sys_amp * (n as f32 * 2.0 * PI * 440.0 / 48_000.0).sin());
        b.feed(seconds, |n, _| mic_amp * (n as f32 * 2.0 * PI * 440.0 / 48_000.0).sin());
    }
    (system, mic)
}

fn request(dir: &TempDir, range: ExportRange, format: ExportFormat, content: ExportContent, sys_gain: f32, mic_gain: f32) -> ExportRequest {
    let mut r = ExportRequest::new(range, format, content, 3600.0, dir.path(), "test");
    r.system_gain = sys_gain;
    r.microphone_gain = mic_gain;
    r
}

#[test]
fn mixed_export_has_requested_duration_and_format() {
    let dir = TempDir::new();
    let (system, mic) = sources(40.0, 0.5, 0.5);
    let result = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::Last(30.0), ExportFormat::Wav, ExportContent::Mixed, 1.0, 1.0)).unwrap();
    assert_eq!(result.files.len(), 1);
    assert_close(result.duration, 30.0, 0.01, "duration");
    let wav = rehear_core::wav::read_wav(&result.files[0]).unwrap();
    assert_eq!(wav.sample_rate, 48_000);
    assert_eq!(wav.channels, 2);
    assert_eq!(wav.bits_per_sample, 24);
    assert_close(wav.planes[0].len() as f64 / 48_000.0, 30.0, 0.1, "file length");
    assert!(result.files[0].file_name().unwrap().to_string_lossy().ends_with("test - Mix.wav"));
}

#[test]
fn separate_files_have_correct_channel_layout() {
    let dir = TempDir::new();
    let (system, mic) = sources(15.0, 0.5, 0.5);
    let result = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Separate, 1.0, 1.0)).unwrap();
    assert_eq!(result.files.len(), 2);
    for f in &result.files {
        let wav = rehear_core::wav::read_wav(f).unwrap();
        let expected = if f.to_string_lossy().contains("Microfone") { 1 } else { 2 };
        assert_eq!(wav.channels, expected);
        assert_eq!(wav.sample_rate, 48_000);
    }
}

#[test]
fn both_produces_three_files_and_clamps_to_available_audio() {
    let dir = TempDir::new();
    let (system, mic) = sources(12.0, 0.5, 0.5);
    let result = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::Last(60.0), ExportFormat::Wav, ExportContent::Both, 1.0, 1.0)).unwrap();
    assert_eq!(result.files.len(), 3);
    // Asking for more than available exports what exists.
    assert!(result.duration < 13.0 && result.duration > 11.0, "{}", result.duration);
}

#[test]
fn mix_never_clips() {
    let dir = TempDir::new();
    // Two full-scale in-phase sines with 2x gain each would reach 4.0 without limiting.
    let (system, mic) = sources(12.0, 0.99, 0.99);
    let result = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Mixed, 2.0, 2.0)).unwrap();
    let planes = read_planes(&result.files[0]);
    let peak = planes.iter().flatten().fold(0f32, |m, v| m.max(v.abs()));
    assert!(peak <= 0.9, "peak {peak}");
    assert!(peak > 0.8, "limiter should keep level close to the ceiling ({peak})");
}

#[test]
fn gain_is_applied() {
    let dir = TempDir::new();
    let (system, mic) = sources(12.0, 0.4, 0.4);
    let result = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Separate, 0.5, 0.0)).unwrap();
    let sys = result.files.iter().find(|p| p.to_string_lossy().contains("Sistema")).unwrap();
    let micf = result.files.iter().find(|p| p.to_string_lossy().contains("Microfone")).unwrap();
    let sys_peak = read_planes(sys)[0][48_000..].iter().fold(0f32, |m, v| m.max(v.abs()));
    let mic_peak = read_planes(micf)[0].iter().fold(0f32, |m, v| m.max(v.abs()));
    assert_close(sys_peak as f64, 0.2, 0.03, "system peak");
    assert_close(mic_peak as f64, 0.0, 0.0001, "mic peak");
}

#[test]
fn export_with_only_one_source() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    SignalFeeder::new(&system, 48_000.0).feed(12.0, |n, _| 0.3 * (n as f32 * 0.06).sin());
    let result = export(&system.snapshot(), &[], &request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Both, 1.0, 1.0)).unwrap();
    assert_eq!(result.files.len(), 2); // mix + system
}

#[test]
fn empty_buffer_is_an_error() {
    let dir = TempDir::new();
    assert!(export(&[], &[], &request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Mixed, 1.0, 1.0)).is_err());
}

#[test]
fn m4a_without_platform_encoder_fails_cleanly() {
    let dir = TempDir::new();
    let (system, mic) = sources(11.0, 0.5, 0.5);
    let r = export(&system.snapshot(), &mic.snapshot(), &request(&dir, ExportRange::All, ExportFormat::M4a, ExportContent::Mixed, 1.0, 1.0));
    assert!(r.is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "no leftovers");
}

#[test]
fn decoded_audio_matches_source_across_segment_boundaries() {
    let dir = TempDir::new();
    // Any discontinuity at segment boundaries (pre-roll errors, missing packets) shows
    // up as a jump. The test codec outputs silence for a cold decoder's first packet, so
    // a missing pre-roll would fail here.
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    SignalFeeder::new(&mic, 48_000.0).feed(32.0, |n, _| 0.5 * (n as f32 * 2.0 * PI * 200.0 / 48_000.0).sin());
    let result = export(&[], &mic.snapshot(), &request(&dir, ExportRange::Last(25.0), ExportFormat::Wav, ExportContent::Separate, 1.0, 1.0)).unwrap();
    let samples = &read_planes(&result.files[0])[0];
    let mut max_jump = 0f32;
    for i in 2_400..samples.len() - 2_400 {
        max_jump = max_jump.max((samples[i] - samples[i - 1]).abs());
    }
    // Max slope of a 200 Hz 0.5 sine is ~0.013 per sample.
    assert!(max_jump < 0.05, "jump {max_jump}");
    let body = &samples[2_400..samples.len() - 2_400];
    let rms = (body.iter().map(|v| v * v).sum::<f32>() / body.len() as f32).sqrt();
    assert_close(rms as f64, 0.5 / 2f64.sqrt(), 0.02, "rms");
}

#[test]
fn export_does_not_interrupt_capture() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 3600.0);
    let mut feeder = SignalFeeder::new(&system, 48_000.0);
    feeder.feed(30.0, |n, _| 0.3 * (n as f32 * 0.05).sin());
    let snapshot = system.snapshot();
    let req = request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Mixed, 1.0, 1.0);
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| export(&snapshot, &[], &req));
        // Capture keeps running while the export reads the snapshot.
        feeder.feed(20.0, |n, _| 0.3 * (n as f32 * 0.05).sin());
        handle.join().unwrap().expect("export");
    });
    let status = system.status();
    assert_close(CLOCK.interval(status.latest_host.unwrap(), status.earliest_host.unwrap()), 50.0, 0.2, "buffer length");
    assert_eq!(status.dropped_records, 0);
}

#[test]
fn file_names_are_unique_and_no_temporary_files_remain() {
    let dir = TempDir::new();
    let (system, mic) = sources(11.0, 0.5, 0.5);
    let req = request(&dir, ExportRange::All, ExportFormat::Wav, ExportContent::Mixed, 1.0, 1.0);
    let a = export(&system.snapshot(), &mic.snapshot(), &req).unwrap();
    let b = export(&system.snapshot(), &mic.snapshot(), &req).unwrap();
    assert_ne!(a.files[0], b.files[0]);
    assert!(b.files[0].to_string_lossy().ends_with("test - Mix (2).wav"));
    let leftovers = std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.')).count();
    assert_eq!(leftovers, 0, "temporary files must be renamed or removed");
}

#[test]
fn limiter_on_synthetic_overs() {
    let mut limiter = Limiter::default();
    let n = 10_000;
    let mut planes = vec![
        (0..n).map(|i| 3.0 * (i as f32 * 0.01).sin()).collect::<Vec<_>>(),
        (0..n).map(|i| -2.5 * (i as f32 * 0.013).sin()).collect::<Vec<_>>(),
    ];
    limiter.process(&mut planes, n);
    for p in &planes {
        for &v in p {
            assert!(v.abs() <= limiter.ceiling + 1e-6);
        }
    }
    assert!(limiter.engaged_frames() > 0);
}

#[test]
fn limiter_leaves_quiet_audio_untouched() {
    let mut limiter = Limiter::default();
    let mut planes = vec![(0..4800).map(|i| 0.5 * (i as f32 * 0.02).sin()).collect::<Vec<_>>()];
    let original = planes.clone();
    limiter.process(&mut planes, 4800);
    assert_eq!(planes, original);
}
