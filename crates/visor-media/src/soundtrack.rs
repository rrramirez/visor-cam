//! The sound of the edited video, in its own time: each clip's sound at its
//! speed (with the whole video's), pitch kept, and voiceovers at theirs.
//! Export and the player both play this, so they sound the same.
//!
//! Sound is stretched in runs, each a stretch of the video at one speed.
//! A run fills exactly the samples from where it starts to where the next
//! one does, both worked out from the edit, so however many there are the
//! sound never drifts from the picture; and one fades into the next, so
//! there's no click between them. Clips at normal speed share a run: what was
//! cut from between them is a straight cut in the sound too.

use std::collections::VecDeque;
use std::path::Path;

use visor_core::{EditList, Micros, Part, Project, Speed, TrackKind};

use crate::audio_writer::{CHANNELS, SAMPLE_RATE};
use crate::tempo::Tempo;
use crate::timeline::{AudioMix, micros_to_samples};

/// How long one run fades into the next, in samples (10 ms).
const FADE: usize = 480;
/// Sound is stretched this many samples at a time.
const CHUNK: usize = 1_024;
/// Read past a run's end at most, for the last of its stretched sound (the
/// filter holds some back) and the fade into the next. More than the filter
/// needs at any speed.
const PAST_END: i64 = 2 * SAMPLE_RATE as i64;

pub(crate) struct Soundtrack {
    layers: Vec<Layer>,
    edit: EditList,
    /// The whole video's speed.
    speed: f64,
}

impl Soundtrack {
    /// The sound of `project`, or none if it has no sound at all.
    pub fn open(dir: &Path, project: &Project) -> anyhow::Result<Option<Self>> {
        let mut layers = Vec::new();
        if let Some(mix) = AudioMix::recorded(dir, project)? {
            layers.push(Layer::new(mix, None));
        }
        if project.has_track(TrackKind::Voice) {
            let (parts, voices) = voice_time(&project.parts(TrackKind::Voice));
            if parts.iter().any(|p| p.file.is_some()) {
                layers.push(Layer::new(AudioMix::voices(dir, &parts)?, Some(voices)));
            }
        }
        if layers.is_empty() {
            return Ok(None);
        }
        let mut sound = Self {
            layers,
            edit: project.edit.clone(),
            speed: project.speed(),
        };
        sound.lay_out();
        Ok(Some(sound))
    }

    pub fn set_edit(&mut self, edit: &EditList) {
        self.edit = edit.clone();
        self.lay_out();
    }

    /// Sets the whole video's speed.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.lay_out();
    }

    fn lay_out(&mut self) {
        for layer in &mut self.layers {
            layer.runs = runs(&self.edit, self.speed, layer.voices.as_deref());
            layer.now = None;
        }
    }

    /// The video's length, in samples.
    pub fn total(&self) -> i64 {
        self.sample_at(self.edit.duration())
    }

    /// The sample playing at output time `out` (before the whole video's
    /// speed).
    pub fn sample_at(&self, out: Micros) -> i64 {
        sample_at(out, self.speed)
    }

    /// `len` stereo frames from sample `at` of the video. Reading on from
    /// where the last read ended goes on without a seam.
    pub fn read(&mut self, at: i64, len: usize) -> anyhow::Result<Vec<f32>> {
        let mut mixed = vec![0f32; len * usize::from(CHANNELS)];
        for layer in &mut self.layers {
            layer.add(at, &mut mixed)?;
        }
        if self.layers.len() > 1 {
            for s in &mut mixed {
                *s = s.clamp(-1.0, 1.0);
            }
        }
        Ok(mixed)
    }
}

fn sample_at(out: Micros, speed: f64) -> i64 {
    (out as f64 / speed * f64::from(SAMPLE_RATE) / 1e6).round() as i64
}

/// Sounds that play at one speed at any moment: what was recorded, or the
/// voiceovers.
struct Layer {
    mix: AudioMix,
    /// For the voiceovers: where each part of the recording is in `mix`'s
    /// time (see [`voice_time`]). What was recorded is in source time.
    voices: Option<Vec<Voice>>,
    runs: Vec<Run>,
    now: Option<Now>,
}

