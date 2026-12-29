//! What's said in a recording, as lines of text with times.
//!
//! Lines belong to what was recorded, not to the edited video: a recorded
//! line has source times, and a voiceover's the times in its voice file. So
//! cuts, moved clips and speeds need nothing transcribed again;
//! [`Transcript::placed`] works out which lines play and when.
//!
//! It has a file of its own in the recording's folder: an older Visor, which
//! doesn't know about it, would drop it from `project.json` on saving.

use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::edit::Range;
use crate::project::{Project, TrackKind, write_whole};
use crate::{EditList, Micros};

pub const TRANSCRIPT_FILE: &str = "transcript.json";
const CURRENT_VERSION: u32 = 1;

/// Subtitles wrap to lines this long, as most players expect.
const SUBTITLE_WIDTH: usize = 42;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub version: u32,
    /// The language to listen for, as a two-letter code; `None` to detect it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The language it was heard in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard: Option<String>,
    /// The stretches of the recording listened to, in source time.
    #[serde(default)]
    pub covered: Vec<Range>,
    /// The voiceovers' voice files listened to.
    #[serde(default)]
    pub voices: Vec<String>,
    #[serde(default)]
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub start_us: Micros,
    pub end_us: Micros,
    pub text: String,
    /// The voice file it's said in, which its times are of; the recording
    /// without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Corrected by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
}

/// A line where it plays, in the edited video's time (before the whole
/// video's speed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    /// Its index in [`Transcript::lines`].
    pub line: usize,
    pub start: Micros,
    pub end: Micros,
}

/// What of a project hasn't been listened to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Missing {
    /// Stretches of the recording that have sound, in source time.
    pub recorded: Vec<Range>,
    /// Voiceovers' voice files.
    pub voices: Vec<String>,
}

impl Missing {
    pub fn is_empty(&self) -> bool {
        self.recorded.is_empty() && self.voices.is_empty()
    }
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            language: None,
            heard: None,
            covered: Vec::new(),
            voices: Vec::new(),
            lines: Vec::new(),
        }
    }
}

impl Transcript {
    /// The transcript in the project folder `dir`, if it has one. One this
    /// version can't read counts as none, so it can be made again.
    pub fn load(dir: &Path, project: &Project) -> Option<Self> {
        let bytes = fs::read(dir.join(TRANSCRIPT_FILE)).ok()?;
        let t: Self = serde_json::from_slice(&bytes).ok()?;
        (t.version <= CURRENT_VERSION).then(|| t.kept(project))
    }

    /// Saves it beside `project`, without what that no longer has: an
    /// addition that was undone can be redone, but only until the editor
    /// closes.
    pub fn save(&self, dir: &Path, project: &Project) -> io::Result<()> {
        let kept = self.kept(project);
        write_whole(dir, TRANSCRIPT_FILE, &serde_json::to_vec_pretty(&kept)?)
    }

    /// What of it is saved with `project`: without what was taken out of
    /// that, whose times and file names something else may get.
    pub fn kept(&self, project: &Project) -> Self {
        let mut kept = self.clone();
        kept.forget_after(project.duration_us);
        let has = |voice: &String| {
            let mut voices = project.voiceovers.iter().filter_map(|v| v.voice.as_ref());
            voices.any(|v| v == voice)
        };
        kept.voices.retain(has);
        kept.lines.retain(|l| l.voice.as_ref().is_none_or(has));
        kept
    }

    /// Whether anything has been listened to.
    pub fn is_made(&self) -> bool {
        !self.covered.is_empty() || !self.voices.is_empty()
    }

    /// Drops what's heard from `end` of the recording on: before something
    /// new goes there, as what was there can't come back.
    pub fn forget_after(&mut self, end: Micros) {
        for r in &mut self.covered {
            r.1 = r.1.min(end);
        }
        self.covered.retain(|r| r.0 < r.1);
        self.lines
            .retain(|l| l.start_us < l.end_us && (l.voice.is_some() || l.start_us < end));
    }

