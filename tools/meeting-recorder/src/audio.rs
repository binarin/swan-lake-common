//! Audio for whisper: the recording at 16 kHz, mixed down to mono and cut
//! into pieces at quiet spots, so that no request hits the server's upload
//! limit or timeout. Both channels' levels are kept per 10 ms frame, for
//! telling who spoke a segment.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// What whisper works at.
pub const RATE: usize = 16_000;
/// Samples per level frame: 10 ms.
pub const FRAME: usize = RATE / 100;
/// A cut goes in the middle of the quietest stretch this long.
const QUIET_FRAMES: usize = 50;
/// A cut is searched for this far either side of the chunk length.
const SEARCH_SECS: usize = 30;
/// A remainder shorter than this at the end is not sent: whisper invents
/// text for near-empty input.
const MIN_TAIL: usize = RATE / 2;
/// Levels are floored here, so that digital silence still has a number.
pub const FLOOR_DB: f64 = -120.0;

/// Decodes a recording to interleaved 16 kHz stereo samples, channel 0
/// first, and hands them to `sink` in blocks.
pub trait Decoder {
    fn decode(&self, path: &Path, sink: &mut dyn FnMut(&[i16]) -> Result<()>) -> Result<()>;
}

pub struct Ffmpeg;

impl Decoder for Ffmpeg {
    fn decode(&self, path: &Path, sink: &mut dyn FnMut(&[i16]) -> Result<()>) -> Result<()> {
        let mut child = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-ac", "2", "-ar", &RATE.to_string()])
            .args(["-f", "s16le", "-"])
            .stdout(Stdio::piped())
            .spawn()
            .context("starting ffmpeg")?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut buf = vec![0u8; 1 << 16];
        let mut have = 0;
        let mut samples = Vec::with_capacity(buf.len() / 2);
        let fed = loop {
            let n = match stdout.read(&mut buf[have..]) {
                Ok(0) => break Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => break Err(e).context("reading from ffmpeg"),
            };
            have += n;
            // Whole stereo frames only; the rest waits for the next read.
            let usable = have - have % 4;
            samples.clear();
            samples.extend(
                buf[..usable]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&b| i16::from_le_bytes(b)),
            );
            buf.copy_within(usable..have, 0);
            have -= usable;
            if let Err(e) = sink(&samples) {
                break Err(e);
            }
        };
        drop(stdout);
        if fed.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().context("waiting for ffmpeg")?;
        fed?;
        if !status.success() {
            bail!("ffmpeg could not decode {}: {status}", path.display());
        }
        Ok(())
    }
}

/// Sums of squares of one frame, per channel.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Energy {
    me: f64,
    them: f64,
}

/// Both channels' levels over the whole recording, per frame.
#[derive(Debug, Default, Clone)]
pub struct Levels {
    frames: Vec<Energy>,
}

fn db(sum_sq: f64, samples: usize) -> f64 {
    if samples == 0 || sum_sq <= 0.0 {
        return FLOOR_DB;
    }
    let rms = (sum_sq / samples as f64).sqrt() / 32768.0;
    (20.0 * rms.log10()).max(FLOOR_DB)
}

impl Levels {
    /// RMS level of each channel (`me`, `them`) from `start` to `end`
    /// seconds, in dBFS; at least one frame is measured.
    pub fn db(&self, start: f64, end: f64) -> (f64, f64) {
        let len = self.frames.len();
        let from = ((start.max(0.0) * 100.0).floor() as usize).min(len);
        let to = ((end * 100.0).ceil() as usize).clamp(from, len);
        let to = if to == from { (from + 1).min(len) } else { to };
        let from = from.min(to.saturating_sub(1));
        let frames = &self.frames[from..to];
        let n = frames.len() * FRAME;
        let me = frames.iter().map(|e| e.me).sum();
        let them = frames.iter().map(|e| e.them).sum();
        (db(me, n), db(them, n))
    }
}

/// A piece of the mono mix to send, starting `offset` seconds into the
/// recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub offset: f64,
    pub samples: Vec<i16>,
}

/// Turns the decoded stereo stream into chunks of about `chunk` samples
/// and the levels.
pub struct Chunker {
    chunk: usize,
    search: usize,
    levels: Levels,
    /// The current frame, not yet complete.
    frame: Energy,
    frame_len: usize,
    /// Mono samples not yet in a chunk; starts at a frame boundary.
    pending: Vec<i16>,
    pending_start: usize,
}

impl Chunker {
    pub fn new(chunk_secs: u32) -> Self {
        let chunk = (chunk_secs as usize).max(2 * SEARCH_SECS) * RATE;
        Self::with_sizes(chunk, SEARCH_SECS * RATE)
    }

    fn with_sizes(chunk: usize, search: usize) -> Self {
        Self {
            chunk,
            search,
            levels: Levels::default(),
            frame: Energy::default(),
            frame_len: 0,
            pending: Vec::new(),
            pending_start: 0,
        }
    }

    /// Takes interleaved samples, `me` then `them`; returns the chunks
    /// completed by them.
    pub fn push(&mut self, stereo: &[i16]) -> Vec<Chunk> {
        for pair in stereo.as_chunks::<2>().0 {
            let (me, them) = (pair[0] as f64, pair[1] as f64);
            self.frame.me += me * me;
            self.frame.them += them * them;
            self.frame_len += 1;
            if self.frame_len == FRAME {
                self.levels.frames.push(self.frame);
                self.frame = Energy::default();
                self.frame_len = 0;
            }
            self.pending
                .push(((pair[0] as i32 + pair[1] as i32) / 2) as i16);
        }
        let mut chunks = Vec::new();
        while self.pending.len() >= self.chunk + self.search {
            let cut = quietest_cut(
                &self.pending,
                self.chunk - self.search,
                self.chunk + self.search,
            );
            let rest = self.pending.split_off(cut);
            let samples = std::mem::replace(&mut self.pending, rest);
            chunks.push(Chunk {
                offset: self.pending_start as f64 / RATE as f64,
                samples,
            });
            self.pending_start += cut;
        }
        chunks
    }