/// A stretch of the video whose sound is stretched as one.
#[derive(Debug, PartialEq)]
struct Run {
    /// Where it plays, in samples of the video.
    start: i64,
    end: i64,
    tempo: f64,
    /// What plays, in samples of the layer's mix: start and length.
    pieces: Vec<(i64, i64)>,
    /// The next run plays what comes next in the mix (a clip only split,
    /// the parts at different speeds).
    goes_on: bool,
}

/// Where a layer has been read to.
struct Now {
    /// The next sample of the video to give out.
    at: i64,
    run: usize,
    tempo: Tempo,
    /// Where the run's pieces have been read to, and how far past the end
    /// of the last.
    piece: usize,
    into: i64,
    /// Stretched, not given out yet.
    ready: VecDeque<f32>,
    /// The run before this one, as it would go on, to fade out.
    fading: VecDeque<f32>,
}

impl Layer {
    fn new(mix: AudioMix, voices: Option<Vec<Voice>>) -> Self {
        Self {
            mix,
            voices,
            runs: Vec::new(),
            now: None,
        }
    }

    /// Adds its sound from sample `at` of the video to `out`.
    fn add(&mut self, at: i64, out: &mut [f32]) -> anyhow::Result<()> {
        let ch = usize::from(CHANNELS);
        let mut now = match self.now.take() {
            Some(now) if now.at == at => now,
            _ => match self.start_at(at)? {
                Some(now) => now,
                // Past the end.
                None => return Ok(()),
            },
        };
        let mut done = 0;
        while done < out.len() / ch {
            let run = &self.runs[now.run];
            let n = (out.len() / ch - done).min((run.end - now.at) as usize);
            fill(&mut self.mix, run, &mut now, n)?;
            let sound = now.ready.drain(..n * ch);
            for (dst, s) in out[done * ch..].iter_mut().zip(sound) {
                *dst += fade(&mut now.fading, s);
            }
            done += n;
            now.at += n as i64;
            if now.at < run.end {
                continue;
            }
            let Some(next) = self.runs.get(now.run + 1) else {
                // The end: silent from here on.
                return Ok(());
            };
            fill(&mut self.mix, run, &mut now, FADE)?;
            let mut fading: VecDeque<f32> = now.ready.drain(..FADE * ch).collect();
            // A run shorter than a fade ends before the one before it has
            // faded out: that goes on doing so under this one's.
            for s in &mut fading {
                *s = fade(&mut now.fading, *s);
            }
            now = Now {
                at: now.at,
                run: now.run + 1,
                tempo: Tempo::new(next.tempo)?,
                piece: 0,
                into: 0,
                ready: VecDeque::new(),
                fading,
            };
        }
        self.now = Some(now);
        Ok(())
    }

    /// Ready to give out sample `at` of the video. `None` past its end.
    fn start_at(&self, at: i64) -> anyhow::Result<Option<Now>> {
        let Some(i) = self.runs.iter().position(|r| at < r.end) else {
            return Ok(None);
        };
        let run = &self.runs[i];
        // As far into its pieces as it's into the run.
        let mut into = ((at - run.start) as f64 * run.tempo).round() as i64;
        let mut piece = 0;
        while piece + 1 < run.pieces.len() && into >= run.pieces[piece].1 {
            into -= run.pieces[piece].1;
            piece += 1;
        }
        Ok(Some(Now {
            at,
            run: i,
            tempo: Tempo::new(run.tempo)?,
            piece,
            into,
            ready: VecDeque::new(),
            fading: VecDeque::new(),
        }))
    }
}

/// The next sample, `s`, with what's left of the run before it (`fading`)
/// fading out under it.
fn fade(fading: &mut VecDeque<f32>, s: f32) -> f32 {
    let share = fading.len() as f32 / (FADE * usize::from(CHANNELS)) as f32;
    match fading.pop_front() {
        Some(old) => old * share + s * (1.0 - share),
        None => s,
    }
}