    /// What of `project` hasn't been listened to and has sound: all of it at
    /// first, then what was added since.
    pub fn missing(&self, project: &Project) -> Missing {
        let mut heard: Vec<Range> = [TrackKind::Mic, TrackKind::System]
            .into_iter()
            .flat_map(|kind| project.parts(kind))
            .filter(|p| p.file.is_some())
            .map(|p| Range(p.start, p.end))
            .collect();
        heard.sort_by_key(|r| (r.0, r.1));
        let mut covered = self.covered.clone();
        covered.sort_by_key(|r| r.0);
        // What was recorded in one go stays in one piece: a word could be
        // said across a border.
        let mut recorded: Vec<Range> = Vec::new();
        for r in heard {
            let mut at = r.0.max(recorded.last().map_or(0, |l| l.1));
            for c in &covered {
                if c.1 <= at || c.0 >= r.1 {
                    continue;
                }
                if c.0 > at {
                    recorded.push(Range(at, c.0));
                }
                at = at.max(c.1);
            }
            if at < r.1 {
                recorded.push(Range(at, r.1));
            }
        }
        let mut voices: Vec<String> = Vec::new();
        for v in project.voiceovers.iter().filter_map(|v| v.voice.as_ref()) {
            if !self.voices.contains(v) && !voices.contains(v) {
                voices.push(v.clone());
            }
        }
        Missing { recorded, voices }
    }

    /// Adds what was heard over `range` of the recording, but for where it
    /// has been listened to already.
    pub fn add_recorded(&mut self, range: Range, lines: Vec<Line>) {
        let covered = std::mem::take(&mut self.covered);
        let new = |l: &Line| {
            let middle = l.start_us.midpoint(l.end_us);
            !covered.iter().any(|c| c.0 <= middle && middle < c.1)
        };
        self.lines.extend(lines.into_iter().filter(new));
        self.covered = covered;
        self.covered.push(range);
        self.covered.sort_by_key(|r| r.0);
        self.covered.dedup_by(|b, a| {
            let joins = b.0 <= a.1;
            if joins {
                a.1 = a.1.max(b.1);
            }
            joins
        });
        self.sort();
    }

    /// Adds what was heard in the voiceover's file `voice`, unless that has
    /// been listened to already.
    pub fn add_voice(&mut self, voice: String, lines: Vec<Line>) {
        if self.voices.contains(&voice) {
            return;
        }
        self.lines.extend(lines);
        self.voices.push(voice);
        self.sort();
    }

    fn sort(&mut self) {
        self.lines
            .sort_by(|a, b| (&a.voice, a.start_us).cmp(&(&b.voice, b.start_us)));
    }

    /// Corrects a line's text. False if nothing changes; a line can't be
    /// left without any.
    pub fn correct(&mut self, line: usize, text: &str) -> bool {
        let text = one_line(text);
        match self.lines.get_mut(line) {
            Some(l) if !text.is_empty() && l.text != text => {
                l.text = text;
                l.edited = true;
                true
            }
            _ => false,
        }
    }

    /// Sets the text of the line that starts at `start` (in `voice`'s file,
    /// if it's a voiceover's), corrected or as heard, and gives what it was:
    /// for undoing a correction, whatever became of the other lines.
    pub fn set_text(
        &mut self,
        voice: Option<&str>,
        start: Micros,
        text: String,
        edited: bool,
    ) -> Option<(String, bool)> {
        let l = self
            .lines
            .iter_mut()
            .find(|l| l.voice.as_deref() == voice && l.start_us == start)?;
        let was = (std::mem::replace(&mut l.text, text), l.edited);
        l.edited = edited;
        Some(was)
    }

    /// How many lines were corrected by hand.
    pub fn corrected(&self) -> usize {
        self.lines.iter().filter(|l| l.edited).count()
    }

