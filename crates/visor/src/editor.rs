//! The editor window: preview playback, trim/cut editing with undo, camera
//! bubble layout and export.

use std::cell::{Cell, RefCell, RefMut};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use visor_core::project::BubbleShape;
use visor_core::{Addition, Blur, EditList, Layout, Marker, Micros, Project, Speed, TrackKind};
use visor_media::dead_time;
use visor_media::player::Player;
use visor_media::{ExportFormat, ExportOptions};

use crate::app::{app, post};
use crate::platform;
use crate::util;
use crate::{BlurBand, BlurRow, Clip, Editor, Gone, MarkerMark, Theme, Thumb, Tick};

mod transcript;

/// The side panel's tabs that something else than a click on them shows, as
/// `tools` in `editor.slint` has them.
const MARKERS: i32 = 3;
const BLUR: i32 = 4;

const THUMBNAILS: usize = 24;
const WAVE_BUCKETS: usize = 600;
/// How much longer an image gets every 50 ms with its edge held past the
/// timeline's end.
const IMAGE_STEP: Micros = 250_000;
/// Ticks with nothing to update before the UI timer stops.
const IDLE_TICKS: u32 = 2;

pub struct EditorWindow {
    ui: Editor,
    dir: PathBuf,
    project: RefCell<Project>,
    player: RefCell<Player>,
    undo: RefCell<Vec<Step>>,
    redo: RefCell<Vec<Step>>,
    export: RefCell<Option<ExportJob>>,
    last_export: RefCell<Option<PathBuf>>,
    /// Polls the player and export while something is happening; stopped
    /// when idle so an open editor doesn't keep waking the CPU.
    timer: Timer,
    idle_ticks: Cell<u32>,
    /// Why the last save failed, for an agent's edit to report.
    save_error: RefCell<Option<String>>,
    /// The edit after the last nudge of a clip's edge, and that edge, so
    /// the nudges that follow join its step to undo.
    nudged: RefCell<Option<(EditList, bool, Micros)>>,
    /// The blurs after the last nudge of a blur's edge, likewise.
    blur_nudged: RefCell<Option<Vec<Blur>>>,
    /// Background work writing into the recording's folder (exports,
    /// thumbnail images); the folder isn't renamed while any runs.
    jobs: Jobs,
    /// Set to stop looking for pauses, when the window closes.
    pauses_cancel: RefCell<Option<Arc<AtomicBool>>>,
    /// Recordings or videos being copied in to add.
    adding: RefCell<Option<AddJob>>,
    /// Files copied in for additions, to delete when the editor closes if
    /// the recording no longer has them (undone).
    added_files: RefCell<Vec<String>>,
    /// The recordings the *Add video…* menu lists, in its order.
    recent: RefCell<Vec<PathBuf>>,
    /// Files dropped on the window, gathered until the drop is over.
    dropped: Rc<RefCell<Vec<PathBuf>>>,
    /// Recording a voiceover: its panel, countdown or recording.
    vo: RefCell<Option<Vo>>,
    /// What's said in it, and the section that shows it.
    transcript: RefCell<visor_core::Transcript>,
    /// The transcript as it's saved.
    saved_transcript: RefCell<visor_core::Transcript>,
    section: RefCell<transcript::Section>,
    /// An export the user asked for that waits for its subtitles: it starts
    /// once the recording is transcribed.
    export_after: Cell<Option<ExportChoice>>,
    /// The language picked to transcribe in; `None` to detect it.
    language: RefCell<Option<String>>,
    /// This window, for timers to call back.
    me: Weak<EditorWindow>,
}

type CameraOpened = crossbeam_channel::Receiver<(
    String,
    anyhow::Result<Arc<visor_capture::camera::CameraStream>>,
)>;

/// A voiceover being set up or recorded.
struct Vo {
    mics: Vec<visor_capture::mic::MicDevice>,
    cameras: Vec<visor_capture::camera::CameraDevice>,
    mic: Option<(String, Arc<visor_capture::mic::MicStream>)>,
    camera: Option<(String, Arc<visor_capture::camera::CameraStream>)>,
    preview: Option<crossbeam_channel::Receiver<Arc<visor_core::VideoFrame>>>,
    /// The camera being opened in the background, and where it arrives.
    camera_opening: Option<String>,
    camera_rx: Option<CameraOpened>,
    /// What it covers: from source time, for at most this long.
    from: Micros,
    len: Micros,
    recorder: Option<visor_recorder::VoiceRecorder>,
    /// The panel's preview, the countdown, or the recording's clock.
    timer: Timer,
    countdown: u32,
}

/// Hears where each added recording or video starts, in source time, with
/// the recording as it now is; or why nothing was added.
pub type AddReply = Box<dyn FnOnce(Result<(Project, Vec<Micros>), String>)>;

struct AddJob {
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
    /// Where they go: just before this source time plays, or last.
    place: Option<Micros>,
    result: Arc<Mutex<Option<anyhow::Result<visor_media::import::Prepared>>>>,
    reply: Option<AddReply>,
}

/// A step to undo or redo: the edit, the markers or the blurs, as they
/// were.
enum Step {
    Edit(EditList),
    /// The edit and the blurs that changed with it (over an image made to
    /// show for longer).
    EditAndBlurs(EditList, Vec<Blur>),
    Markers(Vec<Marker>),
    Blurs(Vec<Blur>),
    /// Recordings or videos added: undoing takes them out (to redo).
    Added(Added),
    /// What was added from that source time on, to play just before the
    /// second one does (or last), taken out (to undo), to put back.
    TakenOut(Micros, Option<Micros>, Addition),
    Voiceovers(Vec<visor_core::Voiceover>),
    /// A line of the transcript corrected: the voice file it's in, if it's a
    /// voiceover's, where it starts, its text and whether that was already
    /// corrected.
    Line(Option<String>, Micros, String, bool),
}

impl Step {
    /// The edit and the blurs it goes back to, if it does to one.
    fn edit_and_blurs(&mut self) -> (Option<&mut EditList>, Option<&mut Vec<Blur>>) {
        match self {
            Step::Edit(edit) => (Some(edit), None),
            Step::EditAndBlurs(edit, blurs) => (Some(edit), Some(blurs)),
            Step::Blurs(blurs) => (None, Some(blurs)),
            _ => (None, None),
        }
    }
}

/// The step back from `project`'s edit and blurs, as they change to
/// `blurs` with the edit.
fn edit_step(project: &Project, blurs: &[Blur]) -> Step {
    let edit = project.edit.clone();
    if project.blurs == blurs {
        Step::Edit(edit)
    } else {
        Step::EditAndBlurs(edit, project.blurs.clone())
    }
}

/// Makes the last step, an edit's, part of the edit's before it: going back
/// then goes back to what that one does.
fn merge_edit_steps(steps: &mut Vec<Step>) {
    let [.., before @ (Step::Edit(_) | Step::EditAndBlurs(..)), last] = steps.as_mut_slice() else {
        return;
    };
    let blurs = match last {
        Step::Edit(_) => None,
        Step::EditAndBlurs(_, blurs) => Some(std::mem::take(blurs)),
        _ => return,
    };
    if let (Step::Edit(edit), Some(blurs)) = (&mut *before, blurs) {
        *before = Step::EditAndBlurs(std::mem::take(edit), blurs);
    }
    steps.pop();
}

/// An addition that can be undone.
#[derive(Default)]
struct Added {
    /// The source time it starts at: what's from there on is it.
    at: Micros,
    /// Where it was put: just before this source time plays, or last.
    place: Option<Micros>,
    /// The edit as it was without it. Kept, as from the clips alone a clip
    /// cut to make room can't be told from one the user had cut there.
    before: EditList,
    /// Likewise the edits in the steps below it (see [`add_to_steps`]).
    steps_before: Vec<EditList>,
}

/// Puts a take just recorded (`clip`, and the `markers` made in it) into
/// every step to undo or redo, so going back never takes it out again. In
/// each it plays just before source time `place` does there, or last.
/// `recorded_end`: where what was recorded here ended before it (see
/// [`carry_blurs`](visor_core::project::carry_blurs)).
fn add_take_to_steps(
    steps: &mut [Step],
    recorded_end: Micros,
    clip: visor_core::Range,
    markers: &[Marker],
    place: Option<Micros>,
) {
    for step in steps {
        let (edit, blurs) = step.edit_and_blurs();
        if let Some(edit) = edit {
            edit.insert(clip, place);
        }
        if let Some(b) = blurs {
            visor_core::project::carry_blurs(b, recorded_end, clip);
        }
        if let Step::Markers(m) = step {
            visor_core::project::keep_before(m, clip.0);
            m.extend(markers.iter().cloned());
            m.sort_by_key(|m| m.at_us);
        }
    }
}

/// Puts what was added at source time `at` (`part`, as [`take_addition`]
/// gives it) into every step, so undoing them doesn't take it out: only
/// undoing the addition does. In each it plays just before source time
/// `place` does there, or last. Returns the edits as they were, for
/// [`strip_from_steps`].
///
/// [`take_addition`]: Project::take_addition
fn add_to_steps(
    steps: &mut [Step],
    at: Micros,
    part: &Addition,
    place: Option<Micros>,
) -> Vec<EditList> {
    let mut before = Vec::new();
    for step in steps {
        let (edit, blurs) = step.edit_and_blurs();
        if let Some(edit) = edit {
            before.push(edit.clone());
            edit.insert_edit(&part.edit, at, place);
        }
        if let Some(b) = blurs {
            b.extend(part.blurs.iter().map(|x| Blur {
                start_us: at + x.start_us,
                end_us: at + x.end_us,
                ..x.clone()
            }));
        }
        match step {
            Step::Markers(m) => {
                // As `Project::add` keeps one at the end before it.
                visor_core::project::keep_before(m, at);
                m.extend(part.markers.iter().map(|x| Marker {
                    at_us: at + x.at_us,
                    ..x.clone()
                }));
                m.sort_by_key(|m| m.at_us);
            }
            Step::Voiceovers(v) => v.extend(part.voiceovers.iter().map(|x| x.clone().later(at))),
            _ => {}
        }
    }
    before
}

/// Takes what was added from source time `at` on out of every step again,
/// as undoing the addition takes it out of the recording. `before`: their
/// edits without it, as [`add_to_steps`] gave them.
fn strip_from_steps(steps: &mut [Step], at: Micros, before: Vec<EditList>) {
    let mut before = before.into_iter();
    for step in steps {
        let (edit, blurs) = step.edit_and_blurs();
        if let Some(edit) = edit {
            // The steps below an addition don't change until it's undone,
            // so there's one for each.
            if let Some(before) = before.next() {
                *edit = before;
            }
        }
        if let Some(b) = blurs {
            b.retain(|b| b.start_us < at);
        }
        match step {
            Step::Markers(m) => m.retain(|m| m.at_us < at),
            Step::Voiceovers(v) => v.retain(|v| !v.is_from(at)),
            _ => {}
        }
    }
}

/// Counts running background jobs; each holds a [`JobGuard`].
#[derive(Clone, Default)]
pub struct Jobs(Arc<AtomicU32>);

pub struct JobGuard(Arc<AtomicU32>);

impl Jobs {
    fn start(&self) -> JobGuard {
        self.0.fetch_add(1, Ordering::SeqCst);
        JobGuard(self.0.clone())
    }

    pub fn running(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What to export, as the editor's export choices name them: format 0 MP4,
/// 1 WebM, 2 WebM (AV1), 3 GIF; size 0 original, 1 1080p, 2 720p.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportChoice {
    pub format: i32,
    pub size: i32,
    pub reduce_noise: bool,
    pub even_volume: bool,
    /// A subtitle file beside it, from the transcript.
    pub subtitles: bool,
}

impl ExportChoice {
    /// The choices the user last exported with.
    pub fn last() -> Self {
        let app = app();
        let s = app.settings.borrow();
        Self {
            format: s.export_format.clamp(0, 3),
            size: s.export_resolution.clamp(0, 2),
            reduce_noise: s.export_denoise,
            even_volume: s.export_normalize,
            subtitles: s.export_subtitles,
        }
    }

    /// What an export was made with, for the summary when it's done: the
    /// format, size and sound options (a GIF has no size choice nor sound,
    /// and a recording without sound, `has_audio` false, no sound options).
    pub fn summary(self, has_audio: bool) -> Vec<&'static str> {
        let (_, kind) = self.options();
        let mut out = vec![kind];
        if self.format != 3 {
            out.push(match self.size {
                1 => "1080p",
                2 => "720p",
                _ => "Original size",
            });
            if has_audio && self.reduce_noise {
                out.push("Background noise reduced");
            }
            if has_audio && self.even_volume {
                out.push("Volume evened out");
            }
        }
        out
    }

    /// The subtitles to write beside the export of `project`, if they're
    /// wanted and there are any. A GIF, which no player shows them over,
    /// has none.
    pub fn srt(self, project: &Project, transcript: &visor_core::Transcript) -> Option<String> {
        if !self.subtitles || self.format == 3 {
            return None;
        }
        Some(transcript.srt(project)).filter(|srt| !srt.is_empty())
    }

    /// Whether that needs something of `project` transcribed first.
    pub fn waits_for_transcript(
        self,
        project: &Project,
        transcript: &visor_core::Transcript,
    ) -> bool {
        self.subtitles
            && self.format != 3
            && project.has_sound()
            && transcript::is_worth_hearing(&transcript.missing(project))
    }

    /// The export options, and the format's name for a summary.
    pub fn options(self) -> (ExportOptions, &'static str) {
        let (format, kind) = match self.format {
            1 => (ExportFormat::WebM { av1: false }, "WebM"),
            2 => (ExportFormat::WebM { av1: true }, "WebM (AV1)"),
            3 => (ExportFormat::Gif, "GIF"),
            _ => (ExportFormat::Mp4, "MP4"),
        };
        let mut options = ExportOptions::new(format);
        options.audio = visor_media::export::AudioCleanup {
            denoise: self.reduce_noise,
            normalize: self.even_volume,
        };
        options.max_height = match self.size {
            1 => Some(1080),
            2 => Some(720),
            _ => None,
        };
        (options, kind)
    }
}

/// Hears where an agent's export was written, or why it wasn't.
pub type ExportReply = Box<dyn FnOnce(Result<PathBuf, String>)>;

/// The recording in `dir`'s `exports` folder, created if needed.
pub fn exports_dir(dir: &Path) -> anyhow::Result<PathBuf> {
    let exports = dir.join("exports");
    // A symlinked exports folder would let a shared project make the
    // export write outside it.
    if exports.is_symlink() {
        anyhow::bail!("the exports folder is a link");
    }
    std::fs::create_dir_all(&exports)?;
    Ok(exports)
}

/// Where a new export of `project` in `dir` goes, in format `ext`: a name
/// no file has, nor an export still being set up (`app().exports_writing`),
/// which may not have made its file yet. With `subtitles`, nor a subtitle
/// file, which goes by the same name.
pub fn export_path(
    dir: &Path,
    project: &Project,
    ext: &str,
    subtitles: bool,
) -> anyhow::Result<PathBuf> {
    let exts: &[&str] = if subtitles { &[ext, "srt"] } else { &[ext] };
    Ok(unique_path_besides(
        &exports_dir(dir)?,
        &sanitize(&project.title),
        exts,
        &app().exports_writing(),
    ))
}

struct ExportJob {
    out: PathBuf,
    /// An agent waiting for it.
    reply: Option<ExportReply>,
    /// What it's made with, said when it's done.
    choice: ExportChoice,
    /// Whether subtitles go with it.
    subtitles: bool,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
    result: Arc<Mutex<Option<anyhow::Result<()>>>>,
}

