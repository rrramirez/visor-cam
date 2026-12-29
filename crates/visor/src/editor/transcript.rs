//! The editor's *Transcript* tab: what's said in the video as lines to
//! read, go to, correct and cut by.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use slint::{Model as _, ModelRc, VecModel};
use visor_core::transcript::{Missing, Placed};
use visor_core::{Micros, Project, Transcript};
use visor_speech::{Heard, Language};

use super::{EditorWindow, Step};
use crate::app::speech::{self, ModelState};
use crate::app::{app, post};
use crate::{TranscriptLine, util};

/// What the section keeps besides the transcript itself.
#[derive(Default)]
pub(super) struct Section {
    /// The lines as they play, as listed.
    placed: Vec<Placed>,
    /// The rows selected, and the one ⇧ selects from.
    chosen: BTreeSet<usize>,
    anchor: usize,
    /// Set to stop transcribing, while it is.
    running: Option<Arc<AtomicBool>>,
    /// Asking whether to download the model.
    asking: bool,
    /// Transcribe once the model being downloaded is here.
    then_transcribe: bool,
    /// The download it waits for was cancelled before: ask again once that
    /// has ended.
    ask_after: bool,
    /// Everything again, rather than what's missing.
    again: bool,
    /// Why it failed, or what came of it.
    note: String,
    /// An agent waiting for it.
    asked: Option<TranscribeReply>,
}

/// Hears what came of transcribing for an agent: the recording's folder,
/// and the project and transcript as they now are.
pub type TranscribeReply = Box<dyn FnOnce(Result<(PathBuf, Project, Transcript), String>)>;

impl Section {
    /// Transcribing, or about to once the model is here.
    fn underway(&self) -> bool {
        self.running.is_some() || self.then_transcribe
    }

    /// What's underway replaces every line.
    fn redoing(&self) -> bool {
        self.underway() && self.again
    }

    /// It's saved: it doesn't say any more that it couldn't be.
    fn saved(&mut self) {
        if self.note.starts_with(NOT_SAVED) {
            self.note.clear();
        }
    }
}

/// What the section's buttons offer, as its `tr-stage` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// A button to transcribe, or the lines.
    Idle = 0,
    /// Asking before downloading the model.
    Ask = 1,
    Downloading = 2,
    Running = 3,
}

const NOT_SAVED: &str = "Couldn't save the transcript";
const OTHER_MODEL: &str = "The other speech model is being downloaded. Try again once it's here.";

/// `chosen` after clicking row `i`: with ⇧, everything from the row last
/// clicked without it; with ⌘, as before but for that row.
fn click(chosen: &mut BTreeSet<usize>, anchor: &mut usize, i: usize, shift: bool, toggle: bool) {
    if shift && !chosen.is_empty() {
        *chosen = (i.min(*anchor)..=i.max(*anchor)).collect();
        return;
    }
    *anchor = i;
    if !toggle {
        chosen.clear();
        chosen.insert(i);
    } else if !chosen.remove(&i) {
        chosen.insert(i);
    }
}

/// Whether there's anything in `missing` to transcribe. Less than a second
/// is a gap no one speaks in.
pub(super) fn is_worth_hearing(missing: &Missing) -> bool {
    !missing_label(missing).is_empty()
}

/// What isn't transcribed yet, for the note beside its button.
fn missing_label(missing: &Missing) -> String {
    let recorded: Micros = missing.recorded.iter().map(|r| r.len()).sum();
    let voices = match missing.voices.len() {
        0 => String::new(),
        1 => "a voiceover".into(),
        n => format!("{n} voiceovers"),
    };
    // Less than a second is a gap no one speaks in.
    match (recorded >= 1_000_000, voices.is_empty()) {
        (true, true) => format!("{} of added footage", util::clock(recorded)),
        (true, false) => format!("{} of added footage and {voices}", util::clock(recorded)),
        (false, _) => voices,
    }
}

