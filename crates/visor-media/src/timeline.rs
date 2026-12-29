//! Edit-aware building blocks shared by export and the preview player.

use std::collections::VecDeque;

use ffmpeg_next::frame;
use visor_core::{Micros, Part};

use crate::audio_writer::{CHANNELS, SAMPLE_RATE};
use crate::decode::{AudioReader, VideoReader};

/// Source time to decode through before seeking instead.
const SEEK_THRESHOLD: Micros = 2_000_000;
const AUDIO_SEEK_THRESHOLD: i64 = 2 * SAMPLE_RATE as i64;

/// Samples kept from before the last ones read: a clip's sound is read a
/// little past its end (see `soundtrack`), where the next may start.
const HISTORY: i64 = 2 * SAMPLE_RATE as i64;

pub(crate) fn micros_to_samples(us: Micros) -> i64 {
    (u128::from(us) * u128::from(SAMPLE_RATE) / 1_000_000) as i64
}

/// Holds the latest decoded frame at or before a requested time, seeking
/// when a request jumps backwards or far ahead. Frames are kept as decoded;
/// only the one returned is converted, so frames skipped on the way to a
/// target cost a decode but no scaling.
pub(crate) struct FrameCursor {
    reader: VideoReader,
    current: Option<(Micros, frame::Video)>,
    upcoming: Option<(Micros, frame::Video)>,
    ended: bool,
    fresh: bool,
    /// `current` converted to the reader's target; reused across frames.
    out: frame::Video,
    out_pts: Option<Micros>,
}

impl FrameCursor {
    pub fn new(reader: VideoReader) -> Self {
        Self {
            reader,
            current: None,
            upcoming: None,
            ended: false,
            fresh: true,
            out: frame::Video::empty(),
            out_pts: None,
        }
    }

    /// Rewinds to the start for another pass.
    pub fn reset(&mut self) -> anyhow::Result<()> {
        self.reader.seek(0)?;
        self.current = None;
        self.upcoming = None;
        self.ended = false;
        self.fresh = true;
        Ok(())
    }

    /// The frame shown at `t` and its source time. The time only changes
    /// when the frame does.
    /// None in a take recorded without the track: an earlier take's last
    /// frame isn't carried into it.
    pub fn at(&mut self, t: Micros) -> anyhow::Result<Option<(Micros, &mut frame::Video)>> {
        if !self.reader.shows(t) {
            return Ok(None);
        }
        // A frame from another take never shows for this one.
        let elsewhere = self
            .current
            .as_ref()
            .is_some_and(|(pts, _)| self.reader.piece(*pts) != self.reader.piece(t));
        let behind = self.current.as_ref().is_some_and(|(pts, _)| t < *pts) || elsewhere;
        let far = self
            .current
            .as_ref()
            .is_some_and(|(pts, _)| t > pts + SEEK_THRESHOLD)
            || (self.fresh && t > SEEK_THRESHOLD);
        if behind || far {
            self.reader.seek(t)?;
            self.current = None;
            self.upcoming = None;
            self.ended = false;
        }
        self.fresh = false;
        loop {
            if self.upcoming.is_none() && !self.ended {
                self.upcoming = self.reader.next_decoded()?;
                self.ended = self.upcoming.is_none();
            }
            match &self.upcoming {
                Some((pts, _)) if *pts <= t || self.current.is_none() => {
                    let first_after = *pts > t;
                    self.current = self.upcoming.take();
                    if first_after {
                        break;
                    }
                }
                _ => break,
            }
        }
        let Some((pts, raw)) = &self.current else {
            return Ok(None);
        };
        if self.out_pts != Some(*pts) {
            self.out_pts = None;
            self.reader.convert_into(raw, &mut self.out)?;
            self.out_pts = Some(*pts);
        }
        Ok(Some((*pts, &mut self.out)))
    }

    /// When the frame shown at `t` is up: its source time, and the next
    /// frame's (`None` after the last).
    pub fn span_at(&mut self, t: Micros) -> anyhow::Result<Option<(Micros, Option<Micros>)>> {
        let Some((pts, _)) = self.at(t)? else {
            return Ok(None);
        };
        if self.upcoming.is_none() && !self.ended {
            self.upcoming = self.reader.next_decoded()?;
            self.ended = self.upcoming.is_none();
        }
        Ok(Some((pts, self.upcoming.as_ref().map(|(next, _)| *next))))
    }
}

/// Mixes several 48 kHz stereo tracks, addressed by source sample position.
pub(crate) struct AudioMix {
    tracks: Vec<MixTrack>,
    /// How loud the ducked tracks play at a source time (voiceovers lower
    /// the video's own sound under them).
    duck: Option<Box<dyn Fn(Micros) -> f64 + Send>>,
}

struct MixTrack {
    reader: AudioReader,
    /// Played quieter under voiceovers.
    ducked: bool,
    /// Interleaved stereo samples starting at `start` (in sample frames).
    buffer: VecDeque<f32>,
    start: i64,
    ended: bool,
    primed: bool,
}