impl EditorWindow {
    /// `name_first`: start with the keyboard in the name field (for a
    /// recording that was just made).
    pub fn open(dir: PathBuf, name_first: bool) -> anyhow::Result<Rc<Self>> {
        let project = visor_media::recover::load_or_recover(&dir)?;
        // What an addition left when Visor quit while copying it (unless a
        // copy into it, an agent's or a closed editor's, is going on now).
        if !app().copying(&dir) {
            for name in visor_media::import::leftovers(&dir, &project) {
                tracing::info!("removing {name}, left by an addition that didn't finish");
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
        let player = Player::open(&dir, &project, (1920, 1200), 360)?;
        let ui = Editor::new()?;

        ui.set_project_title(project.title.clone().into());
        if let Some(t) = &project.tracks.screen
            && let (Some(w), Some(h)) = (t.width, t.height)
        {
            ui.set_screen_aspect(w as f32 / h.max(1) as f32);
        }
        ui.set_has_camera(project.has_track(TrackKind::Camera));
        let o = &project.camera_overlay;
        ui.set_bubble_visible(o.visible);
        ui.set_bubble_shape(if o.shape == BubbleShape::Circle { 0 } else { 1 });
        ui.set_bubble_x(o.x as f32);
        ui.set_bubble_y(o.y as f32);
        ui.set_bubble_size(o.size as f32);
        ui.set_bubble_mirror(o.mirror);
        ui.set_speed(project.speed() as f32);
        {
            let app = app();
            let settings = app.settings.borrow();
            ui.set_export_format(settings.export_format.clamp(0, 3));
            ui.set_export_resolution(settings.export_resolution.clamp(0, 2));
            ui.set_export_denoise(settings.export_denoise);
            ui.set_export_normalize(settings.export_normalize);
            ui.set_export_subtitles(settings.export_subtitles);
            ui.set_insert_at_playhead(settings.insert_at_playhead);
            ui.set_tool(settings.editor_tool);
            ui.set_panel_width(settings.editor_panel_width);
        }
        ui.set_has_audio(project.has_sound());
        ui.set_file_manager(platform::FILE_MANAGER.into());
        ui.set_can_copy(platform::CAN_COPY_FILE);

        let this = Rc::new_cyclic(|weak: &Weak<EditorWindow>| {
            let timer = Timer::default();
            let w = weak.clone();
            timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                if let Some(e) = w.upgrade() {
                    e.tick();
                }
            });
            EditorWindow {
                ui: ui.clone_strong(),
                dir: dir.clone(),
                project: RefCell::new(project),
                player: RefCell::new(player),
                undo: RefCell::default(),
                redo: RefCell::default(),
                export: RefCell::default(),
                last_export: RefCell::default(),
                timer,
                idle_ticks: Cell::new(0),
                save_error: RefCell::default(),
                nudged: RefCell::default(),
                blur_nudged: RefCell::default(),
                jobs: Jobs::default(),
                pauses_cancel: RefCell::default(),
                adding: RefCell::default(),
                added_files: RefCell::default(),
                recent: RefCell::default(),
                dropped: Rc::default(),
                vo: RefCell::default(),
                transcript: RefCell::default(),
                saved_transcript: RefCell::default(),
                section: RefCell::default(),
                export_after: Cell::default(),
                language: RefCell::default(),
                me: weak.clone(),
            }
        });
        this.wire(Rc::downgrade(&this));
        this.wire_transcript();
        this.load_transcript();
        this.refresh_edit_ui();
        this.load_previews();
        ui.show()?;
        platform::blend_title_bar(&ui, ui.global::<Theme>().get_surface());
        if name_first {
            // Focus belongs to the window, so it is in place whenever the
            // window becomes active.
            ui.invoke_focus_name();
            // Once the app knows this window, which it's for.
            let weak = Rc::downgrade(&this);
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(e) = weak.upgrade() {
                    e.transcribe_if_new();
                }
            });
        }
        Ok(this)
    }

    /// Names the recording (its folder follows when the editor closes).
    pub fn rename(&self, title: &str) {
        let title = title.trim().to_string();
        if !title.is_empty() {
            self.ui.set_project_title(title.clone().into());
            self.project.borrow_mut().title = title;
            self.save();
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn show(&self) {
        let _ = self.ui.show();
    }

    /// Whether an export or a search for pauses is running: recording
    /// more waits, as either acts on the recording without the take.
    pub fn is_busy(&self) -> bool {
        self.export.borrow().is_some()
            || self.export_after.get().is_some()
            || self.ui.get_finding_pauses()
            || self.adding.borrow().is_some()
            || self.voiceover_active()
    }

    /// Whether a voiceover is being set up or recorded: what it covers
    /// mustn't change meanwhile.
    pub fn voiceover_active(&self) -> bool {
        self.vo.try_borrow().map_or(true, |v| v.is_some())
    }

    /// Hides the editor to record more onto its recording.
    fn record_more(&self) {
        if self.is_busy() {
            return;
        }
        self.control().pause();
        let place = self.chosen_place();
        let _ = self.ui.hide();
        app().record_more(self.dir.clone(), place);
    }

    /// Where what's added or recorded more now goes, as the user chose: at
    /// the playhead (just before this source time plays), or the end.
    fn chosen_place(&self) -> Option<Micros> {
        if !app().settings.borrow().insert_at_playhead {
            return None;
        }
        let pos = self.player.borrow().position();
        insert_place(&self.project.borrow().edit, pos, self.fps())
    }

    /// Shows whether that's at the playhead.
    pub fn show_insert_at_playhead(&self, on: bool) {
        self.ui.set_insert_at_playhead(on);
    }

    /// Hides the editor while an agent records more onto its recording.
    pub fn hide_for_take(&self) {
        self.control().pause();
        let _ = self.ui.hide();
    }

    /// Back from recording more: the recording, as saved with the take,
    /// replaces the one shown, the take is a clip at `place` (as the
    /// recorder put it), selected, with the playhead at its start; what
    /// there was to undo still is.
    pub fn take_added(&self, place: Option<Micros>) {
        let project = match Project::load(&self.dir) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("could not reload {}: {e}", self.dir.display());
                return self.show();
            }
        };
        self.forget_undone_lines();
        let old_duration = self.project.borrow().duration_us;
        let clip = project
            .edit
            .ranges()
            .iter()
            .copied()
            .find(|r| r.0 >= old_duration);
        if let Some(clip) = clip {
            let markers: Vec<Marker> = {
                let old = self.project.borrow();
                project
                    .markers
                    .iter()
                    .filter(|m| m.at_us >= old_duration && !old.markers.contains(m))
                    .cloned()
                    .collect()
            };
            // What was added before stays: it can't be taken out from
            // under the take, nor put back where the take now is.
            self.undo
                .borrow_mut()
                .retain(|s| !matches!(s, Step::Added(_)));
            if self
                .redo
                .borrow()
                .iter()
                .any(|s| matches!(s, Step::TakenOut(..)))
            {
                tracing::info!("recorded more: an addition undone can't be redone");
                self.redo.borrow_mut().clear();
            }
            let recorded_end = self.project.borrow().recorded_end();
            for steps in [&self.undo, &self.redo] {
                add_take_to_steps(&mut steps.borrow_mut(), recorded_end, clip, &markers, place);
            }
        }
        *self.project.borrow_mut() = project;
        self.reload_media();
        if let Some(clip) = clip {
            self.select_from(clip.0);
        }
        self.show();
    }

    fn wire(&self, weak: Weak<EditorWindow>) {
        let ui = &self.ui;
        macro_rules! on {
            ($setter:ident, |$e:ident $(, $arg:ident)*| $body:expr) => {{
                let w = weak.clone();
                ui.$setter(move |$($arg),*| {
                    if let Some($e) = w.upgrade() {
                        $body
                    }
                });
            }};
        }
        on!(on_toggle_play, |e| e.control().toggle());
        on!(on_seek, |e, f| {
            let t = e.source_at(f);
            e.control().seek(t);
        });
        on!(on_selection_changed, |e, _a, _b| e.show_selection());
        on!(on_set_in, |e| {
            let p = e.position_fraction();
            e.ui.set_sel_start(p);
            if e.ui.get_sel_end() <= p {
                e.ui.set_sel_end((p + 0.05).min(1.0));
            }
            e.show_selection();
        });
        on!(on_set_out, |e| {
            let p = e.position_fraction();
            if e.ui.get_sel_start() < 0.0 || e.ui.get_sel_start() >= p {
                e.ui.set_sel_start((p - 0.05).max(0.0));
            }
            e.ui.set_sel_end(p);
            e.show_selection();
        });
        on!(on_delete_selection, |e| {
            if let Some((a, b)) = e.selection() {
                let pieces = e.layout().kept_pieces(a, b);
                e.apply(|edit| edit.delete(&pieces));
            }
        });
        on!(on_remove_pauses, |e| e.remove_pauses());
        on!(on_record_more, |e| e.record_more());
        on!(on_open_voiceover, |e| e.open_voiceover());
        on!(on_close_voiceover, |e| e.close_voiceover());
        on!(on_vo_devices_changed, |e| e.vo_devices_changed());
        on!(on_start_voiceover, |e| e.start_voiceover());
        on!(on_stop_voiceover, |e| e.stop_voiceover());
        on!(on_cancel_voiceover, |e| e.cancel_voiceover());
        on!(on_delete_voiceover, |e, i| {
            if let Ok(i) = usize::try_from(i) {
                e.change_voiceovers(|v| {
                    if i < v.len() {
                        v.remove(i);
                    }
                });
            }
        });
        on!(on_seek_voice_bar, |e, i| {
            // By its source time: a fraction of the timeline may round to
            // just before its clip, which is another.
            let bar = usize::try_from(i)
                .ok()
                .and_then(|i| voice_bars(&e.project.borrow()).into_iter().nth(i));
            if let Some(bar) = bar {
                e.control().seek(bar.source);
            }
        });
        on!(on_voiceover_sound, |e, i, x, done| {
            if done && let Ok(i) = usize::try_from(i) {
                e.change_voiceovers(|v| {
                    if let Some(v) = v.get_mut(i) {
                        v.clip_sound = f64::from(x).clamp(0.0, 1.0);
                    }
                });
            }
        });
        on!(on_open_add_menu, |e| e.open_add_menu());
        on!(on_add_recent, |e, i| {
            let dir = usize::try_from(i)
                .ok()
                .and_then(|i| e.recent.borrow().get(i).cloned());
            if let Some(dir) = dir {
                let _ = e.add_videos(vec![dir], e.chosen_place(), None);
            }
        });
        on!(on_add_files, |e| e.choose_files_soon(false));
        on!(on_add_recording, |e| e.choose_files_soon(true));
        on!(on_insert_place_chosen, |_e, at_playhead| app()
            .set_insert_at_playhead(at_playhead));
        {
            // A drop of several files comes as one event each: add them
            // together once they're in.
            use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
            let (w, dropped) = (weak.clone(), self.dropped.clone());
            ui.window().on_winit_window_event(move |_, event| {
                if let winit::event::WindowEvent::DroppedFile(path) = event {
                    let first = dropped.borrow().is_empty();
                    dropped.borrow_mut().push(path.clone());
                    if first {
                        // Where the playhead is now, if it's playing.
                        let place = w.upgrade().and_then(|e| e.chosen_place());
                        let (w, dropped) = (w.clone(), dropped.clone());
                        Timer::single_shot(Duration::from_millis(100), move || {
                            let paths = std::mem::take(&mut *dropped.borrow_mut());
                            if let Some(e) = w.upgrade() {
                                let _ = e.add_videos(paths, place, None);
                            }
                        });
                    }
                    return EventResult::PreventDefault;
                }
                EventResult::Propagate
            });
        }
        on!(on_trim_to_selection, |e| {
            if let Some((a, b)) = e.selection() {
                let pieces = e.layout().kept_pieces(a, b);
                e.apply(|edit| edit.keep_only(pieces));
            }
        });
        on!(on_restore, |e| {
            let whole = e.project.borrow().restored();
            e.apply(|edit| *edit = whole);
        });
        on!(on_undo, |e| e.undo_redo(true));
        on!(on_redo, |e| e.undo_redo(false));
        on!(on_step, |e, frames| {
            let to = e.stepped(frames);
            e.control().seek(to);
        });
        on!(on_preview, |e, index, f, end| {
            // The frame it will show once let go.
            let index = index as usize;
            let Some(t) = e.clip_edge_time(index, end, f) else {
                return;
            };
            if let Some((edit, at, shown)) = e.clip_edge_moved(index, end, t) {
                let stopped = if end { t > at } else { t < at };
                e.show_image_drag(index, &edit, stopped);
                // Never what's blurred in an image without its blur.
                if !e.project.borrow().stills().is_empty() {
                    let blurs = e.project.borrow().carried_blurs(&edit);
                    e.control().set_blurs(blurs);
                }
                e.control().preview(shown);
            }
        });
        on!(on_cut_at_playhead, |e| e.cut_at_playhead());
        on!(on_bring_back, |e, index| {
            let edit = usize::try_from(index)
                .ok()
                .and_then(|i| bring_back_shown(&e.project.borrow(), i));
            if let Some(edit) = edit {
                e.apply(|e| *e = edit);
            }
        });
        on!(on_move_clip, |e, from, to| {
            if let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) {
                e.ui.set_active_edge(-1);
                e.apply(|edit| edit.move_clip(from, to));
            }
        });
        on!(on_select_clip, |e, index| {
            let span = usize::try_from(index)
                .ok()
                .and_then(|i| e.layout().clip_span(i));
            if let Some((a, b)) = span {
                e.select(a, b);
            }
        });
        let w = weak.clone();
        ui.on_clip_slot(move |f| {
            w.upgrade().map_or(0, |e| {
                let layout = e.layout();
                let at = f64::from(f) * layout.duration() as f64;
                // Before the first clip whose middle is past the pointer,
                // counting what was removed next to it, which moves with it.
                let n = e.project.borrow().edit.ranges().len();
                (0..n)
                    .find(|&i| {
                        layout
                            .block_span(i)
                            .is_some_and(|(a, b)| (a + b) as f64 / 2.0 > at)
                    })
                    .unwrap_or(n) as i32
            })
        });
        // Back from a preview, which may be inside a cut, to a kept frame.
        on!(on_drag_ended, |e| {
            e.show_blurs_as_saved();
            let pos = e.player.borrow().position();
            e.control().seek(pos);
        });
        on!(on_clip_edge_moved, |e, index, end, f| {
            let index = index as usize;
            if let Some(t) = e.clip_edge_time(index, end, f) {
                e.move_clip_edge(index, end, t, false);
            }
        });
        on!(on_nudge_edge, |e, frames, repeat| {
            let Some((index, end, at)) = e.picked_edge() else {
                return;
            };
            let Some(&clip) = e.project.borrow().edit.ranges().get(index) else {
                return;
            };
            let to = e.frames_from(at, frames);
            // Nudging shrinks a clip to a frame at least, never away.
            if (end && to <= clip.0) || (!end && to >= clip.1) {
                return;
            }
            // Held down, the nudges of one edge are one step to undo.
            let edit = e.project.borrow().edit.clone();
            let again = repeat && e.nudged.borrow().as_ref() == Some(&(edit, end, at));
            e.move_clip_edge(index, end, to, again);
            let nudged = e
                .picked_edge()
                .map(|(_, end, t)| (e.project.borrow().edit.clone(), end, t));
            *e.nudged.borrow_mut() = nudged;
        });
        on!(on_bubble_changed, |e| {
            {
                let mut p = e.project.borrow_mut();
                let o = &mut p.camera_overlay;
                o.visible = e.ui.get_bubble_visible();
                o.shape = if e.ui.get_bubble_shape() == 0 {
                    BubbleShape::Circle
                } else {
                    BubbleShape::RoundedRect
                };
                o.x = f64::from(e.ui.get_bubble_x());
                o.y = f64::from(e.ui.get_bubble_y());
                o.size = f64::from(e.ui.get_bubble_size());
                o.mirror = e.ui.get_bubble_mirror();
            }
            e.save();
        });
        on!(on_tool_chosen, |e| {
            let app = app();
            let mut settings = app.settings.borrow_mut();
            settings.editor_tool = e.ui.get_tool();
            settings.save();
        });
        on!(on_panel_changed, |e| {
            let app = app();
            let mut settings = app.settings.borrow_mut();
            settings.editor_panel_width = e.ui.get_panel_width();
            settings.save();
        });
        on!(on_dismiss_notice, |e| {
            e.ui.set_add_error("".into());
            e.ui.set_export_status("".into());
        });
        on!(on_speed_changed, |e| {
            let speed = f64::from(e.ui.get_speed()).clamp(
                visor_core::project::MIN_SPEED,
                visor_core::project::MAX_SPEED,
            );
            e.project.borrow_mut().speed = speed;
            e.control().set_speed(speed);
            e.save();
            e.refresh_edit_ui();
        });
        on!(on_clip_speed_changed, |e, speed| {
            e.set_clip_speed(Speed::nearest(f64::from(speed)));
        });
        on!(on_add_marker, |e| e.add_marker());
        on!(on_rename_marker, |e, i, text| e
            .rename_marker(i as usize, &text));
        on!(on_delete_marker, |e, i| e.delete_marker(i as usize));
        on!(on_add_blur, |e| e.add_blur());
        on!(on_pick_blur, |e, i| e.pick_blur(i));
        on!(on_delete_blur, |e, i| e.delete_blur(i as usize));
        on!(on_blur_to_selection, |e, i| e.blur_to_selection(i as usize));
        on!(on_blur_moved, |e, done| e.blur_moved(done));
        on!(on_blur_edge_dragged, |e, end, f| {
            if let Some((blurs, shown)) = e.blur_edge_moved(end, e.blur_edge_at(end, f)) {
                e.control().set_blurs(blurs);
                e.control().preview(shown);
            }
        });
        on!(on_blur_edge_moved, |e, end, f| {
            e.move_blur_edge(end, e.blur_edge_at(end, f), false);
        });
        on!(on_show_blur_edge, |e, end| e.show_blur_edge(end));
        on!(on_nudge_blur_edge, |e, frames, repeat| {
            let Some(at) = e.picked_blur_edge(e.ui.get_blur_edge() == 1) else {
                return;
            };
            let end = e.ui.get_blur_edge() == 1;
            // Held down, the nudges of one edge are one step to undo.
            let again =
                repeat && e.blur_nudged.borrow().as_ref() == Some(&e.project.borrow().blurs);
            e.move_blur_edge(end, e.frames_from(at, frames), again);
            *e.blur_nudged.borrow_mut() = Some(e.project.borrow().blurs.clone());
        });
        on!(on_title_edited, |e, title| e.rename(&title));
        on!(on_set_thumbnail, |e| {
            let position = e.player.borrow().position();
            let frame = kept_frame(&e.project.borrow().edit, position);
            e.project.borrow_mut().thumbnail_us = Some(frame);
            e.save();
            e.refresh_edit_ui();
        });
        on!(on_reset_thumbnail, |e| {
            e.project.borrow_mut().thumbnail_us = None;
            e.save();
            e.refresh_edit_ui();
        });
        on!(on_save_thumbnail, |e| e.save_thumbnail());
        on!(on_export, |e| e.start_export());
        on!(on_cancel_export, |e| {
            if e.export_after.take().is_some() {
                e.ui.set_exporting(false);
                e.ui.set_export_status("Export cancelled".into());
                e.cancel_transcribing();
            }
            if let Some(job) = &*e.export.borrow() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        });
        on!(on_reveal_export, |e| {
            if let Some(path) = &*e.last_export.borrow() {
                platform::reveal(path);
            }
        });
        on!(on_reveal_project, |e| platform::reveal(
            &e.dir.join(visor_core::project::PROJECT_FILE)
        ));
        on!(on_open_export, |e| {
            if let Some(path) = &*e.last_export.borrow() {
                platform::open_file(path);
            }
        });
        on!(on_copy_export, |e| {
            if let Some(path) = &*e.last_export.borrow() {
                e.ui.set_copied(platform::copy_file(path));
            }
        });
        on!(on_done, |e| {
            e.closing();
            let _ = e.ui.hide();
        });

        let w = weak.clone();
        ui.window().on_close_requested(move || {
            if let Some(e) = w.upgrade() {
                e.closing();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    /// Stops work for a window that is being hidden, then lets the app drop it.
    fn closing(&self) {
        self.cancel_voiceover();
        self.stop_work();
        self.remove_unused_added_files();
        let (dir, jobs) = (self.dir.clone(), self.jobs.clone());
        // Drop the window (and its player threads) after this callback.
        slint::Timer::single_shot(Duration::ZERO, move || app().editor_closed(&dir, jobs));
    }

    /// Cancels an export and stops playback. Returns the background jobs,
    /// which may take a moment to wind down.
    pub fn stop_work(&self) -> Jobs {
        if let Some(job) = &mut *self.export.borrow_mut() {
            job.cancel.store(true, Ordering::Relaxed);
            if let Some(reply) = job.reply.take() {
                reply(Err(
                    "The editor was closed, which cancelled the export.".into()
                ));
            }
        }
        if let Some(cancel) = self.pauses_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        // A line being corrected is kept, as when clicking elsewhere.
        self.finish_correcting();
        self.stop_transcribing();
        if let Some(job) = self.adding.take() {
            job.cancel.store(true, Ordering::SeqCst);
            // Copied, but not added yet: it never will be.
            if let Some(Ok(prepared)) = job.result.lock().unwrap().take() {
                for name in prepared.files() {
                    let _ = std::fs::remove_file(self.dir.join(name));
                }
            }
            self.ui.set_adding(false);
            if let Some(reply) = job.reply {
                reply(Err("The editor was closed before it was added.".into()));
            }
        }
        self.control().pause();
        self.jobs.clone()
    }

    /// The player, for changing it: restarts the UI timer so the change
    /// shows up.
    fn control(&self) -> RefMut<'_, Player> {
        self.idle_ticks.set(0);
        if !self.timer.running() {
            self.timer.restart();
        }
        self.player.borrow_mut()
    }

    pub fn duration(&self) -> Micros {
        self.project.borrow().duration_us.max(1)
    }

    /// Adds a marker at the playhead, in time order, ready to be named.
    /// Its index is `new-marker`, for the UI to put the keyboard in its name.
    fn add_marker(&self) {
        let at = self.player.borrow().position();
        let index = self
            .project
            .borrow()
            .markers
            .partition_point(|m| m.at_us <= at);
        self.change_markers(|markers| {
            let text = String::new();
            markers.insert(index, Marker { at_us: at, text });
        });
        self.ui.set_tool(MARKERS);
        self.ui.set_new_marker(index as i32);
    }

    fn delete_marker(&self, index: usize) {
        if index < self.project.borrow().markers.len() {
            self.change_markers(|markers| {
                markers.remove(index);
            });
        }
    }

    /// Changes the markers as one step to undo.
    fn change_markers(&self, change: impl FnOnce(&mut Vec<Marker>)) {
        let before = self.project.borrow().markers.clone();
        change(&mut self.project.borrow_mut().markers);
        self.undo.borrow_mut().push(Step::Markers(before));
        self.redo.borrow_mut().clear();
        self.save();
        self.refresh_edit_ui();
    }

    /// Names a marker as it's typed (not a step to undo), updating its row
    /// in place: rebuilding the list would take the keyboard away.
    fn rename_marker(&self, index: usize, typed: &str) {
        let text = typed.trim();
        match self.project.borrow_mut().markers.get_mut(index) {
            Some(m) => m.text = text.to_string(),
            None => return,
        }
        self.save();
        let rows = self.ui.get_markers();
        if let Some(mut row) = rows.row_data(index) {
            row.label = marker_label(&row.time, text).into();
            row.text = typed.into();
            rows.set_row_data(index, row);
        }
    }

    /// Blurs an area during the selection, or the whole video without one,
    /// and shows its box to place it.
    fn add_blur(&self) {
        let duration = self.project.borrow().duration_us;
        // One for each part of the recording the selection plays, as moved
        // clips can make it several.
        let pieces = self.selection_pieces();
        let pieces = if pieces.is_empty() {
            vec![visor_core::Range(0, duration)]
        } else {
            pieces
        };
        let index = self.project.borrow().blurs.len();
        self.change_blurs(|blurs| {
            for p in pieces {
                blurs.push(Blur {
                    start_us: p.0,
                    end_us: p.1,
                    x: 0.35,
                    y: 0.4,
                    width: 0.3,
                    height: 0.2,
                });
            }
        });
        self.ui.set_tool(BLUR);
        self.pick_blur(index as i32);
    }

    /// Shows a blur's box on the video, at a moment it covers, to move and
    /// resize it; -1 hides it.
    fn pick_blur(&self, index: i32) {
        let blur = usize::try_from(index)
            .ok()
            .and_then(|i| self.project.borrow().blurs.get(i).cloned());
        self.ui.set_blur_edge(-1);
        let Some(blur) = blur else {
            self.ui.set_picked_blur(-1);
            return;
        };
        self.ui.set_picked_blur(index);
        self.show_blur_box(&blur);
        if !blur.covers(self.player.borrow().position()) {
            self.control().seek(blur.start_us);
        }
    }

    fn show_blur_box(&self, blur: &Blur) {
        self.ui.set_blur_x(blur.x as f32);
        self.ui.set_blur_y(blur.y as f32);
        self.ui.set_blur_w(blur.width as f32);
        self.ui.set_blur_h(blur.height as f32);
    }

    fn delete_blur(&self, index: usize) {
        if index >= self.project.borrow().blurs.len() {
            return;
        }
        let picked = self.ui.get_picked_blur();
        self.ui.set_picked_blur(match usize::try_from(picked) {
            Ok(p) if p == index => -1,
            Ok(p) if p > index => picked - 1,
            _ => picked,
        });
        self.change_blurs(|blurs| {
            blurs.remove(index);
        });
    }

    /// Makes a blur cover the selection instead: one blur for each part of
    /// the recording it plays, as moved clips can make it several.
    fn blur_to_selection(&self, index: usize) {
        let pieces = self.selection_pieces();
        let Some(blur) = self.project.borrow().blurs.get(index).cloned() else {
            return;
        };
        if pieces.is_empty() {
            return;
        }
        self.change_blurs(|blurs| {
            blurs.splice(index..=index, blur_over(&blur, &pieces));
        });
    }

    /// The picked blur's box moved: the preview follows as it's dragged,
    /// and letting go makes it a step to undo.
    fn blur_moved(&self, done: bool) {
        let Ok(index) = usize::try_from(self.ui.get_picked_blur()) else {
            return;
        };
        let mut blurs = self.project.borrow().blurs.clone();
        let Some(blur) = blurs.get_mut(index) else {
            return;
        };
        // Only what moved: the box comes back from the UI less precise, and
        // a click that moves nothing shouldn't be a step to undo.
        let set = |v: &mut f64, ui: f32| {
            if *v as f32 != ui {
                *v = f64::from(ui);
            }
        };
        set(&mut blur.x, self.ui.get_blur_x());
        set(&mut blur.y, self.ui.get_blur_y());
        set(&mut blur.width, self.ui.get_blur_w());
        set(&mut blur.height, self.ui.get_blur_h());
        if done {
            self.change_blurs(|all| *all = blurs);
        } else {
            self.control().set_blurs(blurs);
        }
    }

    /// Where the picked blur's start (or `end`) is.
    fn picked_blur_edge(&self, end: bool) -> Option<Micros> {
        let index = usize::try_from(self.ui.get_picked_blur()).ok()?;
        let project = self.project.borrow();
        let blur = project.blurs.get(index)?;
        Some(if end { blur.end_us } else { blur.start_us })
    }

    /// The blurs with the picked one's start (or `end`) moved to `t`,
    /// keeping it a frame long at least, and the frame to show for that
    /// edge: the first or the last it blurs (the one up just before it
    /// ends; see `Blur::covers_frame`).
    fn blur_edge_moved(&self, end: bool, t: Micros) -> Option<(Vec<Blur>, Micros)> {
        let index = usize::try_from(self.ui.get_picked_blur()).ok()?;
        let mut blurs = self.project.borrow().blurs.clone();
        let d = self.duration();
        let blur = blurs.get_mut(index)?;
        let shown = if end {
            blur.end_us = t.max(self.frames_from(blur.start_us, 1)).min(d);
            blur.end_us.saturating_sub(1).max(blur.start_us)
        } else {
            blur.start_us = t.min(self.frames_from(blur.end_us, -1));
            blur.start_us
        };
        Some((blurs, shown))
    }

    /// Moves the picked blur's start (or `end`) to `t` and shows the frame
    /// by it (see `blur_edge_moved`). `merge` makes it part of the last
    /// step to undo.
    fn move_blur_edge(&self, end: bool, t: Micros, merge: bool) {
        let Some((blurs, shown)) = self.blur_edge_moved(end, t) else {
            return;
        };
        let steps = self.undo.borrow().len();
        // Unchanged, after a drag's preview of another place: as it was.
        self.control().set_blurs(blurs.clone());
        self.change_blurs(|all| *all = blurs);
        if merge && self.undo.borrow().len() > steps {
            self.undo.borrow_mut().pop();
        }
        self.control().preview(shown);
    }

    /// Shows the frame by the picked blur's start (or `end`) as it is.
    fn show_blur_edge(&self, end: bool) {
        let Some(at) = self.picked_blur_edge(end) else {
            return;
        };
        if let Some((_, shown)) = self.blur_edge_moved(end, at) {
            self.control()
                .set_blurs(self.project.borrow().blurs.clone());
            self.control().preview(shown);
        }
    }

    /// Changes the blurs as one step to undo.
    fn change_blurs(&self, change: impl FnOnce(&mut Vec<Blur>)) {
        let before = self.project.borrow().blurs.clone();
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        self.undo.borrow_mut().push(Step::Blurs(before));
        self.redo.borrow_mut().clear();
        self.set_blurs(after);
    }

    fn set_blurs(&self, blurs: Vec<Blur>) {
        self.project.borrow_mut().blurs = blurs.clone();
        self.control().set_blurs(blurs);
        self.save();
        self.refresh_edit_ui();
    }

    /// The timeline: the whole recording, clip by clip, with what was
    /// removed next to the clip it would come back at.
    fn layout(&self) -> Layout {
        let p = self.project.borrow();
        Layout::of(&p)
    }

    /// Where on the timeline (0..1) source time `t` is.
    fn timeline_pos(&self, t: Micros) -> f32 {
        let layout = self.layout();
        (layout.display(t) as f64 / layout.duration().max(1) as f64) as f32
    }

    fn position_fraction(&self) -> f32 {
        self.timeline_pos(self.player.borrow().position())
    }

    /// Timeline position `f` (0..1) in timeline time.
    fn display_at(&self, f: f32) -> Micros {
        (f64::from(f.clamp(0.0, 1.0)) * self.layout().duration() as f64) as Micros
    }

    /// Selects timeline time `[a, b)`.
    fn select(&self, a: Micros, b: Micros) {
        let d = self.layout().duration().max(1) as f64;
        self.ui.set_sel_start((a as f64 / d) as f32);
        self.ui.set_sel_end((b as f64 / d) as f32);
        self.show_selection();
    }

    /// Shows how long the selection is, and the speed of the clip it is.
    fn show_selection(&self) {
        self.ui.set_kept_label(self.kept_label().into());
        let clip = selected_clip(&self.layout(), self.selection());
        let project = self.project.borrow();
        self.ui.set_speed_clip(clip.map_or(-1, |i| i as i32));
        let speed = clip.map_or(1.0, |i| project.edit.clip_speed(i).value());
        self.ui.set_clip_speed(speed as f32);
        let whole = project.speed();
        self.ui.set_clip_speed_label(
            if clip.is_some() && speed != 1.0 && (whole - 1.0).abs() > 1e-6 {
                format!(
                    "Plays at {} with the whole video's",
                    speed_name(speed * whole)
                )
            } else {
                String::new()
            }
            .into(),
        );
    }

    /// Plays the selected clip at `speed`, as one step to undo. It stays
    /// selected.
    fn set_clip_speed(&self, speed: Speed) {
        let Some(index) = selected_clip(&self.layout(), self.selection()) else {
            return;
        };
        self.apply(|edit| {
            edit.set_clip_speed(index, speed);
        });
        if let Some((a, b)) = self.layout().clip_span(index) {
            self.select(a, b);
        }
    }

    /// The source time that plays at timeline position `f` (0..1), or
    /// next after it if that was removed.
    fn source_at(&self, f: f32) -> Micros {
        self.layout().playing_at(self.display_at(f))
    }

    /// Where a blur's start (or `end`) dragged to timeline position `f`
    /// goes in the recording, at the nearest frame. An end goes after the
    /// frame just before it on the timeline, which may be the last of a
    /// clip that some other part of the recording follows.
    fn blur_edge_at(&self, end: bool, f: f32) -> Micros {
        let layout = self.layout();
        let d = self.display_at(f);
        let t = if end {
            layout.source(d.saturating_sub(1)).0 + 1
        } else {
            layout.source(d).0
        };
        self.frame_time(self.frames_at(t as f64).round())
    }

    /// The selection in timeline time, if any.
    /// Within half a frame of a clip's edge, it's that edge: no flash of
    /// the next clip is left by deleting, nor kept by a trim.
    fn selection(&self) -> Option<(Micros, Micros)> {
        let (a, b) = (self.ui.get_sel_start(), self.ui.get_sel_end());
        (a >= 0.0 && b > a).then(|| {
            let half_frame = (500_000.0 / self.fps()) as Micros;
            let layout = self.layout();
            let at = |f: f32| snap_to_clip_edge(&layout, self.display_at(f), half_frame);
            (at(a), at(b))
        })
    }

    /// The parts of the recording the selection plays, in order, those of
    /// clips split but not moved apart joined.
    fn selection_pieces(&self) -> Vec<visor_core::Range> {
        self.selection()
            .map(|(a, b)| EditList::joined(self.layout().kept_pieces(a, b)))
            .unwrap_or_default()
    }

    /// Where ← → (`frames` frames) takes the playhead: frame by frame in
    /// its clip, and on into the clip that plays before or after it.
    fn stepped(&self, frames: i32) -> Micros {
        let pos = self.player.borrow().position();
        let to = self.frames_from(pos, frames);
        let edit = &self.project.borrow().edit;
        edit.step_from(pos, to as i64 - pos as i64)
    }

    /// Splits the clip under the playhead there, at the nearest frame.
    fn cut_at_playhead(&self) {
        let pos = self.player.borrow().position();
        let t = self.frame_time(self.frames_at(pos as f64).round());
        self.apply(|edit| {
            edit.split(t);
        });
    }

    /// The screen recording's frame rate.
    fn fps(&self) -> f64 {
        let fps = self
            .project
            .borrow()
            .tracks
            .screen
            .as_ref()
            .and_then(|t| t.fps);
        f64::from(fps.unwrap_or(30).max(1))
    }

    /// How many frames into the recording `t` is.
    fn frames_at(&self, t: f64) -> f64 {
        t * self.fps() / 1_000_000.0
    }

    /// When frame `n` starts, on the exact grid so it doesn't drift.
    fn frame_time(&self, n: f64) -> Micros {
        (n.max(0.0) * 1_000_000.0 / self.fps()).round() as Micros
    }

    /// `frames` frames on from `t`, from frame to frame even when `t` is
    /// between frames.
    fn frames_from(&self, t: Micros, frames: i32) -> Micros {
        let at = self.frames_at(t as f64);
        let from = if frames > 0 {
            (at + 0.01).floor()
        } else {
            (at - 0.01).ceil()
        };
        self.frame_time(from + f64::from(frames))
    }

    /// The source time clip `index`'s start (or `end`) goes to, dragged to
    /// timeline position `f`: as far along the recording as it moved on
    /// the timeline, at the nearest frame.
    fn clip_edge_time(&self, index: usize, end: bool, f: f32) -> Option<Micros> {
        let layout = self.layout();
        let at = (f64::from(f) * layout.duration() as f64) as i64;
        let t = clip_edge_source(&self.project.borrow().edit, &layout, index, end, at)? as f64;
        Some(self.frame_time(self.frames_at(t).round()))
    }

    /// The edit with one edge of a clip moved to `t` (see
    /// `Project::with_clip_edge_moved`), where the edge then is, and the
    /// frame to show for it: the clip's first, or its last.
    fn clip_edge_moved(
        &self,
        index: usize,
        end: bool,
        t: Micros,
    ) -> Option<(EditList, Micros, Micros)> {
        let (current, bounds) = {
            let p = self.project.borrow();
            (p.edit.clone(), p.edge_bounds(index, end)?)
        };
        let r = *current.ranges().get(index)?;
        // Less than a frame from another clip's part of the recording (or
        // how far it can go), or from its own other edge, would leave a
        // flash frame: take it all, or none of it.
        let others = current
            .ranges()
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != index);
        let mut t = t;
        let near = |a, b| under_a_frame(a, b, self.fps());
        if end {
            let next = others.map(|(_, o)| o.0).filter(|&s| s >= r.1).min();
            let next = next.unwrap_or(bounds.1).min(bounds.1);
            if t < next && near(t, next) {
                t = next;
            } else if near(t, r.0) {
                t = r.0;
            }
        } else {
            let prev = others.map(|(_, o)| o.1).filter(|&e| e <= r.0).max();
            let prev = prev.unwrap_or(0).max(bounds.0);
            if t > prev && near(t, prev) {
                t = prev;
            } else if near(t, r.1) {
                t = r.1;
            }
        }
        let edit = self.project.borrow().with_clip_edge_moved(index, end, t)?;
        // Where the edge ended up, and the frame by it, in its clip.
        let shown = match edit.ranges().get(index) {
            Some(c) if edit.ranges().len() == current.ranges().len() => {
                t = if end { c.1 } else { c.0 };
                if end {
                    self.frames_from(c.1, -1).max(c.0)
                } else {
                    c.0
                }
            }
            // Gone: where the video goes on.
            _ => edit
                .ranges()
                .get(index)
                .or(edit.ranges().last())
                .map_or(0, |c| c.0),
        };
        Some((edit, t, shown))
    }

    /// Says how long an image will show with its edge dragged (`edit`): its
    /// picture doesn't change, so nothing else would. `stopped`: the edge
    /// can't go as far as it's dragged.
    fn show_image_drag(&self, index: usize, edit: &EditList, stopped: bool) {
        let p = self.project.borrow();
        let clip = p.edit.ranges().get(index);
        if clip.and_then(|c| p.still_at(c.0)).is_none() {
            return;
        }
        let gone = edit.ranges().len() < p.edit.ranges().len();
        let label = match edit.ranges().get(index) {
            Some(c) if !gone => {
                let plays = edit.clip_speed(index).played(c.len());
                util::clock_tenths((plays as f64 / p.speed()).round() as Micros)
            }
            _ => "Deleted".to_string(),
        };
        self.ui.set_drag_label(label.into());
        self.ui.set_drag_furthest(stopped);
    }

    /// Moves one edge of a clip to `t` and shows the frame by it (see
    /// `clip_edge_moved`). `merge` makes it part of the last step to undo.
    fn move_clip_edge(&self, index: usize, end: bool, t: Micros, merge: bool) {
        let steps = self.undo.borrow().len();
        let moved = self.clip_edge_moved(index, end, t);
        if let Some((edit, _, _)) = &moved {
            self.apply(|e| *e = edit.clone());
        }
        // Not moved: back from the drag's preview to where it was.
        let Some((_, t, shown)) = moved.filter(|(edit, ..)| self.project.borrow().edit == *edit)
        else {
            self.show_blurs_as_saved();
            let pos = self.player.borrow().position();
            self.control().seek(pos);
            return;
        };
        if merge && self.undo.borrow().len() > steps {
            merge_edit_steps(&mut self.undo.borrow_mut());
        }
        // Still picked where it now is, unless its clip went away.
        self.pick_edge(Some((end, t)));
        self.control().seek(shown);
    }

    /// The clip edge picked for nudging: its clip's index, whether it's
    /// the end, and where it is in the recording.
    fn picked_edge(&self) -> Option<(usize, bool, Micros)> {
        let edge = usize::try_from(self.ui.get_active_edge()).ok()?;
        let (index, end) = (edge / 2, edge % 2 == 1);
        let clip = *self.project.borrow().edit.ranges().get(index)?;
        Some((index, end, if end { clip.1 } else { clip.0 }))
    }

    /// Picks the clip edge at source time `t` (an end, or a start), if a
    /// clip has one there.
    fn pick_edge(&self, edge: Option<(bool, Micros)>) {
        let index = edge.and_then(|(end, t)| {
            let i = self
                .project
                .borrow()
                .edit
                .ranges()
                .iter()
                .position(|c| if end { c.1 == t } else { c.0 == t })?;
            i32::try_from(i * 2 + usize::from(end)).ok()
        });
        self.ui.set_active_edge(index.unwrap_or(-1));
    }

    /// The project as edited here.
    pub fn project(&self) -> Project {
        self.project.borrow().clone()
    }

    /// Sets an agent's edit as if it were made here, so it shows at once
    /// and the user can undo it. Fails if it couldn't be saved.
    pub fn apply_agent_edit(&self, edit: EditList) -> Result<Project, String> {
        self.save_error.borrow_mut().take();
        self.apply(|e| *e = edit);
        match self.save_error.borrow_mut().take() {
            Some(e) => Err(format!(
                "The change shows in the editor but couldn't be saved: {e}"
            )),
            None => Ok(self.project()),
        }
    }

    /// The project after an agent's change, or why it couldn't be saved.
    fn agent_saved(&self) -> Result<Project, String> {
        match self.save_error.borrow_mut().take() {
            Some(e) => Err(format!(
                "The change shows in the editor but couldn't be saved: {e}"
            )),
            None => Ok(self.project()),
        }
    }

    /// Sets an agent's markers as one step the user can undo.
    pub fn apply_agent_markers(&self, markers: Vec<Marker>) -> Result<Project, String> {
        self.save_error.borrow_mut().take();
        self.change_markers(|m| *m = markers);
        self.agent_saved()
    }

    /// Sets an agent's blurs as one step the user can undo.
    pub fn apply_agent_blurs(&self, blurs: Vec<Blur>) -> Result<Project, String> {
        self.save_error.borrow_mut().take();
        self.ui.set_picked_blur(-1);
        self.ui.set_blur_edge(-1);
        self.change_blurs(|b| *b = blurs);
        self.agent_saved()
    }

    /// Sets an agent's voiceovers (one deleted) as one step to undo.
    pub fn apply_agent_voiceovers(&self, v: Vec<visor_core::Voiceover>) -> Result<Project, String> {
        self.save_error.borrow_mut().take();
        self.change_voiceovers(|all| *all = v);
        self.agent_saved()
    }

    /// Takes an agent's name, speed, thumbnail and camera bubble from
    /// `after`, as the user's own controls set them (not steps to undo).
    pub fn apply_agent_looks(&self, after: &Project) -> Result<Project, String> {
        self.save_error.borrow_mut().take();
        if after.title != self.project.borrow().title {
            self.rename(&after.title);
        }
        let speed = after.speed();
        self.ui.set_speed(speed as f32);
        let o = after.camera_overlay.clone();
        self.ui.set_bubble_visible(o.visible);
        self.ui
            .set_bubble_shape(if o.shape == BubbleShape::Circle { 0 } else { 1 });
        self.ui.set_bubble_x(o.x as f32);
        self.ui.set_bubble_y(o.y as f32);
        self.ui.set_bubble_size(o.size as f32);
        self.ui.set_bubble_mirror(o.mirror);
        {
            let mut p = self.project.borrow_mut();
            p.speed = speed;
            p.thumbnail_us = after.thumbnail_us;
            p.camera_overlay = o;
        }
        self.control().set_speed(speed);
        self.save();
        self.refresh_edit_ui();
        self.agent_saved()
    }

    /// Changes the edit as one step to undo. Returns whether it changed.
    fn apply(&self, change: impl FnOnce(&mut EditList)) -> bool {
        let before = self.project.borrow().edit.clone();
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return false;
        }
        if after.duration() == 0 {
            self.ui
                .set_kept_label("That would remove everything; nothing changed.".into());
            return false;
        }
        let blurs = self.project.borrow().carried_blurs(&after);
        let step = edit_step(&self.project.borrow(), &blurs);
        self.undo.borrow_mut().push(step);
        self.redo.borrow_mut().clear();
        self.project.borrow_mut().blurs = blurs;
        self.set_edit(after);
        self.ui.set_sel_start(-1.0);
        self.ui.set_sel_end(-1.0);
        true
    }

    fn undo_redo(&self, undo: bool) {
        self.finish_correcting();
        let (from, to) = if undo {
            (&self.undo, &self.redo)
        } else {
            (&self.redo, &self.undo)
        };
        let Some(step) = from.borrow_mut().pop() else {
            return;
        };
        match step {
            Step::Edit(edit) => {
                to.borrow_mut()
                    .push(Step::Edit(self.project.borrow().edit.clone()));
                self.set_edit(edit);
            }
            Step::EditAndBlurs(edit, blurs) => {
                let step = edit_step(&self.project.borrow(), &blurs);
                to.borrow_mut().push(step);
                self.project.borrow_mut().blurs = blurs;
                self.set_edit(edit);
            }
            Step::Markers(markers) => {
                let now = std::mem::replace(&mut self.project.borrow_mut().markers, markers);
                to.borrow_mut().push(Step::Markers(now));
                self.save();
                self.refresh_edit_ui();
            }
            Step::Blurs(blurs) => {
                let now = self.project.borrow().blurs.clone();
                // A blur added or deleted renumbers the others: keep the
                // picked one picked, if it's still there as it was.
                if blurs.len() != now.len() {
                    let picked = usize::try_from(self.ui.get_picked_blur())
                        .ok()
                        .and_then(|i| now.get(i))
                        .and_then(|p| blurs.iter().position(|b| b == p));
                    self.ui.set_picked_blur(picked.map_or(-1, |i| i as i32));
                    self.ui.set_blur_edge(-1);
                }
                to.borrow_mut().push(Step::Blurs(now));
                self.set_blurs(blurs);
            }
            Step::Voiceovers(v) => {
                let now = std::mem::replace(&mut self.project.borrow_mut().voiceovers, v);
                to.borrow_mut().push(Step::Voiceovers(now));
                self.save();
                self.reload_keeping_place();
            }
            Step::Line(voice, start, text, edited) => {
                if let Some(back) = self.set_line_text(voice, start, text, edited) {
                    to.borrow_mut().push(back);
                    self.ui.set_can_undo(!self.undo.borrow().is_empty());
                    self.ui.set_can_redo(!self.redo.borrow().is_empty());
                }
            }
            Step::Added(Added {
                at,
                place,
                before,
                steps_before,
            }) => {
                let part = {
                    let mut p = self.project.borrow_mut();
                    let part = p.take_addition(at);
                    // With the clip it cut whole again.
                    p.edit = before;
                    part
                };
                strip_from_steps(&mut self.undo.borrow_mut(), at, steps_before);
                // What's being copied in to go inside it goes where it was.
                if let Some(job) = self.adding.borrow_mut().as_mut()
                    && job.place.is_some_and(|t| t >= at)
                {
                    job.place = place;
                }
                self.redo.borrow_mut().push(Step::TakenOut(at, place, part));
                self.addition_changed();
            }
            Step::TakenOut(at, place, part) => {
                let before = self.project.borrow().edit.clone();
                {
                    let mut p = self.project.borrow_mut();
                    if p.duration_us != at {
                        tracing::warn!("putting back an addition at {at}, not {}", p.duration_us);
                    }
                    p.add_at(part.clone(), place);
                }
                let steps_before = add_to_steps(&mut self.undo.borrow_mut(), at, &part, place);
                self.undo.borrow_mut().push(Step::Added(Added {
                    at,
                    place,
                    before,
                    steps_before,
                }));
                self.addition_changed();
                self.select_from(at);
            }
        }
    }

    /// After adding or taking out recordings or videos: the recording is
    /// saved, and played and shown as it now is.
    fn addition_changed(&self) {
        self.save();
        self.ui.set_sel_start(-1.0);
        self.ui.set_sel_end(-1.0);
        self.pick_edge(None);
        self.ui.set_picked_blur(-1);
        self.ui.set_blur_edge(-1);
        self.reload_media();
    }

    /// Reopens the player and previews over the recording as it now is
    /// (its length or files changed).
    fn reload_media(&self) {
        let project = self.project.borrow().clone();
        match Player::open(&self.dir, &project, (1920, 1200), 360) {
            Ok(player) => *self.player.borrow_mut() = player,
            Err(e) => tracing::error!("could not reopen the player: {e:#}"),
        }
        self.ui.set_has_camera(project.has_track(TrackKind::Camera));
        self.ui.set_has_audio(project.has_sound());
        *self.nudged.borrow_mut() = None;
        self.refresh_edit_ui();
        self.load_previews();
        // The new player shows nothing until told where.
        let at = kept_frame(&project.edit, 0);
        self.control().seek(at);
    }

    /// Selects the first clip (as they play) from source time `at` on, and
    /// puts the playhead at its start.
    fn select_from(&self, at: Micros) {
        let (index, start) = {
            let p = self.project.borrow();
            match p.edit.ranges().iter().position(|r| r.0 >= at) {
                Some(i) => (i, p.edit.ranges()[i].0),
                None => return,
            }
        };
        if let Some((a, b)) = self.layout().clip_span(index) {
            self.select(a, b);
        }
        self.control().seek(start);
    }

    /// Adds Visor recordings (folders), video files and images, to play
    /// just before source time `place` does (wherever that moment is once they're in),
    /// or last: they're copied in the background, then added as one step
    /// to undo. `reply`
    /// hears where each landed in source time, or why none was added.
    /// Refused at once (with why) while exporting, finding pauses, adding or
    /// recording a voiceover (a drop can come at any time).
    pub fn add_videos(
        &self,
        paths: Vec<PathBuf>,
        place: Option<Micros>,
        reply: Option<AddReply>,
    ) -> Result<(), String> {
        let refused = if paths.is_empty() {
            Some("Nothing to add.")
        } else if self.export.borrow().is_some() || self.export_after.get().is_some() {
            Some("Wait for the export to finish, then add it.")
        } else if self.ui.get_finding_pauses() {
            Some("Wait for Remove pauses to finish, then add it.")
        } else if self.adding.borrow().is_some() {
            Some("Still adding the last one.")
        } else if self.voiceover_active() {
            Some("Finish the voiceover, then add it.")
        } else {
            None
        };
        if let Some(why) = refused {
            self.ui.set_add_error(why.into());
            return Err(why.to_string());
        }
        let job = AddJob {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(AtomicU32::new(0)),
            place,
            result: Arc::new(Mutex::new(None)),
            reply,
        };
        let (cancel, progress, result) =
            (job.cancel.clone(), job.progress.clone(), job.result.clone());
        let dir = self.dir.clone();
        let project = self.project();
        let guard = self.jobs.start();
        app().copy_started(&dir);
        std::thread::spawn(move || {
            let _guard = guard;
            let r = visor_media::import::prepare(&dir, &project, &paths).and_then(|prepared| {
                prepared.copy(
                    &dir,
                    &mut |p| progress.store((p as f32).to_bits(), Ordering::Relaxed),
                    &cancel,
                )?;
                Ok(prepared)
            });
            {
                // Under the lock `stop_work` takes the result with, after
                // setting `cancel`: a copy closed on is removed here or there.
                let mut result = result.lock().unwrap();
                match r {
                    Ok(prepared) if cancel.load(Ordering::SeqCst) => {
                        for name in prepared.files() {
                            let _ = std::fs::remove_file(dir.join(name));
                        }
                        *result = Some(Err(anyhow::anyhow!("cancelled")));
                    }
                    r => *result = Some(r),
                }
            }
            post(move |app| {
                app.copy_finished(&dir);
            });
        });
        self.ui.set_add_error("".into());
        self.ui.set_adding(true);
        self.ui.set_adding_label("Adding…".into());
        *self.adding.borrow_mut() = Some(job);
        // The UI timer polls the copy.
        drop(self.control());
        Ok(())
    }

    fn poll_adding(&self) {
        let finished = {
            let job = self.adding.borrow();
            let Some(job) = job.as_ref() else { return };
            let p = f32::from_bits(job.progress.load(Ordering::Relaxed));
            self.ui
                .set_adding_label(format!("Adding… {:.0}%", p * 100.0).into());
            job.result.lock().unwrap().take()
        };
        let Some(result) = finished else { return };
        let job = self.adding.borrow_mut().take().expect("job present");
        self.ui.set_adding(false);
        let outcome = match result {
            Ok(prepared) => Ok(self.apply_addition(prepared, job.place)),
            Err(e) => {
                let why = format!("{e:#}");
                tracing::warn!("adding failed: {why}");
                if !job.cancel.load(Ordering::Relaxed) {
                    self.ui
                        .set_add_error(format!("Couldn't add it: {why}").into());
                }
                Err(why)
            }
        };
        if let Some(reply) = job.reply {
            reply(outcome.map(|starts| (self.project(), starts)));
        }
    }

    /// Adds what was copied in (for an agent, while the editor wasn't
    /// open), as one step to undo; returns where each starts.
    pub fn add_prepared(
        &self,
        prepared: visor_media::import::Prepared,
        place: Option<Micros>,
    ) -> Vec<Micros> {
        self.apply_addition(prepared, place)
    }

    /// Adds what was copied in, to play just before source time `place`
    /// does or last, as one step to undo; returns where each starts in
    /// source time.
    fn apply_addition(
        &self,
        prepared: visor_media::import::Prepared,
        place: Option<Micros>,
    ) -> Vec<Micros> {
        self.forget_undone_lines();
        let (at, before) = {
            let p = self.project.borrow();
            (p.duration_us, p.edit.clone())
        };
        self.added_files
            .borrow_mut()
            .extend(prepared.files().map(String::from));
        let starts = self.project.borrow_mut().add_all(prepared.additions, place);
        let part = self.project.borrow().clone().take_addition(at);
        let steps_before = add_to_steps(&mut self.undo.borrow_mut(), at, &part, place);
        self.undo.borrow_mut().push(Step::Added(Added {
            at,
            place,
            before,
            steps_before,
        }));
        self.redo.borrow_mut().clear();
        self.addition_changed();
        self.select_from(at);
        starts
    }

    /// Deletes the files copied in for additions that the recording no
    /// longer has (undone, or never finished).
    fn remove_unused_added_files(&self) {
        let project = self.project.borrow();
        let mut used: std::collections::HashSet<&str> = std::iter::once(&project.tracks)
            .chain(project.takes.iter().map(|t| &t.tracks))
            .flat_map(|t| [&t.screen, &t.camera, &t.mic, &t.system])
            .flatten()
            .map(|t| t.file.as_str())
            .collect();
        for v in &project.voiceovers {
            used.extend(v.files());
        }
        for name in self.added_files.borrow_mut().drain(..) {
            // Voiceovers' files may still be read by a job that outlives
            // the editor: `App::tidy_voiceovers` deletes them once it's done.
            if visor_core::project::is_voiceover_file(&name) {
                continue;
            }
            if !used.contains(name.as_str()) {
                let path = self.dir.join(&name);
                if let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!("could not remove {}: {e}", path.display());
                }
            }
        }
    }

    /// Opens the *Add video…* menu: fills in the recent recordings.
    fn open_add_menu(&self) {
        let here = std::fs::canonicalize(&self.dir).ok();
        let recent: Vec<(String, PathBuf)> = app()
            .recent()
            .into_iter()
            .filter(|(_, d)| std::fs::canonicalize(d).ok() != here)
            .filter(|(_, d)| !visor_media::recover::is_interrupted(d))
            .collect();
        let names: Vec<slint::SharedString> =
            recent.iter().map(|(t, _)| t.as_str().into()).collect();
        self.ui
            .set_recent_recordings(ModelRc::new(VecModel::from(names)));
        *self.recent.borrow_mut() = recent.into_iter().map(|(_, d)| d).collect();
    }

    /// [`choose_files`](Self::choose_files) once the menu it was picked
    /// from has closed.
    fn choose_files_soon(&self, recordings: bool) {
        let dir = self.dir.clone();
        post(move |app| {
            if let Some(editor) = app.editor_for(&dir) {
                editor.choose_files(recordings);
            }
        });
    }

    fn choose_files(&self, recordings: bool) {
        self.control().pause();
        let dialog = rfd::FileDialog::new();
        let picked = if recordings {
            dialog
                .set_title("Choose a Visor recording")
                .set_directory(app().settings.borrow().save_dir.clone())
                .pick_folders()
        } else {
            dialog
                .set_title("Choose videos or images")
                .add_filter(
                    "Videos and images",
                    &visor_media::import::addable_extensions(),
                )
                .pick_files()
        };
        if let Some(paths) = picked {
            let _ = self.add_videos(paths, self.chosen_place(), None);
        }
    }

    fn set_edit(&self, edit: EditList) {
        // The clips may be renumbered: keep the picked edge by where it is,
        // and end a drag, whose clip may now be another. The timeline
        // changes under the selection: it goes.
        let picked = self.picked_edge().map(|(_, end, t)| (end, t));
        self.project.borrow_mut().edit = edit.clone();
        self.pick_edge(picked);
        self.ui.set_drag_clip(-1);
        self.ui.set_moving_clip(-1);
        self.ui.set_sel_start(-1.0);
        self.ui.set_sel_end(-1.0);
        self.control().set_edit(edit);
        self.show_blurs_as_saved();
        self.save();
        self.refresh_edit_ui();
    }

    /// Shows the project's blurs in the preview: they may have changed with
    /// the edit, or gone on over an image whose edge was being dragged.
    fn show_blurs_as_saved(&self) {
        let project = self.project.borrow();
        if !project.stills().is_empty() {
            self.control().set_blurs(project.blurs.clone());
        }
    }

    fn save(&self) {
        if let Err(e) = self.project.borrow().save(&self.dir) {
            tracing::error!("saving project.json failed: {e}");
            *self.save_error.borrow_mut() = Some(e.to_string());
        }
        // Undoing can take out something that was transcribed, or put it back.
        let _ = self.save_transcript();
    }

    fn refresh_edit_ui(&self) {
        self.show_transcript();
        self.show_voiceovers();
        self.show_voice_bars();
        let project = self.project.borrow();
        let edit = &project.edit;
        // The timeline shows the whole recording, clip after clip, each
        // with what was removed next to it.
        let layout = Layout::of(&project);
        let d = layout.duration().max(1) as f64;
        let stills = project.stills();
        let still_index = |t: Micros| {
            let i = stills.iter().position(|s| (s.0..s.1).contains(&t));
            i.map_or(-1, |i| i as i32)
        };
        self.ui.set_image_step((IMAGE_STEP as f64 / d) as f32);
        let pos = |t: Micros| (layout.display(t) as f64 / d) as f32;
        let frac = |t: Micros| (t as f64 / d) as f32;
        // The footage's pictures and sound wave are drawn as wide as all
        // of it would be at a clip's speed, for the clip to show its part.
        let footage = project.footage_len().max(1) as f64;
        let of_footage = |t: Micros| (project.footage_time(t) as f64 / footage) as f32;
        let width_at = |speed: Speed| (footage / speed.value() / d) as f32;
        let clips: Vec<Clip> = (0..edit.ranges().len())
            .filter_map(|i| {
                let (a, b) = layout.clip_span(i)?;
                let (ba, bb) = layout.block_span(i)?;
                Some(Clip {
                    start: frac(a),
                    end: frac(b),
                    block_start: frac(ba),
                    block_end: frac(bb),
                    src_start: of_footage(edit.ranges()[i].0),
                    content_width: width_at(edit.clip_speed(i)),
                    speed: match edit.clip_speed(i) {
                        Speed::NORMAL => "".into(),
                        speed => speed_name(speed.value()).into(),
                    },
                    still: still_index(edit.ranges()[i].0),
                    // As long as it lasts in the video, after speed.
                    label: util::clock_tenths(((b - a) as f64 / project.speed()).round() as Micros)
                        .into(),
                })
            })
            .collect();
        self.ui.set_clips(ModelRc::new(VecModel::from(clips)));
        let removed: Vec<Gone> = layout
            .segments()
            .iter()
            .filter(|s| !s.kept)
            .map(|s| {
                let len = (s.width() as f64 / project.speed()).round() as Micros;
                Gone {
                    start: frac(s.at),
                    end: frac(s.end()),
                    src_start: of_footage(s.range.0),
                    content_width: width_at(s.speed),
                    still: still_index(s.range.0),
                    clip: s.clip as i32,
                    label: format!("{} deleted", util::clock_tenths(len)).into(),
                }
            })
            .collect();
        self.ui.set_removed(ModelRc::new(VecModel::from(removed)));
        // Times in the video, where they play.
        let ticks: Vec<Tick> = ruler_ticks(project.output_duration())
            .into_iter()
            .filter_map(|t| {
                let src = edit.to_source((t as f64 * project.speed()).round() as Micros)?;
                Some(Tick {
                    pos: pos(src),
                    label: util::clock(t).into(),
                })
            })
            .collect();
        self.ui.set_ticks(ModelRc::new(VecModel::from(ticks)));
        // Marked where they were recorded, at the time the clock shows there.
        let markers: Vec<MarkerMark> = project
            .markers
            .iter()
            .map(|m| {
                let time = util::clock(project.output_time(m.at_us));
                MarkerMark {
                    pos: pos(m.at_us),
                    label: marker_label(&time, &m.text).into(),
                    time: time.into(),
                    text: m.text.clone().into(),
                }
            })
            .collect();
        // Changed in place where the rows stay the same, so a name being
        // typed keeps the keyboard.
        let rows = self.ui.get_markers();
        match rows.as_any().downcast_ref::<VecModel<MarkerMark>>() {
            Some(model) if model.row_count() == markers.len() => {
                for (i, row) in markers.into_iter().enumerate() {
                    if model
                        .row_data(i)
                        .is_none_or(|r| r.label != row.label || r.pos != row.pos)
                    {
                        model.set_row_data(i, row);
                    }
                }
            }
            _ => self.ui.set_markers(ModelRc::new(VecModel::from(markers))),
        }
        // Blurs: where each starts and ends on the timeline, if it does
        // there, and the parts of it that play; and the picked one's box
        // where it now is.
        let blurs: Vec<BlurRow> = project
            .blurs
            .iter()
            .map(|b| {
                let last = b.end_us.saturating_sub(1).max(b.start_us);
                BlurRow {
                    start: pos(b.start_us),
                    end: frac(layout.display(last) + 1),
                    time: blur_label(&project, b).into(),
                }
            })
            .collect();
        self.ui.set_blurs(ModelRc::new(VecModel::from(blurs)));
        let mut bands = Vec::new();
        for (i, b) in project.blurs.iter().enumerate() {
            for seg in layout.segments().iter().filter(|s| s.kept) {
                let r = seg.range;
                let (s, e) = (b.start_us.max(r.0), b.end_us.min(r.1));
                if e > s {
                    bands.push(BlurBand {
                        blur: i as i32,
                        start: frac(seg.display(s)),
                        end: frac(seg.display(e)),
                    });
                }
            }
        }
        self.ui.set_blur_bands(ModelRc::new(VecModel::from(bands)));
        match usize::try_from(self.ui.get_picked_blur()) {
            Ok(i) if i < project.blurs.len() => self.show_blur_box(&project.blurs[i]),
            _ => {
                self.ui.set_picked_blur(-1);
                self.ui.set_blur_edge(-1);
            }
        }
        self.ui.set_can_undo(!self.undo.borrow().is_empty());
        self.ui.set_can_redo(!self.redo.borrow().is_empty());
        self.ui.set_edited(project.is_cut());
        let kept = project.edit.duration();
        let speed_label = if (project.speed() - 1.0).abs() < 1e-6 {
            format!("Normal speed, {}", util::clock(kept))
        } else {
            format!(
                "Exports at {} instead of {}",
                util::clock(project.output_duration()),
                util::clock(kept)
            )
        };
        self.ui.set_speed_label(speed_label.into());
        let thumbnail = visor_media::export::thumbnail_time(&project);
        let chosen = project.thumbnail_us == Some(thumbnail);
        self.ui
            .set_thumbnail_pos(if chosen { pos(thumbnail) } else { -1.0 });
        self.ui.set_thumbnail_label(
            if chosen {
                format!(
                    "Frame at {}",
                    util::clock_tenths(project.output_time(thumbnail))
                )
            } else {
                "First frame".to_string()
            }
            .into(),
        );
        drop(project);
        self.show_selection();
    }

    fn kept_label(&self) -> String {
        let p = self.project.borrow();
        let kept = p.edit.kept();
        let mut label = if kept == p.recorded_len() {
            format!("Full recording, {}", util::clock(kept))
        } else {
            format!(
                "Keeping {} of {}",
                util::clock(kept),
                util::clock(p.recorded_len())
            )
        };
        let clips = p.edit.ranges().len();
        if clips > 1 {
            label.push_str(&format!(" in {clips} clips"));
        }
        if self.selection().is_some() {
            // As long as it plays, as the clips' own labels say.
            let pieces = self.selection_pieces();
            let plays: Micros = pieces.iter().map(|&r| p.edit.played(r)).sum();
            let plays = (plays as f64 / p.speed()).round() as Micros;
            label.push_str(&format!(" · Selected {}", util::clock_tenths(plays)));
        }
        label
    }

    fn tick(&self) {
        let frames = self.player.borrow_mut().take_frames();
        if let Some((screen, camera)) = frames {
            if let Some(f) = screen {
                self.ui.set_screen(util::preview_image(&f));
            }
            if let Some(f) = camera {
                self.ui.set_camera(util::preview_image(&f));
            }
            self.ui
                .set_camera_shown(self.player.borrow().camera_shown());
        }
        let (pos, playing) = {
            let p = self.player.borrow();
            (p.position(), p.is_playing())
        };
        self.ui.set_playing(playing);
        self.ui.set_position(self.timeline_pos(pos));
        self.show_playing_line(pos);
        // Times as they will be in the export, after cuts and speed.
        let label = {
            let p = self.project.borrow();
            format!(
                "{} / {}",
                util::clock_tenths(p.output_time(pos)),
                util::clock_tenths(p.output_duration())
            )
        };
        self.ui.set_time_label(label.into());
        self.poll_export();
        self.poll_adding();

        let idle = self.player.borrow().is_idle()
            && self.export.borrow().is_none()
            && self.adding.borrow().is_none();
        self.idle_ticks
            .set(if idle { self.idle_ticks.get() + 1 } else { 0 });
        if self.idle_ticks.get() >= IDLE_TICKS {
            self.timer.stop();
        }
    }

    fn load_previews(&self) {
        let project = self.project.borrow();
        // Of what was recorded; images show their own picture.
        let duration = project.footage_len();
        let screen = project
            .has_track(TrackKind::Screen)
            .then(|| project.footage_parts(TrackKind::Screen));
        self.load_image_previews(&project);
        let audio: Vec<_> = [TrackKind::Mic, TrackKind::System, TrackKind::Voice]
            .into_iter()
            .filter(|&k| project.has_track(k))
            .map(|k| project.footage_parts(k))
            .collect();
        let dir = self.dir.clone();
        // Separate threads: thumbnails come from the screen track alone and
        // shouldn't wait for every audio track to be decoded.
        let weak = self.ui.as_weak();
        if !audio.is_empty() {
            let (weak, dir) = (weak.clone(), dir.clone());
            std::thread::spawn(move || {
                match visor_media::preview::waveform(&dir, &audio, duration, WAVE_BUCKETS) {
                    Ok(peaks) => {
                        let path = util::wave_path(&peaks);
                        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_wave_path(path.into()));
                    }
                    Err(e) => tracing::warn!("waveform failed: {e:#}"),
                }
            });
        }
        if let Some(screen) = screen {
            std::thread::spawn(move || {
                match visor_media::preview::thumbnails(&dir, &screen, duration, THUMBNAILS, 64) {
                    Ok(thumbs) => {
                        let thumbs: Vec<_> = thumbs.iter().map(|(_, f)| thumb_pixels(f)).collect();
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            let n = thumbs.len().max(1) as f32;
                            let model: Vec<Thumb> = thumbs
                                .into_iter()
                                .enumerate()
                                .map(|(i, buf)| Thumb {
                                    image: slint::Image::from_rgba8(buf),
                                    start: i as f32 / n,
                                    end: (i + 1) as f32 / n,
                                })
                                .collect();
                            ui.set_thumbs(ModelRc::new(VecModel::from(model)));
                        });
                    }
                    Err(e) => tracing::warn!("thumbnails failed: {e:#}"),
                }
            });
        }
    }

    /// Loads the pictures that images' clips show on the timeline.
    fn load_image_previews(&self, project: &Project) {
        let times: Vec<Micros> = project.stills().iter().map(|s| s.0).collect();
        if times.is_empty() {
            return self.ui.set_still_thumbs(ModelRc::default());
        }
        let parts = project.parts(TrackKind::Screen);
        let (dir, weak) = (self.dir.clone(), self.ui.as_weak());
        std::thread::spawn(move || {
            match visor_media::preview::thumbnails_at(&dir, &parts, &times, 64) {
                Ok(thumbs) => {
                    let pixels: Vec<_> = thumbs.iter().map(|(_, f)| thumb_pixels(f)).collect();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let images: Vec<slint::Image> =
                            pixels.into_iter().map(slint::Image::from_rgba8).collect();
                        ui.set_still_thumbs(ModelRc::new(VecModel::from(images)));
                    });
                }
                Err(e) => tracing::warn!("images' thumbnails failed: {e:#}"),
            }
        });
    }

    fn start_export(&self) {
        let choice = ExportChoice {
            format: self.ui.get_export_format(),
            size: self.ui.get_export_resolution(),
            reduce_noise: self.ui.get_export_denoise(),
            even_volume: self.ui.get_export_normalize(),
            subtitles: self.ui.get_export_subtitles(),
        };
        // The next editor starts with these choices.
        {
            let app = app();
            let mut settings = app.settings.borrow_mut();
            settings.export_format = choice.format;
            settings.export_resolution = choice.size;
            settings.export_denoise = choice.reduce_noise;
            settings.export_normalize = choice.even_volume;
            settings.export_subtitles = choice.subtitles;
            settings.save();
        }
        self.ui.set_add_error("".into());
        if self.export_after.get().is_some() || self.voiceover_active() {
            return;
        }
        // Also for one being made again, which replaces these lines.
        let waits = choice.waits_for_transcript(&self.project.borrow(), &self.transcript.borrow())
            || (choice.subtitles && choice.format != 3 && self.transcript_is_coming());
        if waits {
            self.export_once_transcribed(choice);
        } else if let Err(e) = self.export_with(choice, None) {
            self.ui.set_export_done(false);
            self.ui.set_export_status(e.into());
        }
    }

    /// The file an export is being written to, if one is.
    pub fn exporting_to(&self) -> Option<PathBuf> {
        self.export.borrow().as_ref().map(|j| j.out.clone())
    }

    /// Exports for an agent, here, so the user sees it and can cancel it;
    /// `reply` hears where it was written. Refused while exporting already,
    /// or adding videos (it would leave them out).
    pub fn agent_export(&self, choice: ExportChoice, reply: ExportReply) -> Result<(), String> {
        if self.export.borrow().is_some() || self.export_after.get().is_some() {
            return Err("The editor is already exporting it; try again once that's done.".into());
        }
        if self.adding.borrow().is_some() {
            return Err("Videos are being added to it; export once that's done.".into());
        }
        if self.voiceover_active() {
            return Err(
                "The user is recording a voiceover in it; export once they're done.".into(),
            );
        }
        self.export_with(choice, Some(reply))
    }

    fn export_with(&self, choice: ExportChoice, reply: Option<ExportReply>) -> Result<(), String> {
        // While adding, the export would leave out what's being added.
        if self.export.borrow().is_some() || self.adding.borrow().is_some() {
            return Err("Busy".into());
        }
        self.finish_correcting();
        self.control().pause();
        let (options, _) = choice.options();
        let project = self.project.borrow().clone();
        let srt = choice.srt(&project, &self.transcript.borrow());
        let out = export_path(
            &self.dir,
            &project,
            options.format.extension(),
            srt.is_some(),
        )
        .map_err(|e| format!("Export failed: {e}"))?;
        let job = ExportJob {
            out: out.clone(),
            reply,
            choice,
            subtitles: srt.is_some(),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(AtomicU32::new(0)),
            result: Arc::new(Mutex::new(None)),
        };
        let (cancel, progress, result) =
            (job.cancel.clone(), job.progress.clone(), job.result.clone());
        let dir = self.dir.clone();
        let guard = self.jobs.start();
        std::thread::spawn(move || {
            let _guard = guard;
            let r = visor_media::export(
                &dir,
                &project,
                &out,
                &options,
                &mut |p| progress.store(p.to_bits(), Ordering::Relaxed),
                &cancel,
            )
            .and_then(|()| match &srt {
                Some(srt) => crate::app::speech::write_subtitles(&out, srt),
                None => Ok(()),
            });
            *result.lock().unwrap() = Some(r);
        });
        self.ui.set_exporting(true);
        self.ui.set_export_done(false);
        self.ui.set_export_card(false);
        self.ui.set_copied(false);
        self.ui.set_export_progress(0.0);
        self.ui.set_export_status("Exporting… 0%".into());
        *self.export.borrow_mut() = Some(job);
        Ok(())
    }

    /// The recording's `exports` folder, created if needed.
    fn exports_dir(&self) -> anyhow::Result<PathBuf> {
        exports_dir(&self.dir)
    }

    /// Writes the thumbnail to the exports folder as a JPEG and shows it.
    fn save_thumbnail(&self) {
        if self.ui.get_saving_thumbnail() {
            return;
        }
        let project = self.project.borrow().clone();
        let out = match self.exports_dir() {
            Ok(dir) => unique_path(
                &dir,
                &format!("{} thumbnail", sanitize(&project.title)),
                "jpg",
            ),
            Err(e) => {
                self.ui
                    .set_thumbnail_error(format!("Saving the image failed: {e}").into());
                return;
            }
        };
        self.ui.set_thumbnail_error("".into());
        self.ui.set_saving_thumbnail(true);
        let dir = self.dir.clone();
        let weak = self.ui.as_weak();
        let guard = self.jobs.start();
        std::thread::spawn(move || {
            let result = visor_media::export::save_thumbnail(&dir, &project, &out);
            drop(guard);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_saving_thumbnail(false);
                match result {
                    Ok(()) => platform::reveal(&out),
                    Err(e) => {
                        tracing::error!("saving the thumbnail failed: {e:#}");
                        ui.set_thumbnail_error(format!("Saving the image failed: {e:#}").into());
                    }
                }
            });
        });
    }

    /// Looks for dead time (see `visor_media::dead_time`) off the UI
    /// thread, then cuts it all as one step to undo.
    fn remove_pauses(&self) {
        if self.ui.get_finding_pauses() || self.adding.borrow().is_some() {
            return;
        }
        self.ui.set_finding_pauses(true);
        let project = self.project.borrow().clone();
        let dir = self.dir.clone();
        let guard = self.jobs.start();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.pauses_cancel.borrow_mut() = Some(cancel.clone());
        std::thread::spawn(move || {
            let found = dead_time::find(&dir, &project, dead_time::MIN_LEN, &cancel)
                .map_err(|e| format!("{e:#}"));
            drop(guard);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(editor) = app().editor_for(&dir) {
                    editor.pauses_found(found);
                }
            });
        });
    }

    fn pauses_found(&self, found: Result<Vec<visor_core::Range>, String>) {
        // Not this window's: it was closed, and opened again since.
        if !self.ui.get_finding_pauses() {
            return;
        }
        self.ui.set_finding_pauses(false);
        self.pauses_cancel.take();
        let message = match found {
            Err(e) => {
                tracing::error!("looking for pauses failed: {e}");
                format!("Couldn't look for pauses: {e}")
            }
            Ok(pauses) if pauses.is_empty() => format!(
                "No pauses of {} seconds or more to cut.",
                dead_time::MIN_LEN / 1_000_000
            ),
            Ok(pauses) => {
                let mut edit = self.project.borrow().edit.clone();
                // How long they play, at their clips' speeds.
                let total: Micros = pauses.iter().map(|&p| edit.played(p)).sum();
                for p in &pauses {
                    edit.cut(p.0, p.1);
                }
                if !self.apply(|e| *e = edit) {
                    "Nothing happens in what's kept, so nothing was removed.".into()
                } else {
                    format!(
                        "Removed {} pause{}, {} in all. ⌘Z undoes it.",
                        pauses.len(),
                        if pauses.len() == 1 { "" } else { "s" },
                        util::clock_tenths(total)
                    )
                }
            }
        };
        self.ui.set_kept_label(message.into());
    }

    fn poll_export(&self) {
        let finished = {
            let job = self.export.borrow();
            let Some(job) = job.as_ref() else { return };
            let p = f32::from_bits(job.progress.load(Ordering::Relaxed));
            self.ui.set_export_progress(p);
            self.ui
                .set_export_status(format!("Exporting… {:.0}%", p * 100.0).into());
            job.result.lock().unwrap().take()
        };
        let Some(result) = finished else { return };
        let mut job = self.export.borrow_mut().take().expect("job present");
        self.ui.set_exporting(false);
        if let Some(reply) = job.reply.take() {
            reply(match &result {
                Ok(()) => Ok(job.out.clone()),
                Err(_) if job.cancel.load(Ordering::Relaxed) => {
                    Err("The export was cancelled in the editor.".into())
                }
                Err(e) => Err(format!("The export failed: {e:#}")),
            });
        }
        match result {
            Ok(()) => {
                let name = job
                    .out
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                // What it was made with (an agent's choices too, which the
                // pickers don't show).
                let has_audio = self.project.borrow().has_sound();
                let mut detail: Vec<String> = job
                    .choice
                    .summary(has_audio)
                    .into_iter()
                    .map(String::from)
                    .collect();
                if let Ok(meta) = std::fs::metadata(&job.out) {
                    detail.push(util::file_size(meta.len()));
                }
                detail.push(util::clock(self.project.borrow().output_duration()));
                if job.subtitles {
                    detail.push("Subtitle file".into());
                } else if job.choice.subtitles && job.choice.format != 3 && has_audio {
                    detail.push("No subtitles: no one was heard".into());
                }
                self.ui.set_export_done(true);
                self.ui.set_export_status(format!("Saved {name}").into());
                self.ui.set_export_name(name.into());
                self.ui.set_export_detail(detail.join(" · ").into());
                self.ui.set_copied(false);
                self.ui.set_export_card(true);
                *self.last_export.borrow_mut() = Some(job.out);
            }
            Err(e) if job.cancel.load(Ordering::Relaxed) => {
                tracing::info!("export cancelled: {e:#}");
                self.ui.set_export_done(false);
                self.ui.set_export_status("Export cancelled".into());
            }
            Err(e) => {
                tracing::error!("export failed: {e:#}");
                self.ui.set_export_done(false);
                self.ui
                    .set_export_status(format!("Export failed: {e:#}").into());
            }
        }
    }
}

