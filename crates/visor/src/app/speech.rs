//! Transcribing in the background, for the editor and agents, and
//! downloading the speech models.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use slint::{Model as _, ModelRc, SharedString, VecModel};
use visor_core::transcript::Missing;
use visor_core::{Project, Transcript};
use visor_speech::{Heard, Language, Model, Speech};

use super::{App, post};
use crate::util;

/// The model download going on, or how the last one ended.
#[derive(Default)]
pub struct SpeechState {
    download: Option<Download>,
    failed: Option<String>,
}

struct Download {
    model: Model,
    cancel: Arc<AtomicBool>,
    percent: u32,
}

/// What there is of a model, for the editor and Preferences to show.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelState {
    Missing,
    /// How far, in percent.
    Downloading(u32),
    Ready,
}

/// The flags that cancel what's transcribing now, so quitting can stop it
/// and wait: the engine mustn't be running as the process ends.
static RUNNING: (Mutex<Vec<Arc<AtomicBool>>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());
/// One at a time: each takes some hundred MB and the whole processor.
static TURN: Mutex<()> = Mutex::new(());

/// Listens to `missing` of `project`, in `dir`, on a thread of its own.
/// `progress` hears each percent, and `done` what was heard, or why not;
/// both there.
#[allow(clippy::too_many_arguments)]
pub fn transcribe(
    dir: PathBuf,
    project: Project,
    missing: Missing,
    model: Model,
    language: Language,
    cancel: Arc<AtomicBool>,
    mut progress: impl FnMut(u32) + Send + 'static,
    done: impl FnOnce(Result<Heard, String>) + Send + 'static,
) {
    RUNNING.0.lock().unwrap().push(cancel.clone());
    std::thread::spawn(move || {
        let run = || {
            let _turn = loop {
                if cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("cancelled");
                }
                match TURN.try_lock() {
                    Ok(turn) => break turn,
                    // One that panicked leaves nothing behind.
                    Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            };
            let started = std::time::Instant::now();
            let mut speech = Speech::load(&models_dir()?, model)?;
            let mut last = 0;
            let heard = visor_speech::transcribe(
                &mut speech,
                &dir,
                &project,
                &missing,
                language,
                &cancel,
                &mut |p| {
                    let percent = (p * 100.0) as u32;
                    if percent != last {
                        last = percent;
                        progress(percent);
                    }
                },
            )?;
            tracing::info!(?model, took = ?started.elapsed(), "transcribed {}", dir.display());
            Ok(heard)
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("something went wrong; it's in Visor's log")));
        {
            let mut running = RUNNING.0.lock().unwrap();
            running.retain(|c| !Arc::ptr_eq(c, &cancel));
            RUNNING.1.notify_all();
        }
        done(result.map_err(|e| format!("{e:#}")));
    });
}

/// Cancels what's transcribing and waits until it has stopped.
pub fn stop_all() {
    let running = RUNNING.0.lock().unwrap();
    for cancel in running.iter() {
        cancel.store(true, Ordering::Relaxed);
    }
    let wait = Duration::from_secs(10);
    let _ = RUNNING
        .1
        .wait_timeout_while(running, wait, |r| !r.is_empty());
}

/// Where the speech models are kept.
pub fn models_dir() -> anyhow::Result<PathBuf> {
    dirs::data_dir()
        .map(|d| d.join("Visor").join("models"))
        .ok_or_else(|| anyhow::anyhow!("there's no folder for the speech model"))
}

/// A model's size, as "191 MB".
pub fn size_label(model: Model) -> String {
    format!("{:.0} MB", model.size() as f64 / 1e6)
}

/// How much of `model` is here: "111 of 191 MB".
pub fn downloaded_label(model: Model, percent: u32) -> String {
    let here = model.size() as f64 / 1e6 * f64::from(percent) / 100.0;
    format!("{here:.0} of {}", size_label(model))
}

impl App {
    /// Whether `model` is here, or how far its download is.
    pub fn model_state(&self, model: Model) -> ModelState {
        if let Some(d) = &self.speech.borrow().download
            && d.model == model
        {
            return ModelState::Downloading(d.percent);
        }
        match models_dir() {
            Ok(dir) if model.is_ready(&dir) => ModelState::Ready,
            _ => ModelState::Missing,
        }
    }

    /// Why the last download failed, until another one starts.
    pub fn download_failed(&self) -> Option<String> {
        self.speech.borrow().failed.clone()
    }

    /// Whether another model than `model` is being downloaded: one at a
    /// time.
    pub fn downloading_other(&self, model: Model) -> bool {
        let speech = self.speech.borrow();
        speech.download.as_ref().is_some_and(|d| d.model != model)
    }

    /// Whether the download going on was cancelled, and is about to end.
    pub fn download_is_ending(&self) -> bool {
        let speech = self.speech.borrow();
        let download = speech.download.as_ref();
        download.is_some_and(|d| d.cancel.load(Ordering::Relaxed))
    }

    /// Downloads a model, because the user asked to.
    pub fn download_model(&self, model: Model) {
        if self.speech.borrow().download.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.speech.borrow_mut() = SpeechState {
            download: Some(Download {
                model,
                cancel: cancel.clone(),
                percent: 0,
            }),
            failed: None,
        };
        self.speech_changed();
        std::thread::spawn(move || {
            let mut last = 0;
            let result = models_dir().and_then(|dir| {
                model.download(&dir, &cancel, &mut |p| {
                    let percent = (p * 100.0) as u32;
                    if percent != last {
                        last = percent;
                        post(move |app| app.download_at(percent));
                    }
                })
            });
            let cancelled = cancel.load(Ordering::Relaxed);
            post(move |app| {
                let failed = match result {
                    Ok(()) => {
                        tracing::info!(?model, "speech model downloaded");
                        None
                    }
                    Err(_) if cancelled => None,
                    Err(e) => {
                        tracing::warn!(?model, "speech model not downloaded: {e:#}");
                        // The context says what to do; the cause is logged.
                        Some(e.to_string())
                    }
                };
                *app.speech.borrow_mut() = SpeechState {
                    download: None,
                    failed,
                };
                app.speech_changed();
            });
        });
    }

