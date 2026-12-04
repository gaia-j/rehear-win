//! Fixed audio parameters of the rolling buffer (same values as the macOS version).

/// Internal sample rate of every stored stream.
pub const SAMPLE_RATE: f64 = 48_000.0;
/// Integer form of [`SAMPLE_RATE`].
pub const SAMPLE_RATE_HZ: u32 = 48_000;
/// Nominal segment length.
pub const SEGMENT_SECONDS: f64 = 10.0;

pub const MINIMUM_BUFFER_SECONDS: f64 = 30.0;
pub const MAXIMUM_BUFFER_SECONDS: f64 = 60.0 * 60.0;
/// In automatic storage mode, buffers up to this length stay in RAM.
pub const AUTOMATIC_RAM_LIMIT_SECONDS: f64 = 10.0 * 60.0;
/// After a save, audio older than this many seconds before the end of the saved clip
/// is discarded. The short tail keeps the next save from starting on a hard cut.
pub const POST_SAVE_OVERLAP_SECONDS: f64 = 3.0;

/// How often the processing thread drains the real-time rings.
pub const PROCESSING_INTERVAL_SECONDS: f64 = 1.0;
/// Seconds of audio each real-time ring can hold (several processing intervals).
pub const RING_SECONDS: f64 = 4.0;

/// Packets per segment for a codec with `frames_per_packet` frames per packet
/// (469 packets = ~10.005 s for AAC-LC).
pub fn packets_per_segment(frames_per_packet: usize) -> usize {
    (SEGMENT_SECONDS * SAMPLE_RATE / frames_per_packet as f64).ceil() as usize
}

/// Description of one captured source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceKind {
    pub id: &'static str,
    pub display_name: &'static str,
    pub channels: usize,
    pub bit_rate: u32,
}

impl SourceKind {
    pub const SYSTEM: SourceKind = SourceKind {
        id: "system",
        display_name: "Sistema",
        channels: 2,
        bit_rate: 192_000,
    };
    pub const MICROPHONE: SourceKind = SourceKind {
        id: "mic",
        display_name: "Microfone",
        channels: 1,
        bit_rate: 96_000,
    };
}

impl std::fmt::Display for SourceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id)
    }
}
