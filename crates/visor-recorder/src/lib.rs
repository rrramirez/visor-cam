//! The recording engine. A [`Recorder`] starts screen (and system audio)
//! capture, subscribes to already-open mic and camera streams, and runs one
//! writer thread per track, all sharing one pause-aware [`MediaClock`].

use std::borrow::Borrow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, select};
use visor_capture::camera::CameraStream;
use visor_capture::mic::MicStream;
use visor_capture::{Backend, ScreenRequest, ScreenSession, SystemAudio, host_now};
use visor_core::project::{take_file, voice_camera_file, voice_file};
use visor_core::{
    AudioBuffer, MediaClock, Micros, Project, RecordingConfig, Track, Tracks, VideoFrame,
};
use visor_media::{AudioWriter, VideoWriter};

pub use visor_core::project::{CAMERA_FILE, MIC_FILE, SCREEN_FILE, SYSTEM_FILE};

/// How long to keep draining queued buffers after stop.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
/// How long a track may go without writing (the screen is still, or
/// recording is paused) before what its writer holds is saved to the file,
/// so a crash loses little. Matches the tracks' fragment length.
const IDLE_FLUSH: Duration = Duration::from_millis(500);
/// How long after recording starts a screen may send nothing before the last
/// picture it sent earlier is recorded as what was on it. On Linux Visor's
/// countdown can't be kept out of the recording, so that picture could show
/// it; hiding the countdown sends a new one.
const FIRST_WAIT: Micros = if cfg!(target_os = "linux") {
    500_000
} else {
    0
};

pub struct RecorderOptions {
    pub config: RecordingConfig,
    /// Project folder to create; see [`new_project_dir`].
    pub dir: PathBuf,
    pub title: String,
    /// Open mic stream to record from (shared with the level meter).
    pub mic: Option<Arc<MicStream>>,
    /// Open camera stream to record from (shared with the bubble preview).
    pub camera: Option<Arc<CameraStream>>,
    pub exclude_self: bool,
    /// Start paused; call [`Recorder::resume`] to begin. Lets capture warm up
    /// (during a countdown) so recording starts the instant it's resumed.
    pub start_paused: bool,
    /// Record more onto the stopped recording in `dir`, as a take played
    /// at `place` (`title` is then unused).
    pub append: bool,
    /// Where a take plays: just before this source time of the recording,
    /// or after the rest without one.
    pub place: Option<Micros>,
}

type ClockRef = Arc<Mutex<MediaClock>>;

struct Worker {
    track: &'static str,
    stop: Sender<Micros>,
    handle: JoinHandle<anyhow::Result<()>>,
}

/// Marker saves run in the background (see [`Recorder::mark`]); this keeps
/// them from overwriting a newer save, or the final one at stop.
#[derive(Default)]
struct Saves {
    /// Markers in the newest project.json written.
    markers: usize,
    /// The recording stopped or was discarded.
    done: bool,
}

pub struct Recorder {
    clock: ClockRef,
    session: Option<ScreenSession>,
    workers: Vec<Worker>,
    dir: PathBuf,
    project: Project,
    /// Recording more: the project as it was before.
    original: Option<Project>,
    /// Where this recording's time starts in the project: the recording's
    /// length before the take.
    base: Micros,
    saves: Arc<Mutex<Saves>>,
    // Keep the shared streams alive for as long as we record from them.
    _mic: Option<Arc<MicStream>>,
    _camera: Option<Arc<CameraStream>>,
}