    /// The lines that play in the edited video, in order. One that's partly
    /// cut plays if at least half of it does. Where a voiceover speaks, what
    /// was recorded under it is left out.
    pub fn placed(&self, project: &Project) -> Vec<Placed> {
        let voices = project.parts(TrackKind::Voice);
        let (mut spoken, mut recorded) = (Vec::new(), Vec::new());
        for (line, l) in self.lines.iter().enumerate() {
            // Where it is in the recording: the source time, and how much of
            // the line, in its own time, each stretch is.
            let whole = Range(l.start_us, l.end_us);
            let at = match &l.voice {
                None => play(&project.edit, whole, whole.len()),
                Some(voice) => {
                    let mut at = Vec::new();
                    for p in voices.iter().filter(|p| p.file.as_ref() == Some(voice)) {
                        let end = p.offset + p.speed.played(p.end - p.start);
                        let (a, b) = (whole.0.max(p.offset), whole.1.min(end));
                        if a < b {
                            let source =
                                |t: Micros| (p.start + p.speed.source(t - p.offset)).min(p.end);
                            at.extend(play(&project.edit, Range(source(a), source(b)), b - a));
                        }
                    }
                    at
                }
            };
            let Some((start, end, plays)) = longest(at) else {
                continue;
            };
            if plays * 2 >= whole.len() {
                let list = if l.voice.is_some() {
                    &mut spoken
                } else {
                    &mut recorded
                };
                list.push(Placed { line, start, end });
            }
        }
        for p in &mut recorded {
            let len = p.end - p.start;
            let under: Micros = spoken
                .iter()
                .map(|s: &Placed| p.end.min(s.end).saturating_sub(p.start.max(s.start)))
                .sum();
            if under * 2 >= len {
                p.end = p.start;
                continue;
            }
            // Just touching: up to where the voice starts, or from its end.
            for s in &spoken {
                if s.start > p.start && s.start < p.end {
                    p.end = s.start;
                } else if s.end > p.start && s.start <= p.start {
                    p.start = s.end.min(p.end);
                }
            }
        }
        let mut placed = spoken;
        placed.extend(recorded.into_iter().filter(|p| p.end > p.start));
        placed.sort_by_key(|p| (p.start, p.end, p.line));
        placed
    }

    /// The parts of the recording that play over the lines `chosen` (indices
    /// in `placed`), pauses between lines next to each other included: what
    /// to cut to take them out.
    pub fn pieces(edit: &EditList, placed: &[Placed], chosen: &[usize]) -> Vec<Range> {
        let mut chosen: Vec<usize> = chosen
            .iter()
            .copied()
            .filter(|&i| i < placed.len())
            .collect();
        chosen.sort_unstable();
        chosen.dedup();
        let mut spans: Vec<(usize, Micros, Micros)> = Vec::new();
        for i in chosen {
            let p = &placed[i];
            match spans.last_mut() {
                Some((last, _, end)) if *last + 1 == i || *end >= p.start => {
                    (*last, *end) = (i, (*end).max(p.end));
                }
                _ => spans.push((i, p.start, p.end)),
            }
        }
        spans
            .into_iter()
            .flat_map(|(_, a, b)| edit.pieces(a, b))
            .collect()
    }

    /// Where `phrase` is said, as the first and last of the lines in
    /// `placed` it's in: it can go on into the next. Case, accents left as
    /// they are, and punctuation don't matter.
    pub fn find(&self, placed: &[Placed], phrase: &str) -> Vec<(usize, usize)> {
        let wanted = words(phrase);
        if wanted.is_empty() {
            return Vec::new();
        }
        let said: Vec<(String, usize)> = placed
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                words(&self.lines[p.line].text)
                    .into_iter()
                    .map(move |w| (w, i))
            })
            .collect();
        let mut found: Vec<(usize, usize)> = Vec::new();
        for at in said.windows(wanted.len()) {
            // The last word can be only begun.
            let (last, before) = (wanted.len() - 1, at.iter().zip(&wanted));
            let same = before.enumerate().all(|(k, ((w, _), want))| {
                w == want || (k == last && w.starts_with(want.as_str()))
            });
            let hit = (at[0].1, at[last].1);
            if same && found.last() != Some(&hit) {
                found.push(hit);
            }
        }
        found
    }

    /// All that's said, a paragraph for each stretch without a long pause.
    pub fn text(&self, placed: &[Placed]) -> String {
        const PAUSE: Micros = 2_000_000;
        let mut out = String::new();
        let mut end = None;
        for p in placed {
            match end {
                Some(e) if p.start >= e + PAUSE => out.push_str("\n\n"),
                Some(_) => out.push(' '),
                None => {}
            }
            out.push_str(&self.lines[p.line].text);
            end = Some(p.end);
        }
        out
    }

    /// The video's subtitles, as an SRT file.
    pub fn srt(&self, project: &Project) -> String {
        let time = |t: Micros| {
            let ms = (t as f64 / project.speed() / 1000.0).round() as u64;
            format!(
                "{:02}:{:02}:{:02},{:03}",
                ms / 3_600_000,
                ms / 60_000 % 60,
                ms / 1000 % 60,
                ms % 1000
            )
        };
        let mut out = String::new();
        for (n, p) in self.placed(project).iter().enumerate() {
            let text = wrap(&one_line(&self.lines[p.line].text));
            let _ = write!(
                out,
                "{}\n{} --> {}\n{text}\n\n",
                n + 1,
                time(p.start),
                time(p.end)
            );
        }
        out
    }
}

