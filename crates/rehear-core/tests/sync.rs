//! Independent sources must end up aligned on the host clock after resampling, drift
//! correction, encoding, segmenting and export (port of `SyncTests.swift`).

mod common;

use std::collections::HashSet;

use common::*;
use rehear_core::drift::{Decision, DriftCorrector};
use rehear_core::export::{ExportContent, ExportFormat, ExportRange, ExportRequest};
use rehear_core::pipeline::SourcePipeline;
use rehear_core::SourceKind;

const TOLERANCE: i64 = 48; // 1 ms at 48 kHz

fn export_separate(system: &SourcePipeline, mic: &SourcePipeline, dir: &TempDir) -> (Vec<f32>, Vec<f32>, f64) {
    let sys_snap = system.snapshot();
    let mic_snap = mic.snapshot();
    let request = ExportRequest::new(ExportRange::All, ExportFormat::Wav, ExportContent::Separate, 3600.0, dir.path(), "sync");
    let result = export(&sys_snap, &mic_snap, &request).unwrap();
    assert_eq!(result.files.len(), 2);
    let sys = result.files.iter().find(|p| p.to_string_lossy().contains("Sistema")).unwrap();
    let micf = result.files.iter().find(|p| p.to_string_lossy().contains("Microfone")).unwrap();
    let sys = read_planes(sys);
    let micp = read_planes(micf);
    assert_eq!(sys.len(), 2);
    assert_eq!(micp.len(), 1);
    (sys[0].clone(), micp[0].clone(), window_start_seconds(&[&sys_snap, &mic_snap]))
}

fn assert_click(samples: &[f32], expected: i64, window: i64, what: &str) -> i64 {
    let lo = (expected - window).max(0) as usize;
    let hi = ((expected + window) as usize).min(samples.len());
    let peak = peak_index(samples, lo..hi) as i64;
    assert!((peak - expected).abs() <= TOLERANCE, "{what}: peak {peak}, expected {expected}");
    peak
}

#[test]
fn different_rates_and_start_times_align_on_host_clock() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    // System at 44.1 kHz starting at t = 1.0 s, mic at 48 kHz starting at t = 1.37 s.
    let mut sys_feeder = SignalFeeder::with(&system, 44_100.0, 0.0, 1.0, 441);
    let mut mic_feeder = SignalFeeder::with(&mic, 48_000.0, 0.0, 1.37, 480);
    let clicks = [4.0, 13.5, 21.25];
    let sys_clicks: HashSet<usize> = clicks.iter().map(|&t| sys_feeder.frame_at(t)).collect();
    let mic_clicks: HashSet<usize> = clicks.iter().map(|&t| mic_feeder.frame_at(t)).collect();
    sys_feeder.feed(25.0, |n, _| if sys_clicks.contains(&n) { 0.9 } else { 0.0 });
    mic_feeder.feed(25.0, |n, _| if mic_clicks.contains(&n) { 0.9 } else { 0.0 });
    let (sys, mic_samples, window_start) = export_separate(&system, &mic, &dir);
    for t in clicks {
        let expected = ((t - window_start) * 48_000.0).round() as i64;
        let a = assert_click(&sys, expected, 2400, &format!("system click at {t}"));
        let b = assert_click(&mic_samples, expected, 2400, &format!("mic click at {t}"));
        assert!((a - b).abs() <= TOLERANCE, "sources aligned at {t}");
    }
}

#[test]
fn clock_drift_is_corrected() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    // Mic device 400 ppm fast, system 250 ppm slow: ~58 ms apart after 90 s without correction.
    let mut sys_feeder = SignalFeeder::with(&system, 48_000.0, -250.0, 1.0, 512);
    let mut mic_feeder = SignalFeeder::with(&mic, 48_000.0, 400.0, 1.0, 512);
    let clicks = [5.0, 45.0, 88.0];
    let sys_clicks: HashSet<usize> = clicks.iter().map(|&t| sys_feeder.frame_at(t)).collect();
    let mic_clicks: HashSet<usize> = clicks.iter().map(|&t| mic_feeder.frame_at(t)).collect();
    sys_feeder.feed(90.0, |n, _| if sys_clicks.contains(&n) { 0.9 } else { 0.0 });
    mic_feeder.feed(90.0, |n, _| if mic_clicks.contains(&n) { 0.9 } else { 0.0 });
    let (sys, mic_samples, window_start) = export_separate(&system, &mic, &dir);
    for t in clicks {
        let expected = ((t - window_start) * 48_000.0).round() as i64;
        assert_click(&sys, expected, 4800, &format!("system click at {t}"));
        assert_click(&mic_samples, expected, 4800, &format!("mic click at {t}"));
    }
}