impl Recorder {
    pub fn start(backend: &dyn Backend, opts: RecorderOptions) -> anyhow::Result<Self> {
        let RecorderOptions {
            config,
            dir,
            title,
            mic,
            camera,
            exclude_self,
            start_paused,
            append,
            place,
        } = opts;
        let original = if append {
            let project = Project::load(&dir)
                .with_context(|| format!("opening the recording in {}", dir.display()))?;
            if project.recording_take().is_some() {
                return Err(anyhow!("the recording is still being recorded onto"));
            }
            Some(project)
        } else {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            None
        };
        // A take's files are numbered: screen-2.mp4…
        let take = original.as_ref().map(|p| p.free_take_number(&dir));
        let file = |base: &str| take.map_or_else(|| base.to_string(), |n| take_file(base, n));

        let system_audio = match (config.audio.system, config.audio.app_pid) {
            (_, Some(pid)) => SystemAudio::App { pid },
            (true, None) => SystemAudio::All,
            (false, None) => SystemAudio::Off,
        };
        let session = backend.start(&ScreenRequest {
            target: config.target.clone(),
            fps: config.fps,
            show_cursor: config.show_cursor,
            system_audio,
            exclude_self,
        })?;

        let mut tracks = Tracks::default();
        let (width, height) = session.size;
        tracks.screen = Some(Track {
            file: file(SCREEN_FILE),
            width: Some(width),
            height: Some(height),
            fps: Some(config.fps),
            start_us: None,
        });

        // Writers are created before the clock starts so their setup time
        // isn't recorded as blank video.
        let screen_writer =
            VideoWriter::create(&dir.join(file(SCREEN_FILE)), width, height, config.fps)?;
        let camera_writer = match &camera {
            Some(cam) => {
                let (w, h) = cam.size();
                tracks.camera = Some(Track {
                    file: file(CAMERA_FILE),
                    width: Some(w),
                    height: Some(h),
                    fps: Some(30),
                    start_us: None,
                });
                Some(VideoWriter::create(&dir.join(file(CAMERA_FILE)), w, h, 30)?)
            }
            None => None,
        };
        let mic_writer = match &mic {
            Some(_) => {
                tracks.mic = Some(Track {
                    file: file(MIC_FILE),
                    width: None,
                    height: None,
                    fps: None,
                    start_us: None,
                });
                Some(AudioWriter::create(&dir.join(file(MIC_FILE)))?)
            }
            None => None,
        };
        let system_writer = match &session.audio {
            Some(_) => {
                tracks.system = Some(Track {
                    file: file(SYSTEM_FILE),
                    width: None,
                    height: None,
                    fps: None,
                    start_us: None,
                });
                Some(AudioWriter::create(&dir.join(file(SYSTEM_FILE)))?)
            }
            None => None,
        };

        let mut project = match &original {
            Some(p) => p.clone(),
            None => Project::new(title, visor_core::time::rfc3339_now(), 0),
        };
        let base = project.duration_us;
        project.sources = Some(config.clone());
        if original.is_some() {
            project.begin_take(tracks);
            project.take_place_us = place;
        } else {
            project.tracks = tracks;
        }

        let now = host_now();
        let mut start_clock = MediaClock::start(now);
        if start_paused {
            start_clock.pause(now);
        }
        let clock: ClockRef = Arc::new(Mutex::new(start_clock));
        let mut workers = vec![spawn_video(
            "screen",
            session.video.clone(),
            screen_writer,
            clock.clone(),
            FIRST_WAIT,
        )?];
        if let (Some(cam), Some(writer)) = (&camera, camera_writer) {
            workers.push(spawn_video(
                "camera",
                cam.subscribe(),
                writer,
                clock.clone(),
                FIRST_WAIT,
            )?);
        }
        if let (Some(mic), Some(writer)) = (&mic, mic_writer) {
            workers.push(spawn_audio("mic", mic.subscribe(), writer, clock.clone())?);
        }
        if let (Some(rx), Some(writer)) = (session.audio.clone(), system_writer) {
            workers.push(spawn_audio("system", rx, writer, clock.clone())?);
        }
        // Written now with no duration (or the take's), so a recording interrupted by a crash
        // can be found and recovered (see visor_media::recover).
        if let Err(e) = project.save(&dir) {
            tracing::warn!("could not write the project file: {e}");
        }
        tracing::info!(dir = %dir.display(), tracks = workers.len(), "recording started");

        Ok(Self {
            clock,
            session: Some(session),
            workers,
            dir,
            project,
            original,
            base,
            saves: Arc::default(),
            _mic: mic,
            _camera: camera,
        })
    }

    pub fn pause(&self) {
        self.clock.lock().unwrap().pause(host_now());
    }

    pub fn resume(&self) {
        self.clock.lock().unwrap().resume(host_now());
    }

    pub fn is_paused(&self) -> bool {
        self.clock.lock().unwrap().is_paused()
    }

    /// Recorded time so far, excluding pauses.
    pub fn elapsed(&self) -> Micros {
        self.clock.lock().unwrap().elapsed(host_now())
    }

    /// Notes this moment of the recording. Returns the recorded time it
    /// marks (in the whole recording, when recording more).
    pub fn mark(&mut self, text: impl Into<String>) -> Micros {
        let at_us = self.base + self.elapsed();
        self.project.markers.push(visor_core::Marker {
            at_us,
            text: text.into(),
        });
        // Saved now (still with no duration) so a recording recovered after
        // a crash keeps its markers; in the background, as the folder may be
        // slow to write to.
        let (project, dir, saves) = (self.project.clone(), self.dir.clone(), self.saves.clone());
        thread::spawn(move || {
            let mut saves = saves.lock().unwrap_or_else(|e| e.into_inner());
            let markers = project.markers.len();
            if saves.done || saves.markers >= markers {
                return;
            }
            match project.save(&dir) {
                Ok(()) => saves.markers = markers,
                Err(e) => tracing::warn!("could not save the marker: {e}"),
            }
        });
        at_us
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Stops all tracks, finalizes files and writes `project.json`.
    pub fn stop(mut self) -> anyhow::Result<(PathBuf, Project)> {
        let stop_at = host_now();
        let duration = self.clock.lock().unwrap().elapsed(stop_at);
        let failed = self.join_workers(stop_at)?;
        if failed.contains(&"screen") {
            if self.original.is_some() {
                self.forget_take()?;
            }
            return Err(anyhow!("the screen track failed to record"));
        }
        let tracks = match self.project.takes.last_mut() {
            Some(take) if self.original.is_some() => &mut take.tracks,
            _ => &mut self.project.tracks,
        };
        for track in failed {
            match track {
                "camera" => tracks.camera = None,
                "mic" => tracks.mic = None,
                "system" => tracks.system = None,
                _ => {}
            }
        }
        if self.original.is_some() {
            if duration == 0 {
                self.remove_take_files();
            }
            self.project.finish_take(duration, Vec::new());
        } else {
            self.project.duration_us = duration;
            self.project.edit = visor_core::EditList::full(duration);
        }
        {
            let mut saves = self.saves.lock().unwrap_or_else(|e| e.into_inner());
            saves.done = true;
            self.project.save(&self.dir)?;
        }
        tracing::info!(duration_ms = duration / 1000, "recording saved");
        Ok((std::mem::take(&mut self.dir), self.project.clone()))
    }

    /// Stops recording and deletes the project folder, or when recording
    /// more, only the take: the recording is left as it was.
    pub fn discard(mut self) -> anyhow::Result<()> {
        self.saves.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        self.join_workers(host_now())?;
        if self.original.is_some() {
            return self.forget_take();
        }
        std::fs::remove_dir_all(&self.dir)
            .with_context(|| format!("removing {}", self.dir.display()))
    }

    /// Recording more: puts the project back as it was and deletes the
    /// take's files.
    fn forget_take(&mut self) -> anyhow::Result<()> {
        self.saves.lock().unwrap_or_else(|e| e.into_inner()).done = true;
        self.remove_take_files();
        if let Some(original) = &self.original {
            original.save(&self.dir)?;
            self.project = original.clone();
        }
        Ok(())
    }

    fn remove_take_files(&self) {
        let Some(take) = self.project.recording_take() else {
            return;
        };
        let t = &take.tracks;
        for track in [&t.screen, &t.camera, &t.mic, &t.system]
            .into_iter()
            .flatten()
        {
            let path = self.dir.join(&track.file);
            if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("could not remove {}: {e}", path.display());
            }
        }
    }