/// Stretches sound of `run` until `n` frames are ready. Past its last piece
/// it goes on with what comes next in the recording: enough to get the last
/// of its own sound out of the filter, and to fade into the next run. If
/// that isn't what the video plays next (it was removed, or is elsewhere),
/// it's faded out at once: the filter can give sound out a little early.
fn fill(mix: &mut AudioMix, run: &Run, now: &mut Now, n: usize) -> anyhow::Result<()> {
    let n = n * usize::from(CHANNELS);
    let mut stretched = Vec::new();
    while now.ready.len() < n {
        let (start, len) = run.pieces[now.piece];
        let last = now.piece + 1 == run.pieces.len();
        let end = if last { len + PAST_END } else { len };
        let chunk = (end - now.into).min(CHUNK as i64);
        if chunk <= 0 {
            if last {
                now.ready.resize(n, 0.0);
                break;
            }
            now.piece += 1;
            now.into = 0;
            continue;
        }
        stretched.clear();
        let mut sound = mix.read(start + now.into, chunk as usize)?;
        if last && !run.goes_on {
            for (i, frame) in sound.chunks_mut(usize::from(CHANNELS)).enumerate() {
                let past = now.into + i as i64 - len;
                if past >= 0 {
                    let level = (1.0 - past as f32 / FADE as f32).max(0.0);
                    frame.iter_mut().for_each(|s| *s *= level);
                }
            }
        }
        now.tempo.process(&sound, &mut stretched)?;
        now.ready.extend(&stretched);
        now.into += chunk;
    }
    Ok(())
}

/// A stretch of a clip on its way into a run: what plays, in a layer's own
/// time, when it ends in the video (output time; it starts where the one
/// before it ends), and how much faster it plays than it was.
struct Stretch {
    from: Micros,
    to: Micros,
    end: Micros,
    rate: f64,
    /// Nothing about it is sped up.
    normal: bool,
}

/// The runs of `edit` played at `speed`, over a layer (see [`Layer`]).
/// Clips split but not moved apart go on in the same run, as do cuts at
/// normal speed, which play straight one after the other.
fn runs(edit: &EditList, speed: f64, voices: Option<&[Voice]>) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut last: Option<Stretch> = None;
    for s in stretches(edit, voices) {
        // To the microsecond or two a voiceover's times are rounded by.
        let follows = last.as_ref().is_some_and(|l| l.to.abs_diff(s.from) <= 2);
        let joins = last
            .as_ref()
            .is_some_and(|l| l.rate == s.rate && (follows || (l.normal && s.normal)));
        let before = runs.last();
        // Straight on from what's before it, to the sample.
        let from = match before.and_then(|r| r.pieces.last()) {
            Some((start, len)) if follows => start + len,
            _ => micros_to_samples(s.from),
        };
        let tempo = s.rate * speed;
        // From where the last ends, if one too short to hear was left out
        // between them.
        let (start, read) = match before {
            Some(r) if joins => (r.start, r.pieces.iter().map(|p| p.1).sum()),
            r => (r.map_or(0, |r| r.end), 0),
        };
        let end = sample_at(s.end, speed);
        // Rounding each piece must not add up. At a clip's normal speed, as
        // much sound as the run takes by then; else up to where the piece
        // ends, and stretching takes up the sample's difference.
        let len = if s.rate == 1.0 {
            ((end - start) as f64 * tempo).round() as i64 - read
        } else {
            micros_to_samples(s.to) - from
        };
        if end <= before.map_or(0, |r| r.end) || len <= 0 {
            continue;
        }
        match runs.last_mut() {
            Some(run) if joins => {
                run.end = end;
                run.pieces.push((from, len));
            }
            before => {
                if let Some(run) = before {
                    run.goes_on = follows;
                }
                runs.push(Run {
                    start,
                    end,
                    tempo,
                    pieces: vec![(from, len)],
                    goes_on: false,
                });
            }
        }
        last = Some(s);
    }
    runs
}

fn stretches(edit: &EditList, voices: Option<&[Voice]>) -> Vec<Stretch> {
    let mut out = Vec::new();
    for (i, r) in edit.ranges().iter().enumerate() {
        let speed = edit.clip_speed(i);
        let plays = |t: Micros| edit.output_in_clip(i, t).unwrap_or(0);
        let Some(voices) = voices else {
            out.push(Stretch {
                from: r.0,
                to: r.1,
                end: plays(r.1),
                rate: speed.value(),
                normal: speed.is_normal(),
            });
            continue;
        };
        for v in voices {
            let (a, b) = (v.start.max(r.0), v.end.min(r.1));
            if b <= a {
                continue;
            }
            let (from, to) = (v.speed.out(a - v.start), v.speed.out(b - v.start));
            out.push(Stretch {
                from: v.at + from,
                to: v.at + to,
                end: plays(b),
                rate: speed.value() / v.speed.value(),
                normal: speed.is_normal() && v.speed.is_normal(),
            });
        }
    }
    out
}