/// The line playing at `at`, in the edited video's time.
fn playing_at(placed: &[Placed], at: Micros) -> Option<usize> {
    let after = placed.partition_point(|p| p.start <= at);
    // A line under another can end later: the last to start counts.
    (after > 0 && at < placed[after - 1].end).then(|| after - 1)
}

impl EditorWindow {
    pub(super) fn wire_transcript(&self) {
        let ui = &self.ui;
        macro_rules! on {
            ($setter:ident, |$e:ident $(, $arg:ident)*| $body:expr) => {{
                let w = self.weak_self();
                ui.$setter(move |$($arg),*| {
                    if let Some($e) = w.upgrade() {
                        $body
                    }
                });
            }};
        }
        let names = visor_speech::languages();
        let mut languages = vec![slint::SharedString::from("Detect language")];
        languages.extend(names.iter().map(|(_, name)| name.as_str().into()));
        ui.set_tr_languages(ModelRc::new(VecModel::from(languages)));
        on!(on_transcribe, |e| e.transcribe(false));
        on!(on_transcribe_again, |e| e.transcribe(true));
        on!(on_cancel_transcribing, |e| e.cancel_transcribing());
        on!(on_download_model, |e, yes| {
            {
                let mut s = e.section.borrow_mut();
                s.asking = false;
                s.note.clear();
            }
            e.show_transcript_state();
            if yes {
                e.ui.set_tr_download_hidden(false);
                e.download_then_transcribe();
            } else if e.export_after.take().is_some() {
                // Back to the export's choices: it can go without subtitles.
                e.ui.set_exporting(false);
                e.ui.set_export_status("".into());
                e.ui.set_export_panel(true);
            }
        });
        on!(on_tr_language_chosen, |e, i| {
            let language = usize::try_from(i - 1)
                .ok()
                .and_then(|i| names.get(i))
                .map(|(code, _)| code.to_string());
            let app = app();
            let mut settings = app.settings.borrow_mut();
            settings.transcript_language = language.clone();
            settings.save();
            drop(settings);
            *e.language.borrow_mut() = language;
            e.show_transcript_state();
        });
        on!(on_click_line, |e, i, shift, toggle| {
            let Ok(i) = usize::try_from(i) else { return };
            {
                let mut s = e.section.borrow_mut();
                let Section { chosen, anchor, .. } = &mut *s;
                click(chosen, anchor, i, shift, toggle);
            }
            e.show_chosen_lines();
            if !shift && !toggle {
                e.go_to_line(i);
            }
        });
        on!(on_step_line, |e, by, shift| {
            let to = {
                let s = e.section.borrow();
                let from = if by < 0 {
                    s.chosen.first()
                } else {
                    s.chosen.last()
                };
                from.and_then(|f| f.checked_add_signed(by as isize))
                    .filter(|&to| to < s.placed.len())
            };
            if let Some(to) = to {
                {
                    let mut s = e.section.borrow_mut();
                    if shift {
                        s.chosen.insert(to);
                    } else {
                        s.chosen = [to].into();
                        s.anchor = to;
                    }
                }
                e.show_chosen_lines();
                e.go_to_line(to);
            }
        });
        on!(on_clear_lines, |e| {
            e.section.borrow_mut().chosen.clear();
            e.show_chosen_lines();
        });
        on!(on_delete_lines, |e| e.delete_lines());
        on!(on_correct_line, |e, i, text| {
            let line = usize::try_from(i)
                .ok()
                .and_then(|i| e.section.borrow().placed.get(i).copied());
            if let Some(p) = line {
                e.correct_line(p.line, &text);
            }
        });
        let w = self.weak_self();
        ui.on_transcript_text(move || {
            w.upgrade().map_or_else(Default::default, |e| {
                e.finish_correcting();
                let t = e.transcript.borrow();
                t.text(&e.section.borrow().placed).into()
            })
        });
    }