    /// Signals every worker, stops capture and waits. Returns failed tracks.
    fn join_workers(&mut self, stop_at: Micros) -> anyhow::Result<Vec<&'static str>> {
        for w in &self.workers {
            let _ = w.stop.send(stop_at);
        }
        let mut failed = Vec::new();
        for w in self.workers.drain(..) {
            match w.handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::error!(track = w.track, "track failed: {e:#}");
                    failed.push(w.track);
                }
                Err(_) => {
                    tracing::error!(track = w.track, "track writer panicked");
                    failed.push(w.track);
                }
            }
        }
        if let Some(session) = self.session.take() {
            session.stop()?;
        }
        Ok(failed)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if !self.workers.is_empty() {
            let _ = self.join_workers(host_now());
        }
    }
}

/// Creates a folder under `root` named after a recording's name, as the
/// editor names folders (`Demo`, then `Demo 2`…), or after the time if the
/// name makes no folder name.
pub fn named_project_dir(root: &Path, title: &str) -> std::io::Result<PathBuf> {
    match visor_core::project::folder_name(title) {
        Some(name) => visor_core::project::create_unique_dir(root, &name),
        None => new_project_dir(root, "Recording"),
    }
}

/// Creates a folder under `root` named after the local time and title,
/// e.g. `2026-10-20 14.03.27 Recording`.
pub fn new_project_dir(root: &Path, title: &str) -> std::io::Result<PathBuf> {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string();
    let name = visor_core::project::folder_name(&format!("{stamp} {title}")).unwrap_or(stamp);
    visor_core::project::create_unique_dir(root, &name)
}

/// Records a voiceover: voice and/or camera, no screen, on one clock that
/// starts paused, so it begins the instant the video starts playing
/// ([`resume`](Self::resume)). Files: `voice-N.m4a`, `vcam-N.mp4`.
pub struct VoiceRecorder {
    clock: ClockRef,
    workers: Vec<Worker>,
    dir: PathBuf,
    voice: Option<String>,
    camera: Option<Track>,
    /// Whatever must stay alive while it records (the streams).
    _keep: Vec<Box<dyn std::any::Any>>,
}

/// A camera's frames, and their size.
pub type CameraFeed = (Receiver<Arc<VideoFrame>>, (u32, u32));

/// What a voiceover recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceRecording {
    pub duration_us: Micros,
    pub voice: Option<String>,
    pub camera: Option<Track>,
}

impl VoiceRecorder {
    /// Starts paused, writing what `mic` and `camera` (its frames and their
    /// size) send into `dir`, numbered `n`
    /// ([`Project::reserve_voiceover`] gives a free one): files of that
    /// number are written over.
    pub fn start(
        dir: &Path,
        n: usize,
        mic: Option<Receiver<Arc<AudioBuffer>>>,
        camera: Option<CameraFeed>,
    ) -> anyhow::Result<Self> {
        if mic.is_none() && camera.is_none() {
            return Err(anyhow!("nothing to record: no voice and no camera"));
        }
        // Paused from the moment it starts: nothing counts until resumed.
        let now = host_now();
        let mut clock = MediaClock::start(now);
        clock.pause(now);
        let clock: ClockRef = Arc::new(Mutex::new(clock));
        let mut workers = Vec::new();
        let mut voice = None;
        let mut cam = None;
        if let Some((rx, (w, h))) = camera {
            let file = voice_camera_file(n);
            let writer = VideoWriter::create(&dir.join(&file), w, h, 30)?;
            workers.push(spawn_video(
                "camera",
                rx,
                writer,
                clock.clone(),
                FIRST_WAIT,
            )?);
            cam = Some(Track {
                file,
                width: Some(w),
                height: Some(h),
                fps: Some(30),
                start_us: None,
            });
        }
        if let Some(rx) = mic {
            let file = voice_file(n);
            let writer = AudioWriter::create(&dir.join(&file))?;
            workers.push(spawn_audio("mic", rx, writer, clock.clone())?);
            voice = Some(file);
        }
        Ok(Self {
            clock,
            workers,
            dir: dir.to_path_buf(),
            voice,
            camera: cam,
            _keep: Vec::new(),
        })
    }

