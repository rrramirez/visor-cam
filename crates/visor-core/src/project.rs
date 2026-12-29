//! A recording on disk: a folder holding raw tracks and `project.json`.

use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{EditList, Micros, RecordingConfig, Speed};

pub const PROJECT_FILE: &str = "project.json";
/// Track files inside a recording folder.
pub const SCREEN_FILE: &str = "screen.mp4";
pub const CAMERA_FILE: &str = "camera.mp4";
pub const MIC_FILE: &str = "mic.m4a";
pub const SYSTEM_FILE: &str = "system.m4a";
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    /// The file's time at which the track starts (its first frame's
    /// timestamp), for a video added from elsewhere; `None` is 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<Micros>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tracks {
    pub screen: Option<Track>,
    pub camera: Option<Track>,
    pub mic: Option<Track>,
    pub system: Option<Track>,
}

impl Tracks {
    pub fn get(&self, kind: TrackKind) -> Option<&Track> {
        match kind {
            TrackKind::Screen => self.screen.as_ref(),
            TrackKind::Camera => self.camera.as_ref(),
            TrackKind::Mic => self.mic.as_ref(),
            TrackKind::System => self.system.as_ref(),
            TrackKind::Voice => None,
        }
    }

    fn all(&self) -> impl Iterator<Item = &Track> {
        [&self.screen, &self.camera, &self.mic, &self.system]
            .into_iter()
            .flatten()
    }
}

/// Which of a recording's tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Screen,
    Camera,
    Mic,
    System,
    /// Voiceovers' voice, recorded over the video afterwards.
    Voice,
}

/// A piece recorded onto the recording after it stopped (*Record more*).
/// Its tracks are files of their own, which go on from source time
/// `start_us`: the recording's length before it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Take {
    pub start_us: Micros,
    /// 0 while it is being recorded.
    pub duration_us: Micros,
    pub tracks: Tracks,
    /// Added from elsewhere (another recording or a video), not recorded
    /// onto this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub added: bool,
    /// An image: the same picture throughout, of which clips show a part
    /// (see [`crate::still`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub still: bool,
}

/// Voice and/or camera recorded over the video afterwards, while it played.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Voiceover {
    /// The recorded moments it covers, in the order they played, each
    /// played from `file_us` in its files.
    pub pieces: Vec<VoicePiece>,
    /// Its voice file, if it recorded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Its camera, shown in the bubble in place of any other there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Track>,
    /// How loud the video's own sound plays under the voice (0–1).
    #[serde(default = "clip_sound_default")]
    pub clip_sound: f64,
}

fn clip_sound_default() -> f64 {
    0.25
}

impl Voiceover {
    /// The files it plays: its voice and its camera.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        let camera = self.camera.as_ref().map(|c| c.file.as_str());
        self.voice.as_deref().into_iter().chain(camera)
    }

    /// As it is `by` later in source time: from an added recording's own
    /// time to where it was added.
    pub fn later(mut self, by: Micros) -> Self {
        for p in &mut self.pieces {
            p.start_us = p.start_us.saturating_add(by);
            p.end_us = p.end_us.saturating_add(by);
        }
        self
    }

    /// The other way round from [`later`](Self::later).
    fn earlier(mut self, by: Micros) -> Self {
        for p in &mut self.pieces {
            p.start_us = p.start_us.saturating_sub(by);
            p.end_us = p.end_us.saturating_sub(by);
        }
        self
    }

    /// Whether all it covers is from source time `at` on: it came with what
    /// was added there.
    pub fn is_from(&self, at: Micros) -> bool {
        !self.pieces.is_empty() && self.pieces.iter().all(|p| p.start_us >= at)
    }
}

/// A stretch of source time a voiceover covers, and where in its files it
/// starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoicePiece {
    pub start_us: Micros,
    pub end_us: Micros,
    pub file_us: Micros,
    /// How fast the clip it was recorded over played then: its files play
    /// that much slower than the recording does.
    #[serde(default, skip_serializing_if = "Speed::is_normal")]
    pub speed: Speed,
}

/// How long the video's own sound takes to dip under a voice, and to come
/// back after it.
pub const DUCK_FADE: Micros = 150_000;

/// `parts` with `file` (from file time `offset`) laid over what `p` covers
/// up to `end`, splitting what was there.
fn carve(parts: &mut Vec<Part>, end: Micros, p: &VoicePiece, file: &str, offset: Micros) {
    let (start, end) = (p.start_us, p.end_us.min(end));
    if end <= start {
        return;
    }
    let mut out = Vec::with_capacity(parts.len() + 2);
    let speed = p.speed;
    for p in parts.drain(..) {
        if p.end <= start || p.start >= end {
            out.push(p);
            continue;
        }
        if p.start < start {
            out.push(Part {
                end: start,
                ..p.clone()
            });
        }
        if p.end > end {
            out.push(Part {
                start: end,
                offset: p.offset + p.speed.out(end - p.start),
                ..p.clone()
            });
        }
    }
    out.push(Part {
        start,
        end,
        file: Some(file.to_string()),
        offset,
        speed,
    });
    out.sort_by_key(|p| p.start);
    *parts = out;
}

/// A stretch of source time that one file of a track covers; no file when
/// that piece was recorded without the track (blank, or silent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub start: Micros,
    pub end: Micros,
    pub file: Option<String>,
    /// The file's time at `start` (see [`Track::start_us`]).
    pub offset: Micros,
    /// How much faster source time goes by than the file's: more than
    /// normal in a voiceover recorded over a sped-up clip.
    pub speed: Speed,
}

/// Blurs over what was recorded here that last to its end (`recorded_end`)
/// go on over the take `clip`, like the whole-video blur they usually are:
/// stretched if the take follows on, else a copy over it (footage added
/// in between keeps its own).
pub fn carry_blurs(blurs: &mut Vec<Blur>, recorded_end: Micros, clip: crate::Range) {
    let mut copies = Vec::new();
    for b in blurs
        .iter_mut()
        .filter(|b| b.start_us < recorded_end && b.end_us >= recorded_end)
    {
        if recorded_end >= clip.0 {
            b.end_us = b.end_us.max(clip.1);
        } else {
            copies.push(Blur {
                start_us: clip.0,
                end_us: clip.1,
                ..b.clone()
            });
        }
    }
    blurs.extend(copies);
}

/// Moves markers at source time `end` or past it to just before it. One can
/// be at the very end of a recording (marked while paused, then stopped),
/// where the first moment of what's recorded or added next will be; so it
/// stays with what it marked, wherever the new piece plays.
pub fn keep_before(markers: &mut [Marker], end: Micros) {
    for m in markers.iter_mut().filter(|m| m.at_us >= end) {
        m.at_us = end.saturating_sub(1);
    }
}

/// The file name of a track in take `n` (the recording's first piece being
/// 1): `screen.mp4` → `screen-2.mp4`.
pub fn take_file(file: &str, n: usize) -> String {
    match file.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}-{n}.{ext}"),
        None => format!("{file}-{n}"),
    }
}

/// Where a frame of size `src` shows inside one of size `into`: scaled to
/// fit, in the middle, with black bars, as `(x, y, width, height)` in
/// pixels (even, as YUV frames need). A shape within 1% of `into`'s fills it.
pub fn fit_rect(src: (u32, u32), into: (u32, u32)) -> (u32, u32, u32, u32) {
    let (sw, sh) = (u64::from(src.0), u64::from(src.1.max(1)));
    let (w, h) = (u64::from(into.0), u64::from(into.1));
    let (a, b) = (sw * h, w * sh);
    let even = |v: u64| ((v as u32) & !1).max(2);
    let (fw, fh) = if a.abs_diff(b) * 100 <= b {
        into
    } else if a < b {
        (even(a / sh).min(into.0), into.1)
    } else {
        (into.0, even(sh * w / sw.max(1)).min(into.1))
    };
    (((into.0 - fw) / 2) & !1, ((into.1 - fh) / 2) & !1, fw, fh)
}

/// Another recording, or a video, to add to a project
/// ([`Project::add_at`]), in its own source time.
#[derive(Debug, Clone, PartialEq)]
pub struct Addition {
    pub duration_us: Micros,
    /// Its pieces from its time 0, their files named as in the folder it's
    /// added to.
    pub pieces: Vec<Take>,
    pub edit: EditList,
    pub markers: Vec<Marker>,
    pub blurs: Vec<Blur>,
    pub voiceovers: Vec<Voiceover>,
    /// Its frame size, to keep its blurs over what they hid when it shows
    /// with black bars.
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BubbleShape {
    Circle,
    RoundedRect,
}

/// Camera bubble placement, normalized to the screen frame (0.0–1.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraOverlay {
    pub visible: bool,
    pub shape: BubbleShape,
    pub x: f64,
    pub y: f64,
    /// Bubble width as a fraction of the screen width.
    pub size: f64,
    /// Flip the camera horizontally, as the live bubble shows it while
    /// recording (selfie view). The camera track itself is stored unflipped.
    #[serde(default = "mirror_default")]
    pub mirror: bool,
}

fn mirror_default() -> bool {
    true
}