impl EditorWindow {
    fn weak_self(&self) -> Weak<EditorWindow> {
        self.me.clone()
    }

    /// The timeline's lane of voiceovers.
    fn show_voice_bars(&self) {
        let p = self.project.borrow();
        let d = Layout::of(&p).duration().max(1);
        let frac = |t: Micros| (t as f64 / d as f64) as f32;
        let bars = voice_bars(&p);
        let rows = bars.iter().map(|b| b.row + 1).max().unwrap_or(1);
        let bars: Vec<crate::VoiceBar> = bars
            .into_iter()
            .map(|b| {
                let v = &p.voiceovers[b.voiceover];
                let covered = b.covered.iter().map(|&(start, end)| crate::Span {
                    start: frac(start),
                    end: frac(end),
                });
                crate::VoiceBar {
                    voiceover: b.voiceover as i32,
                    clip: b.clip as i32,
                    start: frac(b.start),
                    end: frac(b.end),
                    row: b.row as i32,
                    voice: v.voice.is_some(),
                    camera: v.camera.is_some(),
                    covered: ModelRc::new(covered.collect::<VecModel<_>>()),
                }
            })
            .collect();
        self.ui.set_voice_rows(rows as i32);
        self.ui.set_voice_bars(ModelRc::new(VecModel::from(bars)));
    }