impl AudioMix {
    /// Tracks, each ducked or not under `duck`'s level (by source time).
    pub fn with_duck(
        readers: Vec<(AudioReader, bool)>,
        duck: Option<Box<dyn Fn(Micros) -> f64 + Send>>,
    ) -> Self {
        let tracks = readers
            .into_iter()
            .map(|(reader, ducked)| MixTrack {
                reader,
                ducked,
                buffer: VecDeque::new(),
                start: 0,
                ended: false,
                primed: false,
            })
            .collect();
        Self { tracks, duck }
    }

    /// The mix of what a project recorded, in source time: its mic and
    /// system audio, lowered under voiceovers. `None` without either.
    pub fn recorded(
        dir: &std::path::Path,
        project: &visor_core::Project,
    ) -> anyhow::Result<Option<Self>> {
        use visor_core::TrackKind;
        let readers = [TrackKind::Mic, TrackKind::System]
            .into_iter()
            .filter(|&k| project.has_track(k))
            .map(|k| Ok((AudioReader::open_parts(dir, &project.parts(k))?, true)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        if readers.is_empty() {
            return Ok(None);
        }
        let duck: Option<Box<dyn Fn(Micros) -> f64 + Send>> = if project.voiceovers.is_empty() {
            None
        } else {
            let mut only = visor_core::Project::new("", "", project.duration_us);
            only.voiceovers = project.voiceovers.clone();
            Some(Box::new(move |t| only.clip_sound_gain(t)))
        };
        Ok(Some(Self::with_duck(readers, duck)))
    }

    /// The voices of voiceovers, over `parts` in a time of their own.
    pub fn voices(dir: &std::path::Path, parts: &[Part]) -> anyhow::Result<Self> {
        let reader = AudioReader::open_parts(dir, parts)?;
        Ok(Self::with_duck(vec![(reader, false)], None))
    }

    /// `len` mixed stereo frames starting at source sample `at`. A little
    /// before the last ones read (`HISTORY`) is still at hand: reading it
    /// again needs no seek.
    pub fn read(&mut self, at: i64, len: usize) -> anyhow::Result<Vec<f32>> {
        let ch = usize::from(CHANNELS);
        let mut mixed = vec![0f32; len * ch];
        for t in &mut self.tracks {
            let end_of_buffer = t.start + (t.buffer.len() / ch) as i64;
            // Also after a seek past the track's last sound, which ends it
            // with nothing read: what's before that can still be asked for.
            if (t.primed || t.ended) && (at < t.start || at > end_of_buffer + AUDIO_SEEK_THRESHOLD)
            {
                t.reader
                    .seek((at as u128 * 1_000_000 / u128::from(SAMPLE_RATE)) as Micros)?;
                t.buffer.clear();
                t.start = at;
                t.primed = false;
                t.ended = false;
            }
            // Fill until the buffer covers [at, at + len).
            while !t.ended
                && (!t.primed || t.start + ((t.buffer.len() / ch) as i64) < at + len as i64)
            {
                match t.reader.next_samples()? {
                    Some((pos, chunk)) => {
                        if !t.primed {
                            t.start = pos;
                            t.primed = true;
                        } else {
                            let expected = t.start + (t.buffer.len() / ch) as i64;
                            if pos > expected {
                                t.buffer.extend(std::iter::repeat_n(
                                    0.0,
                                    (pos - expected) as usize * ch,
                                ));
                            }
                        }
                        t.buffer.extend(chunk);
                    }
                    None => t.ended = true,
                }
            }
            // Drop samples well before `at`.
            if at - HISTORY > t.start {
                let drop = ((at - HISTORY - t.start) as usize * ch).min(t.buffer.len());
                t.buffer.drain(..drop);
                t.start += (drop / ch) as i64;
            }
            let offset = (t.start - at).max(0) as usize * ch;
            let skip = ((at - t.start).max(0) as usize * ch).min(t.buffer.len());
            match (&self.duck, t.ducked) {
                (Some(duck), true) => {
                    // The level, looked up per 10 ms block (480 frames):
                    // its fades are much longer.
                    let (mut block, mut gain) = (i64::MIN, 1.0f32);
                    for (i, (dst, src)) in mixed
                        .iter_mut()
                        .skip(offset)
                        .zip(t.buffer.range(skip..))
                        .enumerate()
                    {
                        let frame = at + ((offset + i) / ch) as i64;
                        if frame / 480 != block {
                            block = frame / 480;
                            let us = (block.max(0) as u128 * 480 * 1_000_000
                                / u128::from(SAMPLE_RATE))
                                as Micros;
                            gain = duck(us) as f32;
                        }
                        *dst += *src * gain;
                    }
                }
                _ => {
                    for (dst, src) in mixed.iter_mut().skip(offset).zip(t.buffer.range(skip..)) {
                        *dst += *src;
                    }
                }
            }
        }
        for s in &mut mixed {
            *s = s.clamp(-1.0, 1.0);
        }
        Ok(mixed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the player does when the playhead is put after the last sound
    /// (past a voiceover, say) and then back.
    #[test]
    fn sound_is_heard_again_after_reading_past_its_end() {
        let dir = std::env::temp_dir().join(format!("visor-mix-back-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("voice-1.m4a");
        let mut w = crate::audio_writer::AudioWriter::create(&path).unwrap();
        for i in 0..100u64 {
            let samples = (0..480)
                .flat_map(|n| [if n / 48 % 2 == 0 { 0.3 } else { -0.3 }; 2])
                .collect();
            let buf = visor_core::AudioBuffer {
                host_ts: 0,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                samples,
            };
            w.write(&buf, i * 10_000).unwrap();
        }
        w.finish(1_000_000).unwrap();
        // 1 s of voice from 1 s, in a recording of 9 s.
        let part = |start, end, file: Option<&str>| visor_core::Part {
            start,
            end,
            file: file.map(Into::into),
            offset: 0,
            speed: visor_core::Speed::NORMAL,
        };
        let parts = [
            part(0, 1_000_000, None),
            part(1_000_000, 2_000_000, Some("voice-1.m4a")),
            part(2_000_000, 9_000_000, None),
        ];
        let reader = AudioReader::open_parts(&dir, &parts).unwrap();
        let mut mix = AudioMix::with_duck(vec![(reader, false)], None);
        let rate = i64::from(SAMPLE_RATE);
        let mut loud = |tenths: i64| {
            let read = mix.read(tenths * rate / 10, 4_800).unwrap();
            read.iter().any(|s| s.abs() > 0.1)
        };
        assert!(loud(15));
        for past in [50, 51, 80, 30] {
            assert!(!loud(past), "{past}");
        }
        assert!(loud(15));
        assert!(!loud(5) && loud(12));
        // Likewise a recording's own sound, before a take without any.
        let parts = [
            part(0, 1_000_000, Some("voice-1.m4a")),
            part(1_000_000, 9_000_000, None),
        ];
        let reader = AudioReader::open_parts(&dir, &parts).unwrap();
        let mut mix = AudioMix::with_duck(vec![(reader, true)], None);
        let mut loud = |tenths: i64| {
            let read = mix.read(tenths * rate / 10, 4_800).unwrap();
            read.iter().any(|s| s.abs() > 0.1)
        };
        assert!(loud(2) && !loud(80) && loud(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 440 Hz tone, `secs` long.
    fn tone(path: &std::path::Path, secs: u64) {
        let mut w = crate::audio_writer::AudioWriter::create(path).unwrap();
        for i in 0..secs * 100 {
            let samples = (0..480)
                .flat_map(|n| {
                    let t = (i * 480 + n) as f64 / f64::from(SAMPLE_RATE);
                    [(0.5 * (t * 440.0 * std::f64::consts::TAU).sin()) as f32; 2]
                })
                .collect();
            let buf = visor_core::AudioBuffer {
                host_ts: 0,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                samples,
            };
            w.write(&buf, i * 10_000).unwrap();
        }
        w.finish(secs * 1_000_000).unwrap();
    }

    fn part(start: Micros, end: Micros, file: Option<&str>, offset: Micros) -> Part {
        Part {
            start,
            end,
            file: file.map(Into::into),
            offset,
            speed: visor_core::Speed::NORMAL,
        }
    }

    #[test]
    fn a_pieces_sound_ends_where_the_piece_does() {
        let dir = std::env::temp_dir().join(format!("visor-mix-ends-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        tone(&dir.join("a.m4a"), 10);
        let mix = |parts: &[Part]| AudioMix::voices(&dir, parts).unwrap();
        let rate = i64::from(SAMPLE_RATE);

        // One file in 30 pieces, each a whole number of samples but not of
        // the decoder's chunks: the same as the file read as one.
        let len = 250_125;
        let whole = mix(&[part(0, 30 * len, Some("a.m4a"), 0)])
            .read(0, 7 * rate as usize)
            .unwrap();
        let pieces: Vec<Part> = (0..30)
            .map(|i| part(i * len, (i + 1) * len, Some("a.m4a"), i * len))
            .collect();
        let read = mix(&pieces).read(0, 7 * rate as usize).unwrap();
        let off = read
            .iter()
            .zip(&whole)
            .position(|(a, b)| (a - b).abs() > 0.01);
        assert_eq!(off, None);

        // A take whose file goes on past it, before one with no sound, and
        // before one whose sound starts a few ms in.
        for next in [None, Some("b.m4a")] {
            if next.is_some() {
                tone(&dir.join("b.m4a"), 1);
            }
            let end = 1_003_000;
            let mut parts = vec![part(0, end, Some("a.m4a"), 0)];
            parts.push(part(end, end + 5_000, None, 0));
            parts.push(part(end + 5_000, 3_000_000, next, 0));
            let mut mix = mix(&parts);
            let read = mix.read(0, 2 * rate as usize).unwrap();
            let from = micros_to_samples(end) as usize * 2;
            let to = micros_to_samples(end + 5_000) as usize * 2;
            assert!(read[from - 200..from].iter().any(|s| s.abs() > 0.3));
            assert!(read[from..to].iter().all(|s| *s == 0.0), "{next:?}");
            assert_eq!(
                read[to..to + 9_600].iter().any(|s| s.abs() > 0.3),
                next.is_some()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