impl Default for CameraOverlay {
    fn default() -> Self {
        Self {
            visible: true,
            shape: BubbleShape::Circle,
            x: 0.03,
            y: 0.75,
            size: 0.2,
            mirror: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    pub title: String,
    /// RFC 3339.
    pub created_at: String,
    /// The whole recording's length, takes included.
    pub duration_us: Micros,
    /// The first piece's tracks, from source time 0.
    pub tracks: Tracks,
    /// Pieces recorded after it, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub takes: Vec<Take>,
    /// While a take is being recorded: the source time it plays just before
    /// once it's done, or last without one. Here until then, so nothing is
    /// cut for a take that's discarded, and one recovered after a crash
    /// still goes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub take_place_us: Option<Micros>,
    /// What it was recorded from, to record more from the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<RecordingConfig>,
    pub edit: EditList,
    #[serde(default)]
    pub camera_overlay: CameraOverlay,
    /// Playback speed of the whole video (0.5–2.0), applied after the edit.
    #[serde(default = "speed_default")]
    pub speed: f64,
    /// Source time of the frame used as the video's thumbnail; `None` uses
    /// the first frame kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_us: Option<Micros>,
    /// Points of interest noted while recording, in source time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// Areas of the screen hidden under a blur, e.g. a password.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blurs: Vec<Blur>,
    /// Voice and camera recorded over it afterwards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voiceovers: Vec<Voiceover>,
}

/// An area of the screen blurred for a stretch of the recording. The area
/// is normalized to the screen frame (0.0–1.0), like the camera bubble;
/// the camera bubble goes on top of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blur {
    /// Source time it starts, and where it ends (exclusive).
    pub start_us: Micros,
    pub end_us: Micros,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Blur {
    /// Whether it lasts over source time `t`.
    pub fn covers(&self, t: Micros) -> bool {
        (self.start_us..self.end_us).contains(&t)
    }

    /// Whether it blurs the frame shown from `pts` until `next` (`None`
    /// for the last frame): wherever the frame is shown, if it is on
    /// screen at any moment the blur lasts. So a frame that comes up a
    /// little before the blur starts, as a recording's frames don't keep
    /// to a fixed rate, is never seen unblurred.
    pub fn covers_frame(&self, pts: Micros, next: Option<Micros>) -> bool {
        pts < self.end_us && next.is_none_or(|n| n > self.start_us)
    }

    /// The area in a `width` x `height` frame as pixel edges `(x0, y0, x1,
    /// y1)`, kept inside the frame (`project.json` may say anything), or
    /// `None` if nothing of it is left.
    pub fn pixels(&self, width: u32, height: u32) -> Option<(usize, usize, usize, usize)> {
        let edge = |v: f64, size: u32| {
            let v = if v.is_finite() { v } else { 0.0 };
            (v.clamp(0.0, 1.0) * f64::from(size)).round() as usize
        };
        let (x0, y0) = (edge(self.x, width), edge(self.y, height));
        let x1 = edge(self.x + self.width, width);
        let y1 = edge(self.y + self.height, height);
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    }
}

/// A note at a moment of the recording, e.g. "Step 2: open settings".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub at_us: Micros,
    #[serde(default)]
    pub text: String,
}

/// A chapter of the exported video, in output time.
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub start_us: Micros,
    pub end_us: Micros,
    pub title: String,
}

/// The shortest chapter: a marker this close after the last chapter's
/// start (in the video as exported) takes its place, and one this close to
/// the end starts none.
const MIN_CHAPTER: Micros = 1_000_000;

/// Playback speeds a project can have; others are taken as the nearest.
/// What one `atempo` filter handles: the preview and export rely on it.
pub const MIN_SPEED: f64 = 0.5;
pub const MAX_SPEED: f64 = 2.0;

fn speed_default() -> f64 {
    1.0
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("invalid project.json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported project version {0}")]
    Version(u32),
    #[error("invalid project.json: {0}")]
    Invalid(&'static str),
}

impl Project {
    pub fn new(
        title: impl Into<String>,
        created_at: impl Into<String>,
        duration_us: Micros,
    ) -> Self {
        Self {
            version: CURRENT_VERSION,
            title: title.into(),
            created_at: created_at.into(),
            duration_us,
            tracks: Tracks::default(),
            takes: Vec::new(),
            take_place_us: None,
            sources: None,
            edit: EditList::full(duration_us),
            camera_overlay: CameraOverlay::default(),
            speed: 1.0,
            thumbnail_us: None,
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
        }
    }

    /// The files of track `kind` over source time, in order: the first
    /// piece's, then each take's.
    pub fn parts(&self, kind: TrackKind) -> Vec<Part> {
        match kind {
            // Voiceovers' voice, silence elsewhere.
            TrackKind::Voice => {
                let mut parts = vec![Part {
                    start: 0,
                    end: self.duration_us,
                    file: None,
                    offset: 0,
                    speed: Speed::NORMAL,
                }];
                for v in &self.voiceovers {
                    if let Some(voice) = &v.voice {
                        for p in &v.pieces {
                            carve(&mut parts, self.duration_us, p, voice, p.file_us);
                        }
                    }
                }
                return parts.into_iter().filter(|p| p.end > p.start).collect();
            }
            // A voiceover's camera in place of what was recorded there.
            TrackKind::Camera if self.voiceovers.iter().any(|v| v.camera.is_some()) => {
                let mut parts = self.recorded_parts(kind);
                for v in &self.voiceovers {
                    if let Some(cam) = &v.camera {
                        for p in &v.pieces {
                            let offset = p.file_us + cam.start_us.unwrap_or(0);
                            carve(&mut parts, self.duration_us, p, &cam.file, offset);
                        }
                    }
                }
                return parts;
            }
            _ => {}
        }
        self.recorded_parts(kind)
    }

    /// The files of track `kind` as recorded (or added), before voiceovers.
    fn recorded_parts(&self, kind: TrackKind) -> Vec<Part> {
        let first_end = self.takes.first().map_or(self.duration_us, |t| t.start_us);
        std::iter::once((0, first_end, &self.tracks))
            .chain(
                self.takes
                    .iter()
                    .map(|t| (t.start_us, t.start_us + t.duration_us, &t.tracks)),
            )
            .filter(|(start, end, _)| end > start)
            .map(|(start, end, tracks)| Part {
                start,
                end,
                file: tracks.get(kind).map(|t| t.file.clone()),
                offset: tracks.get(kind).and_then(|t| t.start_us).unwrap_or(0),
                speed: Speed::NORMAL,
            })
            .collect()
    }