    /// The *Voice* tab's rows.
    fn show_voiceovers(&self) {
        let rows: Vec<crate::VoiceoverRow> = {
            let p = self.project.borrow();
            let layout = Layout::of(&p);
            p.voiceovers
                .iter()
                .map(|v| crate::VoiceoverRow {
                    label: voiceover_label(&p, v).into(),
                    pos: voiceover_plays(&p, v).map_or(-1.0, |(source, ..)| {
                        (layout.display(source) as f64 / layout.duration().max(1) as f64) as f32
                    }),
                    sound: v.clip_sound as f32,
                })
                .collect()
        };
        // One added, deleted or undone may leave the others renumbered.
        if self.ui.get_voiceovers().row_count() != rows.len() {
            self.ui.set_picked_voiceover(-1);
        }
        self.ui.set_voiceovers(ModelRc::new(VecModel::from(rows)));
    }

    /// Changes the voiceovers as one step to undo.
    fn change_voiceovers(&self, change: impl FnOnce(&mut Vec<visor_core::Voiceover>)) {
        let before = self.project.borrow().voiceovers.clone();
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        self.undo.borrow_mut().push(Step::Voiceovers(before));
        self.redo.borrow_mut().clear();
        self.project.borrow_mut().voiceovers = after;
        self.save();
        self.reload_keeping_place();
    }