    /// Keeps `thing` (an open device stream) alive while it records.
    pub fn keep(&mut self, thing: Box<dyn std::any::Any>) {
        self._keep.push(thing);
    }

    pub fn resume(&self) {
        self.clock.lock().unwrap().resume(host_now());
    }

    /// Recorded time so far.
    pub fn elapsed(&self) -> Micros {
        self.clock.lock().unwrap().elapsed(host_now())
    }

    fn join(&mut self, stop_at: Micros) -> Vec<&'static str> {
        for w in &self.workers {
            let _ = w.stop.send(stop_at);
        }
        let mut failed = Vec::new();
        for w in self.workers.drain(..) {
            match w.handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::error!(track = w.track, "voiceover track failed: {e:#}");
                    failed.push(w.track);
                }
                Err(_) => failed.push(w.track),
            }
        }
        failed
    }

    /// Stops and says what it recorded; a track that failed is left out.
    pub fn stop(mut self) -> anyhow::Result<VoiceRecording> {
        let stop_at = host_now();
        let duration_us = self.clock.lock().unwrap().elapsed(stop_at);
        let failed = self.join(stop_at);
        let mut made = VoiceRecording {
            duration_us,
            voice: self.voice.take(),
            camera: self.camera.take(),
        };
        if failed.contains(&"mic") {
            made.voice = None;
        }
        if failed.contains(&"camera") {
            made.camera = None;
        }
        if made.voice.is_none() && made.camera.is_none() {
            return Err(anyhow!("the voiceover failed to record"));
        }
        Ok(made)
    }

    /// Stops and deletes what it recorded.
    pub fn discard(mut self) {
        self.join(host_now());
        for file in [self.voice.take(), self.camera.take().map(|c| c.file)]
            .into_iter()
            .flatten()
        {
            let _ = std::fs::remove_file(self.dir.join(file));
        }
    }
}

impl Drop for VoiceRecorder {
    fn drop(&mut self) {
        if !self.workers.is_empty() {
            self.join(host_now());
        }
    }
}

fn spawn_video<F: Borrow<VideoFrame> + Send + 'static>(
    track: &'static str,
    rx: Receiver<F>,
    mut writer: VideoWriter,
    clock: ClockRef,
    first_wait: Micros,
) -> anyhow::Result<Worker> {
    let (stop_tx, stop_rx) = bounded(1);
    let handle = thread::Builder::new()
        .name(format!("visor-{track}"))
        .spawn(move || {
            let mut epoch = usize::MAX;
            // The latest picture that came before recording started, or in a
            // pause. A screen that isn't changing sends no other, so it's
            // recorded from the start or resume until something else comes.
            let mut waiting: Option<VideoFrame> = None;
            let write = |writer: &mut VideoWriter, next: Next<F>| -> anyhow::Result<bool> {
                // `until`: up to when the waiting picture was on screen, as
                // far as known, in recorded time.
                let (pts, shown_from, until, now_epoch) = {
                    let c = clock.lock().unwrap();
                    let (pts, until) = match next {
                        Next::Item(frame) => {
                            let at = frame.borrow().host_ts;
                            (c.pts(at), c.shown_from(at))
                        }
                        Next::Idle => (None, None),
                        Next::Stop(at) => (None, Some(c.elapsed(at))),
                    };
                    (
                        pts,
                        waiting.as_ref().and_then(|w| c.shown_from(w.host_ts)),
                        until.unwrap_or_else(|| c.elapsed(host_now())),
                        c.epoch(),
                    )
                };
                let mut keyframe = now_epoch != epoch;
                let mut wrote = false;
                // The first picture may be about to be replaced; one replaced
                // in a later pause, or at the stop, isn't.
                let first = epoch == usize::MAX;
                let settled = matches!(next, Next::Stop(_))
                    || (matches!(next, Next::Item(_)) && pts.is_none());
                let wait = if first && !settled { first_wait } else { 0 };
                if let Some(from) = shown_from
                    && until > from + wait
                    && let Some(frame) = waiting.take()
                {
                    writer.write(&frame, from, keyframe)?;
                    keyframe = false;
                    wrote = true;
                }
                if let Next::Item(frame) = next {
                    if let Some(pts) = pts {
                        waiting = None;
                        writer.write(frame.borrow(), pts, keyframe)?;
                        wrote = true;
                    } else {
                        waiting = Some(frame.borrow().clone());
                    }
                }
                if wrote {
                    epoch = now_epoch;
                }
                Ok(wrote)
            };
            let stop_at =
                run_until_stopped(&rx, &stop_rx, &mut writer, write, VideoWriter::flush, |f| {
                    f.borrow().host_ts
                })?;
            let duration = clock.lock().unwrap().elapsed(stop_at);
            writer.finish(duration)
        })?;
    Ok(Worker {
        track,
        stop: stop_tx,
        handle,
    })
}

