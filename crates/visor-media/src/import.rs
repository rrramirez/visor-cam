//! Videos and images added to a recording from elsewhere: another app's, a
//! phone's.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, anyhow};
use ffmpeg_next::{self as ffmpeg, Packet, Rational, media};
use visor_core::project::{
    CAMERA_FILE, MIC_FILE, PROJECT_FILE, SCREEN_FILE, SYSTEM_FILE, voice_camera_file, voice_file,
};
use visor_core::still::{STILL_LEN, still_edit};
use visor_core::{Addition, EditList, Micros, Project, Take, Track, Tracks, VoicePiece, Voiceover};

use crate::decode::{VideoReader, open_input, rotation};
use crate::still::{self, IMAGE_EXTENSIONS, is_image_file};

/// The kinds of file a video can be added from.
pub const VIDEO_EXTENSIONS: [&str; 5] = ["mp4", "mov", "m4v", "mkv", "webm"];

/// What a video file holds, in its own time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoInfo {
    /// From `start` to the end of its last frame or sound.
    pub duration: Micros,
    /// As shown: turned upright if it says to be (a phone's).
    pub size: (u32, u32),
    /// The file's time it starts at.
    pub start: Micros,
    /// Whether it has sound Visor can play.
    pub has_audio: bool,
}

/// The extensions a file picker offers, in lower and upper case: some
/// (Linux's) match them case by case, and phones name files `IMG_0001.MOV`.
pub fn picker_extensions() -> Vec<String> {
    in_both_cases(&VIDEO_EXTENSIONS)
}

/// [`picker_extensions`] for adding to a recording: images too.
pub fn addable_extensions() -> Vec<String> {
    [
        in_both_cases(&VIDEO_EXTENSIONS),
        in_both_cases(&IMAGE_EXTENSIONS),
    ]
    .concat()
}

fn in_both_cases(extensions: &[&str]) -> Vec<String> {
    extensions
        .iter()
        .flat_map(|e| [e.to_string(), e.to_ascii_uppercase()])
        .collect()
}

pub(crate) fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.contains(&e.to_ascii_lowercase().as_str()))
}

/// Whether `path` is named like a video that can be added.
pub fn is_video_file(path: &Path) -> bool {
    has_extension(path, &VIDEO_EXTENSIONS)
}

/// Reads what's in a video to add, refusing what Visor can't play: other
/// kinds of file, no video, or video or sound it has no decoder for.
pub fn probe_video(path: &Path) -> anyhow::Result<VideoInfo> {
    ffmpeg::init()?;
    if !is_video_file(path) {
        return Err(anyhow!("Visor can add MP4, MOV, M4V, MKV and WebM videos"));
    }
    let mut input = open_input(path).map_err(|_| anyhow!("can't read this video"))?;
    let video = input
        .streams()
        .best(media::Type::Video)
        .context("no video in this file")?;
    let decoder = |s: &ffmpeg::Stream| {
        ffmpeg::codec::context::Context::from_parameters(s.parameters())
            .ok()
            .filter(|_| ffmpeg::decoder::find(s.parameters().id()).is_some())
    };
    let ctx = decoder(&video).with_context(|| {
        format!(
            "Visor can't play this video's format ({:?})",
            video.parameters().id()
        )
    })?;
    let v = ctx.decoder().video().context("can't read this video")?;
    let (w, h) = (v.width(), v.height());
    if w == 0 || h == 0 {
        return Err(anyhow!("can't read this video's frame size"));
    }
    let size = match rotation(&video.parameters()) {
        90 | 270 => (h, w),
        _ => (w, h),
    };
    let audio = input
        .streams()
        .best(media::Type::Audio)
        .filter(|a| decoder(a).is_some())
        .map(|a| a.index());
    let streams: Vec<(usize, Rational)> = std::iter::once(video.index())
        .chain(audio)
        .map(|i| (i, input.stream(i).unwrap().time_base()))
        .collect();

    // From the packets: containers' own durations and start times aren't
    // always there, nor right.
    let (mut start, mut end) = (Micros::MAX, 0);
    loop {
        let mut packet = Packet::empty();
        if packet.read(&mut input).is_err() {
            break;
        }
        let Some(&(_, tb)) = streams.iter().find(|(i, _)| *i == packet.stream()) else {
            continue;
        };
        if let Some(pts) = packet.pts().or(packet.dts()) {
            let to = |ts: i64| {
                (i128::from(ts.max(0)) * i128::from(tb.0) * 1_000_000 / i128::from(tb.1.max(1)))
                    as Micros
            };
            start = start.min(to(pts));
            end = end.max(to(pts.saturating_add(packet.duration().max(0))));
        }
    }
    if end <= start {
        return Err(anyhow!("nothing to play in this video"));
    }
    Ok(VideoInfo {
        duration: end - start,
        size,
        start,
        has_audio: audio.is_some(),
    })
}