    /// Reopens the media for changed voiceovers, the playhead where it was
    /// (the recording's length hasn't changed).
    fn reload_keeping_place(&self) {
        let at = self.player.borrow().position();
        self.reload_media();
        self.control().seek(at);
    }

    /// What a voiceover would cover now: the selection's kept part, else
    /// from the playhead to the end. Its start, length and description.
    fn voiceover_stretch(&self) -> Option<(Micros, Micros, String)> {
        let p = self.project.borrow();
        let clock = |source: Micros| util::clock(p.output_time(source));
        if let Some((a, b)) = self.selection() {
            let pieces = self.layout().kept_pieces(a, b);
            if let Some(first) = pieces.first() {
                let len: Micros = pieces.iter().map(|&r| p.edit.played(r)).sum();
                let end = p.output_time(first.0) + (len as f64 / p.speed()) as Micros;
                return Some((
                    first.0,
                    len,
                    format!(
                        "Over the selection, {}–{}",
                        clock(first.0),
                        util::clock(end)
                    ),
                ));
            }
        }
        let (from, len) = from_playhead(&p.edit, self.player.borrow().position())?;
        Some((from, len, format!("From {} to the end", clock(from))))
    }

    fn open_voiceover(&self) {
        if self.is_busy() {
            return;
        }
        let Some((from, len, span)) = self.voiceover_stretch() else {
            return;
        };
        self.control().pause();
        let mics = visor_capture::mic::list();
        let cameras = visor_capture::camera::list();
        let choice = crate::settings::VoiceoverDevices::current(&app().settings.borrow());
        let (last_mic, last_camera) = (choice.mic.clone(), choice.camera.clone());
        let index = |id: &Option<String>, ids: Vec<&str>| {
            id.as_deref()
                .and_then(|id| ids.iter().position(|i| *i == id))
                .unwrap_or(0) as i32
        };
        self.ui.set_vo_mics(ModelRc::new(VecModel::from(
            mics.iter()
                .map(|m| m.name.as_str().into())
                .collect::<Vec<slint::SharedString>>(),
        )));
        self.ui.set_vo_cameras(ModelRc::new(VecModel::from(
            cameras
                .iter()
                .map(|c| c.name.as_str().into())
                .collect::<Vec<slint::SharedString>>(),
        )));
        self.ui.set_vo_mic(index(
            &last_mic,
            mics.iter().map(|m| m.id.as_str()).collect(),
        ));
        self.ui.set_vo_camera(index(
            &last_camera,
            cameras.iter().map(|c| c.id.as_str()).collect(),
        ));
        self.ui.set_vo_voice(choice.voice && !mics.is_empty());
        self.ui
            .set_vo_cam_on(choice.camera_on && !cameras.is_empty());
        self.ui.set_vo_span(span.into());
        self.ui.set_vo_note("".into());
        self.ui.set_vo_has_preview(false);
        *self.vo.borrow_mut() = Some(Vo {
            mics,
            cameras,
            mic: None,
            camera: None,
            preview: None,
            camera_opening: None,
            camera_rx: None,
            from,
            len,
            recorder: None,
            timer: Timer::default(),
            countdown: 0,
        });
        self.vo_devices_changed();
        self.ui.set_vo_panel(true);
        // The level meter and camera preview.
        let weak = self.weak_self();
        if let Some(vo) = &*self.vo.borrow() {
            vo.timer
                .start(TimerMode::Repeated, Duration::from_millis(50), move || {
                    if let Some(e) = weak.upgrade() {
                        e.vo_preview();
                    }
                });
        }
    }

    /// Opens the devices the panel now shows, and remembers them.
    fn vo_devices_changed(&self) {
        let (voice, cam_on) = (self.ui.get_vo_voice(), self.ui.get_vo_cam_on());
        // Asking for permission and opening a device let the event loop run
        // (the preview timer among it), so the state isn't held meanwhile.
        let (mic_id, cam_id, mic_now, cam_now) = {
            let guard = self.vo.borrow();
            let Some(vo) = guard.as_ref() else { return };
            let mic_id = usize::try_from(self.ui.get_vo_mic())
                .ok()
                .and_then(|i| vo.mics.get(i))
                .map(|m| m.id.clone())
                .filter(|_| voice);
            let cam_id = usize::try_from(self.ui.get_vo_camera())
                .ok()
                .and_then(|i| vo.cameras.get(i))
                .map(|c| c.id.clone())
                .filter(|_| cam_on);
            let mic_now = vo.mic.as_ref().map(|(i, _)| i.clone());
            let cam_now = vo
                .camera
                .as_ref()
                .map(|(i, _)| i.clone())
                .or_else(|| vo.camera_opening.clone());
            (mic_id, cam_id, mic_now, cam_now)
        };
        {
            // The panel's own choices; the recorder's stay as they are.
            let app = app();
            let mut s = app.settings.borrow_mut();
            let mut choice = crate::settings::VoiceoverDevices::current(&s);
            choice.voice = voice;
            choice.camera_on = cam_on;
            if let Some(id) = &mic_id {
                choice.mic = Some(id.clone());
            }
            if let Some(id) = &cam_id {
                choice.camera = Some(id.clone());
            }
            s.voiceover = Some(choice);
            s.save();
        }
        let mut note = String::new();
        if mic_now != mic_id {
            let mut mic = None;
            if let Some(id) = mic_id {
                if !app().device_allowed(false) {
                    note = "Allow Visor to use the microphone (System Settings › Privacy & Security), then try again.".into();
                } else {
                    let stream = app().shared_mic(&id).map(Ok).unwrap_or_else(|| {
                        visor_capture::mic::MicStream::open(Some(&id)).map(Arc::new)
                    });
                    match stream {
                        Ok(s) => mic = Some((id, s)),
                        Err(e) => note = format!("The microphone isn't available: {e:#}"),
                    }
                }
            }
            if let Some(vo) = self.vo.borrow_mut().as_mut() {
                vo.mic = mic;
            }
        }
        if cam_now != cam_id {
            if let Some(vo) = self.vo.borrow_mut().as_mut() {
                vo.camera = None;
                vo.preview = None;
                vo.camera_opening = None;
                vo.camera_rx = None;
            }
            self.ui.set_vo_has_preview(false);
            if let Some(id) = cam_id {
                if !app().device_allowed(true) {
                    note = "Allow Visor to use the camera (System Settings › Privacy & Security), then try again.".into();
                } else if let Some(s) = app().shared_camera(&id) {
                    self.vo_camera_opened(id, Ok(s));
                } else {
                    // Opening a camera takes a moment: not on the UI thread.
                    // The preview timer takes it when it's open.
                    let (tx, rx) = crossbeam_channel::bounded(1);
                    if let Some(vo) = self.vo.borrow_mut().as_mut() {
                        vo.camera_opening = Some(id.clone());
                        vo.camera_rx = Some(rx);
                    }
                    std::thread::spawn(move || {
                        let result = visor_capture::camera::CameraStream::open(&id).map(Arc::new);
                        let _ = tx.send((id, result));
                    });
                }
            }
        }
        self.ui.set_vo_note(note.into());
    }