fn spawn_audio<B: Borrow<AudioBuffer> + Send + 'static>(
    track: &'static str,
    rx: Receiver<B>,
    mut writer: AudioWriter,
    clock: ClockRef,
) -> anyhow::Result<Worker> {
    let (stop_tx, stop_rx) = bounded(1);
    let handle = thread::Builder::new()
        .name(format!("visor-{track}"))
        .spawn(move || {
            let write = |writer: &mut AudioWriter, next: Next<B>| -> anyhow::Result<bool> {
                let Next::Item(buf) = next else {
                    return Ok(false);
                };
                let buf = buf.borrow();
                let Some(pts) = clock.lock().unwrap().pts(buf.host_ts) else {
                    return Ok(false);
                };
                writer.write(buf, pts)?;
                Ok(true)
            };
            let stop_at =
                run_until_stopped(&rx, &stop_rx, &mut writer, write, AudioWriter::flush, |b| {
                    b.borrow().host_ts
                })?;
            let duration = clock.lock().unwrap().elapsed(stop_at);
            writer.finish(duration)
        })?;
    Ok(Worker {
        track,
        stop: stop_tx,
        handle,
    })
}

/// What a track's `write` is given (see [`run_until_stopped`]).
enum Next<'a, T> {
    Item(&'a T),
    /// Nothing has come for [`IDLE_FLUSH`].
    Idle,
    /// Nothing more comes: the track stops at this time.
    Stop(Micros),
}