/// Copies `src` to `dst`, telling `progress` how far it is (0.0–1.0), and
/// stopping with an error, leaving nothing at `dst`, once `cancel` is set.
/// It's written beside `dst` and renamed, so `dst` is never half a file.
pub fn copy_in(
    src: &Path,
    dst: &Path,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let partial = dst.with_extension("partial");
    let result = copy_to(src, &partial, progress, cancel).and_then(|()| place(&partial, dst));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.with_context(|| format!("copying {}", src.display()))
}

/// Gives a finished copy its name: only onto nothing, or the empty file
/// `prepare` kept the name with.
fn place(partial: &Path, dst: &Path) -> anyhow::Result<()> {
    if fs::metadata(dst).is_ok_and(|m| m.len() > 0) {
        return Err(anyhow!("{} is already there", dst.display()));
    }
    fs::rename(partial, dst).map_err(Into::into)
}

fn copy_to(
    src: &Path,
    dst: &Path,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let mut from = fs::File::open(src)?;
    let total = from.metadata()?.len().max(1);
    let mut to = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    progress(0.0);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled").into());
        }
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n])?;
        done += n as u64;
        progress((done as f64 / total as f64).min(1.0));
    }
    to.sync_all()?;
    progress(1.0);
    Ok(())
}

/// What adding some recordings, videos and images to a recording takes: what each
/// adds ([`Project::add`], in order) and the files to copy in first.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub additions: Vec<Addition>,
    /// Each file to copy, and its name in the recording's folder.
    pub copies: Vec<(PathBuf, String)>,
    /// Those of them that are images, by name: drawn into a video of this
    /// size instead of copied.
    pub images: HashMap<String, (u32, u32)>,
}

/// Whether `path` is a Visor recording's folder.
pub fn is_recording(path: &Path) -> bool {
    path.join(PROJECT_FILE).is_file()
}

/// Reads `paths` (Visor recording folders, video files and images), to add to the
/// recording `project` in `dir`, refusing any it can't: this recording
/// itself, one being recorded or with a file missing, a video it can't play, an
/// image it can't read.
/// Their files get the next free take numbers
/// ([`Project::free_take_number`]), and voiceovers' the next free ones of
/// theirs ([`Project::reserve_voiceover`]), kept as empty files in `dir` until [`Prepared::copy`] fills them in, so nothing else
/// takes them meanwhile; if it fails, they're removed.
pub fn prepare(dir: &Path, project: &Project, paths: &[PathBuf]) -> anyhow::Result<Prepared> {
    let mut prepared = Prepared {
        additions: Vec::new(),
        copies: Vec::new(),
        images: HashMap::new(),
    };
    let result = prepare_into(dir, project, paths, &mut prepared);
    if result.is_err() {
        for name in prepared.files() {
            let _ = fs::remove_file(dir.join(name));
        }
    }
    result.map(|()| prepared)
}