    /// The last chunk, if long enough to send, and the levels.
    pub fn finish(mut self) -> (Option<Chunk>, Levels) {
        if self.frame_len > 0 {
            self.levels.frames.push(self.frame);
        }
        let tail = (self.pending.len() >= MIN_TAIL).then(|| Chunk {
            offset: self.pending_start as f64 / RATE as f64,
            samples: self.pending,
        });
        (tail, self.levels)
    }
}

/// Where to cut `samples` between `lo` and `hi`: the middle of the
/// quietest stretch there, on a frame boundary. Of a run of equally quiet
/// stretches (a pause longer than one), the middle one.
fn quietest_cut(samples: &[i16], lo: usize, hi: usize) -> usize {
    let energies: Vec<f64> = samples[lo / FRAME * FRAME..hi / FRAME * FRAME]
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|f| f.iter().map(|&s| (s as f64) * (s as f64)).sum())
        .collect();
    if energies.len() <= QUIET_FRAMES {
        return lo / FRAME * FRAME + energies.len() / 2 * FRAME;
    }
    let mut window: f64 = energies[..QUIET_FRAMES].iter().sum();
    let (mut best, mut first, mut last) = (window, 0, 0);
    for i in QUIET_FRAMES..energies.len() {
        window += energies[i] - energies[i - QUIET_FRAMES];
        let at = i + 1 - QUIET_FRAMES;
        if window < best {
            (best, first, last) = (window, at, at);
        } else if window == best && at == last + 1 {
            last = at;
        }
    }
    (lo / FRAME + (first + last) / 2 + QUIET_FRAMES / 2) * FRAME
}

/// A 16-bit mono WAV file at [`RATE`].
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// `secs` seconds of stereo: a square wave of amplitude `me` on the
    /// first channel and `them` on the second.
    pub fn stereo(secs: f64, me: i16, them: i16) -> Vec<i16> {
        let n = (secs * RATE as f64) as usize;
        (0..n)
            .flat_map(|i| {
                let sign = if i % 2 == 0 { 1 } else { -1 };
                [me * sign, them * sign]
            })
            .collect()
    }

    #[test]
    fn levels_are_per_channel_over_the_span() {
        let mut c = Chunker::new(600);
        c.push(&stereo(1.0, 16384, 0));
        c.push(&stereo(1.0, 0, 1638));
        let (tail, levels) = c.finish();
        assert_eq!(tail.unwrap().samples.len(), 2 * RATE);
        let (me, them) = levels.db(0.0, 1.0);
        assert!((me - -6.02).abs() < 0.01, "{me}");
        assert_eq!(them, FLOOR_DB);
        let (me, them) = levels.db(1.0, 2.0);
        assert_eq!(me, FLOOR_DB);
        assert!((them - -26.02).abs() < 0.01, "{them}");
        // Past the end and empty spans still measure a frame.
        assert_eq!(levels.db(5.0, 6.0).1, levels.db(1.99, 1.99).1);
    }

    #[test]
    fn the_mix_is_the_mean_of_both_channels() {
        let mut c = Chunker::new(600);
        c.push(&[100, 300, -100, -301, 7, 0]);
        c.push(&stereo(1.0, 0, 0));
        let (tail, _) = c.finish();
        assert_eq!(tail.unwrap().samples[..3], [200, -200, 3]);
    }

    #[test]
    fn chunks_are_cut_in_the_quietest_stretch() {
        // Chunks of 10 s, searched 3 s either side: the silence at 11.5 s
        // is where the first cut goes.
        let mut c = Chunker::with_sizes(10 * RATE, 3 * RATE);
        let mut chunks = c.push(&stereo(11.0, 1000, 500));
        assert!(chunks.is_empty());
        chunks.extend(c.push(&stereo(1.0, 0, 0)));
        chunks.extend(c.push(&stereo(20.0, 1000, 500)));
        let (tail, levels) = c.finish();
        assert_eq!(chunks[0].offset, 0.0);
        let cut = chunks[0].samples.len();
        assert_eq!(cut, (11.5 * RATE as f64) as usize, "{cut}");
        assert_eq!(chunks[1].offset, 11.5);
        let total: usize = chunks
            .iter()
            .chain(tail.as_ref())
            .map(|c| c.samples.len())
            .sum();
        assert_eq!(total, 32 * RATE);
        assert_eq!(levels.frames.len(), 3200);
    }

    #[test]
    fn a_tiny_tail_is_not_sent() {
        let mut c = Chunker::new(600);
        c.push(&stereo(0.2, 1000, 1000));
        assert_eq!(c.finish().0, None);
    }

    #[test]
    fn wav_has_a_canonical_header() {
        let out = wav(&[1, -2]);
        assert_eq!(out.len(), 48);
        assert_eq!(&out[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), 40);
        assert_eq!(u32::from_le_bytes(out[24..28].try_into().unwrap()), 16000);
        assert_eq!(u32::from_le_bytes(out[40..44].try_into().unwrap()), 4);
        assert_eq!(&out[44..], [1, 0, 0xfe, 0xff]);
    }
}