/// Feeds items to `write` until a stop time arrives, then drains items
/// captured before that time. Returns the stop time. `write` says whether
/// it wrote anything (nothing is written while paused); once nothing has
/// been written for [`IDLE_FLUSH`], `flush` saves what the writer holds.
fn run_until_stopped<T, W>(
    rx: &Receiver<T>,
    stop_rx: &Receiver<Micros>,
    writer: &mut W,
    mut write: impl FnMut(&mut W, Next<T>) -> anyhow::Result<bool>,
    flush: impl Fn(&mut W) -> anyhow::Result<()>,
    timestamp: impl Fn(&T) -> Micros,
) -> anyhow::Result<Micros> {
    // Only a safety step: a failure leaves the track recording.
    let flush_or_warn = |writer: &mut W| {
        if let Err(e) = flush(writer) {
            tracing::warn!("could not save a track's latest frames: {e:#}");
        }
    };
    let mut last_write = None;
    let stop_at = loop {
        select! {
            recv(rx) -> item => match item {
                Ok(item) => {
                    if write(writer, Next::Item(&item))? {
                        last_write = Some(Instant::now());
                    }
                }
                // Source ended (e.g. camera unplugged): wait for the stop signal.
                Err(_) => {
                    if last_write.take().is_some() {
                        flush_or_warn(writer);
                    }
                    break stop_rx.recv().unwrap_or_else(|_| host_now());
                }
            },
            recv(stop_rx) -> at => break at.unwrap_or_else(|_| host_now()),
            default(IDLE_FLUSH) => {
                if write(writer, Next::Idle)? {
                    last_write = Some(Instant::now());
                }
            }
        }
        if last_write.is_some_and(|t: Instant| t.elapsed() >= IDLE_FLUSH) {
            flush_or_warn(writer);
            last_write = None;
        }
    };
    loop {
        match rx.recv_timeout(DRAIN_TIMEOUT) {
            Ok(item) if timestamp(&item) <= stop_at => {
                write(writer, Next::Item(&item))?;
            }
            Ok(_) | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
        }
    }
    write(writer, Next::Stop(stop_at))?;
    Ok(stop_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voiceover_records_voice_and_camera_without_a_screen() {
        let dir = std::env::temp_dir().join(format!("visor-voice-rec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (cam_tx, cam_rx) = bounded::<Arc<VideoFrame>>(64);
        let (mic_tx, mic_rx) = bounded::<Arc<AudioBuffer>>(64);
        let rec = VoiceRecorder::start(&dir, 1, Some(mic_rx), Some((cam_rx, (64, 48)))).unwrap();
        // Before resuming nothing counts.
        assert_eq!(rec.elapsed(), 0);
        rec.resume();
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(600) {
            let _ = cam_tx.send(Arc::new(VideoFrame {
                host_ts: host_now(),
                width: 64,
                height: 48,
                format: visor_core::PixelFormat::Nv12,
                planes: vec![
                    visor_core::Plane {
                        data: vec![100u8; 64 * 48].into(),
                        stride: 64,
                    },
                    visor_core::Plane {
                        data: vec![128u8; 64 * 24].into(),
                        stride: 64,
                    },
                ],
            }));
            let _ = mic_tx.send(Arc::new(AudioBuffer {
                host_ts: host_now(),
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.1; 960],
            }));
            thread::sleep(Duration::from_millis(10));
        }
        let made = rec.stop().unwrap();
        assert!(made.duration_us >= 500_000, "{}", made.duration_us);
        assert_eq!(made.voice.as_deref(), Some("voice-1.m4a"));
        let cam = made.camera.unwrap();
        assert_eq!(
            (cam.file.as_str(), cam.width, cam.height),
            ("vcam-1.mp4", Some(64), Some(48))
        );
        assert!(dir.join("voice-1.m4a").metadata().unwrap().len() > 0);
        assert!(dir.join("vcam-1.mp4").metadata().unwrap().len() > 0);

        // Discarded: nothing left.
        let (_cam, cam_rx) = bounded::<Arc<VideoFrame>>(8);
        let rec = VoiceRecorder::start(&dir, 2, None, Some((cam_rx, (64, 48)))).unwrap();
        rec.discard();
        assert!(!dir.join("vcam-2.mp4").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A screen that sends a frame every 20 ms until stopped.
    struct FakeScreen((u32, u32));

    impl Backend for FakeScreen {
        fn shareable(&self) -> anyhow::Result<visor_capture::Shareable> {
            Ok(visor_capture::Shareable::default())
        }

        fn start(&self, _: &ScreenRequest) -> anyhow::Result<ScreenSession> {
            let (w, h) = self.0;
            let (tx, rx) = bounded(64);
            let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let on = running.clone();
            thread::spawn(move || {
                while on.load(std::sync::atomic::Ordering::Relaxed) {
                    let frame = VideoFrame {
                        host_ts: host_now(),
                        width: w,
                        height: h,
                        format: visor_core::PixelFormat::Nv12,
                        planes: vec![
                            visor_core::Plane {
                                data: vec![100u8; (w * h) as usize].into(),
                                stride: w as usize,
                            },
                            visor_core::Plane {
                                data: vec![128u8; (w * h / 2) as usize].into(),
                                stride: w as usize,
                            },
                        ],
                    };
                    if tx.send(frame).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            });
            Ok(ScreenSession::new(rx, (w, h), None, move || {
                running.store(false, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }))
        }
    }

    fn picture(luma: u8) -> VideoFrame {
        VideoFrame {
            host_ts: host_now(),
            width: 64,
            height: 64,
            format: visor_core::PixelFormat::Nv12,
            planes: vec![
                visor_core::Plane {
                    data: vec![luma; 64 * 64].into(),
                    stride: 64,
                },
                visor_core::Plane {
                    data: vec![128u8; 64 * 32].into(),
                    stride: 64,
                },
            ],
        }
    }

    /// A screen that only sends the pictures a test gives it, as macOS does
    /// for one that isn't changing.
    struct StillScreen(Receiver<VideoFrame>);

    impl Backend for StillScreen {
        fn shareable(&self) -> anyhow::Result<visor_capture::Shareable> {
            Ok(visor_capture::Shareable::default())
        }

        fn start(&self, _: &ScreenRequest) -> anyhow::Result<ScreenSession> {
            Ok(ScreenSession::new(
                self.0.clone(),
                (64, 64),
                None,
                || Ok(()),
            ))
        }
    }

    /// The brightness of the picture `screen.mp4` shows at `at`.
    fn luma_at(dir: &Path, at: Micros) -> Option<u8> {
        let mut video =
            visor_media::decode::VideoReader::open(&dir.join(SCREEN_FILE), None).unwrap();
        let (_, frame) = video.frame_at(at).unwrap()?;
        Some(frame.data(0)[0])
    }

    #[test]
    fn a_still_screen_is_recorded_from_its_only_picture() {
        // Sent before recording starts, or during the countdown, and stopped
        // before or after the track has gone idle.
        for (name, countdown, length) in [
            ("no-countdown", false, 200),
            ("countdown", true, 200),
            ("countdown-long", true, 1_300),
        ] {
            let dir =
                std::env::temp_dir().join(format!("visor-still-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let (tx, rx) = bounded(8);
            if !countdown {
                tx.send(picture(100)).unwrap();
            }
            let rec = Recorder::start(
                &StillScreen(rx),
                RecorderOptions {
                    start_paused: countdown,
                    ..options(&dir, false)
                },
            )
            .unwrap();
            if countdown {
                // The last one before recording starts is what's on screen.
                tx.send(picture(30)).unwrap();
                tx.send(picture(100)).unwrap();
                thread::sleep(Duration::from_millis(100));
                rec.resume();
            }
            thread::sleep(Duration::from_millis(length));
            let (_, project) = rec.stop().unwrap();
            for at in [0, project.duration_us - 40_000] {
                let luma = luma_at(&dir, at);
                assert!(
                    luma.is_some_and(|l| l.abs_diff(100) < 5),
                    "{name} at {at}: {luma:?}"
                );
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_screen_that_changed_while_paused_shows_it_from_the_resume() {
        let dir = std::env::temp_dir().join(format!("visor-still-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = bounded(8);
        let rec = Recorder::start(&StillScreen(rx), options(&dir, false)).unwrap();
        tx.send(picture(30)).unwrap();
        thread::sleep(Duration::from_millis(300));
        rec.pause();
        let paused_at = rec.elapsed();
        tx.send(picture(200)).unwrap();
        thread::sleep(Duration::from_millis(100));
        rec.resume();
        thread::sleep(Duration::from_millis(900));
        // A late change doesn't stand in for what was there since the resume.
        tx.send(picture(100)).unwrap();
        thread::sleep(Duration::from_millis(200));
        let (_, project) = rec.stop().unwrap();
        let near = |at, want: u8| {
            let luma = luma_at(&dir, at);
            assert!(
                luma.is_some_and(|l| l.abs_diff(want) < 5),
                "at {at}: {luma:?}, not {want}"
            );
        };
        near(paused_at - 50_000, 30);
        near(paused_at + 50_000, 200);
        near(project.duration_us - 40_000, 100);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn options(dir: &Path, append: bool) -> RecorderOptions {
        RecorderOptions {
            config: RecordingConfig::display(1),
            dir: dir.to_path_buf(),
            title: "Demo".into(),
            mic: None,
            camera: None,
            exclude_self: false,
            start_paused: false,
            append,
            place: None,
        }
    }

    #[test]
    fn records_more_onto_a_recording_as_a_clip_at_the_end() {
        let dir = std::env::temp_dir().join(format!("visor-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = Recorder::start(&FakeScreen((64, 64)), options(&dir, false)).unwrap();
        thread::sleep(Duration::from_millis(300));
        let (_, first) = rec.stop().unwrap();
        assert_eq!(first.sources, Some(RecordingConfig::display(1)));
        let d1 = first.duration_us;

        // Discarded: only the take goes, and nothing is cut for it.
        let inside = |place| RecorderOptions {
            place: Some(place),
            ..options(&dir, true)
        };
        let rec = Recorder::start(&FakeScreen((48, 32)), inside(d1 / 2)).unwrap();
        assert!(Project::load(&dir).unwrap().recording_take().is_some());
        thread::sleep(Duration::from_millis(200));
        rec.discard().unwrap();
        assert_eq!(Project::load(&dir).unwrap(), first);
        assert!(!dir.join("screen-2.mp4").exists());

        let mut rec = Recorder::start(&FakeScreen((48, 32)), options(&dir, true)).unwrap();
        thread::sleep(Duration::from_millis(100));
        let at = rec.mark("In the take");
        thread::sleep(Duration::from_millis(200));
        let (_, p) = rec.stop().unwrap();
        assert_eq!(Project::load(&dir).unwrap(), p);
        assert_eq!(p.takes.len(), 1);
        let take = &p.takes[0];
        assert_eq!(take.start_us, d1);
        assert_eq!(take.tracks.screen.as_ref().unwrap().file, "screen-2.mp4");
        assert_eq!(take.tracks.screen.as_ref().unwrap().width, Some(48));
        assert!(dir.join("screen-2.mp4").is_file());
        assert_eq!(p.duration_us, d1 + take.duration_us);
        assert_eq!(
            p.edit.ranges().last(),
            Some(&visor_core::Range(d1, p.duration_us))
        );
        // Markers are in the recording's time.
        assert!(at > d1);
        assert_eq!(p.markers.last().map(|m| m.at_us), Some(at));
        // The first piece is untouched.
        assert_eq!(p.tracks, first.tracks);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Records a [`StillScreen`] through `steps` (see [`Step`]) and checks
    /// what it shows in the middle of each stretch.
    fn check_still(name: &str, countdown: Option<u8>, steps: &[Step]) {
        let dir = std::env::temp_dir().join(format!("visor-still-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = bounded(8);
        let rec = Recorder::start(
            &StillScreen(rx),
            RecorderOptions {
                start_paused: countdown.is_some(),
                ..options(&dir, false)
            },
        )
        .unwrap();
        if let Some(luma) = countdown {
            tx.send(picture(luma)).unwrap();
            thread::sleep(Duration::from_millis(50));
            rec.resume();
        }
        let mut want = Vec::new();
        for step in steps {
            match *step {
                Step::Show(luma) => tx.send(picture(luma)).unwrap(),
                Step::Record(ms, luma) => {
                    let from = rec.elapsed();
                    thread::sleep(Duration::from_millis(ms));
                    want.push(((from + rec.elapsed()) / 2, luma));
                }
                Step::PauseAndShow(luma) => {
                    rec.pause();
                    tx.send(picture(luma)).unwrap();
                    thread::sleep(Duration::from_millis(50));
                    rec.resume();
                }
            }
        }
        rec.stop().unwrap();
        for (at, want) in want {
            let luma = luma_at(&dir, at);
            assert!(
                luma.is_some_and(|l| l.abs_diff(want) < 8),
                "{name} at {at}: {luma:?}, not {want}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    enum Step {
        Show(u8),
        /// Records for so many milliseconds, showing this.
        Record(u64, u8),
        /// Pauses, changes to this, and resumes.
        PauseAndShow(u8),
    }

    #[test]
    fn each_short_stretch_of_a_still_screen_shows_what_was_on_it() {
        use Step::*;
        check_still(
            "pause-soon",
            Some(100),
            &[Record(300, 100), PauseAndShow(200), Record(300, 200)],
        );
        check_still(
            "pauses",
            None,
            &[
                Show(30),
                Record(300, 30),
                PauseAndShow(100),
                Record(300, 100),
                PauseAndShow(200),
                Record(300, 200),
            ],
        );
        check_still(
            "change-soon",
            None,
            &[
                Show(30),
                Record(300, 30),
                PauseAndShow(100),
                Record(300, 100),
                Show(200),
                Record(300, 200),
            ],
        );
        // On Linux the first could show the countdown.
        if !cfg!(target_os = "linux") {
            check_still(
                "change-soon-after-countdown",
                Some(100),
                &[Record(300, 100), Show(200), Record(300, 200)],
            );
        }
    }

    #[test]
    fn a_picture_that_may_show_the_countdown_waits_for_a_newer_one() {
        // As on Linux: dropped for one soon after the start, used without.
        for (newer, want) in [(Some(200), 200), (None, 100)] {
            let dir = std::env::temp_dir().join(format!(
                "visor-first-wait-{}-{}",
                newer.is_some(),
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let writer = VideoWriter::create(&dir.join(SCREEN_FILE), 64, 64, 30).unwrap();
            let mut clock = MediaClock::start(host_now());
            clock.pause(host_now());
            let clock: ClockRef = Arc::new(Mutex::new(clock));
            let (tx, rx) = bounded(8);
            let worker = spawn_video("screen", rx, writer, clock.clone(), 500_000).unwrap();
            tx.send(picture(100)).unwrap();
            thread::sleep(Duration::from_millis(50));
            clock.lock().unwrap().resume(host_now());
            thread::sleep(Duration::from_millis(100));
            if let Some(luma) = newer {
                tx.send(picture(luma)).unwrap();
            }
            thread::sleep(Duration::from_millis(1_100));
            worker.stop.send(host_now()).unwrap();
            worker.handle.join().unwrap().unwrap();
            let luma = luma_at(&dir, 0);
            assert!(luma.is_some_and(|l| l.abs_diff(want) < 8), "{luma:?}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn records_more_into_the_middle_of_a_recording() {
        use visor_core::Range;
        let dir = std::env::temp_dir().join(format!("visor-more-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = Recorder::start(&FakeScreen((64, 64)), options(&dir, false)).unwrap();
        thread::sleep(Duration::from_millis(200));
        let d1 = rec.stop().unwrap().1.duration_us;
        let rec = Recorder::start(
            &FakeScreen((64, 64)),
            RecorderOptions {
                place: Some(d1 / 2),
                ..options(&dir, true)
            },
        )
        .unwrap();
        // For a crash meanwhile: where it goes, with nothing cut yet.
        let pending = Project::load(&dir).unwrap();
        assert_eq!(pending.take_place_us, Some(d1 / 2));
        assert_eq!(pending.edit.ranges(), [Range(0, d1)]);
        thread::sleep(Duration::from_millis(200));
        let (_, p) = rec.stop().unwrap();
        assert_eq!(
            p.edit.ranges(),
            [
                Range(0, d1 / 2),
                Range(d1, p.duration_us),
                Range(d1 / 2, d1)
            ]
        );
        assert_eq!(Project::load(&dir).unwrap(), p);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn idle_tracks_are_flushed() {
        // Items 1-3 are written, then 4-9 aren't (paused) though they keep
        // coming: the track is idle all the same, and is flushed once.
        let (tx, rx) = bounded(16);
        let (stop_tx, stop_rx) = bounded(1);
        let feeder = thread::spawn(move || {
            for i in 1..10u64 {
                tx.send(i).unwrap();
                thread::sleep(Duration::from_millis(100));
            }
            thread::sleep(IDLE_FLUSH);
            stop_tx.send(100).unwrap();
        });
        let mut log = Vec::new();
        run_until_stopped(
            &rx,
            &stop_rx,
            &mut log,
            |log, next| {
                let Next::Item(&i) = next else {
                    return Ok(false);
                };
                log.push(format!("{i}"));
                Ok(i <= 3)
            },
            |log| {
                log.push("flush".into());
                Ok(())
            },
            |&i| i,
        )
        .unwrap();
        feeder.join().unwrap();
        let flushes: Vec<_> = (0..log.len()).filter(|&i| log[i] == "flush").collect();
        assert_eq!(flushes.len(), 1, "{log:?}");
        // Half a second after item 3: around when item 8 arrives.
        assert!((7..=10).contains(&flushes[0]), "{log:?}");
    }

    #[test]
    fn project_dirs_are_created_unique_and_sanitized() {
        let root = std::env::temp_dir().join(format!("visor-dirs-{}", std::process::id()));
        let a = new_project_dir(&root, "Demo: a/b").unwrap();
        assert!(a.is_dir());
        assert!(
            a.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("Demo- a-b")
        );
        let b = new_project_dir(&root, "Demo: a/b").unwrap();
        assert_ne!(a, b);
        let named = named_project_dir(&root, "Safari demo: v2").unwrap();
        assert_eq!(named, root.join("Safari demo- v2"));
        // Taken as soon as it's chosen, before anything is recorded in it.
        assert_eq!(
            named_project_dir(&root, "Safari demo: v2").unwrap(),
            root.join("Safari demo- v2 2")
        );
        assert!(
            named_project_dir(&root, " .. ")
                .unwrap()
                .to_string_lossy()
                .ends_with(" Recording")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn drains_only_items_before_stop() {
        let (tx, rx) = bounded(16);
        let (stop_tx, stop_rx) = bounded(1);
        for ts in [10, 20, 30] {
            tx.send(ts).unwrap();
        }
        stop_tx.send(25).unwrap();
        tx.send(40).unwrap();
        let mut seen = Vec::new();
        // select! may pick the stop first; either way only ts <= 25 are written.
        let at = run_until_stopped(
            &rx,
            &stop_rx,
            &mut seen,
            |seen, next| {
                if let Next::Item(&t) = next {
                    seen.push(t);
                }
                Ok(true)
            },
            |_| Ok(()),
            |&t| t,
        )
        .unwrap();
        assert_eq!(at, 25);
        assert!(seen.iter().all(|&t| t <= 25 || t == 30), "{seen:?}");
        assert!(!seen.contains(&40));
    }
}