    /// Of the files `names` (a folder's), the voiceover files (`voice-N.m4a`,
    /// `vcam-N.mp4`) no voiceover uses: left from deleted voiceovers.
    pub fn unused_voiceover_files<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        let used: Vec<&str> = self.voiceovers.iter().flat_map(Voiceover::files).collect();
        names
            .into_iter()
            .filter(|n| is_voiceover_file(n))
            .filter(|n| !used.contains(n))
            .map(str::to_owned)
            .collect()
    }

    /// Whether it has any sound: mic, system audio or a voiceover's voice.
    pub fn has_sound(&self) -> bool {
        [TrackKind::Mic, TrackKind::System, TrackKind::Voice]
            .into_iter()
            .any(|k| self.has_track(k))
    }

    /// Whether any piece of the recording has track `kind`.
    pub fn has_track(&self, kind: TrackKind) -> bool {
        let voiceover = self.voiceovers.iter().any(|v| match kind {
            TrackKind::Voice => v.voice.is_some(),
            TrackKind::Camera => v.camera.is_some(),
            _ => false,
        });
        voiceover
            || self.tracks.get(kind).is_some()
            || self.takes.iter().any(|t| t.tracks.get(kind).is_some())
    }

    /// How loud the video's own sound plays at source time `t`: lowered
    /// under a voiceover's voice to its `clip_sound`, fading down and back
    /// over [`DUCK_FADE`] at the voiceover's start and end. Where they
    /// overlap, the later one's (its voice is the one heard).
    pub fn clip_sound_gain(&self, t: Micros) -> f64 {
        let mut gain: f64 = 1.0;
        for v in self.voiceovers.iter().filter(|v| v.voice.is_some()) {
            let level = v.clip_sound.clamp(0.0, 1.0);
            let last = v.pieces.len().saturating_sub(1);
            for (i, p) in v.pieces.iter().enumerate() {
                // 0 outside the piece, 1 past its fades. The fades are at
                // the voiceover's start and end, inside them (next to it may
                // be another clip), not where one piece of it joins the
                // next: it was recorded as one.
                if t < p.start_us || t >= p.end_us {
                    continue;
                }
                let fade = DUCK_FADE as f64;
                let rise = if i == 0 {
                    (t - p.start_us) as f64 / fade
                } else {
                    1.0
                };
                let fall = if i == last {
                    (p.end_us - t) as f64 / fade
                } else {
                    1.0
                };
                let depth = rise.min(fall).min(1.0);
                // A later voiceover wins over one under it, as its voice
                // does, fading from that one's level.
                gain += (level - gain) * depth;
            }
        }
        gain
    }

    /// Where what was recorded onto this recording ends: its first piece,
    /// or the last take recorded (not added) after it.
    pub fn recorded_end(&self) -> Micros {
        let first = self.takes.first().map_or(self.duration_us, |t| t.start_us);
        self.takes
            .iter()
            .filter(|t| !t.added && t.duration_us > 0)
            .map(|t| t.start_us + t.duration_us)
            .fold(first, Micros::max)
    }

    /// The take being recorded, if one is.
    pub fn recording_take(&self) -> Option<&Take> {
        self.takes.last().filter(|t| t.duration_us == 0)
    }

    /// Starts recording a take after what is recorded, into `tracks`;
    /// returns its number (2 for the first take), which names its files
    /// ([`take_file`]). A marker at the very end of what is recorded moves
    /// back to stay there ([`keep_before`]).
    pub fn begin_take(&mut self, tracks: Tracks) -> usize {
        keep_before(&mut self.markers, self.duration_us);
        self.takes.push(Take {
            start_us: self.duration_us,
            duration_us: 0,
            tracks,
            added: false,
            still: false,
        });
        self.takes.len() + 1
    }

    /// Ends the take being recorded, `duration` long: the recording grows by
    /// it, it plays as a clip at its place (`take_place_us`, cutting the
    /// clip there) or last, and `markers` (in the take's own time) are
    /// added. Blurs that lasted to the end go on over it, like the
    /// whole-video blur they usually are. One with nothing recorded is
    /// dropped.
    pub fn finish_take(&mut self, duration: Micros, markers: Vec<Marker>) {
        if duration == 0 {
            self.drop_take();
            return;
        }
        let recorded_end = self.recorded_end();
        let Some(take) = self.takes.last_mut().filter(|t| t.duration_us == 0) else {
            return;
        };
        take.duration_us = duration;
        let start = take.start_us;
        self.duration_us = start + duration;
        let clip = crate::Range(start, start + duration);
        self.edit.insert(clip, self.take_place_us.take());
        carry_blurs(&mut self.blurs, recorded_end, clip);
        self.markers.extend(markers.into_iter().map(|m| Marker {
            at_us: start + m.at_us.min(duration),
            ..m
        }));
        // One at the very end stays in the take, wherever that plays.
        for m in self.markers.iter_mut().filter(|m| m.at_us == clip.1) {
            m.at_us = clip.1 - 1;
        }
    }

    /// Forgets the take being recorded (its files are the caller's). False
    /// if none is.
    pub fn drop_take(&mut self) -> bool {
        let recording = self.recording_take().is_some();
        if recording {
            self.takes.pop();
            self.take_place_us = None;
        }
        recording
    }

    /// Adds another recording or a video at the end; see
    /// [`add_at`](Self::add_at).
    pub fn add(&mut self, addition: Addition) -> Micros {
        self.add_at(addition, None)
    }

    /// Adds recordings or videos one after another, playing where
    /// [`add_at`](Self::add_at) puts one. Returns where each starts.
    pub fn add_all(
        &mut self,
        additions: impl IntoIterator<Item = Addition>,
        place: Option<Micros>,
    ) -> Vec<Micros> {
        // Settled once: with everything after `place` removed, the first
        // one added would be what plays next, and the second go before it.
        let place = place.and_then(|t| self.edit.plays_from(t));
        additions
            .into_iter()
            .map(|a| self.add_at(a, place))
            .collect()
    }

    /// Adds another recording or a video after everything recorded: its
    /// pieces as takes, its clips (in its order), which play just before
    /// source time `place` does (cutting the clip there) or last without
    /// one, its markers, blurs and voiceovers. Blurs here don't go on over
    /// it: it's other footage. Returns the source time it starts at.
    pub fn add_at(&mut self, addition: Addition, place: Option<Micros>) -> Micros {
        let start = self.duration_us;
        // A marker right at the end (as a take's last can be) moves a
        // microsecond back, so it stays this recording's: what's from
        // `start` on is the addition's.
        keep_before(&mut self.markers, start);
        self.takes.extend(addition.pieces.into_iter().map(|t| Take {
            start_us: start + t.start_us,
            added: true,
            ..t
        }));
        self.duration_us = start + addition.duration_us;
        self.edit.insert_edit(&addition.edit, start, place);
        self.markers
            .extend(addition.markers.into_iter().map(|m| Marker {
                // One at its very end stays in it, wherever it plays.
                at_us: start + m.at_us.min(addition.duration_us.saturating_sub(1)),
                ..m
            }));
        self.markers.sort_by_key(|m| m.at_us);
        self.voiceovers
            .extend(addition.voiceovers.into_iter().map(|v| v.later(start)));
        let frame = self
            .tracks
            .screen
            .as_ref()
            .and_then(|t| Some((t.width?, t.height?)));
        let place = match (addition.size, frame) {
            (Some(src), Some(into)) if into.0 > 0 && into.1 > 0 => {
                let (x, y, w, h) = fit_rect(src, into);
                let (fw, fh) = (f64::from(into.0), f64::from(into.1));
                Some((
                    f64::from(x) / fw,
                    f64::from(y) / fh,
                    f64::from(w) / fw,
                    f64::from(h) / fh,
                ))
            }
            _ => None,
        };
        self.blurs.extend(addition.blurs.into_iter().map(|b| {
            let (x, y, w, h) = place.unwrap_or((0.0, 0.0, 1.0, 1.0));
            Blur {
                start_us: start + b.start_us,
                end_us: start + b.end_us,
                x: x + b.x * w,
                y: y + b.y * h,
                width: b.width * w,
                height: b.height * h,
            }
        }));
        start
    }

    /// Takes out what was added from source time `at` on, as it is now:
    /// the takes, clips, markers, blurs and voiceovers from there, which
    /// [`add`](Self::add) puts back.
    pub fn take_addition(&mut self, at: Micros) -> Addition {
        let (pieces, takes) = std::mem::take(&mut self.takes)
            .into_iter()
            .partition(|t| t.start_us >= at);
        self.takes = takes;
        let pieces: Vec<Take> = pieces;
        let (markers, kept) = std::mem::take(&mut self.markers)
            .into_iter()
            .partition(|m| m.at_us >= at);
        self.markers = kept;
        let markers: Vec<Marker> = markers;
        let (blurs, kept) = std::mem::take(&mut self.blurs)
            .into_iter()
            .partition(|b| b.start_us >= at);
        self.blurs = kept;
        let blurs: Vec<Blur> = blurs;
        let (voiceovers, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.voiceovers)
            .into_iter()
            .partition(|v| v.is_from(at));
        self.voiceovers = kept;
        let duration_us = self.duration_us.saturating_sub(at);
        self.duration_us = at.min(self.duration_us);
        Addition {
            duration_us,
            pieces: pieces
                .into_iter()
                .map(|t| Take {
                    start_us: t.start_us - at,
                    ..t
                })
                .collect(),
            edit: self.edit.split_off(at),
            markers: markers
                .into_iter()
                .map(|m| Marker {
                    at_us: m.at_us - at,
                    ..m
                })
                .collect(),
            blurs: blurs
                .into_iter()
                .map(|b| Blur {
                    start_us: b.start_us - at,
                    end_us: b.end_us - at,
                    ..b
                })
                .collect(),
            voiceovers: voiceovers.into_iter().map(|v| v.earlier(at)).collect(),
            size: None,
        }
    }

    /// The lowest number (2 or more) to name a new take's files with
    /// ([`take_file`]) that no file of this project nor in `dir` has: one
    /// of an addition that was undone may still be there, to redo it.
    pub fn free_take_number(&self, dir: &Path) -> usize {
        let mut names: Vec<String> = std::iter::once(&self.tracks)
            .chain(self.takes.iter().map(|t| &t.tracks))
            .flat_map(Tracks::all)
            .map(|t| t.file.clone())
            .collect();
        if let Ok(entries) = fs::read_dir(dir) {
            names.extend(
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().into_string().ok()),
            );
        }
        let stems: Vec<&str> = names
            .iter()
            .map(|n| n.split_once('.').map_or(n.as_str(), |(stem, _)| stem))
            .collect();
        (2..)
            .find(|n| {
                let tail = format!("-{n}");
                !stems.iter().any(|s| s.ends_with(&tail))
            })
            .unwrap_or(2)
    }

    /// Keeps the lowest number (from 1) free for a voiceover's files, as
    /// empty ones in `dir` (its `voice`, its `camera` or both), and returns
    /// it. A number a file in `dir` or a voiceover here has isn't free: one
    /// deleted or undone may still be wanted, and one being recorded or
    /// copied in (a `.partial` file, maybe left by a copy cut short) is.
    /// Nothing already there is ever opened.
    pub fn reserve_voiceover(&self, dir: &Path, voice: bool, camera: bool) -> io::Result<usize> {
        let mut n = 0;
        'next: loop {
            n += 1;
            let names = [voice_file(n), voice_camera_file(n)];
            let taken = |name: &String| {
                self.voiceovers.iter().any(|v| v.files().any(|f| f == name))
                    || [dir.join(name), dir.join(name).with_extension("partial")]
                        .iter()
                        .any(|path| path.symlink_metadata().is_ok())
            };
            if names.iter().any(taken) {
                continue;
            }
            let mut made = Vec::new();
            for (name, _) in names
                .iter()
                .zip([voice, camera])
                .filter(|(_, wanted)| *wanted)
            {
                let path = dir.join(name);
                // Made only if it still isn't there: another may have been
                // quicker.
                let result = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path);
                match result {
                    Ok(_) => made.push(path),
                    Err(e) => {
                        for path in made {
                            let _ = fs::remove_file(path);
                        }
                        if e.kind() == io::ErrorKind::AlreadyExists {
                            continue 'next;
                        }
                        return Err(e);
                    }
                }
            }
            return Ok(n);
        }
    }

    /// Length of the exported video: the kept time, sped up or slowed down.
    pub fn output_duration(&self) -> Micros {
        (self.edit.duration() as f64 / self.speed()).round() as Micros
    }

    /// The speed the video plays and exports at.
    pub fn speed(&self) -> f64 {
        self.speed.clamp(MIN_SPEED, MAX_SPEED)
    }

    /// Where source time `source` is in the export, after cuts and speed;
    /// inside a cut, where the video goes on.
    pub fn output_time(&self, source: Micros) -> Micros {
        (self.edit.kept_before(source) as f64 / self.speed()).round() as Micros
    }

    /// The exported video's chapters: one from each marker, in output time,
    /// and before the first one a chapter named after the recording. None
    /// without markers. Markers in what's trimmed off either end start none.
    pub fn chapters(&self) -> Vec<Chapter> {
        let end = self.output_duration();
        let first_kept = self.edit.ranges().iter().map(|r| r.0).min().unwrap_or(0);
        // In the order they play, which moved clips change.
        let mut markers: Vec<(Micros, &Marker)> = self
            .markers
            .iter()
            .filter(|m| m.at_us >= first_kept)
            .map(|m| (self.output_time(m.at_us), m))
            .collect();
        markers.sort_by_key(|&(at, m)| (at, m.at_us));
        // FFmpeg takes C strings: a marker's text could hold a NUL.
        let clean = |text: &str| text.replace('\0', "").trim().to_string();
        let mut starts = vec![(0, clean(&self.title))];
        for (at, m) in markers {
            if at + MIN_CHAPTER > end {
                break;
            }
            let (mut start, mut title) = (at, clean(&m.text));
            if starts.last().is_some_and(|(t, _)| at - t < MIN_CHAPTER) {
                // The later marker, about what follows, names it, unless
                // it says nothing.
                let (last, last_title) = starts.pop().unwrap();
                start = last;
                if title.is_empty() {
                    title = last_title;
                }
            }
            starts.push((start, title));
        }
        if starts.len() < 2 {
            return Vec::new();
        }
        let mut chapters: Vec<Chapter> = Vec::new();
        for (i, (start_us, title)) in starts.into_iter().enumerate() {
            if let Some(last) = chapters.last_mut() {
                last.end_us = start_us;
            }
            chapters.push(Chapter {
                start_us,
                end_us: end,
                title: if title.is_empty() {
                    format!("Chapter {}", i + 1)
                } else {
                    title
                },
            });
        }
        chapters
    }

    pub fn load(dir: &Path) -> Result<Self, ProjectError> {
        let project: Self = serde_json::from_slice(&fs::read(dir.join(PROJECT_FILE))?)?;
        if project.version > CURRENT_VERSION {
            return Err(ProjectError::Version(project.version));
        }
        project.validate()?;
        Ok(project)
    }

    /// Project folders can come from elsewhere (shared, unzipped), so
    /// `project.json` is untrusted: track files must stay inside the folder
    /// and the edit list must be well formed.
    fn validate(&self) -> Result<(), ProjectError> {
        let takes = self.takes.iter().map(|t| &t.tracks);
        for track in std::iter::once(&self.tracks)
            .chain(takes)
            .flat_map(Tracks::all)
        {
            if !is_plain_file_name(&track.file) {
                return Err(ProjectError::Invalid(
                    "track file outside the project folder",
                ));
            }
        }
        let voiceovers = self.voiceovers.iter();
        if !voiceovers
            .flat_map(Voiceover::files)
            .all(is_plain_file_name)
        {
            return Err(ProjectError::Invalid(
                "voiceover file outside the project folder",
            ));
        }
        let mut end = 0;
        for take in &self.takes {
            if take.start_us < end || take.start_us + take.duration_us > self.duration_us {
                return Err(ProjectError::Invalid("takes out of order or out of bounds"));
            }
            end = take.start_us + take.duration_us;
        }
        if !self.edit.is_valid(self.duration_us) {
            return Err(ProjectError::Invalid(
                "edit ranges out of order or out of bounds",
            ));
        }
        Ok(())
    }

    /// Writes atomically (temp file + rename) so a crash never leaves a
    /// truncated `project.json`. The temp file is created fresh, never
    /// opened through an existing symlink.
    pub fn save(&self, dir: &Path) -> Result<(), ProjectError> {
        write_whole(dir, PROJECT_FILE, &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// Writes `name` in the project folder `dir` in one go: a crash leaves the
/// file as it was. A link left where it's first written isn't followed, as
/// the folder can come from elsewhere.
pub(crate) fn write_whole(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(tmp, dir.join(name))
}

/// A bare file name: no directories, no `..`, not absolute.
fn is_plain_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

/// `path` resolved to its real, absolute form, as editors, agents and the
/// Recordings window compare folders by: links followed, and on Windows
/// without the `\\?\` prefix `canonicalize` adds to drive paths, which
/// Explorer and other programs don't take.
pub fn real_path(path: &Path) -> io::Result<PathBuf> {
    Ok(without_verbatim_prefix(path.canonicalize()?))
}

/// `\\?\C:\…` as `C:\…`; anything else (a network path, a path
/// that needs the prefix to be valid, other platforms) as it is.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    match text.strip_prefix(r"\\?\") {
        Some(rest)
            if rest.len() < 260
                && rest.as_bytes().get(1) == Some(&b':')
                && rest.as_bytes()[0].is_ascii_alphabetic() =>
        {
            PathBuf::from(rest)
        }
        _ => path,
    }
}