    /// Reads the recording's transcript, if it has one, when it opens.
    pub(super) fn load_transcript(&self) {
        let made = Transcript::load(&self.dir, &self.project.borrow());
        let language = match &made {
            Some(t) => t.language.clone(),
            None => app().settings.borrow().transcript_language.clone(),
        };
        *self.language.borrow_mut() = language;
        let made = made.unwrap_or_default();
        *self.saved_transcript.borrow_mut() = made.clone();
        *self.transcript.borrow_mut() = made;
    }

    /// Transcribes a recording that was just made, if the user has that on.
    pub(super) fn transcribe_if_new(&self) {
        let app = app();
        let (on, model) = {
            let s = app.settings.borrow();
            (s.transcribe_new, s.speech_model())
        };
        if on && self.project.borrow().has_sound() && app.model_state(model) == ModelState::Ready {
            self.transcribe(false);
        }
    }

    /// Transcribes what isn't yet, or all of it `again`; asks first if that
    /// needs a download.
    fn transcribe(&self, again: bool) {
        if self.section.borrow().running.is_some() {
            return;
        }
        let app = app();
        {
            let mut s = self.section.borrow_mut();
            s.again = again;
            s.note.clear();
            if app.is_agent_transcribing(&self.dir) {
                s.note = "An agent is having it transcribed. It'll show here once done.".into();
            }
        }
        if app.is_agent_transcribing(&self.dir) {
            self.show_transcript_state();
            return;
        }
        self.ui.set_tr_download_hidden(false);
        let model = app.settings.borrow().speech_model();
        match app.model_state(model) {
            ModelState::Ready => self.start_transcribing(),
            ModelState::Downloading(_) => {
                {
                    let mut s = self.section.borrow_mut();
                    s.then_transcribe = true;
                    s.ask_after = app.download_is_ending();
                }
                self.show_transcript_state();
            }
            ModelState::Missing => {
                self.section.borrow_mut().asking = true;
                self.show_transcript_state();
            }
        }
    }

    /// Exports with `choice` once what's missing for its subtitles is
    /// transcribed.
    pub(super) fn export_once_transcribed(&self, choice: super::ExportChoice) {
        self.export_after.set(Some(choice));
        self.ui.set_exporting(true);
        self.ui.set_export_done(false);
        // One waiting for the model stays as it was asked for.
        let again = self.section.borrow().redoing();
        self.transcribe(again);
        if self.section.borrow().asking
            || self.section.borrow().then_transcribe
            || self.transcribing()
        {
            self.show_transcript_state();
        } else {
            let why = self.section.borrow().note.clone();
            self.export_waited_for(Some(&why));
        }
    }

    /// How far what an export waits for is, where the export's own goes.
    fn show_export_waiting(&self) {
        if self.export_after.get().is_none() {
            return;
        }
        let progress = self.ui.get_tr_progress();
        let (status, progress) = match self.ui.get_tr_stage() {
            1 => ("Waiting for the speech model".into(), 0.0),
            2 => (
                format!("Downloading the model… {:.0}%", progress * 100.0),
                progress,
            ),
            _ => (
                format!("Transcribing first… {:.0}%", progress * 100.0),
                progress,
            ),
        };
        self.ui.set_export_status(status.into());
        self.ui.set_export_progress(progress);
    }

    /// The user cancelled what an export waited for.
    fn export_cancelled(&self) {
        if self.export_after.take().is_some() {
            self.ui.set_exporting(false);
            self.ui.set_export_status("Export cancelled".into());
        }
    }

