//! Listens to what of a project hasn't been transcribed.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::Context;
use visor_core::edit::Range;
use visor_core::transcript::{Line, Missing};
use visor_core::{Micros, Project, Transcript};
use visor_media::listen::Listener;

use crate::{Language, Said, Speech};

/// What was heard, to add to the project's transcript.
#[derive(Debug, Default)]
pub struct Heard {
    pub language: Option<String>,
    pub recorded: Vec<(Range, Vec<Line>)>,
    pub voices: Vec<(String, Vec<Line>)>,
}

impl Heard {
    /// Adds it to `transcript`, without what `project` has lost since.
    pub fn add_to(self, transcript: &mut Transcript, project: &Project) {
        if self.language.is_some() {
            transcript.heard = self.language;
        }
        for (range, lines) in self.recorded {
            transcript.add_recorded(range, lines);
        }
        for (voice, lines) in self.voices {
            transcript.add_voice(voice, lines);
        }
        transcript.forget_gone(project);
    }
}

/// Listens to `missing` of the project in `dir`, each take and voiceover in
/// its own language unless one is picked. `progress` goes from 0 to 1. Fails soon
/// after `cancel` is set.
pub fn transcribe(
    speech: &mut Speech,
    dir: &Path,
    project: &Project,
    missing: &Missing,
    mut language: Language,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> anyhow::Result<Heard> {
    let mut heard = Heard::default();
    let mut voices = Vec::new();
    for voice in &missing.voices {
        let (listener, len) = Listener::file(dir, voice)
            .with_context(|| format!("could not open the voiceover {voice}"))?;
        voices.push((voice, listener, len));
    }
    let total = missing.recorded.iter().map(Range::len).sum::<Micros>()
        + voices.iter().map(|v| v.2).sum::<Micros>();
    let mut before = 0;
    let mut hear = |listener: &mut Listener, range: Range, voice: Option<&String>| {
        let said = speech.hear(
            range.len(),
            &mut |at, len| listener.read(range.0 + at, len),
            &mut language,
            cancel,
            &mut |at| progress((before + at) as f32 / total.max(1) as f32),
        )?;
        before += range.len();
        let line = |s: Said| Line {
            start_us: range.0 + s.start,
            end_us: (range.0 + s.end).min(range.1),
            text: s.text,
            voice: voice.cloned(),
            edited: false,
        };
        anyhow::Ok(said.into_iter().map(line).collect::<Vec<_>>())
    };
    if !missing.recorded.is_empty() {
        let mut listener =
            Listener::recorded(dir, project)?.context("the recording has no sound")?;
        for &range in &missing.recorded {
            let lines = hear(&mut listener, range, None)?;
            heard.recorded.push((range, lines));
        }
    }
    for (voice, mut listener, len) in voices {
        let lines = hear(&mut listener, Range(0, len), Some(voice))?;
        heard.voices.push((voice.clone(), lines));
    }
    heard.language = language.picked.or(language.heard);
    Ok(heard)
}