/// Lists project folders under `root`, newest first by when they were
/// recorded. This is a plain directory scan; there is no library database.
pub fn list_projects(root: &Path) -> io::Result<Vec<PathBuf>> {
    // Folders are renamed after their recordings, so names don't sort by
    // date; the folder's creation time does, survives renames, and costs a
    // stat rather than reading every project.json.
    let mut dirs: Vec<(Option<SystemTime>, PathBuf)> = fs::read_dir(root)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join(PROJECT_FILE).is_file())
        .map(|p| (recorded_at(&p), p))
        .collect();
    dirs.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.file_name().cmp(&a.1.file_name()))
    });
    Ok(dirs.into_iter().map(|(_, p)| p).collect())
}

/// When the recording in `dir` was made: its folder's creation time, where
/// the file system keeps one.
pub fn recorded_at(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).and_then(|m| m.created()).ok()
}

/// Longest folder or file name stem, in bytes: file systems allow 255
/// bytes, leaving room for " 2" and extensions like " thumbnail.jpg".
const MAX_NAME_BYTES: usize = 200;

/// A folder (or file) name for a recording titled `title`: characters that
/// aren't allowed in file names (on any platform) become "-", leading or
/// trailing dots and spaces go, and long titles are cut short. `None` if
/// nothing usable is left.
pub fn folder_name(title: &str) -> Option<String> {
    let mut cleaned = String::new();
    for c in title.chars() {
        let c = if c.is_control()
            || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        {
            '-'
        } else {
            c
        };
        if cleaned.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        cleaned.push(c);
    }
    let name = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if name.is_empty() {
        return None;
    }
    // Windows reserves device names, with any extension ("COM1.mp4" too):
    // set the stem apart.
    let (stem, rest) = name.split_at(name.find('.').unwrap_or(name.len()));
    let device = stem.trim_end().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.as_bytes()[3].is_ascii_digit());
    Some(if reserved {
        format!("{} recording{rest}", stem.trim_end())
    } else {
        name.to_string()
    })
}

/// The voice file of voiceover number `n`.
pub fn voice_file(n: usize) -> String {
    format!("voice-{n}.m4a")
}

/// The camera file of voiceover number `n`.
pub fn voice_camera_file(n: usize) -> String {
    format!("vcam-{n}.mp4")
}

