//! Streams decoded PCM of one source onto a common 48 kHz timeline.
//!
//! Timeline frame 0 is `window_start` (a host time). Reads must be monotonic. Only the
//! segments needed for the requested range are decoded, and only a few seconds of PCM
//! are kept in memory at any time, so exporting a 60 minute buffer uses bounded RAM.

use std::sync::Arc;

use crate::clock::HostClock;
use crate::codec::{AudioDecoder, Codec};
use crate::constants::SAMPLE_RATE;
use crate::error::Result;
use crate::segment::Segment;

/// Packets decoded and discarded before the first needed packet so that the decoder's
/// overlap-add state is warm (AAC needs the previous packet).
pub const PREROLL_PACKETS: usize = 3;

struct Group {
    segments: Vec<Arc<Segment>>,
    /// timeline frame = run frame + offset
    offset: i64,
}

struct Chunk {
    start: i64,
    planes: Vec<Vec<f32>>,
}

impl Chunk {
    fn end(&self) -> i64 {
        self.start + self.planes.first().map_or(0, |p| p.len()) as i64
    }
}

pub struct TimelineReader<'a> {
    codec: &'a dyn Codec,
    channels: usize,
    groups: Vec<Group>,
    group_index: usize,
    segment_index: usize,
    decoder: Option<Box<dyn AudioDecoder>>,
    decode_position: i64,
    chunks: Vec<Chunk>,
}

impl<'a> TimelineReader<'a> {
    pub fn new(codec: &'a dyn Codec, segments: &[Arc<Segment>], window_start: u64, clock: &HostClock, channels: usize) -> Self {
        let mut groups = Vec::new();
        let mut current: Vec<Arc<Segment>> = Vec::new();
        let make = |segs: Vec<Arc<Segment>>| {
            let anchor = segs[0].run_anchor_host;
            let offset = (clock.interval(anchor, window_start) * SAMPLE_RATE).round() as i64;
            Group { segments: segs, offset }
        };
        for segment in segments {
            if let Some(last) = current.last() {
                if !last.is_continued_by(segment) {
                    groups.push(make(std::mem::take(&mut current)));
                }
            }
            current.push(segment.clone());
        }
        if !current.is_empty() {
            groups.push(make(current));
        }
        Self {
            codec,
            channels,
            groups,
            group_index: 0,
            segment_index: 0,
            decoder: None,
            decode_position: 0,
            chunks: Vec::new(),
        }
    }

    fn has_more_data(&self) -> bool {
        self.group_index < self.groups.len()
    }

    /// Writes timeline frames `[position, position + frames)` into `planes`
    /// (`channels` planes of at least `frames` samples). Frames without audio are zero.
    pub fn read(&mut self, planes: &mut [Vec<f32>], position: i64, frames: usize) -> Result<()> {
        for plane in planes.iter_mut().take(self.channels) {
            plane[..frames].fill(0.0);
        }
        let end = position + frames as i64;
        self.chunks.retain(|c| c.end() > position);

        while self.has_more_data()
            && self.chunks.last().map_or(self.decode_position, |c| c.end()) < end
            && self.decode_position_or_next_group_start() < end
        {
            self.decode_next(position)?;
            self.chunks.retain(|c| c.end() > position);
        }

        for chunk in &self.chunks {
            if chunk.start >= end || chunk.end() <= position {
                continue;
            }
            let from = chunk.start.max(position);
            let to = chunk.end().min(end);
            let count = (to - from) as usize;
            let src = (from - chunk.start) as usize;
            let dst = (from - position) as usize;
            for ch in 0..self.channels {
                planes[ch][dst..dst + count].copy_from_slice(&chunk.planes[ch][src..src + count]);
            }
        }
        Ok(())
    }

    /// Timeline position of the next audio this reader would produce.
    fn decode_position_or_next_group_start(&self) -> i64 {
        if !self.has_more_data() {
            return i64::MAX;
        }
        if self.decoder.is_some() {
            return self.decode_position;
        }
        let group = &self.groups[self.group_index];
        group.segments[self.segment_index].start_run_frame().max(0) + group.offset
    }

    fn decode_next(&mut self, position: i64) -> Result<()> {
        let group_index = self.group_index;
        let offset = self.groups[group_index].offset;
        let channels = self.channels;

        if self.decoder.is_none() {
            let segments = &self.groups[group_index].segments;
            // Skip segments that end before the requested position.
            while self.segment_index < segments.len() - 1 && segments[self.segment_index].end_run_frame() + offset <= position {
                self.segment_index += 1;
            }
            let segment = segments[self.segment_index].clone();
            let mut decoder = self.codec.new_decoder(channels, segment.magic_cookie.as_deref())?;
            let mut preroll = 0;
            if self.segment_index > 0 {
                preroll = PREROLL_PACKETS.min(segments[self.segment_index - 1].packet_count());
            }
            // Output frame j of a cold-started decoder fed from packet q maps to run
            // frame q * fpp + j - codec_delay.
            let first_packet = segment.first_packet - preroll as i64;
            self.decode_position = first_packet * segment.frames_per_packet as i64 - segment.codec_delay as i64 + offset;
            if preroll > 0 {
                let previous = segments[self.segment_index - 1].clone();
                let data = previous.store.data()?;
                let n = previous.packet_sizes.len();
                let sizes = &previous.packet_sizes[n - preroll..];
                let skip: usize = previous.packet_sizes[..n - preroll].iter().map(|&s| s as usize).sum();
                let chunks = &mut self.chunks;
                let pos = &mut self.decode_position;
                decoder.decode(&data[skip..], sizes, &mut |pcm| collect(chunks, pos, channels, pcm))?;
            }
            self.decoder = Some(decoder);
        }

        let segment = self.groups[group_index].segments[self.segment_index].clone();
        let data = segment.store.data()?;
        {
            let chunks = &mut self.chunks;
            let pos = &mut self.decode_position;
            let decoder = self.decoder.as_mut().unwrap();
            decoder.decode(&data, &segment.packet_sizes, &mut |pcm| collect(chunks, pos, channels, pcm))?;
        }
        self.segment_index += 1;
        if self.segment_index >= self.groups[group_index].segments.len() {
            self.decoder = None;
            self.group_index += 1;
            self.segment_index = 0;
        }
        Ok(())
    }
}

fn collect(chunks: &mut Vec<Chunk>, position: &mut i64, channels: usize, pcm: &[&[f32]]) {
    let count = pcm.first().map_or(0, |p| p.len());
    if count == 0 {
        return;
    }
    let planes = (0..channels).map(|ch| pcm[ch.min(pcm.len() - 1)].to_vec()).collect();
    chunks.push(Chunk { start: *position, planes });
    *position += count as i64;
}