/// A part of the voiceovers' track: source `[start, end)`, which is from
/// `at` on in the voices' own time.
struct Voice {
    start: Micros,
    end: Micros,
    at: Micros,
    speed: Speed,
}

/// The voiceovers' track in a time of its own, in which its files play whole,
/// as they were recorded, one after the other: a second of voice is a second,
/// though the clip under it was sped up then and it covers two of the
/// recording. Stretching it from there to the video changes it once, or not at
/// all, and a voice recorded across several clips goes on from one to the next
/// without a seam. Silence, where there's no voice, comes last.
fn voice_time(parts: &[Part]) -> (Vec<Part>, Vec<Voice>) {
    let len = |p: &Part| p.speed.played(p.end - p.start);
    // Each file, and how much of it plays, the silence as one too.
    let mut files: Vec<(Option<&str>, Micros)> = Vec::new();
    for p in parts {
        let end = if p.file.is_some() { p.offset } else { 0 } + len(p);
        match files.iter_mut().find(|(f, _)| *f == p.file.as_deref()) {
            Some((_, to)) => *to = end.max(*to),
            None => files.push((p.file.as_deref(), end)),
        }
    }
    files.sort_by_key(|(f, _)| f.is_none());
    let mut at = 0;
    let own: Vec<Part> = files
        .into_iter()
        .map(|(file, len)| {
            let start = at;
            // From a whole second, which is a whole sample, and with some
            // of what comes after the last of it to fade out.
            at += (len.div_ceil(1_000_000) + 1) * 1_000_000;
            Part {
                start,
                end: at,
                file: file.map(Into::into),
                offset: 0,
                speed: Speed::NORMAL,
            }
        })
        .collect();
    let voices = parts
        .iter()
        .map(|p| {
            let file = own.iter().find(|o| o.file == p.file);
            let into = if p.file.is_some() { p.offset } else { 0 };
            Voice {
                start: p.start,
                end: p.end,
                at: file.map_or(0, |o| o.start) + into,
                speed: p.speed,
            }
        })
        .collect();
    (own, voices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use visor_core::{Speed, Track, VoicePiece, Voiceover};

    const S: Micros = 1_000_000;
    const RATE: i64 = SAMPLE_RATE as i64;

    fn dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("visor-sound-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `secs` of sound, `level(t)` loud at second `t`, at `hz`.
    fn write(path: &Path, secs: f64, hz: f64, level: impl Fn(f64) -> f64) {
        let mut w = crate::audio_writer::AudioWriter::create(path).unwrap();
        for i in 0..(secs * 100.0) as u64 {
            let samples = (0..480)
                .flat_map(|n| {
                    let t = (i * 480 + n) as f64 / f64::from(SAMPLE_RATE);
                    [(level(t) * (t * hz * std::f64::consts::TAU).sin()) as f32; 2]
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
        w.finish((secs * 1e6) as Micros).unwrap();
    }

    fn project(secs: u64) -> Project {
        let mut p = Project::new("Demo", "", secs * S);
        p.tracks.mic = Some(Track {
            file: "mic.m4a".into(),
            ..Track::default()
        });
        p
    }

    fn read_all(s: &mut Soundtrack) -> Vec<f32> {
        // In uneven chunks, as an export's frames ask for them.
        let mut out = Vec::new();
        let mut at = 0;
        while at < s.total() {
            let n = 1_601.min(s.total() - at);
            out.extend(s.read(at, n as usize).unwrap());
            at += n;
        }
        out.chunks(2).map(|c| c[0]).collect()
    }

    fn rms(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt()
    }

    fn at(secs: f64) -> usize {
        (secs * RATE as f64) as usize
    }

    /// Times a second the sound goes from below zero to above it: its pitch.
    fn pitch(s: &[f32]) -> f64 {
        let n = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        n as f64 / (s.len() as f64 / RATE as f64)
    }

    #[test]
    fn each_clip_sounds_at_its_speed_in_its_own_pitch_without_clicks() {
        let dir = dir("edges");
        write(&dir.join("mic.m4a"), 6.0, 440.0, |_| 0.5);
        let mut p = project(6);
        p.edit.split(2 * S);
        p.edit.split(4 * S);
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        p.edit.set_clip_speed(2, Speed::nearest(0.5));
        // 2 s at 1×, 1 s at 2×, 4 s at 0.5×; then all of it 2× faster.
        for (whole, secs) in [(1.0, 7.0), (2.0, 3.5), (0.5, 14.0)] {
            p.speed = whole;
            let mut sound = Soundtrack::open(&dir, &p).unwrap().unwrap();
            assert_eq!(sound.total(), (secs * RATE as f64) as i64);
            let out = read_all(&mut sound);
            assert_eq!(out.len() as i64, sound.total());
            for (from, to) in [(0.2, 1.8), (2.1, 2.9), (3.2, 6.8)] {
                let hz = pitch(&out[at(from / whole)..at(to / whole)]);
                assert!((hz - 440.0).abs() < 12.0, "{whole}× {from}: {hz} Hz");
            }
            // The tone's own steepest step, and a little; no gap either.
            let body = &out[at(0.05)..out.len() - at(0.05)];
            let step = body
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f32::max);
            assert!(step < 0.05, "{whole}×: a step of {step}");
            for (i, part) in body.chunks(at(0.02)).enumerate() {
                assert!(rms(part) > 0.15, "{whole}×: a gap at {} ms", 50 + i * 20);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_stays_in_step_over_many_clips() {
        let dir = dir("drift");
        // A beep in the first tenth of each half second.
        let beep = |t: f64| if t % 0.5 < 0.1 { 0.5 } else { 0.0 };
        write(&dir.join("mic.m4a"), 20.0, 1_000.0, beep);
        let mut p = project(20);
        for i in 1..40 {
            p.edit.split(i * S / 2);
        }
        for i in 0..40 {
            p.edit
                .set_clip_speed(i, Speed::nearest([1.25, 2.0, 0.75, 1.0][i % 4]));
        }
        // Played backwards by clip, too.
        for i in 0..40 {
            p.edit.move_clip(39, i);
        }
        p.speed = 1.75;
        let mut sound = Soundtrack::open(&dir, &p).unwrap().unwrap();
        let out = read_all(&mut sound);
        for i in 0..40 {
            let (a, b) = p.edit.clip_span(i).unwrap();
            let sec = |us: Micros| us as f64 / 1e6 / p.speed;
            let (from, len) = (sec(a), sec(b) - sec(a));
            // Beeps for its first fifth, and is quiet from soon after.
            let on = rms(&out[at(from + len * 0.03)..at(from + len * 0.14)]);
            let off = rms(&out[at(from + len * 0.35)..at(from + len * 0.93)]);
            assert!(on > 0.2 && off < 0.02, "clip {i}: {on} then {off}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn going_elsewhere_in_the_video_plays_what_is_there() {
        let dir = dir("seek");
        write(&dir.join("mic.m4a"), 8.0, 500.0, |t| {
            if t < 4.0 { 0.0 } else { 0.5 }
        });
        let mut p = project(8);
        p.edit.split(2 * S);
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        // Silent to 2 s + 1 s, then a tone to 5 s.
        let mut sound = Soundtrack::open(&dir, &p).unwrap().unwrap();
        let mut loud = |secs: f64| rms(&sound.read(at(secs) as i64, 2_400).unwrap()) > 0.2;
        assert!(!loud(1.0) && loud(3.5) && !loud(2.5) && loud(4.8) && !loud(0.1) && loud(3.1));
        // Past the end: silence.
        assert!(!loud(5.5) && loud(4.0));
        // A new edit, from where it now plays.
        p.edit.set_clip_speed(1, Speed::NORMAL);
        sound.set_edit(&p.edit);
        assert_eq!(sound.total(), 8 * RATE);
        assert!(rms(&sound.read(at(3.5) as i64, 2_400).unwrap()) < 0.01);
        sound.set_speed(2.0);
        assert_eq!(sound.total(), 4 * RATE);
        assert_eq!(sound.sample_at(4 * S), 2 * RATE);
        assert!(rms(&sound.read(at(2.1) as i64, 2_400).unwrap()) > 0.2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_voiceover_speeds_up_with_its_clip_unless_recorded_over_it_sped_up() {
        let dir = dir("voice");
        write(&dir.join("mic.m4a"), 10.0, 200.0, |_| 0.0);
        // A second of voice, from the second second of its file.
        write(&dir.join("voice-1.m4a"), 4.0, 440.0, |t| {
            if (1.0..2.0).contains(&t) { 0.5 } else { 0.0 }
        });
        let mut p = project(10);
        p.edit.split(2 * S);
        p.edit.split(6 * S);
        let vo = |end_us, speed| Voiceover {
            pieces: vec![VoicePiece {
                start_us: 2 * S,
                end_us,
                file_us: 0,
                speed: Speed::nearest(speed),
            }],
            voice: Some("voice-1.m4a".into()),
            camera: None,
            clip_sound: 0.25,
        };
        // How long the voice is heard, and from when.
        let heard = |p: &Project| {
            let out = read_all(&mut Soundtrack::open(&dir, p).unwrap().unwrap());
            let tenths: Vec<bool> = out.chunks(at(0.05)).map(|c| rms(c) > 0.15).collect();
            let from = tenths.iter().position(|&l| l).unwrap();
            let n = tenths.iter().filter(|&&l| l).count();
            let mid = (from as f64 + n as f64 / 2.0) * 0.05;
            let hz = pitch(&out[at(mid - 0.1)..at(mid + 0.1)]);
            assert!((hz - 440.0).abs() < 15.0, "{hz} Hz");
            (from as f64 * 0.05, n as f64 * 0.05)
        };
        let near = |(a, n): (f64, f64), (b, m): (f64, f64)| {
            assert!(
                (a - b).abs() < 0.11 && (n - m).abs() < 0.11,
                "{a} for {n}, not {b} for {m}"
            );
        };
        // Recorded at normal speed over 2–6 s.
        p.voiceovers = vec![vo(6 * S, 1.0)];
        near(heard(&p), (3.0, 1.0));
        // Its clip sped up afterwards: twice as fast.
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        near(heard(&p), (2.5, 0.5));
        // Recorded while it played at 2×: as it was said.
        p.voiceovers = vec![vo(6 * S, 2.0)];
        near(heard(&p), (3.0, 1.0));
        // The whole video's speed goes on top.
        p.speed = 2.0;
        near(heard(&p), (1.5, 0.5));
        // Its clip back at normal speed, it's slowed down with it.
        p.speed = 1.0;
        p.edit.set_clip_speed(1, Speed::NORMAL);
        near(heard(&p), (4.0, 2.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_voiceover_goes_on_over_the_edge_of_a_sped_up_clip() {
        let dir = dir("voice-edge");
        write(&dir.join("voice-1.m4a"), 4.0, 440.0, |_| 0.5);
        let mut p = Project::new("Demo", "", 10 * S);
        // Plays 6–10, then 0–4 at 2×: recorded across both, one take.
        p.edit.cut(4 * S, 6 * S);
        p.edit.move_clip(1, 0);
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        let pieces = p.edit.play_span(8 * S, 4 * S);
        let pieces: Vec<_> = pieces
            .into_iter()
            .map(|(r, file_us)| VoicePiece {
                start_us: r.0,
                end_us: r.1,
                file_us,
                speed: p.edit.clip_speed(p.edit.clip_at(r.0).unwrap()),
            })
            .collect();
        assert_eq!(pieces.len(), 2);
        p.voiceovers.push(Voiceover {
            pieces,
            voice: Some("voice-1.m4a".into()),
            camera: None,
            clip_sound: 0.25,
        });
        let out = read_all(&mut Soundtrack::open(&dir, &p).unwrap().unwrap());
        let body = &out[at(2.1)..at(5.9)];
        let step = body
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(step < 0.05, "a step of {step}");
        assert!(body.chunks(at(0.02)).all(|c| rms(c) > 0.3), "a gap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_voice_ending_just_before_its_clip_does_fades_out_whole() {
        let dir = dir("voice-end");
        write(&dir.join("voice-1.m4a"), 6.0, 440.0, |_| 0.5);
        let mut p = Project::new("Demo", "", 8 * S);
        p.edit.split(4 * S);
        p.edit.set_clip_speed(0, Speed::nearest(2.0));
        // It ends this many µs before the clip, as recorded, leaving a run
        // of silence shorter than a fade. (Where in the tone it ends
        // matters: at its loudest it would click most.)
        for left in [2_000, 2_570, 3_140, 4_000, 8_000] {
            p.voiceovers = vec![Voiceover {
                pieces: vec![VoicePiece {
                    start_us: S,
                    end_us: 4 * S - left,
                    file_us: 0,
                    speed: Speed::nearest(2.0),
                }],
                voice: Some("voice-1.m4a".into()),
                camera: None,
                clip_sound: 0.25,
            }];
            let out = read_all(&mut Soundtrack::open(&dir, &p).unwrap().unwrap());
            let step = out[at(1.8)..at(2.2)]
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f32::max);
            assert!(step < 0.05, "{left} µs before: a step of {step}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_video_at_normal_speed_plays_its_samples_as_they_are() {
        let dir = dir("plain");
        write(&dir.join("mic.m4a"), 3.0, 440.0, |t| 0.1 + t / 10.0);
        let mut p = project(3);
        p.edit.cut(S, 2 * S);
        let mut mix = AudioMix::recorded(&dir, &p).unwrap().unwrap();
        let mut want = mix.read(0, RATE as usize).unwrap();
        want.extend(mix.read(2 * RATE, RATE as usize).unwrap());
        let mut sound = Soundtrack::open(&dir, &p).unwrap().unwrap();
        assert_eq!(sound.total(), 2 * RATE);
        assert!(sound.read(0, 2 * RATE as usize).unwrap() == want);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_voiceover_over_many_clips_stays_whole_and_in_step() {
        let dir = dir("voice-pieces");
        write(&dir.join("voice-1.m4a"), 12.0, 440.0, |_| 0.5);
        // Quiet but for a beep near its end.
        write(&dir.join("voice-2.m4a"), 12.0, 1_000.0, |t| {
            if (9.5..9.7).contains(&t) { 0.5 } else { 0.0 }
        });
        let beeps = |sound: &[f32]| {
            let i = sound.iter().position(|s| s.abs() > 0.1).unwrap();
            i as f64 / RATE as f64
        };
        // 30 clips, no edge on a sample or a decoder's chunk; the second
        // way, played in another order than recorded and with gaps between.
        let len = 333_357;
        for moved in [false, true] {
            let mut p = Project::new("Demo", "", 31 * len);
            for i in 1..31 {
                p.edit.split(i * len);
            }
            if moved {
                for i in 0..30 {
                    p.edit.move_clip(30, i);
                }
                p.edit.cut(3 * len, 3 * len + 100_003);
            }
            let pieces: Vec<_> = p
                .edit
                .play_span(p.edit.ranges()[0].0, 11 * S)
                .into_iter()
                .map(|(r, file_us)| VoicePiece {
                    start_us: r.0,
                    end_us: r.1,
                    file_us,
                    speed: Speed::NORMAL,
                })
                .collect();
            assert!(pieces.len() > 28);
            let voice = |file: &str| Voiceover {
                pieces: pieces.clone(),
                voice: Some(file.into()),
                camera: None,
                clip_sound: 0.25,
            };
            for speed in [1.0, 2.0] {
                for i in 0..p.edit.ranges().len() {
                    p.edit.set_clip_speed(i, Speed::nearest(speed));
                }
                p.voiceovers = vec![voice("voice-1.m4a")];
                let out = read_all(&mut Soundtrack::open(&dir, &p).unwrap().unwrap());
                let body = &out[at(0.1)..at(9.9 / speed)];
                let (i, step) = body
                    .windows(2)
                    .map(|w| (w[1] - w[0]).abs())
                    .enumerate()
                    .fold((0, 0.0), |a, b| if b.1 > a.1 { b } else { a });
                // The tone's own steepest is 0.029.
                let limit = if speed == 1.0 { 0.032 } else { 0.045 };
                assert!(step < limit, "{speed}×, moved {moved}: {step} at {i}");

                p.voiceovers = vec![voice("voice-2.m4a")];
                let out = read_all(&mut Soundtrack::open(&dir, &p).unwrap().unwrap());
                // As when it's over one clip, in one piece.
                let mut one = Project::new("Demo", "", 12 * S);
                one.edit.set_clip_speed(0, Speed::nearest(speed));
                one.voiceovers = vec![Voiceover {
                    pieces: vec![VoicePiece {
                        start_us: 0,
                        end_us: 11 * S,
                        file_us: 0,
                        speed: Speed::NORMAL,
                    }],
                    ..voice("voice-2.m4a")
                }];
                let whole = read_all(&mut Soundtrack::open(&dir, &one).unwrap().unwrap());
                let late = beeps(&out) - beeps(&whole);
                assert!(late.abs() < 0.001, "{speed}×, moved {moved}: {late} s late");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