/// Whether `name` is a voiceover's file: `voice-N.m4a` or `vcam-N.mp4`.
pub fn is_voiceover_file(name: &str) -> bool {
    let numbered = |prefix: &str, ext: &str| {
        name.strip_prefix(prefix)
            .and_then(|n| n.strip_suffix(ext))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    numbered("voice-", ".m4a") || numbered("vcam-", ".mp4")
}

/// Deletes the files of voiceovers no longer in `project` from its folder
/// `dir` (best effort: one that can't be removed stays).
pub fn remove_unused_voiceover_files(dir: &Path, project: &Project) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for name in project.unused_voiceover_files(names.iter().map(String::as_str)) {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// Renames the recording folder `dir` after its project's title, if it is
/// directly inside `root` (the recordings folder) and named otherwise. A
/// taken name gets " 2", " 3", …. Returns the new path when it moved.
pub fn rename_to_title(dir: &Path, root: &Path) -> io::Result<Option<PathBuf>> {
    if dir.is_symlink() {
        return Ok(None);
    }
    // Real paths, as the folder is known elsewhere (see `real_path`).
    let dir = real_path(dir)?;
    let root = real_path(root)?;
    if dir.parent() != Some(root.as_path()) {
        return Ok(None);
    }
    let title = Project::load(&dir)
        .map_err(|e| io::Error::other(e.to_string()))?
        .title;
    let Some(name) = folder_name(&title) else {
        return Ok(None);
    };
    if dir.file_name() == Some(name.as_ref()) {
        return Ok(None);
    }
    // Taken unless it is this folder under another case (on case-insensitive
    // file systems), which a rename can still change.
    let target = numbered(&name)
        .map(|n| root.join(n))
        .find(|t| t.symlink_metadata().is_err() || real_path(t).ok().as_ref() == Some(&dir))
        .expect("numbered names never run out");
    fs::rename(&dir, &target)?;
    Ok(Some(target))
}

/// `name`, then `name 2`, `name 3`…: the names to try when one is taken.
pub fn numbered(name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(name.to_string()).chain((2u64..).map(move |n| format!("{name} {n}")))
}

/// Creates a new folder in `root` named `name`, or the first free name
/// from [`numbered`]. Creating it (rather than checking that the name is
/// free) claims it, so two recordings can't end up in one folder.
pub fn create_unique_dir(root: &Path, name: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    for candidate in numbered(name) {
        let dir = root.join(candidate);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("numbered names never run out")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Range;

    #[test]
    fn blurs_cover_frames_up_at_any_moment_they_last() {
        let blur = Blur {
            start_us: 5_000_000,
            end_us: 6_000_000,
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        // Up a little before it starts, or until a little after it ends.
        assert!(blur.covers_frame(4_980_000, Some(5_010_000)));
        assert!(blur.covers_frame(5_990_000, Some(6_020_000)));
        assert!(blur.covers_frame(5_990_000, None));
        // Gone before it starts, or up only once it's over.
        assert!(!blur.covers_frame(4_950_000, Some(5_000_000)));
        assert!(!blur.covers_frame(6_000_000, Some(6_030_000)));
    }

    #[test]
    fn chapters_follow_markers_through_cuts_and_speed() {
        const S: Micros = 1_000_000;
        let mut p = Project::new("Safari tour", "", 60 * S);
        assert!(p.chapters().is_empty());
        let marker = |at_us, text: &str| Marker {
            at_us,
            text: text.into(),
        };
        p.markers = vec![
            marker(30 * S, "Settings"),
            marker(10 * S, "Open Safari"),
            // Just before the cut below, and both in it: the last one
            // with text names the chapter.
            marker(39 * S + S * 8 / 10, "Mistake"),
            marker(41 * S, "Oops"),
            marker(42 * S, " \0"),
            // Less than a second before the end, and past it.
            marker(54 * S + S / 2, "Too late"),
            marker(58 * S, "Gone"),
        ];
        p.edit.cut(40 * S, 45 * S);
        p.edit.cut(55 * S, 60 * S);
        p.speed = 2.0;
        let chapter = |start: f64, end: f64, title: &str| Chapter {
            start_us: (start * 1e6) as Micros,
            end_us: (end * 1e6) as Micros,
            title: title.into(),
        };
        assert_eq!(
            p.chapters(),
            [
                chapter(0.0, 5.0, "Safari tour"),
                chapter(5.0, 15.0, "Open Safari"),
                chapter(15.0, 19.9, "Settings"),
                chapter(19.9, 25.0, "Oops"),
            ]
        );
        // A speed out of range plays (and exports) at the nearest allowed.
        let chapters = p.chapters();
        p.speed = 5.0;
        assert_eq!(p.chapters(), chapters);
        // Markers trimmed off the start start nothing.
        let mut trimmed = p.clone();
        trimmed.edit.cut(0, 12 * S);
        assert_eq!(trimmed.chapters()[0], chapter(0.0, 9.0, "Safari tour"));
        // A first marker right at the start starts the video.
        p.markers[1].at_us = S;
        assert_eq!(p.chapters()[0], chapter(0.0, 15.0, "Open Safari"));
    }

    fn recording(root: &Path, folder: &str, title: &str, created: &str) -> PathBuf {
        let dir = root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        Project::new(title, created, 1_000_000).save(&dir).unwrap();
        dir
    }

    #[test]
    fn real_paths_drop_windows_verbatim_prefixes() {
        let p = |s: &str| without_verbatim_prefix(PathBuf::from(s));
        assert_eq!(
            p(r"\\?\C:\Users\x\Videos\Visor"),
            PathBuf::from(r"C:\Users\x\Videos\Visor")
        );
        // A network share keeps it: dropping it would change the path.
        assert_eq!(
            p(r"\\?\UNC\server\share"),
            PathBuf::from(r"\\?\UNC\server\share")
        );
        assert_eq!(
            p("/Users/x/Movies/Visor"),
            PathBuf::from("/Users/x/Movies/Visor")
        );
        let here = std::env::temp_dir();
        assert_eq!(real_path(&here).unwrap(), here.canonicalize().unwrap());
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name(" Demo: a/b? ").as_deref(), Some("Demo- a-b-"));
        assert_eq!(folder_name("..hidden.").as_deref(), Some("hidden"));
        assert_eq!(folder_name(" . "), None);
        assert_eq!(folder_name("con").as_deref(), Some("con recording"));
        // Reserved with any extension: the suffix goes on the stem.
        assert_eq!(
            folder_name("Com1.mp4").as_deref(),
            Some("Com1 recording.mp4")
        );
        assert_eq!(
            folder_name("nul .txt").as_deref(),
            Some("nul recording.txt")
        );
        assert_eq!(folder_name("Console").as_deref(), Some("Console"));
        assert_eq!(folder_name(&"x".repeat(300)).unwrap().len(), 200);
        // Bytes, not characters: 3-byte characters stop at 66 of them.
        let cjk = folder_name(&"録".repeat(100)).unwrap();
        assert_eq!(cjk.chars().count(), 66);
    }

    #[test]
    fn folders_follow_titles_inside_the_recordings_folder() {
        let root = std::env::temp_dir().join(format!("visor-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let a = recording(
            &root,
            "2026-10-01 10.00.00 Recording",
            "Demo",
            "2026-10-01T10:00:00Z",
        );
        let b = recording(
            &root,
            "2026-10-02 10.00.00 Recording",
            "Demo",
            "2026-10-02T10:00:00Z",
        );
        // Given as configured (on macOS, /var/… for /private/var/…): the
        // new folder comes back as its real path, as editors know it.
        let given = root.clone();
        let root = real_path(&root).unwrap();

        let a = rename_to_title(&a, &given).unwrap().unwrap();
        assert_eq!(a, root.join("Demo"));
        // Taken: numbered. Already named: left alone.
        let b = rename_to_title(&b, &root).unwrap().unwrap();
        assert_eq!(b, root.join("Demo 2"));
        assert_eq!(rename_to_title(&a, &root).unwrap(), None);
        // Newest first, whatever the names.
        assert_eq!(list_projects(&root).unwrap(), [b.clone(), a.clone()]);

        // A case-only change isn't blocked by the folder itself.
        let mut p = Project::load(&a).unwrap();
        p.title = "DEMO".into();
        p.save(&a).unwrap();
        let renamed = rename_to_title(&a, &root).unwrap().unwrap();
        assert_eq!(renamed.file_name().unwrap(), "DEMO");

        // Outside the recordings folder: never moved.
        let elsewhere = recording(&root.join("nested"), "x", "Moved?", "2026-10-03T10:00:00Z");
        assert_eq!(rename_to_title(&elsewhere, &root).unwrap(), None);
        assert!(elsewhere.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    fn track(file: &str) -> Option<Track> {
        Some(Track {
            file: file.into(),
            width: None,
            height: None,
            fps: None,
            start_us: None,
        })
    }

    #[test]
    fn takes_continue_the_recording_with_their_own_files() {
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 25);
        p.tracks.screen = track(SCREEN_FILE);
        p.tracks.camera = track(CAMERA_FILE);
        p.takes.push(Take {
            start_us: 20,
            duration_us: 5,
            tracks: Tracks {
                screen: track("screen-2.mp4"),
                ..Tracks::default()
            },
            added: false,
            still: false,
        });
        let part = |start, end, file: Option<&str>| Part {
            start,
            end,
            file: file.map(String::from),
            offset: 0,
            speed: Speed::NORMAL,
        };
        assert_eq!(
            p.parts(TrackKind::Screen),
            [
                part(0, 20, Some(SCREEN_FILE)),
                part(20, 25, Some("screen-2.mp4"))
            ]
        );
        // No camera in the second take: nothing to show there.
        assert_eq!(
            p.parts(TrackKind::Camera),
            [part(0, 20, Some(CAMERA_FILE)), part(20, 25, None)]
        );
        assert!(p.has_track(TrackKind::Camera));
        assert!(!p.has_track(TrackKind::Mic));
        assert_eq!(take_file(MIC_FILE, 3), "mic-3.m4a");

        // A take being recorded has no length yet, and no part.
        p.takes.push(Take {
            start_us: 25,
            duration_us: 0,
            tracks: Tracks::default(),
            added: false,
            still: false,
        });
        assert_eq!(p.parts(TrackKind::Screen).len(), 2);

        let dir = std::env::temp_dir().join(format!("visor-takes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        p.sources = Some(crate::RecordingConfig::display(1));
        p.save(&dir).unwrap();
        assert_eq!(Project::load(&dir).unwrap(), p);

        // Takes come from project.json too: their files stay in the folder,
        // and they stay inside the recording.
        let mut bad = p.clone();
        bad.takes[0].tracks.mic = track("../mic.m4a");
        bad.save(&dir).unwrap();
        assert!(Project::load(&dir).is_err());
        let mut bad = p.clone();
        bad.takes[0].duration_us = 10;
        bad.save(&dir).unwrap();
        assert!(Project::load(&dir).is_err());

        // Projects from before takes load with none, and save as before.
        let old = Project::new("Old", "2026-10-19T18:42:00Z", 10);
        let json = serde_json::to_string(&old).unwrap();
        assert!(!json.contains("takes") && !json.contains("sources"));
        let loaded: Project = serde_json::from_str(&json).unwrap();
        assert!(loaded.takes.is_empty() && loaded.sources.is_none());
        assert_eq!(loaded.parts(TrackKind::Screen), [part(0, 10, None)]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_finished_take_plays_as_a_clip_at_the_end() {
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 20);
        p.edit.cut(5, 8);
        p.edit.split(12);
        p.edit.move_clip(2, 0);
        p.markers.push(Marker {
            at_us: 3,
            text: "Before".into(),
        });
        let blur = |start_us, end_us| Blur {
            start_us,
            end_us,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        p.blurs = vec![blur(0, 20), blur(2, 6)];
        let before = p.clone();

        // Being recorded: nothing changes but the pending take.
        let tracks = Tracks {
            screen: track("screen-2.mp4"),
            ..Tracks::default()
        };
        assert_eq!(p.begin_take(tracks.clone()), 2);
        assert_eq!(p.recording_take().map(|t| t.start_us), Some(20));
        assert_eq!((p.duration_us, &p.edit), (20, &before.edit));
        // Discarded: as it was.
        assert!(p.drop_take());
        assert_eq!(p, before);

        p.begin_take(tracks);
        let marker = Marker {
            at_us: 2,
            text: "In the take".into(),
        };
        p.finish_take(5, vec![marker]);
        assert_eq!(p.recording_take(), None);
        assert_eq!(p.duration_us, 25);
        assert_eq!(p.takes[0].duration_us, 5);
        assert_eq!(
            p.edit.ranges(),
            [Range(12, 20), Range(0, 5), Range(8, 12), Range(20, 25)]
        );
        assert_eq!(p.markers.last().map(|m| m.at_us), Some(22));
        // A blur lasting to the end goes on over the take; others don't.
        assert_eq!(
            p.blurs
                .iter()
                .map(|b| (b.start_us, b.end_us))
                .collect::<Vec<_>>(),
            [(0, 25), (2, 6)]
        );
        assert!(p.edit.is_valid(p.duration_us));

        // A take with nothing in it is dropped.
        let mut q = before.clone();
        q.begin_take(Tracks::default());
        q.finish_take(0, Vec::new());
        assert_eq!(q, before);
    }

    #[test]
    fn a_take_plays_where_it_was_asked_to() {
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 20);
        p.edit.cut(5, 8);
        p.markers.push(Marker {
            at_us: 15,
            text: "After".into(),
        });
        p.blurs.push(Blur {
            start_us: 0,
            end_us: 20,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        });
        let before = p.clone();
        p.begin_take(Tracks::default());
        p.take_place_us = Some(10);
        // Nothing is cut while it records, and the place is kept on disk
        // for a crash.
        assert_eq!(p.edit, before.edit);
        let json = serde_json::to_string(&p).unwrap();
        let mut p: Project = serde_json::from_str(&json).unwrap();
        // Discarded, or nothing recorded: as it was.
        let mut q = p.clone();
        assert!(q.drop_take());
        assert_eq!(q, before);
        let mut q = p.clone();
        q.finish_take(0, Vec::new());
        assert_eq!(q, before);

        p.finish_take(
            5,
            vec![Marker {
                at_us: 5,
                text: "Its end".into(),
            }],
        );
        assert_eq!(
            p.edit.ranges(),
            [Range(0, 5), Range(8, 10), Range(20, 25), Range(10, 20)]
        );
        assert_eq!(p.take_place_us, None);
        assert!(!serde_json::to_string(&p).unwrap().contains("take_place"));
        // The blur lasting to the end covers it too, as at the end.
        assert_eq!((p.blurs.len(), p.blurs[0].end_us), (1, 25));
        // What was marked after the place still is, after the take, and a
        // marker at the take's very end stays in it.
        assert_eq!(p.output_time(15), 7 + 5 + 5);
        assert_eq!(p.output_time(p.markers[1].at_us), 7 + 4);
    }

    #[test]
    fn a_marker_at_the_very_end_stays_there_when_a_take_goes_in_before_it() {
        let marker = |at_us, text: &str| Marker {
            at_us,
            text: text.into(),
        };
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 20);
        // Marked while paused, then stopped: right at the end.
        p.markers = vec![marker(20, "The end")];
        p.begin_take(Tracks::default());
        p.take_place_us = Some(10);
        // Marked as the take starts: the take's.
        p.markers.push(marker(20, "The take"));
        p.finish_take(5, Vec::new());
        assert_eq!(
            p.edit.ranges(),
            [Range(0, 10), Range(20, 25), Range(10, 20)]
        );
        let plays = |i: usize| p.output_time(p.markers[i].at_us);
        assert_eq!((plays(0), plays(1)), (24, 10));
    }

    #[test]
    fn additions_play_together_where_they_were_asked_to() {
        let video = |markers| Addition {
            duration_us: 5,
            pieces: Vec::new(),
            edit: EditList::full(5),
            markers,
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        };
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 20);
        p.edit.cut(5, 8);
        p.edit.cut(18, 20);
        p.voiceovers.push(Voiceover {
            pieces: vec![VoicePiece {
                start_us: 8,
                end_us: 18,
                file_us: 0,
                speed: Speed::NORMAL,
            }],
            voice: Some("voice-1.m4a".into()),
            camera: None,
            clip_sound: 0.25,
        });
        let end = Marker {
            at_us: 5,
            text: "Its end".into(),
        };
        let add = |place| {
            let mut p = p.clone();
            let starts = p.add_all(vec![video(vec![end.clone()]), video(Vec::new())], place);
            assert_eq!(starts, [20, 25]);
            assert!(p.validate().is_ok());
            p
        };
        let (one, two) = (Range(20, 25), Range(25, 30));
        let q = add(Some(10));
        assert_eq!(
            q.edit.ranges(),
            [Range(0, 5), Range(8, 10), one, two, Range(10, 18)]
        );
        // A marker at the first one's very end stays in it.
        assert_eq!(q.output_time(q.markers[0].at_us), 7 + 4);
        // The voiceover pauses for them, then goes on from where it was.
        let voice: Vec<_> = q
            .parts(TrackKind::Voice)
            .into_iter()
            .filter(|p| p.file.is_some())
            .map(|p| (p.start, p.end, p.offset))
            .collect();
        assert_eq!(voice, [(8, 18, 0)]);
        assert_eq!(q.clip_sound_gain(22), 1.0);

        // In a removed part, before what plays next; past what's kept,
        // last, still in their order.
        assert_eq!(
            add(Some(6)).edit.ranges(),
            [Range(0, 5), one, two, Range(8, 18)]
        );
        for place in [None, Some(19)] {
            assert_eq!(
                add(place).edit.ranges(),
                [Range(0, 5), Range(8, 18), one, two]
            );
        }
        // Taken out and put back there in one go: the same.
        let mut r = q.clone();
        let part = r.take_addition(20);
        r.edit = p.edit.clone();
        r.add_at(part, Some(10));
        assert_eq!(r, q);
    }

    #[test]
    fn an_added_recording_comes_with_its_edit_markers_and_blurs() {
        let size = |file: &str, w, h| {
            Some(Track {
                width: Some(w),
                height: Some(h),
                ..track(file).unwrap()
            })
        };
        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 20);
        p.tracks.screen = size(SCREEN_FILE, 1600, 900);
        p.markers.push(Marker {
            at_us: 3,
            text: "Here".into(),
        });
        let blur = |start_us, end_us, x, y, width, height| Blur {
            start_us,
            end_us,
            x,
            y,
            width,
            height,
        };
        p.blurs.push(blur(0, 20, 0.0, 0.0, 0.5, 0.5));
        let before = p.clone();

        // A square recording, 10 long, recorded more onto at 6, its first
        // 2 trimmed off; a marker and a blur in its own time.
        let mut edit = EditList::full(10);
        edit.cut(0, 2);
        let take = |start_us, duration_us, file: &str| Take {
            start_us,
            duration_us,
            tracks: Tracks {
                screen: size(file, 800, 800),
                ..Tracks::default()
            },
            added: false,
            still: false,
        };
        let added = Addition {
            duration_us: 10,
            pieces: vec![take(0, 6, "screen-2.mp4"), take(6, 4, "screen-3.mp4")],
            edit,
            markers: vec![Marker {
                at_us: 7,
                text: "There".into(),
            }],
            blurs: vec![blur(4, 9, 0.5, 0.0, 0.5, 1.0)],
            voiceovers: Vec::new(),
            size: Some((800, 800)),
        };
        assert_eq!(p.add(added), 20);
        assert_eq!(p.duration_us, 30);
        assert_eq!(p.edit.ranges(), [Range(0, 20), Range(22, 30)]);
        assert_eq!(
            p.takes
                .iter()
                .map(|t| (t.start_us, t.duration_us))
                .collect::<Vec<_>>(),
            [(20, 6), (26, 4)]
        );
        assert_eq!(
            p.parts(TrackKind::Screen)[1..]
                .iter()
                .map(|part| part.file.clone().unwrap())
                .collect::<Vec<_>>(),
            ["screen-2.mp4", "screen-3.mp4"]
        );
        assert_eq!(p.markers.last().map(|m| m.at_us), Some(27));
        // This one's blur stays on this one; the added one is on the right
        // half of the 900x900 square in the middle of the 1600x900 frame.
        assert_eq!(p.blurs[0], before.blurs[0]);
        let b = &p.blurs[1];
        assert_eq!((b.start_us, b.end_us), (24, 29));
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let (x, w) = ((350.0 + 450.0) / 1600.0, 450.0 / 1600.0);
        assert!(near(b.x, x) && near(b.y, 0.0) && near(b.width, w) && near(b.height, 1.0));
        assert!(p.validate().is_ok());

        // Taken out again (to undo it): as before; put back: as added.
        let mut q = p.clone();
        let part = q.take_addition(20);
        assert_eq!(q, before);
        assert_eq!(part.size, None);
        q.add(part);
        assert_eq!(q, p);

        // A marker of this recording right at its end stays with it.
        let mut m = before.clone();
        m.markers.push(Marker {
            at_us: 20,
            text: "End".into(),
        });
        m.add(Addition {
            duration_us: 5,
            pieces: Vec::new(),
            edit: EditList::full(5),
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        });
        m.take_addition(20);
        assert_eq!(
            m.markers
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            ["Here", "End"]
        );

        // Recording more after it: this recording's whole-video blur
        // covers the new take too, the added one's doesn't.
        assert!(p.takes.iter().all(|t| t.added));
        assert_eq!(p.recorded_end(), 20);
        let mut r = p.clone();
        r.begin_take(Tracks::default());
        r.finish_take(5, Vec::new());
        assert!(!r.takes.last().unwrap().added);
        let spans: Vec<_> = r
            .blurs
            .iter()
            .map(|b| (b.start_us, b.end_us, b.x))
            .collect();
        assert_eq!(spans, [(0, 20, 0.0), (24, 29, b.x), (30, 35, 0.0)]);
        assert_eq!(r.recorded_end(), 35);

        // Its files' numbers aren't taken again by a take recorded later.
        let dir = std::env::temp_dir().join(format!("visor-added-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(before.free_take_number(&dir), 2);
        assert_eq!(p.free_take_number(&dir), 4);
        // Nor those of files left in the folder (an addition undone).
        fs::write(dir.join("screen-2.mov"), b"").unwrap();
        assert_eq!(before.free_take_number(&dir), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_added_recordings_voiceovers_come_after_this_ones_and_go_with_it() {
        let vo = |n: usize, clip_sound, pieces: &[(Micros, Micros, Micros)]| Voiceover {
            pieces: pieces
                .iter()
                .map(|&(start_us, end_us, file_us)| VoicePiece {
                    start_us,
                    end_us,
                    file_us,
                    speed: Speed::NORMAL,
                })
                .collect(),
            voice: Some(format!("voice-{n}.m4a")),
            camera: track(&format!("vcam-{n}.mp4")),
            clip_sound,
        };
        let mut p = Project::new("Demo", "2026-12-28T10:00:00Z", 20);
        // Up to this recording's very end.
        p.voiceovers = vec![vo(1, 0.25, &[(15, 20, 0)])];
        let before = p.clone();
        let added = Addition {
            duration_us: 10,
            pieces: Vec::new(),
            edit: EditList::full(10),
            markers: Vec::new(),
            blurs: Vec::new(),
            // From its very start, over two clips it played the other way
            // round; and another over the first.
            voiceovers: vec![
                vo(2, 0.0, &[(6, 9, 0), (0, 4, 3)]),
                vo(3, 0.5, &[(7, 8, 1)]),
            ],
            size: None,
        };
        assert_eq!(p.add(added.clone()), 20);
        assert_eq!(
            p.voiceovers,
            [
                vo(1, 0.25, &[(15, 20, 0)]),
                vo(2, 0.0, &[(26, 29, 0), (20, 24, 3)]),
                vo(3, 0.5, &[(27, 28, 1)]),
            ]
        );

        // Taken out again (to undo it) and put back.
        let mut q = p.clone();
        let part = q.take_addition(20);
        assert_eq!(q, before);
        assert_eq!(part.voiceovers, added.voiceovers);
        q.add(part);
        assert_eq!(q, p);

        // Recording more after it leaves them where they are.
        p.begin_take(Tracks::default());
        let voiceovers = p.voiceovers.clone();
        p.finish_take(5, Vec::new());
        assert_eq!(p.voiceovers, voiceovers);
    }

    #[test]
    fn voiceover_numbers_are_kept_without_touching_whats_there() {
        let dir = std::env::temp_dir().join(format!("visor-vo-n-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("voice-1.m4a"), b"voice").unwrap();
        fs::write(dir.join("vcam-2.partial"), b"camera").unwrap();
        let mut p = Project::new("Demo", "2026-12-28T10:00:00Z", 20);
        // Its file is gone, but another in its place would play for it.
        p.voiceovers.push(Voiceover {
            pieces: Vec::new(),
            voice: Some("voice-3.m4a".into()),
            camera: None,
            clip_sound: 0.25,
        });
        assert_eq!(p.reserve_voiceover(&dir, true, true).unwrap(), 4);
        assert_eq!(p.reserve_voiceover(&dir, true, false).unwrap(), 5);
        assert_eq!(p.reserve_voiceover(&dir, false, true).unwrap(), 6);
        let len = |name: &str| fs::metadata(dir.join(name)).ok().map(|m| m.len());
        assert_eq!(len("voice-4.m4a"), Some(0));
        assert_eq!(len("vcam-4.mp4"), Some(0));
        assert_eq!((len("voice-5.m4a"), len("vcam-5.mp4")), (Some(0), None));
        assert_eq!((len("voice-6.m4a"), len("vcam-6.mp4")), (None, Some(0)));
        assert_eq!(len("voice-1.m4a"), Some(5));
        assert_eq!(len("vcam-2.partial"), Some(6));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_voiceover_file_outside_the_folder_is_refused() {
        let mut p = Project::new("Demo", "2026-12-28T10:00:00Z", 20);
        p.voiceovers.push(Voiceover {
            pieces: Vec::new(),
            voice: Some("voice-1.m4a".into()),
            camera: track("vcam-1.mp4"),
            clip_sound: 0.25,
        });
        assert!(p.validate().is_ok());
        p.voiceovers[0].voice = Some("../secret.m4a".into());
        assert!(p.validate().is_err());
        p.voiceovers[0].voice = None;
        p.voiceovers[0].camera = track("/etc/passwd");
        assert!(p.validate().is_err());
    }

    #[test]
    fn a_file_starting_late_says_where_it_starts() {
        let mut t = track("screen-2.mp4").unwrap();
        assert!(!serde_json::to_string(&t).unwrap().contains("start_us"));
        t.start_us = Some(1_400_000);
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(serde_json::from_str::<Track>(&json).unwrap(), t);
    }

    #[test]
    fn a_clips_speed_multiplies_with_the_whole_videos() {
        const S: Micros = 1_000_000;
        let mut p = Project::new("Demo", "", 60 * S);
        p.edit.split(30 * S);
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        p.speed = 1.5;
        assert_eq!(p.output_duration(), 30 * S);
        assert_eq!(p.output_time(45 * S), 25 * S);
        for (at_us, text) in [(15 * S, "One"), (45 * S, "Two")] {
            let text = text.into();
            p.markers.push(Marker { at_us, text });
        }
        let starts: Vec<_> = p.chapters().iter().map(|c| c.start_us).collect();
        assert_eq!(starts, [0, 10 * S, 25 * S]);
        // Saved with it; one without writes none.
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains(r#""speeds":{"30000000":2.0}"#), "{json}");
        assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
        p.edit = EditList::full(60 * S);
        assert!(!serde_json::to_string(&p).unwrap().contains("speeds"));
    }

    #[test]
    fn a_voiceover_recorded_over_a_sped_up_clip_plays_slower_in_source_time() {
        let mut p = Project::new("Demo", "", 100);
        let piece = |start_us, end_us, file_us, speed| VoicePiece {
            start_us,
            end_us,
            file_us,
            speed: Speed::nearest(speed),
        };
        let vo = |pieces, n| Voiceover {
            pieces,
            voice: Some(voice_file(n)),
            camera: track("vcam.mp4"),
            clip_sound: 0.25,
        };
        // Over 20–80, played at 2× while it recorded; a later one over a
        // part of it.
        p.voiceovers = vec![
            vo(vec![piece(20, 80, 5, 2.0)], 1),
            vo(vec![piece(40, 60, 0, 1.0)], 2),
        ];
        let parts: Vec<_> = p
            .parts(TrackKind::Voice)
            .into_iter()
            .filter(|p| p.file.is_some())
            .map(|p| (p.start, p.end, p.offset, p.speed.value()))
            .collect();
        assert_eq!(
            parts,
            [(20, 40, 5, 2.0), (40, 60, 0, 1.0), (60, 80, 25, 2.0)]
        );
        assert_eq!(p.parts(TrackKind::Camera)[1].offset, 5);
        assert_eq!(p.parts(TrackKind::Camera)[1].speed.value(), 2.0);
        let json = serde_json::to_string(&p.voiceovers).unwrap();
        assert_eq!(json.matches("speed").count(), 1, "{json}");
        assert_eq!(
            serde_json::from_str::<Vec<Voiceover>>(&json).unwrap(),
            p.voiceovers
        );
    }

    #[test]
    fn frames_of_another_shape_fit_in_the_middle() {
        assert_eq!(fit_rect((800, 800), (1600, 900)), (350, 0, 900, 900));
        assert_eq!(fit_rect((1600, 900), (800, 800)), (0, 174, 800, 450));
        assert_eq!(fit_rect((1280, 720), (1920, 1080)), (0, 0, 1920, 1080));
    }

    #[test]
    fn voiceovers_lay_voice_and_camera_over_what_they_cover() {
        let mut p = Project::new("Demo", "2026-11-28T10:00:00Z", 20);
        p.tracks.screen = track(SCREEN_FILE);
        p.tracks.mic = track(MIC_FILE);
        p.tracks.camera = track(CAMERA_FILE);
        assert!(!p.has_track(TrackKind::Voice));
        assert_eq!(p.clip_sound_gain(5), 1.0);
        // Over 4–8 and then 12–14 (clips played in that order), from the
        // files' start.
        p.voiceovers.push(Voiceover {
            pieces: vec![
                VoicePiece {
                    start_us: 4,
                    end_us: 8,
                    file_us: 0,
                    speed: Speed::NORMAL,
                },
                VoicePiece {
                    start_us: 12,
                    end_us: 14,
                    file_us: 4,
                    speed: Speed::NORMAL,
                },
            ],
            voice: Some("voice-1.m4a".into()),
            camera: track("vcam-1.mp4"),
            clip_sound: 0.25,
        });
        let part = |start, end, file: Option<&str>, offset| Part {
            start,
            end,
            file: file.map(String::from),
            offset,
            speed: Speed::NORMAL,
        };
        assert_eq!(
            p.parts(TrackKind::Voice),
            [
                part(0, 4, None, 0),
                part(4, 8, Some("voice-1.m4a"), 0),
                part(8, 12, None, 8),
                part(12, 14, Some("voice-1.m4a"), 4),
                part(14, 20, None, 14),
            ]
        );
        assert_eq!(
            p.parts(TrackKind::Camera),
            [
                part(0, 4, Some(CAMERA_FILE), 0),
                part(4, 8, Some("vcam-1.mp4"), 0),
                part(8, 12, Some(CAMERA_FILE), 8),
                part(12, 14, Some("vcam-1.mp4"), 4),
                part(14, 20, Some(CAMERA_FILE), 14),
            ]
        );
        assert!(p.has_track(TrackKind::Voice));
        // Files of deleted voiceovers: only those.
        assert_eq!(
            p.unused_voiceover_files([
                "voice-1.m4a",
                "vcam-1.mp4",
                "voice-2.m4a",
                "vcam-7.mp4",
                "voice-x.m4a",
                "screen.mp4",
                "voice-3.mp4",
            ]),
            ["voice-2.m4a", "vcam-7.mp4"]
        );
        let mut silent = Project::new("Silent", "", 10);
        assert!(!silent.has_sound());
        silent.voiceovers = p.voiceovers.clone();
        assert!(silent.has_sound());
        // The screen and mic are as recorded.
        assert_eq!(p.parts(TrackKind::Mic), [part(0, 20, Some(MIC_FILE), 0)]);
        // The clip's sound: lowered under the voice, fading.
        let mut q = p.clone();
        q.duration_us = 2_000_000;
        q.voiceovers[0].pieces = vec![VoicePiece {
            start_us: 1_000_000,
            end_us: 1_500_000,
            file_us: 0,
            speed: Speed::NORMAL,
        }];
        assert!((q.clip_sound_gain(1_250_000) - 0.25).abs() < 1e-9);
        assert_eq!(q.clip_sound_gain(500_000), 1.0);
        // The fades are inside the piece: what plays next to it (another
        // clip, maybe) isn't lowered.
        let mid_fade = q.clip_sound_gain(1_000_000 + DUCK_FADE / 2);
        assert!(mid_fade > 0.25 && mid_fade < 1.0, "{mid_fade}");
        assert_eq!(q.clip_sound_gain(1_000_000 - 1), 1.0);
        assert_eq!(q.clip_sound_gain(1_500_000), 1.0);
        // Across a join between its pieces (a clip boundary), no swell.
        q.voiceovers[0].pieces = vec![
            VoicePiece {
                start_us: 1_000_000,
                end_us: 1_500_000,
                file_us: 0,
                speed: Speed::NORMAL,
            },
            VoicePiece {
                start_us: 1_500_000,
                end_us: 1_900_000,
                file_us: 500_000,
                speed: Speed::NORMAL,
            },
        ];
        for t in [1_450_000, 1_499_999, 1_500_000, 1_550_000] {
            assert!((q.clip_sound_gain(t) - 0.25).abs() < 1e-9, "{t}");
        }
        q.voiceovers[0].pieces.truncate(1);
        // Overlapping: the later voiceover's level, as its voice is heard.
        let mut both = q.clone();
        both.voiceovers[0].pieces = vec![VoicePiece {
            start_us: 0,
            end_us: 2_000_000,
            file_us: 0,
            speed: Speed::NORMAL,
        }];
        both.voiceovers[0].clip_sound = 0.0;
        let mut later = both.voiceovers[0].clone();
        later.pieces = vec![VoicePiece {
            start_us: 500_000,
            end_us: 1_500_000,
            file_us: 0,
            speed: Speed::NORMAL,
        }];
        later.clip_sound = 1.0;
        both.voiceovers.push(later);
        assert_eq!(both.clip_sound_gain(1_000_000), 1.0);
        assert_eq!(both.clip_sound_gain(1_800_000), 0.0);
        // From the very start too.
        q.voiceovers[0].pieces[0].start_us = 0;
        assert!(q.clip_sound_gain(10_000) < 1.0);

        // Saved and loaded; old projects have none and don't write any.
        let dir = std::env::temp_dir().join(format!("visor-vo-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        p.save(&dir).unwrap();
        assert_eq!(Project::load(&dir).unwrap(), p);
        fs::remove_dir_all(&dir).unwrap();
        let old = serde_json::to_string(&Project::new("Old", "", 10)).unwrap();
        assert!(!old.contains("voiceovers"));
        let loaded: Project = serde_json::from_str(&old).unwrap();
        assert!(loaded.voiceovers.is_empty());
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("visor-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 10_000_000);
        p.tracks.screen = Some(Track {
            file: "screen.mp4".into(),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60),
            start_us: None,
        });
        p.edit.cut(2_000_000, 3_000_000);
        p.markers.push(Marker {
            at_us: 4_000_000,
            text: "Step 2: open settings".into(),
        });
        p.save(&dir).unwrap();

        assert_eq!(Project::load(&dir).unwrap(), p);
        assert_eq!(
            list_projects(dir.parent().unwrap())
                .unwrap()
                .iter()
                .filter(|d| **d == dir)
                .count(),
            1
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_untrusted_paths_and_ranges() {
        assert!(is_plain_file_name("screen.mp4"));
        for bad in ["", "..", "../x.mp4", "/etc/passwd", "a/b.mp4", "."] {
            assert!(!is_plain_file_name(bad), "{bad:?}");
        }

        let mut p = Project::new("Demo", "2026-10-19T18:42:00Z", 100);
        p.tracks.screen = Some(Track {
            file: "../other/screen.mp4".into(),
            width: None,
            height: None,
            fps: None,
            start_us: None,
        });
        assert!(p.validate().is_err());
        p.tracks.screen = None;
        assert!(p.validate().is_ok());
        p.duration_us = 50;
        assert!(p.validate().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn save_does_not_follow_a_symlinked_temp_file() {
        let dir = std::env::temp_dir().join(format!("visor-link-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("project.json.tmp")).unwrap();

        Project::new("Demo", "2026-10-19T18:42:00Z", 10)
            .save(&dir)
            .unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(
            !fs::symlink_metadata(dir.join(PROJECT_FILE))
                .unwrap()
                .is_symlink()
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