    /// A camera opened for the panel, if it's still the one chosen.
    fn vo_camera_opened(
        &self,
        id: String,
        result: anyhow::Result<Arc<visor_capture::camera::CameraStream>>,
    ) {
        let mut guard = self.vo.borrow_mut();
        let Some(vo) = guard.as_mut() else { return };
        let shared = vo.camera_opening.is_none();
        if !shared && vo.camera_opening.as_deref() != Some(id.as_str()) {
            return;
        }
        vo.camera_opening = None;
        vo.camera_rx = None;
        match result {
            Ok(s) => {
                vo.preview = Some(s.subscribe());
                vo.camera = Some((id, s));
            }
            Err(e) => {
                drop(guard);
                self.ui
                    .set_vo_note(format!("The camera isn't available: {e:#}").into());
            }
        }
    }

    fn vo_preview(&self) {
        let opened = self
            .vo
            .try_borrow()
            .ok()
            .and_then(|g| g.as_ref()?.camera_rx.as_ref()?.try_recv().ok());
        if let Some((id, result)) = opened {
            self.vo_camera_opened(id, result);
        }
        let Ok(guard) = self.vo.try_borrow() else {
            return;
        };
        let Some(vo) = guard.as_ref() else { return };
        if vo.recorder.is_some() {
            return;
        }
        let level = vo.mic.as_ref().map_or(0.0, |(_, m)| m.level());
        self.ui.set_vo_level(level);
        if let Some(frame) = vo.preview.as_ref().and_then(|rx| rx.try_iter().last())
            && let Some(buf) = util::nv12_square_preview(&frame, 280)
        {
            self.ui.set_vo_preview(slint::Image::from_rgba8(buf));
            self.ui.set_vo_has_preview(true);
        }
    }

    fn close_voiceover(&self) {
        self.ui.set_vo_panel(false);
        if let Some(vo) = self.vo.borrow_mut().take() {
            vo.timer.stop();
            if let Some(r) = vo.recorder {
                r.discard();
            }
        }
        self.end_voiceover_playback();
    }

    /// Record: a countdown, then the stretch plays (silent, at 1x) while
    /// the voice and camera record.
    fn start_voiceover(&self) {
        let started = {
            let mut guard = self.vo.borrow_mut();
            let Some(vo) = guard.as_mut() else { return };
            if vo.camera_opening.is_some() {
                self.ui
                    .set_vo_note("The camera is still starting: a moment.".into());
                return;
            }
            let mic = vo.mic.as_ref().map(|(_, m)| m.subscribe());
            let cam = vo.camera.as_ref().map(|(_, c)| (c.subscribe(), c.size()));
            if mic.is_none() && cam.is_none() {
                self.ui
                    .set_vo_note("Choose a microphone or a camera to record from.".into());
                return;
            }
            // Its files' names are kept first: an agent's addition may be
            // copying voiceovers in right now.
            let (voice, camera) = (mic.is_some(), cam.is_some());
            let n = match self
                .project
                .borrow()
                .reserve_voiceover(&self.dir, voice, camera)
            {
                Ok(n) => n,
                Err(e) => {
                    self.ui
                        .set_vo_note(format!("Couldn't start recording: {e}").into());
                    return;
                }
            };
            let names: Vec<String> = [
                voice.then(|| visor_core::project::voice_file(n)),
                camera.then(|| visor_core::project::voice_camera_file(n)),
            ]
            .into_iter()
            .flatten()
            .collect();
            match visor_recorder::VoiceRecorder::start(&self.dir, n, mic, cam) {
                Ok(mut r) => {
                    if let Some((_, m)) = &vo.mic {
                        r.keep(Box::new(m.clone()));
                    }
                    if let Some((_, c)) = &vo.camera {
                        r.keep(Box::new(c.clone()));
                    }
                    self.added_files.borrow_mut().extend(names);
                    vo.recorder = Some(r);
                    vo.preview = None;
                    vo.countdown = 3;
                    Ok(vo.from)
                }
                Err(e) => {
                    for name in names {
                        let _ = std::fs::remove_file(self.dir.join(name));
                    }
                    Err(format!("Couldn't start recording: {e:#}"))
                }
            }
        };
        let from = match started {
            Ok(from) => from,
            Err(e) => return self.ui.set_vo_note(e.into()),
        };
        self.ui.set_vo_panel(false);
        self.ui.set_vo_countdown(3);
        self.control().seek(from);
        let weak = self.weak_self();
        if let Some(vo) = &*self.vo.borrow() {
            vo.timer.start(
                TimerMode::Repeated,
                Duration::from_millis(1000),
                move || {
                    if let Some(e) = weak.upgrade() {
                        e.vo_count();
                    }
                },
            );
        }
    }

    fn vo_count(&self) {
        let go = {
            let mut guard = self.vo.borrow_mut();
            let Some(vo) = guard.as_mut() else { return };
            vo.countdown = vo.countdown.saturating_sub(1);
            self.ui.set_vo_countdown(vo.countdown as i32);
            vo.countdown == 0
        };
        if !go {
            return;
        }
        // Picture only, at 1x: the voice is recorded as it happens.
        let from = self.vo.borrow().as_ref().map_or(0, |v| v.from);
        {
            let mut player = self.control();
            player.set_speed(1.0);
            player.set_muted(true);
            player.seek(from);
            player.play();
        }
        if let Some(vo) = &*self.vo.borrow() {
            if let Some(r) = &vo.recorder {
                r.resume();
            }
            let weak = self.weak_self();
            vo.timer
                .start(TimerMode::Repeated, Duration::from_millis(100), move || {
                    if let Some(e) = weak.upgrade() {
                        e.vo_tick();
                    }
                });
        }
        self.ui.set_vo_recording(true);
        self.ui.set_vo_time("0:00".into());
    }

    fn vo_tick(&self) {
        let (elapsed, len) = {
            let guard = self.vo.borrow();
            let Some(vo) = guard.as_ref() else { return };
            let Some(r) = &vo.recorder else { return };
            (r.elapsed(), vo.len)
        };
        self.ui.set_vo_time(util::clock(elapsed).into());
        // At the end of what it covers, or of the video.
        let ended = !self.player.borrow().is_playing() && elapsed > 500_000;
        if elapsed >= len || ended {
            self.stop_voiceover();
        }
    }

    /// Stop: the voiceover is added over what played, as one step to undo.
    fn stop_voiceover(&self) {
        let Some(vo) = self.vo.borrow_mut().take() else {
            return;
        };
        vo.timer.stop();
        self.ui.set_vo_recording(false);
        self.ui.set_vo_countdown(0);
        self.end_voiceover_playback();
        let Some(recorder) = vo.recorder else { return };
        match recorder.stop() {
            Ok(made) => {
                let duration = made.duration_us.min(vo.len);
                if duration < MIN_VOICEOVER {
                    // Stopped as it began: nothing worth keeping.
                    for name in [&made.voice, &made.camera.as_ref().map(|c| c.file.clone())]
                        .into_iter()
                        .flatten()
                    {
                        let _ = std::fs::remove_file(self.dir.join(name));
                    }
                    return;
                }
                let v = {
                    let p = self.project.borrow();
                    voiceover_over(&p.edit, vo.from, duration, made.voice, made.camera)
                };
                if v.pieces.is_empty() {
                    return;
                }
                self.change_voiceovers(|all| all.push(v));
                self.control().seek(vo.from);
            }
            Err(e) => {
                tracing::warn!("voiceover failed: {e:#}");
                self.ui
                    .set_add_error(format!("The voiceover didn't record: {e:#}").into());
            }
        }
    }

    /// Esc while counting down or recording: nothing is kept.
    fn cancel_voiceover(&self) {
        self.ui.set_vo_recording(false);
        self.ui.set_vo_countdown(0);
        self.close_voiceover();
    }

    /// The player as before a voiceover: its speed, its sound, paused.
    fn end_voiceover_playback(&self) {
        let speed = self.project.borrow().speed();
        let mut player = self.control();
        player.pause();
        player.set_muted(false);
        player.set_speed(speed);
    }
}

/// A voiceover recorded for `duration` while the video played from source
/// time `from`: over what played, in play order, from its files' start.
fn voiceover_over(
    edit: &EditList,
    from: Micros,
    duration: Micros,
    voice: Option<String>,
    camera: Option<visor_core::Track>,
) -> visor_core::Voiceover {
    visor_core::Voiceover {
        pieces: edit
            .play_span(from, duration)
            .into_iter()
            .map(|(r, file_us)| visor_core::VoicePiece {
                start_us: r.0,
                end_us: r.1,
                file_us,
                // How fast it went by then, so it plays as it was said.
                speed: edit
                    .clip_at(r.0)
                    .map_or(Speed::NORMAL, |i| edit.clip_speed(i)),
            })
            .collect(),
        voice,
        camera,
        clip_sound: 0.25,
    }
}

/// What a voiceover from the playhead at source time `pos` covers: its
/// start and length, to the end. Once (nearly) at the end, from the start.
fn from_playhead(edit: &EditList, pos: Micros) -> Option<(Micros, Micros)> {
    let from = kept_frame(edit, pos);
    let played = edit.to_output(from)?;
    let left = edit.duration().saturating_sub(played);
    if left >= MIN_VOICEOVER {
        return Some((from, left));
    }
    let first = edit.ranges().first()?.0;
    Some((first, edit.duration()))
}

/// Shorter than this, a voiceover isn't kept (nor started).
const MIN_VOICEOVER: Micros = 500_000;

/// "0:12–0:30 · Voice and camera": where a voiceover is in the video, and
/// what it has.
fn voiceover_label(project: &Project, v: &visor_core::Voiceover) -> String {
    let has = match (v.voice.is_some(), v.camera.is_some()) {
        (true, true) => "Voice and camera",
        (true, false) => "Voice",
        _ => "Camera",
    };
    match voiceover_plays(project, v) {
        Some((_, start, end)) => format!("{}–{} · {has}", util::clock(start), util::clock(end)),
        None => format!("Deleted with its clips · {has}"),
    }
}

/// Where what's left of a voiceover plays: the source time of its earliest
/// moment in the video, and the earliest and latest output times it plays
/// at (clips moved or partly deleted since). None once it's all deleted.
fn voiceover_plays(
    project: &Project,
    v: &visor_core::Voiceover,
) -> Option<(Micros, Micros, Micros)> {
    let mut found: Option<(Micros, Micros, Micros)> = None;
    for p in &v.pieces {
        for r in project.edit.ranges() {
            let (lo, hi) = (p.start_us.max(r.0), p.end_us.min(r.1));
            if lo >= hi {
                continue;
            }
            let (out_lo, out_hi) = (project.output_time(lo), project.output_time(hi - 1) + 1);
            found = Some(match found {
                None => (lo, out_lo, out_hi),
                Some((src, a, b)) => {
                    let src = if out_lo < a { lo } else { src };
                    (src, a.min(out_lo), b.max(out_hi))
                }
            });
        }
    }
    found
}

/// Where new clips go with the playhead at source time `pos`: just before
/// the source time given plays, or last. At the nearest frame (`fps`), as
/// cutting a clip there does, and within half a frame of a clip's edge
/// between the clips, so nothing shorter is left. In a removed part it's
/// where playing goes on, and where playing would start over, the end.
fn insert_place(edit: &EditList, pos: Micros, fps: f64) -> Option<Micros> {
    /// As `Player::play` takes the playhead to be at the end.
    const AT_END: Micros = 50_000;
    let t = edit.plays_from(pos)?;
    let i = edit.clip_at(t)?;
    let clip = edit.ranges()[i];
    let next = edit.ranges().get(i + 1).map(|r| r.0);
    let half = (500_000.0 / fps) as Micros;
    let end = if next.is_none() {
        // Of the recording, as far as that is at the clip's speed.
        half.max(edit.clip_speed(i).source(AT_END))
    } else {
        half
    };
    let frame = ((t as f64 * fps / 1e6).round() * 1e6 / fps).round() as Micros;
    if t - clip.0 < half || frame < clip.0 + half {
        Some(clip.0)
    } else if clip.1 - t <= end || clip.1 <= frame + end {
        next
    } else {
        Some(frame)
    }
}

/// Where a voiceover plays in one clip, for the timeline's lane. Its times
/// are timeline times.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VoiceBar {
    /// Its place in `Project::voiceovers`.
    voiceover: usize,
    clip: usize,
    start: Micros,
    end: Micros,
    /// The source time at `start`.
    source: Micros,
    /// Which row of the lane it's on: the first, unless earlier voiceovers
    /// play there too.
    row: usize,
    /// The parts of it that later voiceovers play over in its place.
    covered: Vec<(Micros, Micros)>,
}

/// The lane's most rows. With more voiceovers over the same moment, the
/// later ones share the last, the latest in front.
const VOICE_ROWS: usize = 3;

/// The timeline's voiceover bars, by voiceover, then from left to right: one
/// for each stretch of a clip it plays over without a break. Each belongs to
/// one clip, as clips move apart.
fn voice_bars(project: &Project) -> Vec<VoiceBar> {
    let layout = Layout::of(project);
    let mut bars: Vec<VoiceBar> = Vec::new();
    for (i, v) in project.voiceovers.iter().enumerate() {
        let first = bars.len();
        let mut pieces: Vec<_> = v.pieces.iter().map(|p| (p.start_us, p.end_us)).collect();
        pieces.sort_unstable();
        for seg in layout.segments().iter().filter(|s| s.kept) {
            let mut last: Option<(Micros, Micros)> = None;
            let mut stretches = Vec::new();
            for &(start, end) in &pieces {
                let (a, b) = (start.max(seg.range.0), end.min(seg.range.1));
                if b <= a {
                    continue;
                }
                last = match last {
                    Some((from, to)) if a <= to => Some((from, to.max(b))),
                    _ => {
                        stretches.extend(last);
                        Some((a, b))
                    }
                };
            }
            stretches.extend(last);
            for (a, b) in stretches {
                let shown = |t: Micros| seg.display(t);
                let (start, end) = (shown(a), shown(b));
                // The first row free of earlier voiceovers there.
                let taken = |row: usize| {
                    bars[..first]
                        .iter()
                        .any(|o| o.row == row && o.start < end && o.end > start)
                };
                let row = (0..VOICE_ROWS - 1).find(|&r| !taken(r));
                bars.push(VoiceBar {
                    voiceover: i,
                    clip: seg.clip,
                    start,
                    end,
                    source: a,
                    row: row.unwrap_or(VOICE_ROWS - 1),
                    covered: covered(v, &project.voiceovers[i + 1..], a, b)
                        .into_iter()
                        .map(|(a, b)| (shown(a), shown(b)))
                        .collect(),
                });
            }
        }
    }
    bars
}