/// Keeps `name` in `dir` for a copy of `src`: an empty file, made only if
/// nothing has the name.
fn reserve(
    dir: &Path,
    copies: &mut Vec<(PathBuf, String)>,
    src: PathBuf,
    name: String,
) -> anyhow::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(&name))
        .with_context(|| format!("can't make {name} in the recording"))?;
    copies.push((src, name));
    Ok(())
}

fn prepare_into(
    dir: &Path,
    project: &Project,
    paths: &[PathBuf],
    prepared: &mut Prepared,
) -> anyhow::Result<()> {
    let mut next = project.free_take_number(dir);
    let here = fs::canonicalize(dir).ok();
    for path in paths {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let addition = if is_recording(path) {
            if fs::canonicalize(path).ok() == here {
                return Err(anyhow!("can't add a recording to itself"));
            }
            recording(dir, project, path, &mut next, &mut prepared.copies)
        } else if is_image_file(path) {
            image(dir, project, path, &mut next, prepared)
        } else {
            video(dir, project, path, &mut next, &mut prepared.copies)
        }
        .with_context(|| format!("adding {name}"))?;
        prepared.additions.push(addition);
    }
    Ok(())
}

impl Prepared {
    /// Copies the files into `dir`, telling `progress` how far it is over
    /// all of them. On failure or `cancel`, all of its files are removed.
    /// They get their names once all are copied, so if Visor quits before
    /// then, only `.partial` and empty files are left ([`leftovers`]).
    pub fn copy(
        &self,
        dir: &Path,
        progress: &mut dyn FnMut(f64),
        cancel: &AtomicBool,
    ) -> anyhow::Result<()> {
        let partial = |name: &str| dir.join(name).with_extension("partial");
        let (mut started, mut placed) = (0, 0);
        let result = self.copy_files(dir, &partial, progress, cancel, &mut started, &mut placed);
        if result.is_err() {
            for name in self.files().take(started) {
                let _ = fs::remove_file(partial(name));
            }
            for (i, name) in self.files().enumerate() {
                let path = dir.join(name);
                // Its own copies, and the names it kept for the rest: a file
                // with something in it that it didn't put there isn't its.
                if i < placed || fs::metadata(&path).is_ok_and(|m| m.len() == 0) {
                    let _ = fs::remove_file(path);
                }
            }
        }
        result
    }

    /// Does [`copy`](Self::copy)'s copying, counting the files it `started`
    /// to copy and those it `placed` under their names.
    fn copy_files(
        &self,
        dir: &Path,
        partial: &dyn Fn(&str) -> PathBuf,
        progress: &mut dyn FnMut(f64),
        cancel: &AtomicBool,
        started: &mut usize,
        placed: &mut usize,
    ) -> anyhow::Result<()> {
        let sizes: Vec<u64> = self
            .copies
            .iter()
            .map(|(src, _)| fs::metadata(src).map_or(0, |m| m.len()))
            .collect();
        let total = sizes.iter().sum::<u64>().max(1) as f64;
        let mut done = 0u64;
        for ((src, name), &size) in self.copies.iter().zip(&sizes) {
            *started += 1;
            let mut progress = |p| progress((done as f64 + p * size as f64) / total);
            match self.images.get(name) {
                Some(&frame) => still::render(src, &partial(name), frame, &mut progress, cancel),
                None => copy_to(src, &partial(name), &mut progress, cancel),
            }
            .with_context(|| format!("copying {}", src.display()))?;
            done += size;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("cancelled"));
        }
        for name in self.files() {
            place(&partial(name), &dir.join(name))?;
            *placed += 1;
        }
        progress(1.0);
        Ok(())
    }

    /// The names of the files it copies in.
    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.copies.iter().map(|(_, n)| n.as_str())
    }
}

/// The next take's number: free in the folder (where those kept so far
/// are, as empty files) and in the project, and after the last one taken.
fn take_number(dir: &Path, project: &Project, next: &mut usize) -> usize {
    let n = project.free_take_number(dir).max(*next);
    *next = n + 1;
    n
}