/// Where the source stretch `range` plays: from when to when in the edited
/// video, and how much of `len`, the length it stands for, that is.
fn play(edit: &EditList, range: Range, len: Micros) -> Vec<(Micros, Micros, Micros)> {
    let Range(from, to) = range;
    if to <= from {
        return Vec::new();
    }
    let share = len as f64 / (to - from) as f64;
    let mut out = Vec::new();
    for (i, clip) in edit.ranges().iter().enumerate() {
        let (a, b) = (from.max(clip.0), to.min(clip.1));
        if a >= b {
            continue;
        }
        let Some((start, end)) = edit.clip_span(i) else {
            continue;
        };
        let speed = edit.clip_speed(i);
        let begins = start + speed.out(a - clip.0);
        let ends = if b == clip.1 {
            end
        } else {
            start + speed.out(b - clip.0)
        };
        out.push((
            begins,
            ends.max(begins),
            ((b - a) as f64 * share).round() as Micros,
        ));
    }
    out
}

/// The longest of the stretches `at` once those that play straight one after
/// the other are joined (a clip cut in two in the middle of a line).
fn longest(mut at: Vec<(Micros, Micros, Micros)>) -> Option<(Micros, Micros, Micros)> {
    at.sort_unstable();
    at.dedup_by(|b, a| {
        // To the microsecond or two that speeds round by.
        let joins = b.0 <= a.1 + 2;
        if joins {
            (a.1, a.2) = (a.1.max(b.1), a.2 + b.2);
        }
        joins
    });
    // The first of the longest.
    at.into_iter().rev().max_by_key(|a| a.2)
}