#[test]
fn drift_of_hundreds_of_ppm_at_44100_is_corrected() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut sys_feeder = SignalFeeder::with(&system, 44_100.0, 300.0, 1.0, 441);
    let mut mic_feeder = SignalFeeder::with(&mic, 48_000.0, -300.0, 1.2, 480);
    let clicks = [10.0, 60.0];
    let sys_clicks: HashSet<usize> = clicks.iter().map(|&t| sys_feeder.frame_at(t)).collect();
    let mic_clicks: HashSet<usize> = clicks.iter().map(|&t| mic_feeder.frame_at(t)).collect();
    sys_feeder.feed(62.0, |n, _| if sys_clicks.contains(&n) { 0.9 } else { 0.0 });
    mic_feeder.feed(62.0, |n, _| if mic_clicks.contains(&n) { 0.9 } else { 0.0 });
    let (sys, mic_samples, window_start) = export_separate(&system, &mic, &dir);
    for t in clicks {
        let expected = ((t - window_start) * 48_000.0).round() as i64;
        assert_click(&sys, expected, 4800, &format!("system click at {t}"));
        assert_click(&mic_samples, expected, 4800, &format!("mic click at {t}"));
    }
}

#[test]
fn dropout_gap_is_filled_with_silence_keeping_sync() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut sys_feeder = SignalFeeder::new(&system, 48_000.0);
    let mut mic_feeder = SignalFeeder::new(&mic, 48_000.0);
    sys_feeder.feed_silence(10.0);
    mic_feeder.feed_silence(10.0);
    // The mic device drops out for 700 ms (no callbacks), then resumes.
    mic_feeder.host_offset_seconds = 0.7;
    let t = 15.0;
    let sys_click = sys_feeder.frame_at(t);
    let mic_click = mic_feeder.frame_at(t);
    sys_feeder.feed(10.0, |n, _| if n == sys_click { 0.9 } else { 0.0 });
    mic_feeder.feed(9.3, |n, _| if n == mic_click { 0.9 } else { 0.0 });
    let (sys, mic_samples, window_start) = export_separate(&system, &mic, &dir);
    let expected = ((t - window_start) * 48_000.0).round() as i64;
    assert_click(&sys, expected, 4800, "system");
    assert_click(&mic_samples, expected, 4800, "mic");
}

#[test]
fn overlapping_timestamps_discard_the_overlap() {
    let dir = TempDir::new();
    let system = make_pipeline(SourceKind::SYSTEM, 120.0);
    let mic = make_pipeline(SourceKind::MICROPHONE, 120.0);
    let mut sys_feeder = SignalFeeder::new(&system, 48_000.0);
    let mut mic_feeder = SignalFeeder::new(&mic, 48_000.0);
    sys_feeder.feed_silence(10.0);
    mic_feeder.feed_silence(10.0);
    // The mic timestamps jump 300 ms back (e.g. a device reset): the overlap is dropped.
    mic_feeder.host_offset_seconds = -0.3;
    let t = 16.0;
    let sys_click = sys_feeder.frame_at(t);
    let mic_click = mic_feeder.frame_at(t);
    sys_feeder.feed(10.0, |n, _| if n == sys_click { 0.9 } else { 0.0 });
    mic_feeder.feed(10.3, |n, _| if n == mic_click { 0.9 } else { 0.0 });
    let (sys, mic_samples, window_start) = export_separate(&system, &mic, &dir);
    let expected = ((t - window_start) * 48_000.0).round() as i64;
    assert_click(&sys, expected, 4800, "system");
    assert_click(&mic_samples, expected, 4800, "mic");
}

#[test]
fn drift_corrector_decisions() {
    let mut c = DriftCorrector::default();
    assert_eq!(c.evaluate(0.0, 512), Decision::None);
    assert_eq!(c.evaluate(3_000.0, 512), Decision::InsertSilence(3_000));
    assert_eq!(c.evaluate(-3_000.0, 512), Decision::Discard(3_000));
    assert_eq!(c.evaluate(10.0 * 48_000.0, 512), Decision::Restart);
    c.reset();
    // A persistent +30 frame error eventually triggers single-sample duplication.
    let mut decisions = Vec::new();
    for _ in 0..200 {
        decisions.push(c.evaluate(30.0, 512));
    }
    assert!(decisions.contains(&Decision::DuplicateSample));
    assert!(!decisions.contains(&Decision::DropSample));
    c.reset();
    for _ in 0..200 {
        decisions.push(c.evaluate(-30.0, 512));
    }
    assert!(decisions.contains(&Decision::DropSample));
    // Thresholds are the macOS ones: 0.5 ms tolerance, 50 ms gap, 5 s fill.
    let d = DriftCorrector::default();
    assert_eq!((d.tolerance, d.gap_threshold, d.maximum_fill, d.smoothing), (24.0, 2_400.0, 240_000.0, 0.05));
}

#[test]
fn resampler_keeps_amplitude_and_timing() {
    use rehear_core::resampler::Resampler;
    let mut r = Resampler::new(44_100.0, 48_000.0, 1);
    let input: Vec<f32> = (0..44_100).map(|n| 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / 44_100.0).sin()).collect();
    let mut out = vec![Vec::new()];
    for chunk in input.chunks(441) {
        r.process(&[chunk], &mut out);
    }
    r.flush(&mut out);
    assert_eq!(out[0].len(), 48_000);
    // Compare against the ideal 48 kHz sine away from the edges.
    let mut max_err = 0f32;
    for (j, &v) in out[0].iter().enumerate().take(47_000).skip(1000) {
        let ideal = 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * j as f32 / 48_000.0).sin();
        max_err = max_err.max((v - ideal).abs());
    }
    assert!(max_err < 0.002, "max error {max_err}");
}