/// A file's name for track `base` (`screen.mp4`) in take `n`, keeping the
/// file's own extension: `screen-3.mov`.
fn numbered(base: &str, n: usize, file: &str) -> String {
    let stem = base.split_once('.').map_or(base, |(s, _)| s);
    match file.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() => format!("{stem}-{n}.{ext}"),
        _ => format!("{stem}-{n}"),
    }
}

/// Another Visor recording, as it's edited: each of its pieces a take, and
/// its voiceovers.
fn recording(
    dir: &Path,
    project: &Project,
    src: &Path,
    next: &mut usize,
    copies: &mut Vec<(PathBuf, String)>,
) -> anyhow::Result<Addition> {
    if crate::recover::is_interrupted(src) {
        return Err(anyhow!(
            "it's being recorded, or wasn't saved properly (open it in Visor first)"
        ));
    }
    let theirs = Project::load(src).context("can't read the recording")?;
    if theirs.duration_us == 0 {
        return Err(anyhow!("nothing is recorded in it"));
    }
    let first_end = theirs
        .takes
        .first()
        .map_or(theirs.duration_us, |t| t.start_us);
    let pieces = std::iter::once((0, first_end, &theirs.tracks, false))
        .chain(
            theirs
                .takes
                .iter()
                .map(|t| (t.start_us, t.duration_us, &t.tracks, t.still)),
        )
        .filter(|&(_, len, _, _)| len > 0);
    let pieces = pieces
        .map(|(start_us, duration_us, tracks, still)| {
            let n = take_number(dir, project, next);
            // A file two tracks share (a video's picture and sound) is
            // copied once.
            let mut names: HashMap<String, String> = HashMap::new();
            let mut rename = |track: &Option<Track>, base: &str| -> anyhow::Result<Option<Track>> {
                let Some(t) = track else { return Ok(None) };
                let file = src.join(&t.file);
                if !file.is_file() {
                    return Err(anyhow!("its file {} is missing", t.file));
                }
                let name = match names.get(&t.file) {
                    Some(name) => name.clone(),
                    None => {
                        let name = numbered(base, n, &t.file);
                        reserve(dir, copies, file, name.clone())?;
                        names.insert(t.file.clone(), name.clone());
                        name
                    }
                };
                Ok(Some(Track {
                    file: name,
                    ..t.clone()
                }))
            };
            let tracks = Tracks {
                screen: rename(&tracks.screen, SCREEN_FILE)?,
                camera: rename(&tracks.camera, CAMERA_FILE)?,
                mic: rename(&tracks.mic, MIC_FILE)?,
                system: rename(&tracks.system, SYSTEM_FILE)?,
            };
            Ok(Take {
                start_us,
                duration_us,
                tracks,
                added: true,
                still,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let voiceovers = theirs
        .voiceovers
        .iter()
        .filter_map(|v| voiceover(dir, project, src, theirs.duration_us, v, copies).transpose())
        .collect::<anyhow::Result<Vec<_>>>()?;
    let size = theirs
        .tracks
        .screen
        .as_ref()
        .and_then(|t| Some((t.width?, t.height?)));
    Ok(Addition {
        duration_us: theirs.duration_us,
        pieces,
        edit: theirs.edit,
        markers: theirs.markers,
        blurs: theirs.blurs,
        voiceovers,
        size,
    })
}

/// A voiceover `v` of the recording in `src`, `duration` long, its files
/// under a free number. `None` if it's over nothing of the recording: it
/// could never play.
fn voiceover(
    dir: &Path,
    project: &Project,
    src: &Path,
    duration: Micros,
    v: &Voiceover,
    copies: &mut Vec<(PathBuf, String)>,
) -> anyhow::Result<Option<Voiceover>> {
    // Inside the recording, or it'd be heard over what comes after it.
    let pieces: Vec<VoicePiece> = v
        .pieces
        .iter()
        .map(|p| VoicePiece {
            end_us: p.end_us.min(duration),
            ..*p
        })
        .filter(|p| p.end_us > p.start_us)
        .collect();
    if pieces.is_empty() {
        return Ok(None);
    }
    if let Some(gone) = v.files().find(|f| !src.join(f).is_file()) {
        return Err(anyhow!("its voiceover file {gone} is missing"));
    }
    let n = project
        .reserve_voiceover(dir, v.voice.is_some(), v.camera.is_some())
        .context("can't make a voiceover's file in the recording")?;
    let voice = v.voice.as_ref().map(|file| {
        let name = voice_file(n);
        copies.push((src.join(file), name.clone()));
        name
    });
    let camera = v.camera.as_ref().map(|track| {
        let name = voice_camera_file(n);
        copies.push((src.join(&track.file), name.clone()));
        Track {
            file: name,
            ..track.clone()
        }
    });
    Ok(Some(Voiceover {
        pieces,
        voice,
        camera,
        clip_sound: v.clip_sound,
    }))
}

/// A video file: one take, its picture and sound from the same file.
fn video(
    dir: &Path,
    project: &Project,
    src: &Path,
    next: &mut usize,
    copies: &mut Vec<(PathBuf, String)>,
) -> anyhow::Result<Addition> {
    if !is_video_file(src) {
        return Err(anyhow!(
            "Visor can add MP4, MOV, M4V, MKV and WebM videos, and PNG, JPEG and WebP images"
        ));
    }
    let n = take_number(dir, project, next);
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("video.mp4");
    let name = numbered(SCREEN_FILE, n, file_name);
    // Its number is kept before reading it, which can take a while.
    reserve(dir, copies, src.to_path_buf(), name.clone())?;
    let info = probe_video(src)?;
    let start_us = (info.start > 0).then_some(info.start);
    let tracks = Tracks {
        screen: Some(Track {
            file: name.clone(),
            width: Some(info.size.0),
            height: Some(info.size.1),
            fps: None,
            start_us,
        }),
        mic: info.has_audio.then(|| Track {
            file: name,
            start_us,
            ..Track::default()
        }),
        ..Tracks::default()
    };
    Ok(Addition {
        duration_us: info.duration,
        pieces: vec![Take {
            start_us: 0,
            duration_us: info.duration,
            tracks,
            added: true,
            still: false,
        }],
        edit: EditList::full(info.duration),
        markers: Vec::new(),
        blurs: Vec::new(),
        voiceovers: Vec::new(),
        size: Some(info.size),
    })
}

/// The size of the recording `project`'s frames.
fn frame_size(dir: &Path, project: &Project) -> anyhow::Result<(u32, u32)> {
    let screen = project.tracks.screen.as_ref();
    if let Some(size) = screen
        .and_then(|t| t.width.zip(t.height))
        .filter(|s| s.0 > 0 && s.1 > 0)
    {
        return Ok(size);
    }
    let parts = project.parts(visor_core::TrackKind::Screen);
    let reader = VideoReader::open_parts(dir, &parts, None);
    Ok(reader.context("can't read the recording's size")?.size())
}

/// An image: one take, a video of it drawn at the recording's size, whose
/// clip shows a part of it (see [`visor_core::still`]).
fn image(
    dir: &Path,
    project: &Project,
    src: &Path,
    next: &mut usize,
    prepared: &mut Prepared,
) -> anyhow::Result<Addition> {
    let n = take_number(dir, project, next);
    let name = numbered(SCREEN_FILE, n, SCREEN_FILE);
    reserve(dir, &mut prepared.copies, src.to_path_buf(), name.clone())?;
    // All of it, so one that's damaged is refused before anything is added.
    still::read(src)?;
    let size = still::drawn_size(frame_size(dir, project)?);
    prepared.images.insert(name.clone(), size);
    Ok(Addition {
        duration_us: STILL_LEN,
        pieces: vec![Take {
            start_us: 0,
            duration_us: STILL_LEN,
            tracks: Tracks {
                screen: Some(Track {
                    file: name,
                    width: Some(size.0),
                    height: Some(size.1),
                    ..Track::default()
                }),
                ..Tracks::default()
            },
            added: true,
            still: true,
        }],
        edit: still_edit(),
        markers: Vec::new(),
        blurs: Vec::new(),
        voiceovers: Vec::new(),
        size: Some(size),
    })
}

/// Files an addition that never finished left in the recording `dir` (Visor
/// quit while copying): half-copied `.partial` files, and the empty files
/// that kept take and voiceover numbers for it, which the project doesn't
/// name.
pub fn leftovers(dir: &Path, project: &Project) -> Vec<String> {
    let used: Vec<&str> = std::iter::once(&project.tracks)
        .chain(project.takes.iter().map(|t| &t.tracks))
        .flat_map(|t| [&t.screen, &t.camera, &t.mic, &t.system])
        .flatten()
        .map(|t| t.file.as_str())
        .chain(project.voiceovers.iter().flat_map(Voiceover::files))
        .collect();
    let numbered_stem = |name: &str| {
        let stem = name.split_once('.').map_or(name, |(s, _)| s);
        stem.rsplit_once('-').is_some_and(|(base, n)| {
            ["screen", "camera", "mic", "system", "voice", "vcam"].contains(&base)
                && !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
        })
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let empty = e.metadata().is_ok_and(|m| m.len() == 0);
            let left = (name.ends_with(".partial") && numbered_stem(&name))
                || (empty && numbered_stem(&name) && !used.contains(&name.as_str()));
            left.then_some(name)
        })
        .collect()
}

/// Starts a new recording under `root` from video files (not Visor
/// recordings): they're copied in as its clips, in the order given. Named
/// `name`, else after the first file. Returns its folder; on failure or
/// `cancel`, nothing is left.
pub fn new_recording(
    root: &Path,
    paths: &[PathBuf],
    name: Option<&str>,
    progress: &mut dyn FnMut(f64),
    cancel: &AtomicBool,
) -> anyhow::Result<PathBuf> {
    if paths.is_empty() {
        return Err(anyhow!("give one or more video files"));
    }
    if let Some(r) = paths.iter().find(|p| is_recording(p)) {
        return Err(anyhow!(
            "{} is a Visor recording: open it and add videos there instead",
            r.display()
        ));
    }
    if let Some(i) = paths.iter().find(|p| is_image_file(p)) {
        return Err(anyhow!(
            "{} is an image: start from a video, then add images to it",
            i.file_name().unwrap_or(i.as_os_str()).to_string_lossy()
        ));
    }
    let title = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(String::from)
        .or_else(|| {
            paths[0]
                .file_stem()
                .map(|s| s.to_string_lossy().trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Recording".into());
    let folder = visor_core::project::folder_name(&title).unwrap_or_else(|| "Recording".into());
    let dir = visor_core::project::create_unique_dir(root, &folder)?;
    let made = (|| {
        let mut project = Project::new(title, visor_core::time::rfc3339_now(), 0);
        let prepared = prepare(&dir, &project, paths)?;
        prepared.copy(&dir, progress, cancel)?;
        for addition in prepared.additions {
            project.add(addition);
        }
        // The first video is the recording's first piece, as a recorded
        // one would be (its frame size is the recording's); the rest are
        // takes after it.
        if project.takes.first().is_some_and(|t| t.start_us == 0) {
            project.tracks = project.takes.remove(0).tracks;
        }
        project.save(&dir)?;
        anyhow::Ok(())
    })();
    match made {
        Ok(()) => Ok(dir),
        Err(e) => {
            let _ = fs::remove_dir_all(&dir);
            Err(e)
        }
    }
}
