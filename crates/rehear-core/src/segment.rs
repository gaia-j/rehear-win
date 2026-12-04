//! Immutable groups of ~10 s of encoded packets, kept in RAM or on disk.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::clock::HostClock;
use crate::constants::{SourceKind, AUTOMATIC_RAM_LIMIT_SECONDS, SAMPLE_RATE};

/// Where finished segments are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorageMode {
    /// RAM for buffers up to 10 min, disk for longer ones.
    #[default]
    Automatic,
    Memory,
    Disk,
}

impl StorageMode {
    pub const ALL: [StorageMode; 3] = [StorageMode::Automatic, StorageMode::Memory, StorageMode::Disk];

    pub fn resolved(self, buffer_seconds: f64) -> StorageMode {
        match self {
            StorageMode::Automatic => {
                if buffer_seconds <= AUTOMATIC_RAM_LIMIT_SECONDS {
                    StorageMode::Memory
                } else {
                    StorageMode::Disk
                }
            }
            other => other,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            StorageMode::Automatic => "automatic",
            StorageMode::Memory => "memory",
            StorageMode::Disk => "disk",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.id() == id)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            StorageMode::Automatic => "Automático (RAM até 10 min)",
            StorageMode::Memory => "Memória (RAM)",
            StorageMode::Disk => "Disco",
        }
    }
}

enum Backing {
    Memory(Arc<[u8]>),
    File(PathBuf),
}

/// The encoded bytes of one segment, in RAM or in a file.
///
/// Segments are shared through `Arc`, so a segment that expires while an export still
/// reads it stays valid; the file is deleted when the last reference goes away.
pub struct PacketStore {
    backing: Mutex<Backing>,
}

impl PacketStore {
    pub fn new(data: Vec<u8>) -> Self {
        Self { backing: Mutex::new(Backing::Memory(Arc::from(data.into_boxed_slice()))) }
    }

    pub fn is_on_disk(&self) -> bool {
        matches!(*self.backing.lock().unwrap_or_else(std::sync::PoisonError::into_inner), Backing::File(_))
    }

    pub fn file_path(&self) -> Option<PathBuf> {
        match &*self.backing.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            Backing::File(p) => Some(p.clone()),
            Backing::Memory(_) => None,
        }
    }

    pub fn data(&self) -> std::io::Result<Arc<[u8]>> {
        let path = match &*self.backing.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            Backing::Memory(d) => return Ok(d.clone()),
            Backing::File(p) => p.clone(),
        };
        Ok(Arc::from(std::fs::read(path)?.into_boxed_slice()))
    }

    /// Writes the bytes to `path` and releases the RAM copy. Runs on the disk writer thread.
    pub fn move_to_disk(&self, path: &Path) -> std::io::Result<()> {
        let data = match &*self.backing.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            Backing::Memory(d) => d.clone(),
            Backing::File(_) => return Ok(()),
        };
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, path)?;
        *self.backing.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Backing::File(path.to_path_buf());
        Ok(())
    }
}

impl Drop for PacketStore {
    fn drop(&mut self) {
        if let Ok(b) = self.backing.get_mut() {
            if let Backing::File(p) = b {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// An immutable group of consecutive packets of one source.
///
/// Timing model: inside a run the pipeline keeps PCM frame `k` at host time
/// `run_anchor_host + k / 48000` (drift corrected). Packet `p` decodes, after the codec
/// delay, to run frames `[p * fpp - delay, (p + 1) * fpp - delay)`.
pub struct Segment {
    pub source: SourceKind,
    pub run_id: u64,
    pub run_anchor_host: u64,
    pub first_packet: i64,
    pub packet_sizes: Vec<u32>,
    pub frames_per_packet: usize,
    pub codec_delay: usize,
    pub magic_cookie: Option<Arc<[u8]>>,
    pub store: PacketStore,
    pub is_partial: bool,
}

impl Segment {
    pub fn packet_count(&self) -> usize {
        self.packet_sizes.len()
    }

    pub fn end_packet(&self) -> i64 {
        self.first_packet + self.packet_count() as i64
    }

    pub fn byte_count(&self) -> usize {
        self.packet_sizes.iter().map(|&s| s as usize).sum()
    }

    /// First run frame represented by this segment (negative for the priming packets).
    pub fn start_run_frame(&self) -> i64 {
        self.first_packet * self.frames_per_packet as i64 - self.codec_delay as i64
    }

    pub fn end_run_frame(&self) -> i64 {
        self.end_packet() * self.frames_per_packet as i64 - self.codec_delay as i64
    }

    pub fn duration(&self) -> f64 {
        (self.packet_count() * self.frames_per_packet) as f64 / SAMPLE_RATE
    }

    pub fn host_time_of_run_frame(&self, frame: i64, clock: &HostClock) -> u64 {
        clock.adding(frame as f64 / SAMPLE_RATE, self.run_anchor_host)
    }

    pub fn start_host(&self, clock: &HostClock) -> u64 {
        self.host_time_of_run_frame(self.start_run_frame().max(0), clock)
    }

    pub fn end_host(&self, clock: &HostClock) -> u64 {
        self.host_time_of_run_frame(self.end_run_frame(), clock)
    }

    /// True when `next` continues this segment without a gap in the same encoder run.
    pub fn is_continued_by(&self, next: &Segment) -> bool {
        next.run_id == self.run_id && next.first_packet == self.end_packet()
    }
}