    fn download_at(&self, percent: u32) {
        if let Some(d) = &mut self.speech.borrow_mut().download {
            d.percent = percent;
        }
        self.speech_changed();
    }

    pub fn cancel_download(&self) {
        if let Some(d) = &self.speech.borrow().download {
            d.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Deletes a downloaded model.
    pub fn delete_model(&self, model: Model) {
        if let Err(e) = models_dir().and_then(|dir| Ok(model.delete(&dir)?)) {
            tracing::warn!(?model, "could not delete the speech model: {e:#}");
        }
        self.speech_changed();
    }

    /// Shows the speech model in Preferences.
    pub(super) fn sync_speech_preferences(&self) {
        let prefs = self.prefs.borrow();
        let Some(ui) = &*prefs else { return };
        let names = Model::ALL.map(|m| {
            let name = match m {
                Model::Small => "Small",
                Model::Accurate => "More accurate, slower",
            };
            SharedString::from(format!("{name} ({})", size_label(m)))
        });
        if ui.get_models().row_count() == 0 {
            ui.set_models(ModelRc::new(VecModel::from(names.to_vec())));
        }
        let model = self.settings.borrow().speech_model();
        ui.set_model(i32::from(model == Model::Accurate));
        ui.set_model_state(match self.model_state(model) {
            ModelState::Missing => 0,
            ModelState::Downloading(percent) => {
                ui.set_model_progress(percent as f32 / 100.0);
                1
            }
            ModelState::Ready => 2,
        });
        let note = if self.downloading_other(model) {
            "The other model is being downloaded.".into()
        } else {
            self.download_failed()
                .map(util::capitalized)
                .unwrap_or_default()
        };
        ui.set_model_note(note.into());
    }

    /// Shows a model's download, or that it's here or gone, everywhere.
    pub(super) fn speech_changed(&self) {
        self.sync_speech_preferences();
        let editors: Vec<_> = self.editors.borrow().iter().cloned().collect();
        for editor in editors {
            editor.speech_model_changed();
        }
    }
}

/// Whether the recorded sound over `missing` is still what it was in
/// `before`, now that `now` is the project: what was added could have been
/// undone, and something else added there.
fn same_sound(before: &Project, now: &Project, heard: &Heard) -> bool {
    use visor_core::TrackKind::{Mic, System};
    heard.recorded.iter().all(|(range, _)| {
        [Mic, System].into_iter().all(|kind| {
            let of = |p: &Project| -> Vec<_> {
                let parts = p.parts(kind).into_iter();
                parts
                    .filter(|p| p.file.is_some() && p.start < range.1 && p.end > range.0)
                    .map(|p| (p.start, p.file))
                    .collect()
            };
            // Undone and not replaced is fine too: it can be redone.
            range.0 >= now.duration_us || of(before) == of(now)
        })
    })
}

/// Adds what was `heard` in the recording as it was in `of` to its
/// transcript `t`, or replaces that when it was made `again`, now that the
/// recording is `project`.
pub fn keep(
    t: &mut Transcript,
    of: &Project,
    project: &Project,
    heard: Heard,
    language: Option<String>,
    again: bool,
) -> Result<(), String> {
    if !same_sound(of, project, &heard) {
        return Err("The recording changed meanwhile. Transcribe it again.".into());
    }
    if again {
        *t = Transcript::default();
    }
    t.language = language;
    heard.add_to(t);
    Ok(())
}

/// Writes the subtitles of the video at `video` beside it, with its name.
pub fn write_subtitles(video: &Path, srt: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    std::fs::write(video.with_extension("srt"), srt)
        .context("the video was saved, but not its subtitle file")
}

#[cfg(test)]
mod tests {
    use super::*;
    use visor_core::edit::Range;
    use visor_core::{Track, Tracks};

    #[test]
    fn what_was_heard_counts_only_if_the_sound_is_still_there() {
        let track = |file: &str| Track {
            file: file.into(),
            width: None,
            height: None,
            fps: None,
            start_us: None,
        };
        let with = |file: Option<&str>| {
            let mut p = Project::new("a", "", 10);
            p.tracks.mic = Some(track("mic.m4a"));
            if let Some(file) = file {
                p.begin_take(Tracks {
                    mic: Some(track(file)),
                    ..Tracks::default()
                });
                p.finish_take(10, Vec::new());
            }
            p
        };
        let heard = Heard {
            recorded: vec![(Range(10, 20), Vec::new())],
            ..Heard::default()
        };
        let before = with(Some("mic-2.m4a"));
        assert!(same_sound(&before, &before, &heard));
        assert!(same_sound(&before, &with(None), &heard));
        assert!(!same_sound(&before, &with(Some("mic-3.m4a")), &heard));
        // Something silent there instead.
        let mut silent = with(None);
        silent.begin_take(Tracks::default());
        silent.finish_take(10, Vec::new());
        assert!(!same_sound(&before, &silent, &heard));
    }

    #[test]
    fn models_say_how_large_they_are() {
        assert_eq!(size_label(Model::Small), "191 MB");
        assert_eq!(size_label(Model::Accurate), "575 MB");
        assert_eq!(downloaded_label(Model::Small, 0), "0 of 191 MB");
        assert_eq!(downloaded_label(Model::Small, 58), "111 of 191 MB");
        assert_eq!(downloaded_label(Model::Small, 100), "191 of 191 MB");
    }
}