    /// Whatever an export waited for ended: exports, or says why not.
    fn export_waited_for(&self, failed: Option<&str>) {
        let Some(choice) = self.export_after.take() else {
            return;
        };
        self.ui.set_exporting(false);
        let result = match failed {
            Some(why) => Err(format!("Not exported. {why}")),
            // More was added meanwhile.
            None if choice
                .waits_for_transcript(&self.project.borrow(), &self.transcript.borrow()) =>
            {
                return self.export_once_transcribed(choice);
            }
            None => self.export_with(choice, None),
        };
        if let Err(e) = result {
            self.ui.set_export_done(false);
            self.ui.set_export_status(e.trim_end().into());
        }
    }

    fn download_then_transcribe(&self) {
        let app = app();
        let model = app.settings.borrow().speech_model();
        let other = app.downloading_other(model);
        {
            let mut s = self.section.borrow_mut();
            s.then_transcribe = !other;
            s.ask_after = false;
            if other {
                s.note = OTHER_MODEL.into();
            }
        }
        self.show_transcript_state();
        if other {
            self.export_waited_for(Some(OTHER_MODEL));
            return;
        }
        app.download_model(model);
    }

    fn start_transcribing(&self) {
        let project = self.project.borrow().clone();
        let again = self.section.borrow().again;
        let (missing, heard) = {
            let t = self.transcript.borrow();
            if again {
                (Transcript::default().missing(&project), None)
            } else {
                (t.missing(&project), t.heard.clone())
            }
        };
        let language = Language {
            picked: self.language.borrow().clone(),
            heard,
        };
        {
            let mut s = self.section.borrow_mut();
            s.then_transcribe = false;
            s.asking = false;
        }
        if missing.is_empty() {
            self.show_transcript_state();
            self.export_waited_for(None);
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.section.borrow_mut().running = Some(cancel.clone());
        self.ui.set_tr_progress(0.0);
        self.show_transcript_state();
        let model = app().settings.borrow().speech_model();
        let guard = self.jobs.start();
        let (to, dir) = (cancel.clone(), self.dir.clone());
        speech::transcribe(
            self.dir.clone(),
            project.clone(),
            missing,
            model,
            language,
            cancel.clone(),
            move |percent| {
                let (dir, cancel) = (dir.clone(), cancel.clone());
                post(move |app| {
                    if let Some(e) = app.editor_for(&dir)
                        && e.is_transcribing(&cancel)
                    {
                        e.ui.set_tr_progress(percent as f32 / 100.0);
                        e.show_export_waiting();
                    }
                });
            },
            {
                let dir = self.dir.clone();
                move |result| {
                    drop(guard);
                    post(move |app| {
                        if let Some(e) = app.editor_for(&dir)
                            && e.is_transcribing(&to)
                        {
                            e.transcribed(result, &project, again);
                        }
                    });
                }
            },
        );
    }

    /// Whether that's what this window is waiting for: it may have been
    /// closed, and opened again since.
    fn is_transcribing(&self, cancel: &Arc<AtomicBool>) -> bool {
        let s = self.section.borrow();
        s.running.as_ref().is_some_and(|r| Arc::ptr_eq(r, cancel))
    }

    fn transcribed(&self, result: Result<Heard, String>, of: &Project, again: bool) {
        let (cancelled, asked) = {
            let mut s = self.section.borrow_mut();
            let cancelled = s.running.take().is_some_and(|c| c.load(Ordering::Relaxed));
            (cancelled, s.asked.take())
        };
        let language = self.language.borrow().clone();
        let result = match result {
            _ if cancelled => Err("The user cancelled it.".into()),
            Err(e) => {
                tracing::error!("transcribing failed: {e}");
                Err(format!("Couldn't transcribe it: {e}"))
            }
            Ok(heard) => self.take_heard(of, heard, language, again),
        };
        self.section.borrow_mut().note = match &result {
            _ if cancelled => String::new(),
            Err(e) => e.clone(),
            Ok(()) if self.transcript.borrow().lines.is_empty() => {
                "No one was heard speaking.".into()
            }
            Ok(()) => String::new(),
        };
        self.show_transcript_state();
        if cancelled {
            // Cancelling took the export that waited: this one was asked for
            // since, and isn't to end with it.
            if let Some(choice) = self.export_after.take() {
                self.export_once_transcribed(choice);
            }
        } else {
            self.export_waited_for(result.as_ref().err().map(String::as_str));
        }
        if let Some(asked) = asked {
            asked(result.map(|()| (self.dir.clone(), self.project(), self.transcript())));
        }
    }

    /// Adds what was heard in the recording as it was in `of`, by this
    /// window or before it opened, and shows it.
    pub fn take_heard(
        &self,
        of: &Project,
        heard: Heard,
        language: Option<String>,
        again: bool,
    ) -> Result<(), String> {
        self.finish_correcting();
        {
            let project = self.project.borrow();
            let mut t = self.transcript.borrow_mut();
            speech::keep(&mut t, of, &project, heard, language.clone(), again)?;
        }
        *self.language.borrow_mut() = language;
        if again {
            // The lines they corrected are gone.
            for steps in [&self.undo, &self.redo] {
                steps.borrow_mut().retain(|s| !matches!(s, Step::Line(..)));
            }
        }
        self.section.borrow_mut().note.clear();
        let saved = self.save_transcript();
        self.refresh_edit_ui();
        saved
    }

    /// An agent had it transcribed in the background, and that failed.
    pub fn agent_transcribing_failed(&self, why: &str) {
        self.section.borrow_mut().note = why.into();
        self.show_transcript_state();
    }

    /// Whether lines are on their way, the user's or an agent's doing.
    pub(super) fn transcript_is_coming(&self) -> bool {
        self.section.borrow().underway() || app().is_agent_transcribing(&self.dir)
    }

    pub fn transcribing(&self) -> bool {
        self.section.borrow().running.is_some()
    }

    /// Whether all of it is being transcribed again: a line corrected
    /// meanwhile would be replaced.
    pub fn remaking(&self) -> bool {
        let s = self.section.borrow();
        (s.running.is_some() && s.again) || app().is_agent_remaking(&self.dir)
    }

    /// Transcribes it for an agent, as the button would, in `language` if it
    /// gave one; `done` hears what came of it. The model must be here.
    pub fn agent_transcribe(
        &self,
        language: Option<Option<String>>,
        again: bool,
        done: TranscribeReply,
    ) {
        if let Some(language) = language {
            *self.language.borrow_mut() = language;
        }
        {
            let mut s = self.section.borrow_mut();
            s.again = again;
            s.note.clear();
            s.asked = Some(done);
        }
        self.start_transcribing();
    }

    /// Stops transcribing, or the download it waits for.
    pub(super) fn cancel_transcribing(&self) {
        let (running, waiting) = {
            let mut s = self.section.borrow_mut();
            s.ask_after = false;
            (s.running.clone(), std::mem::take(&mut s.then_transcribe))
        };
        if let Some(cancel) = running {
            cancel.store(true, Ordering::Relaxed);
        } else if waiting {
            app().cancel_download();
        }
        self.export_cancelled();
        self.show_transcript_state();
    }

    /// Stops transcribing because the window closes.
    pub(super) fn stop_transcribing(&self) {
        let (running, asked) = {
            let mut s = self.section.borrow_mut();
            (s.running.take(), s.asked.take())
        };
        if let Some(cancel) = running {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(asked) = asked {
            asked(Err("Its editor was closed before it was done.".into()));
        }
    }

    /// A model's download went on, ended, or it was deleted.
    pub fn speech_model_changed(&self) {
        let waiting = self.section.borrow().then_transcribe;
        let app = app();
        let model = app.settings.borrow().speech_model();
        match app.model_state(model) {
            ModelState::Ready if waiting => self.start_transcribing(),
            ModelState::Missing if waiting => {
                let why = match app.download_failed() {
                    // The user chose another one meanwhile.
                    _ if app.downloading_other(model) => OTHER_MODEL.into(),
                    failed => failed.map(util::capitalized).unwrap_or_default(),
                };
                // Its dialog, if it's still open, offers to try again.
                // Nor was a new one cancelled with the one before it.
                let ended = std::mem::take(&mut self.section.borrow_mut().ask_after);
                let again = ended || (!why.is_empty() && !self.ui.get_tr_download_hidden());
                {
                    let mut s = self.section.borrow_mut();
                    s.then_transcribe = false;
                    s.asking = again;
                    s.note = why.clone();
                }
                if !again {
                    self.export_waited_for(Some(&why));
                }
            }
            _ => {}
        }
        self.show_transcript_state();
    }

    /// What the section offers and says, besides the lines.
    fn show_transcript_state(&self) {
        let app = app();
        let model = app.settings.borrow().speech_model();
        let t = self.transcript.borrow();
        let s = self.section.borrow();
        let ui = &self.ui;
        let mut stage = if s.asking { Stage::Ask } else { Stage::Idle };
        if s.running.is_some() {
            stage = Stage::Running;
        } else if s.then_transcribe {
            stage = Stage::Downloading;
            if let ModelState::Downloading(percent) = app.model_state(model) {
                ui.set_tr_progress(percent as f32 / 100.0);
                ui.set_tr_downloaded(speech::downloaded_label(model, percent).into());
            }
        }
        ui.set_tr_stage(stage as i32);
        ui.set_tr_remaking(self.remaking());
        ui.set_tr_model_size(speech::size_label(model).into());
        ui.set_tr_note(s.note.as_str().into());
        ui.set_tr_made(t.is_made());
        ui.set_tr_corrected(t.corrected() as i32);
        let missing = if t.is_made() {
            missing_label(&t.missing(&self.project.borrow()))
        } else {
            String::new()
        };
        ui.set_tr_missing(missing.into());
        let names = visor_speech::languages();
        let index = |code: &Option<String>| {
            let at = code
                .as_ref()
                .and_then(|c| names.iter().position(|n| n.0 == c));
            at.map_or(0, |i| i as i32 + 1)
        };
        let language = self.language.borrow();
        ui.set_tr_language(index(&language));
        // Another language picked than it was transcribed in.
        ui.set_tr_other_language(
            t.is_made() && language.is_some() && *language != t.heard && t.heard.is_some(),
        );
        ui.set_tr_heard(match (&t.heard, &*language) {
            (Some(code), None) => names
                .iter()
                .find(|n| n.0 == code)
                .map(|n| n.1.as_str())
                .unwrap_or_default()
                .into(),
            _ => "".into(),
        });
        self.show_export_waiting();
    }

    /// Keeps the correction being typed, if one is, before the lines change
    /// or are used.
    pub(super) fn finish_correcting(&self) {
        self.ui.invoke_finish_correcting(true);
    }

    /// Lists the lines as they now play.
    pub(super) fn show_transcript(&self) {
        if self.ui.get_tr_editing() >= 0 {
            let now = self.transcript.borrow().placed(&self.project.borrow());
            if self.section.borrow().placed != now {
                self.finish_correcting();
            }
        }
        let project = self.project.borrow();
        let t = self.transcript.borrow();
        let placed = t.placed(&project);
        let rows: Vec<TranscriptLine> = placed
            .iter()
            .map(|p| {
                let l = &t.lines[p.line];
                TranscriptLine {
                    time: util::clock((p.start as f64 / project.speed()).round() as Micros).into(),
                    text: l.text.as_str().into(),
                    voice: l.voice.is_some(),
                    chosen: false,
                }
            })
            .collect();
        {
            let mut s = self.section.borrow_mut();
            // The rows selected are others now.
            if s.placed != placed {
                s.chosen.clear();
                self.ui.set_tr_editing(-1);
            }
            s.placed = placed;
        }
        drop((project, t));
        // In place where there are as many, which keeps the list where it's
        // scrolled to.
        let model = self.ui.get_tr_lines();
        match model.as_any().downcast_ref::<VecModel<TranscriptLine>>() {
            Some(model) if model.row_count() == rows.len() => {
                for (i, row) in rows.into_iter().enumerate() {
                    if model.row_data(i).as_ref() != Some(&row) {
                        model.set_row_data(i, row);
                    }
                }
            }
            _ => self.ui.set_tr_lines(ModelRc::new(VecModel::from(rows))),
        }
        self.show_chosen_lines();
        self.show_transcript_state();
    }

    fn show_chosen_lines(&self) {
        let s = self.section.borrow();
        let model = self.ui.get_tr_lines();
        for (i, mut row) in model.iter().enumerate() {
            let chosen = s.chosen.contains(&i);
            if row.chosen != chosen {
                row.chosen = chosen;
                model.set_row_data(i, row);
            }
        }
        self.ui.set_tr_chosen(s.chosen.len() as i32);
        let one = s.chosen.first().filter(|_| s.chosen.len() == 1);
        self.ui.set_tr_one(one.map_or(-1, |&i| i as i32));
    }

    /// Highlights the line playing at source time `pos`.
    pub(super) fn show_playing_line(&self, pos: Micros) {
        let s = self.section.borrow();
        if s.placed.is_empty() {
            return;
        }
        let at = self.project.borrow().edit.to_output(pos);
        let playing = at.and_then(|at| playing_at(&s.placed, at));
        self.ui.set_tr_playing(playing.map_or(-1, |i| i as i32));
    }

    fn go_to_line(&self, i: usize) {
        let start = self.section.borrow().placed.get(i).map(|p| p.start);
        let source = start.and_then(|t| self.project.borrow().edit.to_source(t));
        if let Some(t) = source {
            self.control().seek(t);
        }
    }

    /// Cuts the parts of the video the selected lines play over.
    fn delete_lines(&self) {
        let pieces = {
            let s = self.section.borrow();
            let chosen: Vec<usize> = s.chosen.iter().copied().collect();
            Transcript::pieces(&self.project.borrow().edit, &s.placed, &chosen)
        };
        if !pieces.is_empty() {
            self.apply(|edit| edit.delete(&pieces));
        }
    }

    /// Corrects a line, by its index in the transcript, as one step to undo.
    pub fn correct_line(&self, line: usize, text: &str) -> bool {
        let step = {
            let t = self.transcript.borrow();
            let Some(l) = t.lines.get(line) else {
                return false;
            };
            Step::Line(l.voice.clone(), l.start_us, l.text.clone(), l.edited)
        };
        if !self.transcript.borrow_mut().correct(line, text) {
            return false;
        }
        self.undo.borrow_mut().push(step);
        self.redo.borrow_mut().clear();
        let _ = self.save_transcript();
        self.refresh_edit_ui();
        true
    }

    /// Undoes or redoes a correction; gives the step back from there.
    pub(super) fn set_line_text(
        &self,
        voice: Option<String>,
        start: Micros,
        text: String,
        edited: bool,
    ) -> Option<Step> {
        let was = self
            .transcript
            .borrow_mut()
            .set_text(voice.as_deref(), start, text, edited);
        let _ = self.save_transcript();
        self.refresh_edit_ui();
        was.map(|(text, edited)| Step::Line(voice, start, text, edited))
    }

    /// Before something new goes in at the recording's end: what was said in
    /// an addition undone there can't come back.
    pub(super) fn forget_undone_lines(&self) {
        // The line being corrected is known by its place among them all.
        self.finish_correcting();
        let end = self.project.borrow().duration_us;
        self.transcript.borrow_mut().forget_after(end);
    }

    /// Saves what of the transcript goes with the project as it is, if that
    /// changed. If that fails, the section says so too.
    pub(super) fn save_transcript(&self) -> Result<(), String> {
        let project = self.project.borrow();
        let kept = self.transcript.borrow().kept(&project);
        if kept == *self.saved_transcript.borrow() {
            self.section.borrow_mut().saved();
            return Ok(());
        }
        match kept.save(&self.dir, &project) {
            Ok(()) => {
                *self.saved_transcript.borrow_mut() = kept;
                self.section.borrow_mut().saved();
                Ok(())
            }
            Err(e) => {
                tracing::error!("saving the transcript failed: {e}");
                let why = format!("{NOT_SAVED}: {e}");
                self.section.borrow_mut().note = why.clone();
                *self.save_error.borrow_mut() = Some(e.to_string());
                Err(why)
            }
        }
    }

    /// The transcript, for an agent and exports.
    pub fn transcript(&self) -> Transcript {
        self.transcript.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use visor_core::edit::Range;

    const S: Micros = 1_000_000;

    #[test]
    fn lines_are_selected_as_in_a_list() {
        let (mut chosen, mut anchor) = (BTreeSet::new(), 0);
        let mut go = |i, shift, toggle| {
            click(&mut chosen, &mut anchor, i, shift, toggle);
            chosen.iter().copied().collect::<Vec<_>>()
        };
        assert_eq!(go(3, false, false), [3]);
        assert_eq!(go(5, true, false), [3, 4, 5]);
        // From the same row again.
        assert_eq!(go(1, true, false), [1, 2, 3]);
        assert_eq!(go(7, false, true), [1, 2, 3, 7]);
        assert_eq!(go(2, false, true), [1, 3, 7]);
        assert_eq!(go(4, false, false), [4]);
    }

    #[test]
    fn the_line_playing_is_the_last_that_started() {
        let at = |start, end| Placed {
            line: 0,
            start,
            end,
        };
        let placed = [at(S, 3 * S), at(2 * S, 4 * S), at(6 * S, 7 * S)];
        assert_eq!(playing_at(&placed, 0), None);
        assert_eq!(playing_at(&placed, S), Some(0));
        assert_eq!(playing_at(&placed, 2 * S), Some(1));
        assert_eq!(playing_at(&placed, 4 * S), None);
        assert_eq!(playing_at(&placed, 6 * S + 1), Some(2));
        assert_eq!(playing_at(&placed, 9 * S), None);
        assert_eq!(playing_at(&[], 0), None);
    }

    #[test]
    fn what_waits_for_the_model_is_underway() {
        let mut s = Section::default();
        assert!(!s.underway() && !s.redoing());
        // Left from the last time.
        s.again = true;
        assert!(!s.redoing());
        s.then_transcribe = true;
        assert!(s.underway() && s.redoing());
        s.then_transcribe = false;
        s.running = Some(Arc::default());
        assert!(s.redoing());
        s.again = false;
        assert!(s.underway() && !s.redoing());
    }

    #[test]
    fn only_a_failed_save_is_forgotten_once_saved() {
        let mut s = Section {
            note: format!("{NOT_SAVED}: disk full"),
            ..Section::default()
        };
        s.saved();
        assert_eq!(s.note, "");
        s.note = OTHER_MODEL.into();
        s.saved();
        assert_eq!(s.note, OTHER_MODEL);
    }

    #[test]
    fn what_is_missing_is_said() {
        let label = |recorded: &[Micros], voices: usize| {
            missing_label(&Missing {
                recorded: recorded.iter().map(|&r| Range(0, r)).collect(),
                voices: vec!["v".into(); voices],
            })
        };
        assert_eq!(label(&[], 0), "");
        assert_eq!(label(&[S / 2], 0), "");
        assert_eq!(label(&[42 * S, 60 * S], 0), "1:42 of added footage");
        assert_eq!(label(&[S / 2], 1), "a voiceover");
        assert_eq!(label(&[5 * S], 2), "0:05 of added footage and 2 voiceovers");
    }
}
