//! Ring buffer: round trip, channel mapping, overflow, wrap-around, concurrency.

use rehear_core::ring::{AudioRing, ReadOutcome, FLAG_HOST_TIME_ESTIMATED};

fn planes(ch: usize, n: usize) -> Vec<Vec<f32>> {
    vec![vec![0f32; n]; ch]
}

#[test]
fn round_trip_preserves_samples_and_header() {
    let (mut p, mut c) = AudioRing::with_capacity(1 << 16, 2).unwrap();
    let left: Vec<f32> = (0..300).map(|i| i as f32 / 300.0).collect();
    let right: Vec<f32> = (0..300).map(|i| -(i as f32) / 300.0).collect();
    assert!(p.write_planar(42, 44_100.0, &[&left, &right], FLAG_HOST_TIME_ESTIMATED));
    let h = c.peek_header().unwrap();
    assert_eq!(h.host_time, 42);
    assert_eq!(h.sample_rate, 44_100.0);
    assert_eq!(h.frame_count, 300);
    assert_eq!(h.channel_count, 2);
    assert_eq!(h.flags, FLAG_HOST_TIME_ESTIMATED);
    let mut dst = planes(2, 512);
    assert!(matches!(c.read(&mut dst), Some(ReadOutcome::Data(_))));
    assert_eq!(&dst[0][..300], &left[..]);
    assert_eq!(&dst[1][..300], &right[..]);
    assert!(c.peek_header().is_none());
}

#[test]
fn mono_to_stereo_duplicates_and_stereo_to_mono_averages() {
    let (mut p, mut c) = AudioRing::with_capacity(1 << 16, 2).unwrap();
    let mono = vec![0.5f32; 10];
    assert!(p.write_planar(1, 48_000.0, &[&mono], 0));
    let mut dst = planes(2, 16);
    c.read(&mut dst).unwrap();
    assert_eq!(dst[0][..10], dst[1][..10]);
    assert_eq!(dst[1][3], 0.5);

    let (mut p, mut c) = AudioRing::with_capacity(1 << 16, 1).unwrap();
    // Interleaved stereo [L, R] = [1, 0] -> mono 0.5
    let inter: Vec<f32> = (0..20).map(|i| if i % 2 == 0 { 1.0 } else { 0.0 }).collect();
    assert!(p.write_interleaved(1, 48_000.0, &inter, 2, 0));
    let mut dst = planes(1, 16);
    c.read(&mut dst).unwrap();
    assert!(dst[0][..10].iter().all(|&v| v == 0.5));
}

#[test]
fn overflow_drops_and_counts_records() {
    let (mut p, mut c) = AudioRing::with_capacity(4096, 1).unwrap();
    let data = vec![0.1f32; 256]; // 1024 + 32 bytes per record
    let mut accepted = 0;
    for i in 0..10 {
        if p.write_planar(i, 48_000.0, &[&data], 0) {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 3);
    assert_eq!(p.dropped_records(), 7);
    assert_eq!(c.dropped_records(), 7);
    let mut dst = planes(1, 256);
    let mut read = 0;
    while let Some(ReadOutcome::Data(h)) = c.read(&mut dst) {
        assert_eq!(h.host_time, read);
        read += 1;
    }
    assert_eq!(read, 3);
    // Space is available again.
    assert!(p.write_planar(99, 48_000.0, &[&data], 0));
}

#[test]
fn wrap_around_keeps_data_intact() {
    // Capacity deliberately not a multiple of the record size.
    let (mut p, mut c) = AudioRing::with_capacity(5_000, 2).unwrap();
    let mut dst = planes(2, 300);
    for round in 0..500u64 {
        let n = 37 + (round as usize * 13) % 250;
        let l: Vec<f32> = (0..n).map(|i| (round as f32) + i as f32 * 1e-3).collect();
        let r: Vec<f32> = l.iter().map(|v| -v).collect();
        assert!(p.write_planar(round, 48_000.0, &[&l, &r], 0));
        match c.read(&mut dst) {
            Some(ReadOutcome::Data(h)) => {
                assert_eq!(h.host_time, round);
                assert_eq!(h.frame_count as usize, n);
                assert_eq!(&dst[0][..n], &l[..]);
                assert_eq!(&dst[1][..n], &r[..]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(p.dropped_records(), 0);
}

#[test]
fn too_small_destination_skips_the_record() {
    let (mut p, mut c) = AudioRing::with_capacity(1 << 16, 1).unwrap();
    assert!(p.write_planar(1, 48_000.0, &[&vec![0.2f32; 100]], 0));
    assert!(p.write_planar(2, 48_000.0, &[&vec![0.3f32; 10]], 0));
    let mut small = planes(1, 50);
    assert!(matches!(c.read(&mut small), Some(ReadOutcome::Skipped(h)) if h.host_time == 1));
    assert!(matches!(c.read(&mut small), Some(ReadOutcome::Data(h)) if h.host_time == 2));
}

#[test]
fn silence_records_carry_no_samples() {
    let (mut p, mut c) = AudioRing::with_capacity(4096, 2).unwrap();
    // 10 s of silence fits in a 4 KB ring because only the header is stored.
    assert!(p.write_silence(5, 48_000.0, 480_000, 0));
    let mut dst = planes(2, 16);
    match c.read(&mut dst) {
        Some(ReadOutcome::Silence(h)) => assert_eq!(h.frame_count, 480_000),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(c.readable_bytes(), 0);
}

#[test]
fn reset_discards_everything() {
    let (mut p, mut c) = AudioRing::with_capacity(1 << 16, 1).unwrap();
    for i in 0..5 {
        p.write_planar(i, 48_000.0, &[&[0.1f32; 64]], 0);
    }
    c.reset();
    assert!(c.peek_header().is_none());
}

#[test]
fn concurrent_producer_and_consumer_see_every_record_in_order() {
    let (mut p, mut c) = AudioRing::new(48_000.0, 2, 0.05).unwrap();
    const RECORDS: u64 = 50_000;
    let producer = std::thread::spawn(move || {
        let mut i = 0u64;
        let mut l = [0f32; 96];
        let mut r = [0f32; 96];
        while i < RECORDS {
            for k in 0..96 {
                l[k] = (i % 1000) as f32 + k as f32 * 1e-3;
                r[k] = -l[k];
            }
            if p.write_planar(i, 48_000.0, &[&l, &r], 0) {
                i += 1;
            } else {
                std::thread::yield_now();
            }
        }
        p.dropped_records()
    });
    let mut dst = planes(2, 96);
    let mut expected = 0u64;
    while expected < RECORDS {
        match c.read(&mut dst) {
            Some(ReadOutcome::Data(h)) => {
                assert_eq!(h.host_time, expected);
                for k in 0..96 {
                    let v = (expected % 1000) as f32 + k as f32 * 1e-3;
                    assert_eq!(dst[0][k], v);
                    assert_eq!(dst[1][k], -v);
                }
                expected += 1;
            }
            Some(other) => panic!("unexpected {other:?}"),
            None => std::thread::yield_now(),
        }
    }
    let dropped = producer.join().unwrap();
    // Every refused write was retried, so all records arrived; drops were only counted.
    assert!(dropped < RECORDS * 100);
}