/// The parts of source `[start, end)` where nothing of voiceover `v` plays:
/// `later` ones have a voice in place of its voice, and a camera in place of
/// its camera (see `Project::parts`).
fn covered(
    v: &visor_core::Voiceover,
    later: &[visor_core::Voiceover],
    start: Micros,
    end: Micros,
) -> Vec<(Micros, Micros)> {
    // What's covered only changes where a later one starts or ends.
    let mut at: Vec<Micros> = later
        .iter()
        .flat_map(|o| &o.pieces)
        .flat_map(|p| [p.start_us, p.end_us])
        .filter(|t| (start..end).contains(t))
        .chain([start, end])
        .collect();
    at.sort_unstable();
    at.dedup();
    let mut out: Vec<(Micros, Micros)> = Vec::new();
    for (a, b) in at.iter().copied().zip(at.iter().copied().skip(1)) {
        let over = |has: fn(&visor_core::Voiceover) -> bool| {
            later
                .iter()
                .filter(|o| has(o))
                .flat_map(|o| &o.pieces)
                .any(|p| p.start_us <= a && b <= p.end_us)
        };
        let voice_plays = v.voice.is_some() && !over(|o| o.voice.is_some());
        let camera_plays = v.camera.is_some() && !over(|o| o.camera.is_some());
        if voice_plays || camera_plays {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == a => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

/// `t` if the edit keeps it, else the closest kept frame before it (the
/// playhead rests just past the last kept frame after playing to the end),
/// else the first kept frame.
fn kept_frame(edit: &EditList, t: Micros) -> Micros {
    if edit.to_output(t).is_some() {
        return t;
    }
    let ranges = edit.ranges();
    // The latest part recorded before it, wherever it plays.
    ranges
        .iter()
        .map(|r| r.1)
        .filter(|&e| e <= t)
        .max()
        .map(|e| e - 1)
        .or_else(|| ranges.first().map(|r| r.0))
        .unwrap_or(0)
}

/// A file name stem for exports of a recording titled `title`, made safe
/// the same way as its folder name.
fn sanitize(title: &str) -> String {
    visor_core::project::folder_name(title).unwrap_or_else(|| "Recording".into())
}

/// `dir/name.ext`, or `dir/name 2.ext`, … if taken. Any entry counts as
/// taken, including a dangling symlink, which FFmpeg would write through.
fn unique_path(dir: &Path, name: &str, ext: &str) -> PathBuf {
    unique_path_besides(dir, name, &[ext], &[])
}

/// [`unique_path`] with the first of `exts`, for a name that's free with all
/// of them, also skipping the paths in `taken`.
fn unique_path_besides(dir: &Path, name: &str, exts: &[&str], taken: &[PathBuf]) -> PathBuf {
    let mut stem = name.to_string();
    let mut n = 2;
    loop {
        let path = |ext: &str| dir.join(format!("{stem}.{ext}"));
        if !exts.iter().any(|e| path(e).symlink_metadata().is_ok())
            && !taken.contains(&path(exts[0]))
        {
            return path(exts[0]);
        }
        stem = format!("{name} {n}");
        n += 1;
    }
}

/// When a blur is in the video: the whole of it, a stretch in the video's
/// time (after cuts and speed), or nothing if that was cut.
fn blur_label(project: &Project, blur: &Blur) -> String {
    if blur.start_us == 0 && blur.end_us >= project.duration_us {
        return "Whole video".to_string();
    }
    // The stretches of the video it plays in, after moves, cuts and speed;
    // parts of it that play one after the other are one.
    let mut parts: Vec<(Micros, Micros)> = Vec::new();
    for (i, r) in project.edit.ranges().iter().enumerate() {
        let (s, e) = (blur.start_us.max(r.0), blur.end_us.min(r.1));
        if e > s {
            let plays = |t: Micros| project.edit.output_in_clip(i, t).unwrap_or(0);
            let part = (plays(s), plays(e));
            match parts.last_mut() {
                Some(last) if last.1 == part.0 => last.1 = part.1,
                _ => parts.push(part),
            }
        }
    }
    let Some(&(start, end)) = parts.first() else {
        return "Deleted from the video".to_string();
    };
    let time = |t: Micros| util::clock_tenths((t as f64 / project.speed()).round() as Micros);
    let range = format!("{} – {}", time(start), time(end));
    match parts.len() {
        1 => range,
        2 => format!("{range} and 1 more part"),
        n => format!("{range} and {} more parts", n - 1),
    }
}

/// The edit with the `index`th dimmed part on the timeline back, in the
/// order the timeline shows them (`refresh_edit_ui` lists them that way).
fn bring_back_shown(project: &Project, index: usize) -> Option<EditList> {
    let layout = Layout::of(project);
    let gone = layout.segments().iter().filter(|s| !s.kept).nth(index)?;
    project.bring_back(gone.range)
}

fn thumb_pixels(
    f: &visor_media::player::PreviewFrame,
) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    slint::SharedPixelBuffer::clone_from_slice(&f.rgba, f.width, f.height)
}

/// Times to mark on the ruler of a video `duration` long: every second, or
/// every 2, 5, 10… so there are a dozen at most, from 0.
fn ruler_ticks(duration: Micros) -> Vec<Micros> {
    const STEPS: [Micros; 10] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600];
    let secs = duration / 1_000_000;
    let step = STEPS.into_iter().find(|s| secs / s <= 12).unwrap_or(1_200) * 1_000_000;
    (0..duration).step_by(step as usize).collect()
}

/// Output time `t` moved onto the nearest clip edge (or either end of the
/// video) if it's within `tolerance` of one, so a selection made from a
/// clip's span, which comes back from the UI a few µs off, covers it
/// exactly.
fn snap_to_clip_edge(layout: &Layout, t: Micros, tolerance: Micros) -> Micros {
    layout
        .segments()
        .iter()
        .flat_map(|s| [s.at, s.end()])
        .chain([0])
        .min_by_key(|e| e.abs_diff(t))
        .filter(|e| e.abs_diff(t) <= tolerance)
        .unwrap_or(t)
}

/// The clip that `selection` (in timeline time) is all of, and nothing else.
fn selected_clip(layout: &Layout, selection: Option<(Micros, Micros)>) -> Option<usize> {
    let selection = selection?;
    let clip = layout
        .segments()
        .iter()
        .find(|s| s.kept && (s.at, s.end()) == selection)?;
    Some(clip.clip)
}

/// "2×", "1.25×".
fn speed_name(speed: f64) -> String {
    format!("{}×", (speed * 100.0).round() / 100.0)
}

/// Whether `a` and `b` are less than a frame apart. Times are rounded to
/// the microsecond, so two frames next to each other can measure a hair
/// less than one apart: they aren't.
fn under_a_frame(a: Micros, b: Micros, fps: f64) -> bool {
    a.abs_diff(b) as f64 * fps / 1_000_000.0 < 0.99
}

/// The source time clip `index`'s start (or `end`) goes to when dragged to
/// timeline time `at`: as far along the recording as it moved on the
/// timeline, over what was removed next to it.
fn clip_edge_source(
    edit: &EditList,
    layout: &Layout,
    index: usize,
    end: bool,
    at: i64,
) -> Option<Micros> {
    let r = *edit.ranges().get(index)?;
    let (a, b) = layout.clip_span(index)?;
    let (edge, shown) = if end { (r.1, b) } else { (r.0, a) };
    let moved = (at - shown as i64) as f64 * edit.clip_speed(index).value();
    Some((edge as i64 + moved.round() as i64).max(0) as Micros)
}

/// `blur` as one blur for each of `pieces`, the same area in each.
fn blur_over(blur: &Blur, pieces: &[visor_core::Range]) -> Vec<Blur> {
    pieces
        .iter()
        .map(|p| Blur {
            start_us: p.0,
            end_us: p.1,
            ..blur.clone()
        })
        .collect()
}

/// A marker as the timeline shows it: its time, and its text if any.
fn marker_label(time: &str, text: &str) -> String {
    match text.trim() {
        "" => time.to_string(),
        text => format!("{time}  {text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use visor_core::Range;

    #[test]
    fn a_take_is_in_every_step_to_undo_or_redo() {
        let marker = |at_us| Marker {
            at_us,
            text: String::new(),
        };
        let mut cut = EditList::full(20);
        cut.cut(5, 8);
        let mut steps = vec![
            Step::Edit(EditList::full(20)),
            Step::Markers(vec![marker(3)]),
            Step::Blurs(Vec::new()),
            Step::Edit(cut),
        ];
        let blur = |start_us, end_us| Blur {
            start_us,
            end_us,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        steps[2] = Step::Blurs(vec![blur(0, 20), blur(2, 6)]);
        add_take_to_steps(&mut steps, 20, Range(20, 25), &[marker(22)], None);
        // A blur lasting to the end goes on over the take.
        let Step::Blurs(b) = &steps[2] else { panic!() };
        assert_eq!(
            b.iter().map(|b| (b.start_us, b.end_us)).collect::<Vec<_>>(),
            [(0, 25), (2, 6)]
        );
        let Step::Edit(e) = &steps[0] else { panic!() };
        assert_eq!(e.ranges(), [Range(0, 20), Range(20, 25)]);
        let Step::Markers(m) = &steps[1] else {
            panic!()
        };
        assert_eq!(m.iter().map(|m| m.at_us).collect::<Vec<_>>(), [3, 22]);
        let Step::Edit(e) = &steps[3] else { panic!() };
        assert_eq!(e.ranges(), [Range(0, 5), Range(8, 20), Range(20, 25)]);
        assert!(e.is_valid(25));

        // A marker at the very end of what was there stays its own.
        let mut steps = vec![Step::Markers(vec![marker(20)])];
        add_take_to_steps(&mut steps, 20, Range(20, 25), &[marker(20)], Some(10));
        let Step::Markers(m) = &steps[0] else {
            panic!()
        };
        assert_eq!(m.iter().map(|m| m.at_us).collect::<Vec<_>>(), [19, 20]);
    }

    #[test]
    fn an_images_blur_goes_on_in_the_same_step_as_its_edge() {
        let mut p = with_image();
        let still = p.stills()[0];
        let shown = p.edit.ranges().iter().position(|r| r.0 >= still.0).unwrap();
        let clip = p.edit.ranges()[shown];
        p.blurs = vec![Blur {
            start_us: clip.0,
            end_us: clip.1,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        }];
        let start = p.clone();
        // Held down: shorter by a frame, then longer, twice.
        let mut steps = Vec::new();
        for by in [-1i64, 5, 9] {
            let to = clip.1.saturating_add_signed(by * 100_000);
            let after = p.with_clip_edge_moved(shown, true, to).unwrap();
            let blurs = p.carried_blurs(&after);
            steps.push(edit_step(&p, &blurs));
            if steps.len() > 1 {
                merge_edit_steps(&mut steps);
            }
            p.blurs = blurs;
            p.edit = after;
            assert_eq!(steps.len(), 1);
            assert!(p.blurs[0].end_us >= to);
        }
        // One step back to how both were.
        let Step::EditAndBlurs(edit, blurs) = &steps[0] else {
            panic!()
        };
        assert_eq!(*edit, start.edit);
        assert_eq!(*blurs, start.blurs);

        // Something added later goes in and out of both.
        let mut part = with_image();
        let part = part.take_addition(still.0);
        let mut steps = vec![Step::EditAndBlurs(start.edit.clone(), start.blurs.clone())];
        let were = add_to_steps(&mut steps, p.duration_us, &part, None);
        let Step::EditAndBlurs(edit, _) = &steps[0] else {
            panic!()
        };
        assert_eq!(edit.ranges().len(), start.edit.ranges().len() + 1);
        strip_from_steps(&mut steps, p.duration_us, were);
        let Step::EditAndBlurs(edit, blurs) = &steps[0] else {
            panic!()
        };
        assert_eq!((edit, blurs), (&start.edit, &start.blurs));

        // Not merged into a step that isn't an edit's.
        let mut steps = vec![Step::Markers(Vec::new()), Step::Edit(start.edit)];
        merge_edit_steps(&mut steps);
        assert_eq!(steps.len(), 2);
    }

    #[test]
    fn an_addition_is_in_every_step_below_it_until_undone() {
        let marker = |at_us| Marker {
            at_us,
            text: String::new(),
        };
        let blur = |start_us, end_us| Blur {
            start_us,
            end_us,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        let vo = |n: usize, start_us, end_us| visor_core::Voiceover {
            pieces: vec![visor_core::VoicePiece {
                start_us,
                end_us,
                file_us: 0,
                speed: visor_core::Speed::NORMAL,
            }],
            voice: Some(format!("voice-{n}.m4a")),
            camera: None,
            clip_sound: 0.25,
        };
        let mut cut = EditList::full(20);
        cut.cut(5, 8);
        let before = || {
            vec![
                Step::Edit(EditList::full(20)),
                Step::Markers(vec![marker(3), marker(19)]),
                Step::Blurs(vec![blur(0, 20)]),
                Step::Added(Added::default()),
                Step::Edit(cut.clone()),
                Step::Voiceovers(Vec::new()),
                Step::Voiceovers(vec![vo(1, 15, 20)]),
            ]
        };
        let mut edit = EditList::full(10);
        edit.cut(0, 2);
        let part = visor_core::Addition {
            duration_us: 10,
            pieces: Vec::new(),
            edit,
            markers: vec![marker(4)],
            blurs: vec![blur(1, 3)],
            voiceovers: vec![vo(2, 0, 4), vo(3, 5, 6)],
            size: None,
        };
        let mut steps = before();
        let were = add_to_steps(&mut steps, 20, &part, None);
        let Step::Edit(e) = &steps[0] else { panic!() };
        assert_eq!(e.ranges(), [Range(0, 20), Range(22, 30)]);
        let Step::Markers(m) = &steps[1] else {
            panic!()
        };
        assert_eq!(m.iter().map(|m| m.at_us).collect::<Vec<_>>(), [3, 19, 24]);
        // This recording's blurs don't go on over it.
        let Step::Blurs(b) = &steps[2] else { panic!() };
        assert_eq!(
            b.iter().map(|b| (b.start_us, b.end_us)).collect::<Vec<_>>(),
            [(0, 20), (21, 23)]
        );
        let Step::Edit(e) = &steps[4] else { panic!() };
        assert_eq!(e.ranges(), [Range(0, 5), Range(8, 20), Range(22, 30)]);
        // Its voiceovers after this recording's, also before there were any.
        let Step::Voiceovers(v) = &steps[5] else {
            panic!()
        };
        assert_eq!(*v, [vo(2, 20, 24), vo(3, 25, 26)]);
        let Step::Voiceovers(v) = &steps[6] else {
            panic!()
        };
        assert_eq!(*v, [vo(1, 15, 20), vo(2, 20, 24), vo(3, 25, 26)]);

        // A marker right at the end stays when the addition is undone.
        let mut end = vec![Step::Markers(vec![marker(20)])];
        let none = add_to_steps(&mut end, 20, &part, None);
        strip_from_steps(&mut end, 20, none);
        let Step::Markers(m) = &end[0] else { panic!() };
        assert_eq!(m.iter().map(|m| m.at_us).collect::<Vec<_>>(), [19]);

        strip_from_steps(&mut steps, 20, were);
        for (a, b) in steps.iter().zip(before()) {
            match (a, b) {
                (Step::Edit(x), Step::Edit(y)) => assert_eq!(*x, y),
                (Step::Markers(x), Step::Markers(y)) => assert_eq!(*x, y),
                (Step::Blurs(x), Step::Blurs(y)) => assert_eq!(*x, y),
                (Step::Added(_), Step::Added(_)) => {}
                (Step::Voiceovers(x), Step::Voiceovers(y)) => assert_eq!(*x, y),
                _ => panic!("steps changed kind"),
            }
        }
    }

    #[test]
    fn what_goes_in_at_a_place_goes_there_in_every_step() {
        // From the last step back: cut in two at 10 by the user, 8–12
        // removed, as recorded.
        let mut split = EditList::full(20);
        split.split(10);
        let mut gone = EditList::full(20);
        gone.cut(8, 12);
        let before = || {
            vec![
                Step::Edit(EditList::full(20)),
                Step::Edit(gone.clone()),
                Step::Edit(split.clone()),
            ]
        };
        let edits = |steps: &[Step]| -> Vec<EditList> {
            steps
                .iter()
                .map(|s| match s {
                    Step::Edit(e) => e.clone(),
                    _ => panic!(),
                })
                .collect()
        };
        let new = Range(20, 25);
        let expected = [
            vec![Range(0, 10), new, Range(10, 20)],
            vec![Range(0, 8), new, Range(12, 20)],
            vec![Range(0, 10), new, Range(10, 20)],
        ];
        let shown = |steps: &[Step]| -> Vec<Vec<Range>> {
            edits(steps).iter().map(|e| e.ranges().to_vec()).collect()
        };

        let mut steps = before();
        add_take_to_steps(&mut steps, 20, new, &[], Some(10));
        assert_eq!(shown(&steps), expected);

        let part = Addition {
            duration_us: 5,
            pieces: Vec::new(),
            edit: EditList::full(5),
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        };
        let mut steps = before();
        let were = add_to_steps(&mut steps, 20, &part, Some(10));
        assert_eq!(shown(&steps), expected);
        // Out again: the clip it cut is whole, the one the user cut isn't.
        strip_from_steps(&mut steps, 20, were);
        assert_eq!(edits(&steps), edits(&before()));
    }

    #[test]
    fn the_playhead_is_a_place_between_frames_and_clips() {
        const F: Micros = 100_000; // 10 fps
        let place = |e: &EditList, pos| insert_place(e, pos, 10.0);
        // Plays 2–4 s, then 0–1 s; 1–2 s is removed.
        let mut e = EditList::full(40 * F);
        e.cut(10 * F, 20 * F);
        e.move_clip(1, 0);
        // At the nearest frame, as cutting there does.
        assert_eq!(place(&e, 25 * F), Some(25 * F));
        assert_eq!(place(&e, 25 * F + 60_000), Some(26 * F));
        // Within half a frame of a clip's edge, that edge.
        assert_eq!(place(&e, 20 * F), Some(20 * F));
        assert_eq!(place(&e, 20 * F + 40_000), Some(20 * F));
        assert_eq!(place(&e, 40 * F - 1), Some(0));
        // At the end of the video, where playing stops: last.
        assert_eq!(place(&e, 10 * F - 1), None);
        assert_eq!(place(&e, 10 * F - 50_000), None);
        // A preview in what's removed: where playing goes on.
        assert_eq!(place(&e, 15 * F), Some(20 * F));
        assert_eq!(place(&e, 40 * F), None);

        // Clips that start and end between frames leave no sliver.
        let e = {
            let mut e = EditList::full(40 * F);
            e.split(10 * F + 30_000);
            e
        };
        assert_eq!(place(&e, 10 * F + 29_999), Some(10 * F + 30_000));
        assert_eq!(place(&e, 10 * F + 30_000), Some(10 * F + 30_000));
        assert_eq!(place(&e, 10 * F + 85_000), Some(11 * F));
        assert_eq!(place(&EditList::full(0), 0), None);
    }

    #[test]
    fn bring_back_restores_the_dimmed_part_shown_there() {
        let mut p = Project::new("Demo", "", 100);
        p.edit.cut(0, 10);
        p.edit.split(50);
        p.edit.cut(60, 70);
        p.edit.cut(90, 100);
        p.edit.move_clip(0, 3);
        // On the timeline: [50, 60) dimmed [60, 70), [70, 90) dimmed
        // [90, 100), dimmed [0, 10) [10, 50).
        p.edit = bring_back_shown(&p, 0).unwrap();
        assert_eq!(
            p.edit.ranges(),
            [Range(50, 70), Range(70, 90), Range(10, 50)]
        );
        p.edit = bring_back_shown(&p, 1).unwrap();
        // Now dimmed: [90, 100), then [0, 10).
        assert_eq!(
            p.edit.ranges(),
            [Range(50, 70), Range(70, 90), Range(0, 50)]
        );
        assert_eq!(bring_back_shown(&p, 1), None);
    }

    /// 20 s recorded with an image added at 5 s, over source 20–137 s and
    /// showing 77–80 s.
    fn with_image() -> Project {
        use visor_core::still::{STILL_LEN, still_edit};
        const S: Micros = 1_000_000;
        let mut p = Project::new("Demo", "", 20 * S);
        let addition = Addition {
            duration_us: STILL_LEN,
            pieces: vec![visor_core::Take {
                start_us: 0,
                duration_us: STILL_LEN,
                tracks: Default::default(),
                added: true,
                still: true,
            }],
            edit: still_edit(),
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        };
        p.add_at(addition, Some(5 * S));
        p
    }

    #[test]
    fn an_images_edges_drag_past_the_clips_around_it() {
        const S: i64 = 1_000_000;
        let p = with_image();
        let l = Layout::of(&p);
        assert_eq!(l.clip_span(1), Some((5_000_000, 8_000_000)));
        // Out over the clip after it, before it, and off the timeline.
        assert_eq!(
            clip_edge_source(&p.edit, &l, 1, true, 12 * S),
            Some(84_000_000)
        );
        assert_eq!(
            clip_edge_source(&p.edit, &l, 1, true, 50 * S),
            Some(122_000_000)
        );
        assert_eq!(
            clip_edge_source(&p.edit, &l, 1, false, -10 * S),
            Some(62_000_000)
        );
        // Nothing of it is dimmed, until it's deleted.
        assert_eq!(bring_back_shown(&p, 0), None);
        let mut gone = p.clone();
        gone.edit.cut(70_000_000, 90_000_000);
        let back = bring_back_shown(&gone, 0).unwrap();
        assert!(back.ranges().contains(&Range(77_000_000, 80_000_000)));
        assert_eq!(back.duration(), p.edit.duration());
    }

    #[test]
    fn voiceovers_show_over_images() {
        let mut p = with_image();
        p.voiceovers = vec![voiceover(
            &[(4_000_000, 5_000_000), (77_000_000, 79_000_000)],
            true,
            false,
        )];
        let bars: Vec<_> = voice_bars(&p).iter().map(|b| (b.start, b.end)).collect();
        assert_eq!(bars, [(4_000_000, 5_000_000), (5_000_000, 7_000_000)]);
    }

    #[test]
    fn the_ruler_marks_a_dozen_times_at_most() {
        const S: Micros = 1_000_000;
        assert_eq!(ruler_ticks(4 * S + S / 2), [0, S, 2 * S, 3 * S, 4 * S]);
        assert_eq!(ruler_ticks(16 * S).len(), 8, "every 2 s");
        let hour = ruler_ticks(3_600 * S);
        assert_eq!(hour[1], 300 * S);
        assert!(hour.len() <= 13);
        assert!(ruler_ticks(0).is_empty());
    }

    #[test]
    fn blurs_are_labelled_with_their_time_in_the_video() {
        let mut project = Project::new("Demo", "2026-10-30T00:00:00Z", 20_000_000);
        let blur = |start_us, end_us| Blur {
            start_us,
            end_us,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        assert_eq!(blur_label(&project, &blur(0, 20_000_000)), "Whole video");
        // After cuts and speed, as the clock under the video shows it.
        project.edit.cut(0, 2_000_000);
        project.speed = 2.0;
        assert_eq!(
            blur_label(&project, &blur(4_000_000, 8_000_000)),
            "0:01.0 – 0:03.0"
        );
        assert_eq!(
            blur_label(&project, &blur(500_000, 1_500_000)),
            "Deleted from the video"
        );
    }

    #[test]
    fn blurs_over_moved_clips_are_labelled_by_when_they_play() {
        let mut project = Project::new("Demo", "2026-10-30T00:00:00Z", 100_000_000);
        project.edit.split(50_000_000);
        project.edit.move_clip(1, 0);
        // [50, 100) plays first, then [0, 50): source 10–60 s plays at
        // 0–10 s and 60–100 s.
        let blur = Blur {
            start_us: 10_000_000,
            end_us: 60_000_000,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        assert_eq!(
            blur_label(&project, &blur),
            "0:00.0 – 0:10.0 and 1 more part"
        );
        let inside = Blur {
            start_us: 60_000_000,
            end_us: 70_000_000,
            ..blur.clone()
        };
        assert_eq!(blur_label(&project, &inside), "0:10.0 – 0:20.0");
    }

    #[test]
    fn selected_clips_snap_to_their_edges() {
        let mut edit = EditList::full(123_456_789);
        edit.split(61_000_001);
        edit.cut(70_000_000, 80_000_000);
        let l = Layout::new(&edit, 123_456_789);
        // A few µs off, as a clip's span is after a trip through f32.
        assert_eq!(snap_to_clip_edge(&l, 61_000_004, 1_000), 61_000_001);
        assert_eq!(snap_to_clip_edge(&l, 123_456_780, 1_000), 123_456_789);
        assert_eq!(snap_to_clip_edge(&l, 9, 1_000), 0);
        assert_eq!(snap_to_clip_edge(&l, 61_500_000, 1_000), 61_500_000);
        // And to what was removed.
        assert_eq!(snap_to_clip_edge(&l, 79_999_500, 1_000), 80_000_000);
    }

    #[test]
    fn clip_edges_drag_over_what_was_removed_next_to_them() {
        let mut edit = EditList::full(100);
        edit.trim(10, 90);
        edit.split(50);
        edit.move_clip(1, 0);
        // [50, 90) then [10, 50): what was trimmed off either end shows
        // by the clip it would come back at.
        let l = Layout::new(&edit, 100);
        assert_eq!(l.clip_span(0), Some((0, 40)));
        assert_eq!(l.clip_span(1), Some((60, 100)));
        // The first clip's end over the 10 trimmed after it.
        assert_eq!(clip_edge_source(&edit, &l, 0, true, 46), Some(96));
        // The second's start over the 10 trimmed before it.
        assert_eq!(clip_edge_source(&edit, &l, 1, false, 55), Some(5));
        assert_eq!(clip_edge_source(&edit, &l, 1, false, -50), Some(0));
        assert_eq!(clip_edge_source(&edit, &l, 2, false, 0), None);
    }

    #[test]
    fn frames_next_to_each_other_are_a_whole_frame_apart() {
        for fps in [24.0, 29.97, 30.0, 59.94, 60.0] {
            let at = |n: u32| (f64::from(n) * 1_000_000.0 / fps).round() as Micros;
            for n in 0..200 {
                assert!(!under_a_frame(at(n), at(n + 1), fps), "{fps}, {n}");
                assert!(!under_a_frame(at(n + 1), at(n), fps), "{fps}, {n}");
            }
            assert!(under_a_frame(0, at(1) * 9 / 10, fps));
        }
    }

    #[test]
    fn a_blur_limited_to_a_selection_over_moved_clips_covers_only_it() {
        let blur = Blur {
            start_us: 0,
            end_us: 100,
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.4,
        };
        let parts = blur_over(
            &blur,
            &[visor_core::Range(90, 100), visor_core::Range(0, 10)],
        );
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].start_us, parts[0].end_us), (90, 100));
        assert_eq!((parts[1].start_us, parts[1].end_us), (0, 10));
        assert!(parts.iter().all(|p| p.x == 0.1 && p.height == 0.4));
    }

    #[test]
    fn thumbnails_snap_to_kept_frames_of_moved_clips() {
        let mut edit = EditList::full(10_000_000);
        edit.cut(4_000_000, 6_000_000);
        edit.trim(0, 8_000_000);
        edit.move_clip(1, 0);
        // Past everything: the last frame of the latest part recorded.
        assert_eq!(kept_frame(&edit, 9_000_000), 7_999_999);
    }

    #[test]
    fn thumbnails_snap_to_kept_frames() {
        let mut edit = EditList::full(10_000_000);
        edit.cut(4_000_000, 6_000_000);
        edit.trim(1_000_000, 9_000_000);
        assert_eq!(kept_frame(&edit, 2_000_000), 2_000_000);
        // At the end of the last kept range: its last frame.
        assert_eq!(kept_frame(&edit, 9_000_000), 8_999_999);
        // In a cut: the frame before it.
        assert_eq!(kept_frame(&edit, 5_000_000), 3_999_999);
        // Before everything kept: the first kept frame.
        assert_eq!(kept_frame(&edit, 0), 1_000_000);
    }

    #[test]
    fn a_voiceover_covers_what_played_while_it_recorded() {
        let mut e = EditList::full(20_000_000);
        e.cut(5_000_000, 8_000_000);
        // From 3 s for 4 s: 3–5 s, then on after the cut, 8–10 s.
        let v = voiceover_over(&e, 3_000_000, 4_000_000, Some("voice-1.m4a".into()), None);
        assert_eq!(
            v.pieces,
            [
                visor_core::VoicePiece {
                    start_us: 3_000_000,
                    end_us: 5_000_000,
                    file_us: 0,
                    speed: Speed::NORMAL
                },
                visor_core::VoicePiece {
                    start_us: 8_000_000,
                    end_us: 10_000_000,
                    file_us: 2_000_000,
                    speed: Speed::NORMAL
                },
            ]
        );
        assert_eq!(v.clip_sound, 0.25);
        let mut p = Project::new("Demo", "", 20_000_000);
        p.edit = e;
        assert_eq!(voiceover_label(&p, &v), "0:03–0:07 · Voice");
        let cam = visor_core::Track {
            file: "vcam-1.mp4".into(),
            ..Default::default()
        };
        let both = voiceover_over(&p.edit, 0, 1_000_000, Some("voice-2.m4a".into()), Some(cam));
        assert_eq!(voiceover_label(&p, &both), "0:00–0:01 · Voice and camera");
        // From what still plays of it: part of its first piece deleted, its
        // second moved to the front.
        let mut q = p.clone();
        q.edit.cut(3_000_000, 4_000_000);
        assert_eq!(voiceover_label(&q, &v), "0:03–0:06 · Voice");
        // Moved: from the earliest moment it plays to the latest (8–10 s
        // plays first, 4–5 s at 0:15).
        let last = q.edit.ranges().len() - 1;
        q.edit.move_clip(last, 0);
        assert_eq!(voiceover_label(&q, &v), "0:00–0:16 · Voice");
        q.edit = EditList::full(20_000_000);
        q.edit.cut(3_000_000, 10_000_000);
        assert_eq!(voiceover_label(&q, &v), "Deleted with its clips · Voice");
        // From the playhead to the end; from the start once at the end, as
        // Play does.
        assert_eq!(
            from_playhead(&p.edit, 3_000_000),
            Some((3_000_000, 14_000_000))
        );
        assert_eq!(from_playhead(&p.edit, 20_000_000), Some((0, 17_000_000)));
        assert_eq!(from_playhead(&p.edit, 19_900_000), Some((0, 17_000_000)));
        // Nothing played: nothing covered.
        assert!(
            voiceover_over(&p.edit, 6_000_000, 1_000_000, None, None)
                .pieces
                .is_empty()
        );
    }

    /// A voiceover over these stretches of source time, with a voice
    /// and/or a camera.
    fn voiceover(pieces: &[(Micros, Micros)], voice: bool, camera: bool) -> visor_core::Voiceover {
        let mut file_us = 0;
        visor_core::Voiceover {
            pieces: pieces
                .iter()
                .map(|&(start_us, end_us)| {
                    let at = file_us;
                    file_us += end_us - start_us;
                    visor_core::VoicePiece {
                        start_us,
                        end_us,
                        file_us: at,
                        speed: visor_core::Speed::NORMAL,
                    }
                })
                .collect(),
            voice: voice.then(|| "voice-1.m4a".into()),
            camera: camera.then(visor_core::Track::default),
            clip_sound: 0.25,
        }
    }

    /// Each bar's voiceover, clip, and start and end on the timeline.
    fn shown(p: &Project) -> Vec<(usize, usize, Micros, Micros)> {
        voice_bars(p)
            .iter()
            .map(|b| (b.voiceover, b.clip, b.start, b.end))
            .collect()
    }

    #[test]
    fn voiceover_bars_follow_what_plays_of_them() {
        let mut p = Project::new("Demo", "", 100);
        assert!(voice_bars(&p).is_empty());
        // Recorded across two clips: a bar on each, which move apart.
        p.edit.split(50);
        p.voiceovers = vec![voiceover(&[(30, 50), (50, 70)], true, false)];
        assert_eq!(shown(&p), [(0, 0, 30, 50), (0, 1, 50, 70)]);
        let whole = p.edit.clone();
        p.edit.move_clip(1, 0);
        assert_eq!(shown(&p), [(0, 0, 0, 20), (0, 1, 80, 100)]);
        // Each knows the recorded moment it starts at.
        let starts: Vec<_> = voice_bars(&p).iter().map(|b| b.source).collect();
        assert_eq!(starts, [50, 30]);
        // Split around what's deleted, and back with it.
        p.edit = whole.clone();
        p.edit.cut(35, 40);
        assert_eq!(shown(&p), [(0, 0, 30, 35), (0, 1, 40, 50), (0, 2, 50, 70)]);
        p.edit.cut(20, 80);
        assert!(voice_bars(&p).is_empty());
        p.edit = whole;
        assert_eq!(shown(&p), [(0, 0, 30, 50), (0, 1, 50, 70)]);
        // Pieces that touch in a clip are one bar: here they were recorded
        // over two clips since put back together.
        p.edit = EditList::full(100);
        assert_eq!(shown(&p), [(0, 0, 30, 70)]);
        // Pieces apart in one clip aren't.
        p.voiceovers = vec![voiceover(&[(60, 70), (10, 20)], true, false)];
        assert_eq!(shown(&p), [(0, 0, 10, 20), (0, 0, 60, 70)]);
    }

    #[test]
    fn a_narrated_recording_put_inside_a_narrated_clip_keeps_both_voices() {
        let mut p = Project::new("Demo", "", 100);
        p.voiceovers = vec![voiceover(&[(20, 80)], true, false)];
        let before = p.clone();
        let mut other = Project::new("Other", "", 30);
        other.voiceovers = vec![voiceover(&[(10, 20)], true, false)];
        let at = p.add_at(other.take_addition(0), Some(50));
        assert_eq!(at, 100);
        // The clip is cut at 50: its voiceover goes on after what was put
        // in, which plays with its own.
        assert_eq!(shown(&p), [(0, 0, 20, 50), (0, 2, 80, 110), (1, 1, 60, 70)]);
        assert!(voice_bars(&p).iter().all(|b| b.covered.is_empty()));
        // Undone, as `undo_redo` does.
        p.take_addition(at);
        p.edit = before.edit.clone();
        assert_eq!(p.voiceovers, before.voiceovers);
        assert_eq!(shown(&p), [(0, 0, 20, 80)]);
    }

    #[test]
    fn overlapping_voiceover_bars_show_which_plays() {
        let mut p = Project::new("Demo", "", 100);
        let rows = |p: &Project| -> Vec<_> {
            voice_bars(p)
                .into_iter()
                .map(|b| (b.voiceover, b.row, b.covered))
                .collect()
        };
        // The later one plays where they overlap; each has its own row
        // there, and one that overlaps nothing stays on the first.
        p.voiceovers = vec![
            voiceover(&[(0, 50)], true, false),
            voiceover(&[(20, 30), (40, 60)], true, true),
            voiceover(&[(70, 80)], true, false),
        ];
        assert_eq!(
            rows(&p),
            [
                (0, 0, vec![(20, 30), (40, 50)]),
                (1, 1, vec![]),
                (1, 1, vec![]),
                (2, 0, vec![]),
            ]
        );
        // On the timeline, not in the recording, once clips are moved.
        p.edit.split(40);
        p.edit.move_clip(1, 0);
        let first: Vec<_> = rows(&p).into_iter().filter(|r| r.0 == 0).collect();
        assert_eq!(first, [(0, 0, vec![(0, 10)]), (0, 0, vec![(80, 90)])]);
        // A later camera leaves an earlier voice playing.
        p.edit = EditList::full(100);
        p.voiceovers = vec![
            voiceover(&[(0, 50)], true, false),
            voiceover(&[(0, 50)], false, true),
        ];
        assert_eq!(rows(&p), [(0, 0, vec![]), (1, 1, vec![])]);
        // It takes a later voice and a later camera to silence both.
        p.voiceovers = vec![
            voiceover(&[(0, 50)], true, true),
            voiceover(&[(0, 30)], true, false),
            voiceover(&[(20, 50)], false, true),
        ];
        assert_eq!(rows(&p)[0], (0, 0, vec![(20, 30)]));
        // The lane stops growing at a few rows; later ones share the last.
        p.voiceovers = vec![voiceover(&[(0, 50)], true, false); 5];
        let rows: Vec<_> = voice_bars(&p).iter().map(|b| b.row).collect();
        assert_eq!(rows, [0, 1, 2, 2, 2]);
    }

    #[test]
    fn exports_say_what_they_were_made_with() {
        let c = |format, size, reduce_noise, even_volume| ExportChoice {
            format,
            size,
            reduce_noise,
            even_volume,
            subtitles: false,
        };
        let mp4 = c(0, 2, true, false).summary(true);
        assert_eq!(mp4, ["MP4", "720p", "Background noise reduced"]);
        let webm = c(1, 0, false, true).summary(true);
        assert_eq!(webm, ["WebM", "Original size", "Volume evened out"]);
        // A GIF has neither a size choice nor sound.
        assert_eq!(c(3, 1, true, true).summary(true), ["GIF"]);
        // Nor does a recording without sound get sound options.
        assert_eq!(c(0, 1, true, true).summary(false), ["MP4", "1080p"]);
    }

    #[test]
    fn subtitles_are_written_if_wanted_and_there_are_any() {
        let p = Project::new("a", "", 10_000_000);
        let mut t = visor_core::Transcript::default();
        let mut c = ExportChoice {
            format: 0,
            size: 0,
            reduce_noise: false,
            even_volume: false,
            subtitles: true,
        };
        assert_eq!(c.srt(&p, &t), None);
        t.lines.push(visor_core::transcript::Line {
            start_us: 1_000_000,
            end_us: 2_000_000,
            text: "Hello.".into(),
            voice: None,
            edited: false,
        });
        assert!(c.srt(&p, &t).unwrap().contains("Hello."));
        c.format = 3;
        assert_eq!(c.srt(&p, &t), None);
        c.format = 0;
        c.subtitles = false;
        assert_eq!(c.srt(&p, &t), None);
    }

    #[test]
    fn subtitles_wait_for_what_is_not_transcribed() {
        let sounding = |p: &Project| {
            let mut p = p.clone();
            p.tracks.mic = Some(visor_core::project::Track {
                file: "mic.m4a".into(),
                ..Default::default()
            });
            p
        };
        let project = Project::new("Demo", "2026-01-01T00:00:00Z", 10_000_000);
        let mut t = visor_core::Transcript::default();
        let with = ExportChoice {
            format: 0,
            size: 1,
            reduce_noise: false,
            even_volume: false,
            subtitles: true,
        };
        assert!(with.waits_for_transcript(&sounding(&project), &t));
        // Not wanted, in a GIF, or nothing to hear.
        let without = ExportChoice {
            subtitles: false,
            ..with
        };
        assert!(!without.waits_for_transcript(&sounding(&project), &t));
        let gif = ExportChoice { format: 3, ..with };
        assert!(!gif.waits_for_transcript(&sounding(&project), &t));
        assert!(!with.waits_for_transcript(&project, &t));

        // All of it transcribed, but for a gap no one speaks in.
        t.add_recorded(visor_core::Range(0, 9_500_000), vec![]);
        assert!(!with.waits_for_transcript(&sounding(&project), &t));
        // More recorded since.
        let mut more = sounding(&project);
        more.duration_us = 14_000_000;
        more.edit = visor_core::EditList::full(14_000_000);
        assert!(with.waits_for_transcript(&more, &t));
    }

    #[test]
    fn export_names_are_safe_and_unique() {
        assert_eq!(sanitize(" Demo: a/b? "), "Demo- a-b-");
        assert_eq!(sanitize("  "), "Recording");
        let dir = std::env::temp_dir().join(format!("visor-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.mp4"), b"").unwrap();
        assert_eq!(unique_path(&dir, "x", "mp4"), dir.join("x 2.mp4"));
        // Its subtitles go by the same name: neither may be there.
        std::fs::write(dir.join("w.srt"), b"").unwrap();
        assert_eq!(unique_path(&dir, "w", "mp4"), dir.join("w.mp4"));
        assert_eq!(
            unique_path_besides(&dir, "w", &["mp4", "srt"], &[]),
            dir.join("w 2.mp4")
        );
        // Names of exports still being set up count too.
        let busy = [dir.join("z.gif")];
        assert_eq!(
            unique_path_besides(&dir, "z", &["gif"], &busy),
            dir.join("z 2.gif")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("missing"), dir.join("y.mp4")).unwrap();
            assert_eq!(unique_path(&dir, "y", "mp4"), dir.join("y 2.mp4"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 100 s: 0–20, 20–80 at 2×, 80–100.
    fn sped_up() -> Project {
        let mut p = Project::new("Demo", "", 100 * S);
        p.edit.split(20 * S);
        p.edit.split(80 * S);
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        p
    }
    const S: Micros = 1_000_000;

    #[test]
    fn a_clip_is_selected_when_all_of_it_is() {
        let p = sped_up();
        let l = Layout::new(&p.edit, p.duration_us);
        // As its span comes back from the UI: snapped to its edges.
        assert_eq!(selected_clip(&l, Some((20 * S, 50 * S))), Some(1));
        assert_eq!(selected_clip(&l, Some((0, 20 * S))), Some(0));
        assert_eq!(selected_clip(&l, Some((20 * S, 49 * S))), None);
        assert_eq!(selected_clip(&l, Some((0, 50 * S))), None);
        assert_eq!(selected_clip(&l, None), None);
        assert_eq!(speed_name(2.0), "2×");
        assert_eq!(speed_name(1.25), "1.25×");
        assert_eq!(speed_name(1.35), "1.35×");
    }

    #[test]
    fn what_is_on_a_sped_up_clip_is_where_it_plays() {
        let mut p = sped_up();
        // Recorded over 10 s of the first clip and 20 s of the second.
        p.voiceovers = vec![voiceover(
            &[(10 * S, 20 * S), (20 * S, 40 * S)],
            true,
            false,
        )];
        assert_eq!(shown(&p), [(0, 0, 10 * S, 20 * S), (0, 1, 20 * S, 30 * S)]);
        assert_eq!(voiceover_label(&p, &p.voiceovers[0]), "0:10–0:30 · Voice");
        let blur = Blur {
            start_us: 10 * S,
            end_us: 90 * S,
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        assert_eq!(blur_label(&p, &blur), "0:10.0 – 1:00.0");
        // Its end dragged 5 s to the left shows 10 s less of it.
        let l = Layout::new(&p.edit, p.duration_us);
        let end = |at: i64| clip_edge_source(&p.edit, &l, 1, true, at * S as i64);
        assert_eq!(end(45), Some(70 * S));
        assert_eq!(end(52), Some(84 * S));
        assert_eq!(snap_to_clip_edge(&l, 50 * S + 4, 1_000), 50 * S);
    }

    #[test]
    fn a_voiceover_over_a_sped_up_clip_knows_its_speed() {
        let p = sped_up();
        // 10 s of voice from 15 s: 5 s of the first clip, 10 s of the next.
        let v = voiceover_over(&p.edit, 15 * S, 10 * S, Some("voice-1.m4a".into()), None);
        let pieces: Vec<_> = v
            .pieces
            .iter()
            .map(|x| (x.start_us / S, x.end_us / S, x.file_us / S, x.speed.value()))
            .collect();
        assert_eq!(pieces, [(15, 20, 0, 1.0), (20, 30, 5, 2.0)]);
        // As long as it plays, not as was recorded.
        assert_eq!(from_playhead(&p.edit, 20 * S), Some((20 * S, 50 * S)));
    }

    #[test]
    fn the_end_of_a_sped_up_video_is_as_near_as_it_plays() {
        // 80 ms before the end of a clip at 2× plays for 40 ms: the end.
        let mut edit = EditList::full(10 * S);
        assert_eq!(insert_place(&edit, 10 * S - 80_000, 30.0), Some(9_933_333));
        edit.set_clip_speed(0, Speed::nearest(2.0));
        assert_eq!(insert_place(&edit, 10 * S - 80_000, 30.0), None);
    }

    #[test]
    fn an_added_recordings_clips_keep_their_speeds_in_every_step() {
        let p = sped_up();
        let mut other = Project::new("Other", "", 10 * S);
        other.edit.set_clip_speed(0, Speed::nearest(0.5));
        let part = other.take_addition(0);
        let mut steps = [
            Step::Edit(p.edit.clone()),
            Step::Edit(EditList::full(100 * S)),
        ];
        let before = add_to_steps(&mut steps, 100 * S, &part, Some(50 * S));
        let speeds = |step: &Step| match step {
            Step::Edit(e) => (0..e.ranges().len())
                .map(|i| e.clip_speed(i).value())
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        assert_eq!(speeds(&steps[0]), [1.0, 2.0, 0.5, 2.0, 1.0]);
        assert_eq!(speeds(&steps[1]), [1.0, 0.5, 1.0]);
        strip_from_steps(&mut steps, 100 * S, before);
        assert_eq!(speeds(&steps[0]), [1.0, 2.0, 1.0]);
        assert!(matches!(&steps[0], Step::Edit(e) if *e == p.edit));
    }
}
