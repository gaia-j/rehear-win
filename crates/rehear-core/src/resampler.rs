//! Streaming windowed-sinc sample-rate converter (to the internal 48 kHz).
//!
//! On Windows the capture streams normally ask WASAPI for 48 kHz directly
//! (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`), so this is only used when a device refuses
//! that, and by the future Linux port. It lives in the core so the timing model can be
//! tested with sources at other rates (e.g. 44.1 kHz).
//!
//! Timing is exact: output frame `j` is the input signal interpolated at input position
//! `j * in_rate / out_rate`, so the resampler adds no time offset. Because each output
//! needs `half_width` future input samples, outputs lag the input slightly inside a
//! stream; [`Resampler::flush`] emits the outputs still owed (with zero look-ahead).

use std::f64::consts::PI;

const BASE_HALF_WIDTH: usize = 16;
const PHASES: usize = 256;
const KAISER_BETA: f64 = 8.0;
const ROLL_OFF: f64 = 0.95;

pub struct Resampler {
    channels: usize,
    step: f64,
    half_width: usize,
    taps: usize,
    table: Vec<f32>,
    buf: Vec<Vec<f32>>,
    buf_start: i64,
    total_in: i64,
    next_out: u64,
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new(input_rate: f64, output_rate: f64, channels: usize) -> Self {
        let step = input_rate / output_rate;
        let fc = if step > 1.0 { 1.0 / step } else { 1.0 } * ROLL_OFF;
        let half_width = ((BASE_HALF_WIDTH as f64) / fc.min(1.0)).ceil() as usize;
        let taps = 2 * half_width;
        let norm = bessel_i0(KAISER_BETA);
        let mut table = vec![0f32; (PHASES + 1) * taps];
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row = &mut table[p * taps..(p + 1) * taps];
            let mut sum = 0.0;
            let mut values = vec![0f64; taps];
            for (m, v) in values.iter_mut().enumerate() {
                let x = frac + half_width as f64 - 1.0 - m as f64;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { (PI * fc * x).sin() / (PI * fc * x) };
                let r = x / half_width as f64;
                let w = if r.abs() >= 1.0 { 0.0 } else { bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / norm };
                *v = fc * sinc * w;
                sum += *v;
            }
            for (dst, v) in row.iter_mut().zip(values) {
                *dst = (v / sum) as f32;
            }
        }
        let mut r = Self {
            channels,
            step,
            half_width,
            taps,
            table,
            buf: vec![Vec::new(); channels],
            buf_start: 0,
            total_in: 0,
            next_out: 0,
        };
        r.reset();
        r
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Ratio output/input.
    pub fn ratio(&self) -> f64 {
        1.0 / self.step
    }

    /// Restarts the stream (history is cleared).
    pub fn reset(&mut self) {
        for b in &mut self.buf {
            b.clear();
            b.resize(self.half_width, 0.0);
        }
        self.buf_start = -(self.half_width as i64);
        self.total_in = 0;
        self.next_out = 0;
    }

    #[inline]
    fn output_at(&self, ch: usize, t: f64) -> f32 {
        let i0 = t.floor();
        let frac = t - i0;
        let i0 = i0 as i64;
        let pos = frac * PHASES as f64;
        let p = (pos as usize).min(PHASES - 1);
        let a = (pos - p as f64) as f32;
        let row0 = &self.table[p * self.taps..(p + 1) * self.taps];
        let row1 = &self.table[(p + 1) * self.taps..(p + 2) * self.taps];
        let start = (i0 - self.half_width as i64 + 1 - self.buf_start) as usize;
        let x = &self.buf[ch][start..start + self.taps];
        let mut acc0 = 0f32;
        let mut acc1 = 0f32;
        for m in 0..self.taps {
            acc0 += x[m] * row0[m];
            acc1 += x[m] * row1[m];
        }
        acc0 + (acc1 - acc0) * a
    }

    fn emit(&mut self, out: &mut [Vec<f32>], limit_exclusive: i64, require_lookahead: bool) {
        loop {
            let t = self.next_out as f64 * self.step;
            let i0 = t.floor() as i64;
            if require_lookahead {
                if i0 + self.half_width as i64 > self.total_in - 1 {
                    break;
                }
            } else if t >= limit_exclusive as f64 {
                break;
            }
            for (ch, plane) in out.iter_mut().enumerate().take(self.channels) {
                let v = self.output_at(ch, t);
                plane.push(v);
            }
            self.next_out += 1;
        }
    }

    fn trim(&mut self) {
        let t = self.next_out as f64 * self.step;
        let keep_from = t.floor() as i64 - self.half_width as i64 + 1;
        let drop = (keep_from - self.buf_start).max(0) as usize;
        if drop > 4096 {
            for b in &mut self.buf {
                b.drain(..drop);
            }
            self.buf_start += drop as i64;
        }
    }

    /// Feeds `input` (one slice per channel) and appends every output that can be
    /// computed to `out` (one vector per channel).
    pub fn process(&mut self, input: &[&[f32]], out: &mut [Vec<f32>]) {
        let n = input.first().map_or(0, |p| p.len());
        for (ch, b) in self.buf.iter_mut().enumerate() {
            b.extend_from_slice(input[ch.min(input.len() - 1)]);
        }
        self.total_in += n as i64;
        self.emit(out, 0, true);
        self.trim();
    }

    /// Emits the outputs owed for all input fed so far (positions before the end of the
    /// input), treating future input as silence, then resets the stream.
    pub fn flush(&mut self, out: &mut [Vec<f32>]) {
        for b in &mut self.buf {
            b.extend(std::iter::repeat(0.0).take(self.taps + 1));
        }
        let limit = self.total_in;
        self.emit(out, limit, false);
        self.reset();
    }
}