/// `text` on one line, without what a subtitle or a list can't show.
fn one_line(text: &str) -> String {
    let shown: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of `text`, to compare: lowercase, without punctuation.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c == '-' || c == '–' || c == '—')
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// A subtitle's text on two lines if it's too long for one, about as long
/// as each other. Text without spaces (Japanese, say) is broken anywhere.
fn wrap(text: &str) -> String {
    let len = text.chars().count();
    if len <= SUBTITLE_WIDTH {
        return text.to_string();
    }
    let middle = len / 2;
    let space = text
        .chars()
        .enumerate()
        .filter(|(_, c)| *c == ' ')
        .map(|(i, _)| i)
        .min_by_key(|i| i.abs_diff(middle));
    let (at, skip) = space.map_or((middle, 0), |i| (i, 1));
    let first: String = text.chars().take(at).collect();
    let second: String = text.chars().skip(at + skip).collect();
    format!("{first}\n{second}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Addition, Speed, Take, Track, Tracks, VoicePiece, Voiceover};

    const S: Micros = 1_000_000;

    fn line(a: Micros, b: Micros, text: &str) -> Line {
        Line {
            start_us: a,
            end_us: b,
            text: text.into(),
            voice: None,
            edited: false,
        }
    }

    fn said(a: Micros, b: Micros, text: &str) -> Line {
        Line {
            voice: Some("voice-1.m4a".into()),
            ..line(a, b, text)
        }
    }

    fn sound(file: &str) -> Tracks {
        Tracks {
            mic: Some(Track {
                file: file.into(),
                ..Track::default()
            }),
            ..Tracks::default()
        }
    }

    /// 20 s with a line in each of 1–3, 5–7, 10–14 and 16–18 s.
    fn demo() -> (Project, Transcript) {
        let p = Project::new("Demo", "", 20 * S);
        let mut t = Transcript::default();
        t.add_recorded(
            Range(0, 20 * S),
            vec![
                line(S, 3 * S, "Hello there."),
                line(5 * S, 7 * S, "This is the first step,"),
                line(10 * S, 14 * S, "and this is the second one."),
                line(16 * S, 18 * S, "Bye!"),
            ],
        );
        (p, t)
    }

    fn narrated(p: &mut Project, pieces: &[(Micros, Micros, Micros)]) {
        p.voiceovers.push(Voiceover {
            pieces: pieces
                .iter()
                .map(|&(start_us, end_us, file_us)| VoicePiece {
                    start_us,
                    end_us,
                    file_us,
                    speed: Speed::NORMAL,
                })
                .collect(),
            voice: Some("voice-1.m4a".into()),
            camera: None,
            clip_sound: 0.25,
        });
    }

    /// Which lines play, and when.
    fn plays(p: &Project, t: &Transcript) -> Vec<(usize, Micros, Micros)> {
        let placed = t.placed(p);
        placed.iter().map(|p| (p.line, p.start, p.end)).collect()
    }

    #[test]
    fn lines_follow_cuts_moves_and_speeds() {
        let (mut p, t) = demo();
        let all = plays(&p, &t);
        assert_eq!(all[2], (2, 10 * S, 14 * S));
        assert_eq!(all.len(), 4);
        // The second line cut, and what's after it earlier.
        p.edit.cut(4 * S, 8 * S);
        assert_eq!(
            plays(&p, &t),
            [(0, S, 3 * S), (2, 6 * S, 10 * S), (3, 12 * S, 14 * S)]
        );
        // The end first, and at 2×.
        p.edit.move_clip(1, 0);
        p.edit.set_clip_speed(0, Speed::nearest(2.0));
        assert_eq!(
            plays(&p, &t),
            [(2, S, 3 * S), (3, 4 * S, 5 * S), (0, 7 * S, 9 * S)]
        );
        p.edit = p.restored();
        assert_eq!(plays(&p, &t), all);
    }

    #[test]
    fn a_line_partly_cut_plays_if_half_of_it_does() {
        let (mut p, t) = demo();
        p.edit.cut(12 * S, 15 * S);
        assert!(plays(&p, &t).contains(&(2, 10 * S, 12 * S)));
        p.edit.cut(11 * S, 15 * S);
        assert!(plays(&p, &t).iter().all(|l| l.0 != 2));
        // Cut in two in the middle, it still plays all through.
        let (mut p, t) = demo();
        p.edit.split(11 * S);
        assert!(plays(&p, &t).contains(&(2, 10 * S, 14 * S)));
        // And with its start moved elsewhere, where most of it is.
        p.edit.move_clip(0, 2);
        assert_eq!(plays(&p, &t)[0], (2, 0, 3 * S));
    }

    #[test]
    fn a_voiceovers_lines_play_where_it_does_and_hide_what_is_under_them() {
        let (mut p, mut t) = demo();
        // Recorded over 9–12 s and then, after a moved clip, 15–19 s.
        narrated(&mut p, &[(9 * S, 12 * S, 0), (15 * S, 19 * S, 3 * S)]);
        t.add_voice(
            "voice-1.m4a".into(),
            vec![
                said(S / 2, 3 * S, "A better take"),
                said(5 * S, 6 * S, "of the end"),
            ],
        );
        let texts: Vec<_> = t
            .placed(&p)
            .iter()
            .map(|p| (t.lines[p.line].text.as_str(), p.start, p.end))
            .collect();
        assert_eq!(
            texts,
            [
                ("Hello there.", S, 3 * S),
                ("This is the first step,", 5 * S, 7 * S),
                ("A better take", 9 * S + S / 2, 12 * S),
                // Under the voice for half of it or more: left out. This one
                // is, from 16 to 18 s, only for 1 s of 2.
                ("of the end", 17 * S, 18 * S),
            ]
        );
    }

    #[test]
    fn a_line_that_only_touches_a_voice_stops_for_it() {
        let (mut p, mut t) = demo();
        narrated(&mut p, &[(13 * S, 17 * S, 0)]);
        t.add_voice(
            "voice-1.m4a".into(),
            vec![said(0, 3 * S + S / 2, "Over it")],
        );
        let placed: Vec<_> = plays(&p, &t).into_iter().map(|(_, a, b)| (a, b)).collect();
        assert_eq!(
            placed[2..],
            [
                (10 * S, 13 * S),
                (13 * S, 16 * S + S / 2),
                (16 * S + S / 2, 18 * S)
            ]
        );
    }

    #[test]
    fn a_voice_over_a_sped_up_clip_is_placed_as_it_plays() {
        let (mut p, mut t) = demo();
        p.edit.set_clip_speed(0, Speed::nearest(2.0));
        // Recorded while it played at 2×: 5 s of voice over 10 s of it.
        narrated(&mut p, &[(0, 10 * S, 0)]);
        p.voiceovers[0].pieces[0].speed = Speed::nearest(2.0);
        t.lines.clear();
        t.add_voice("voice-1.m4a".into(), vec![said(2 * S, 4 * S, "Quick")]);
        assert_eq!(plays(&p, &t), [(0, 2 * S, 4 * S)]);
        p.edit.set_clip_speed(0, Speed::NORMAL);
        assert_eq!(plays(&p, &t), [(0, 4 * S, 8 * S)]);
    }

    #[test]
    fn choosing_lines_gives_what_to_cut() {
        let (mut p, t) = demo();
        p.edit.cut(8 * S, 9 * S);
        let placed = t.placed(&p);
        // Two in a row, with the pause (and the cut) between them.
        assert_eq!(
            Transcript::pieces(&p.edit, &placed, &[2, 1]),
            [Range(5 * S, 8 * S), Range(9 * S, 14 * S)]
        );
        // Two apart: not what's between them.
        assert_eq!(
            Transcript::pieces(&p.edit, &placed, &[0, 3, 9]),
            [Range(S, 3 * S), Range(16 * S, 18 * S)]
        );
        p.edit
            .delete(&Transcript::pieces(&p.edit, &placed, &[1, 2]));
        assert_eq!(
            plays(&p, &t).iter().map(|l| l.0).collect::<Vec<_>>(),
            [0, 3]
        );
    }

    #[test]
    fn only_what_was_added_since_is_missing() {
        let (mut p, _) = demo();
        assert!(Transcript::default().missing(&p).is_empty(), "no sound");
        p.tracks = sound("mic.m4a");
        let mut t = Transcript::default();
        assert_eq!(t.missing(&p).recorded, [Range(0, 20 * S)]);
        t.add_recorded(Range(0, 20 * S), vec![]);
        assert!(t.missing(&p).is_empty() && t.is_made());

        p.add(Addition {
            duration_us: 5 * S,
            pieces: vec![Take {
                start_us: 0,
                duration_us: 5 * S,
                tracks: sound("a.m4a"),
                added: true,
                still: false,
            }],
            edit: EditList::full(5 * S),
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        });
        narrated(&mut p, &[(0, S, 0)]);
        let missing = t.missing(&p);
        assert_eq!(missing.recorded, [Range(20 * S, 25 * S)]);
        assert_eq!(missing.voices, ["voice-1.m4a"]);
        t.add_recorded(Range(20 * S, 25 * S), vec![line(21 * S, 22 * S, "New")]);
        t.add_voice("voice-1.m4a".into(), vec![said(0, S, "Voice")]);
        assert!(t.missing(&p).is_empty());
        assert_eq!(t.covered, [Range(0, 25 * S)]);

        // Taken out again: something else may get their time and names, so
        // they aren't saved, but undoing that brings them back.
        p.take_addition(20 * S);
        let voiceovers = std::mem::take(&mut p.voiceovers);
        let kept = t.kept(&p);
        assert_eq!(
            (kept.covered, kept.lines.len(), kept.voices.len()),
            (vec![Range(0, 20 * S)], 0, 0)
        );
        // Once something else goes there, only the voiceover can come back.
        t.forget_after(20 * S);
        p.voiceovers = voiceovers;
        assert_eq!(t.kept(&p).lines, [said(0, S, "Voice")]);
        assert_eq!(t.covered, [Range(0, 20 * S)]);
    }

    #[test]
    fn what_two_heard_is_added_once() {
        let (_, mut t) = demo();
        let before = t.clone();
        t.add_recorded(Range(0, 20 * S), before.lines.clone());
        assert_eq!(t, before);
        // Only what's past what was heard.
        let more = vec![line(16 * S, 18 * S, "Bye!"), line(21 * S, 22 * S, "New")];
        t.add_recorded(Range(15 * S, 25 * S), more);
        assert_eq!(t.lines.len(), 5);
        t.add_voice("voice-1.m4a".into(), vec![said(0, S, "Voice")]);
        t.add_voice("voice-1.m4a".into(), vec![said(0, S, "Voice")]);
        assert_eq!((t.lines.len(), t.voices.len()), (6, 1));
    }

    #[test]
    fn a_line_is_corrected_but_never_left_empty() {
        let (_, mut t) = demo();
        assert!(t.correct(0, "  Hello,\nVisor. "));
        assert_eq!(t.lines[0].text, "Hello, Visor.");
        assert!(t.lines[0].edited && !t.lines[1].edited);
        assert!(!t.correct(0, "Hello, Visor."));
        assert!(!t.correct(1, " \n"));
        assert!(!t.correct(9, "x"));
    }

    #[test]
    fn a_correction_is_undone_whatever_became_of_the_others() {
        let (_, mut t) = demo();
        t.correct(1, "Corrected");
        assert_eq!(t.corrected(), 1);
        let (start, heard) = (t.lines[1].start_us, "This is the first step,");
        t.lines.remove(0);
        let was = t.set_text(None, start, heard.into(), false);
        assert_eq!(was, Some(("Corrected".into(), true)));
        assert_eq!((t.lines[0].text.as_str(), t.corrected()), (heard, 0));
        assert_eq!(
            t.set_text(Some("voice-1.m4a"), start, "x".into(), true),
            None
        );
    }

    #[test]
    fn phrases_are_found_across_lines() {
        let (p, t) = demo();
        let placed = t.placed(&p);
        let find = |s| t.find(&placed, s);
        assert_eq!(find("HELLO"), [(0, 0)]);
        assert_eq!(find("this is the"), [(1, 1), (2, 2)]);
        assert_eq!(find("first step and this"), [(1, 2)]);
        assert_eq!(find("the sec"), [(2, 2)]);
        // From the start of a word.
        assert_eq!(find("ello"), []);
        assert_eq!(find("?!"), []);
    }

    #[test]
    fn subtitles_go_by_the_video_and_its_speed() {
        let (mut p, mut t) = demo();
        p.edit.cut(0, S / 2);
        p.edit.cut(4 * S, 15 * S);
        p.speed = 2.0;
        t.correct(
            0,
            "Hello there, and welcome to this very short look at Visor.",
        );
        assert_eq!(
            t.srt(&p),
            "1\n00:00:00,250 --> 00:00:01,250\n\
             Hello there, and welcome to\nthis very short look at Visor.\n\n\
             2\n00:00:02,250 --> 00:00:03,250\nBye!\n\n"
        );
        assert_eq!(wrap(&"字".repeat(50)).lines().count(), 2);
    }

    #[test]
    fn the_text_has_a_paragraph_after_a_long_pause() {
        let (mut p, t) = demo();
        p.edit.cut(8 * S, 9 * S);
        assert_eq!(
            t.text(&t.placed(&p)),
            "Hello there.\n\nThis is the first step,\n\nand this is the second one.\n\nBye!"
        );
        p.edit.cut(4 * S, 5 * S);
        assert!(t.text(&t.placed(&p)).starts_with("Hello there. This is"));
    }

    #[test]
    fn it_is_saved_beside_the_project_and_bad_files_count_as_none() {
        let dir = std::env::temp_dir().join(format!("visor-transcript-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (p, mut t) = demo();
        assert_eq!(Transcript::load(&dir, &p), None);
        t.heard = Some("en".into());
        t.save(&dir, &p).unwrap();
        assert_eq!(Transcript::load(&dir, &p), Some(t.clone()));
        // Lines that can't be are dropped, one from a newer Visor isn't read.
        t.lines.push(line(3 * S, 3 * S, "no time"));
        t.lines.push(line(30 * S, 31 * S, "past the end"));
        t.save(&dir, &p).unwrap();
        // Not even saved: an older Visor may add something there.
        let saved = fs::read_to_string(dir.join(TRANSCRIPT_FILE)).unwrap();
        assert!(!saved.contains("past the end"));
        assert_eq!(Transcript::load(&dir, &p).unwrap().lines.len(), 4);
        t.version = 99;
        t.save(&dir, &p).unwrap();
        assert_eq!(Transcript::load(&dir, &p), None);
        fs::write(dir.join(TRANSCRIPT_FILE), "{").unwrap();
        assert_eq!(Transcript::load(&dir, &p), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
