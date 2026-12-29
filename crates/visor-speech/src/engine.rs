//! Hears speech in sound, with whisper.cpp. Everything runs on this
//! computer: on its graphics processor on macOS, on the processor elsewhere.

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};
use visor_core::Micros;
use visor_media::listen::LISTEN_RATE;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

use crate::lines::{Said, Words, lines};
use crate::models::Model;
use crate::packs::Pack;

/// Sound is looked through for speech this much at a time.
const BLOCK: Micros = 60_000_000;
/// The longest stretch of speech to take as one, in seconds.
const LONGEST_STRETCH: f32 = 25.0;

/// How sure it has to be that something is in another language than what was
/// heard before: a few words can sound like any.
const SURE: f32 = 0.7;

/// The language to listen for, as two-letter codes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Language {
    /// The one the user picked; without it, each part's is detected.
    pub picked: Option<String>,
    /// The one most likely: heard before, or first.
    pub heard: Option<String>,
}

impl Language {
    /// The language of what sounds like `code`, `sure` from 0 to 1.
    fn settle(&mut self, code: &str, sure: f32) -> String {
        match &self.heard {
            Some(heard) if sure < SURE => heard.clone(),
            heard => {
                if heard.is_none() {
                    self.heard = Some(code.into());
                }
                code.into()
            }
        }
    }
}

/// A loaded model. It takes some hundred MB, so it's best dropped once done.
pub struct Speech {
    whisper: WhisperContext,
    /// Tells speech from silence and noise.
    speech: WhisperVadContext,
}

impl Speech {
    /// Loads `model` from `dir`, where it was downloaded. The first time on a
    /// computer can take some seconds.
    pub fn load(dir: &Path, model: Model) -> anyhow::Result<Self> {
        can_run()?;
        // Its own log goes nowhere rather than on the terminal.
        whisper_rs::install_logging_hooks();
        let path = |p: std::path::PathBuf| {
            p.to_str()
                .map(str::to_owned)
                .context("the folder's name isn't text")
        };
        let mut params = WhisperContextParameters::default();
        params.flash_attn(true);
        let whisper = WhisperContext::new_with_params(&path(model.path(dir))?, params)
            .context("could not load the speech model")?;
        let mut params = WhisperVadContextParams::new();
        params.set_n_threads(threads());
        let speech = WhisperVadContext::new(&path(crate::models::speech_filter(dir))?, params)
            .context("could not load the speech model")?;
        Ok(Self { whisper, speech })
    }

    /// What's said in `len` of sound, which `read` gives by when it starts
    /// and for how long, at [`LISTEN_RATE`]. It's taken to be in one language,
    /// which is told from the first speech unless one is picked: in another
    /// language's, the engine translates.
    /// `progress` gets how far it is. Fails soon after `cancel` is set.
    pub fn hear(
        &mut self,
        len: Micros,
        read: &mut dyn FnMut(Micros, Micros) -> anyhow::Result<Vec<f32>>,
        language: &mut Language,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Micros),
    ) -> anyhow::Result<Vec<Said>> {
        let rate = LISTEN_RATE as usize;
        let mut state = self.whisper.create_state()?;
        let mut spoken = language.picked.clone();
        let mut words = Words::default();
        let mut pack = Pack::default();
        // Sound not looked through yet, or that speech may go on from, and
        // its first sample's place.
        let (mut sound, mut from): (Vec<f32>, usize) = (Vec::new(), 0);
        let mut at = 0;
        while at < len {
            check(cancel)?;
            let block = BLOCK.min(len - at);
            sound.extend(read(at, block)?);
            at += block;
            let stretches = self.stretches(&sound)?;
            let mut done = sound.len();
            for (i, &(start, end)) in stretches.iter().enumerate() {
                // Speech up to the end of the block may go on in the next.
                let cut = at < len && i + 1 == stretches.len() && end + rate / 2 > sound.len();
                if cut && end - start < (LONGEST_STRETCH as usize) * rate {
                    done = start;
                    break;
                }
                let stretch = &sound[start..end];
                if !pack.fits(stretch.len()) {
                    if spoken.is_none() {
                        spoken = self.language_of(&mut state, &pack, language)?;
                    }
                    self.hear_pack(&mut state, &pack, spoken.as_deref(), cancel, &mut words)?;
                    pack = Pack::default();
                    progress(((from + start) as u64) * 1_000_000 / rate as u64);
                }
                pack.add(from + start, stretch);
            }
            if done == sound.len() && at < len && stretches.last().is_none_or(|s| s.1 < sound.len())
            {
                // The next words may start right at the end.
                done = done
                    .saturating_sub(rate / 5)
                    .max(stretches.last().map_or(0, |s| s.1));
            }
            sound.drain(..done);
            from += done;
        }
        if !pack.is_empty() {
            if spoken.is_none() {
                spoken = self.language_of(&mut state, &pack, language)?;
            }
            self.hear_pack(&mut state, &pack, spoken.as_deref(), cancel, &mut words)?;
        }
        progress(len);
        Ok(lines(&words.finish()))
    }

    /// Where someone speaks in `sound`, in samples.
    fn stretches(&mut self, sound: &[f32]) -> anyhow::Result<Vec<(usize, usize)>> {
        let mut params = WhisperVadParams::new();
        params.set_min_silence_duration(300);
        params.set_speech_pad(150);
        params.set_max_speech_duration(LONGEST_STRETCH);
        let found = self.speech.segments_from_samples(params, sound)?;
        let sample =
            |cs: f32| ((cs.max(0.0) * LISTEN_RATE as f32 / 100.0) as usize).min(sound.len());
        let mut out: Vec<(usize, usize)> = Vec::new();
        for s in found {
            let start = sample(s.start).max(out.last().map_or(0, |l| l.1));
            let end = sample(s.end);
            if start < end {
                out.push((start, end));
            }
        }
        Ok(out)
    }

    /// What language `pack` is in.
    fn language_of(
        &self,
        state: &mut WhisperState,
        pack: &Pack,
        language: &mut Language,
    ) -> anyhow::Result<Option<String>> {
        let threads = threads() as usize;
        state.pcm_to_mel(&pack.samples, threads)?;
        let (id, sure) = state.lang_detect(0, threads)?;
        let sure = sure.get(id as usize).copied().unwrap_or_default();
        Ok(whisper_rs::get_lang_str(id).map(|code| language.settle(code, sure)))
    }

    fn hear_pack(
        &self,
        state: &mut WhisperState,
        pack: &Pack,
        language: Option<&str>,
        cancel: &AtomicBool,
        words: &mut Words,
    ) -> anyhow::Result<()> {
        check(cancel)?;
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(language);
        p.set_n_threads(threads());
        p.set_token_timestamps(true);
        p.set_suppress_nst(true);
        p.set_no_context(true);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_special(false);
        p.set_print_timestamps(false);
        // SAFETY: the callback reads the flag, which outlives `full` below,
        // as `p` isn't used after it. (whisper-rs's own safe wrapper hands
        // its callback a pointer of another type.)
        unsafe {
            p.set_abort_callback(Some(cancelled));
            p.set_abort_callback_user_data(std::ptr::from_ref(cancel).cast_mut().cast());
        }
        let result = state.full(p, &pack.samples);
        check(cancel)?;
        result.context("could not listen to the recording")?;
        let end = self.whisper.token_eot();
        for segment in state.as_iter() {
            let tokens = (0..segment.n_tokens()).filter_map(|i| segment.get_token(i));
            let heard: Vec<_> = tokens.filter(|t| t.token_id() < end).collect();
            let sure = heard.iter().map(|t| t.token_probability()).sum::<f32>()
                / heard.len().max(1) as f32;
            // Noise taken for speech.
            if segment.no_speech_probability() > 0.6 && sure < 0.5 {
                continue;
            }
            words.start_anew();
            for t in heard {
                let data = t.token_data();
                let (start, end) = pack.said_at(data.t0, data.t1);
                words.add(start, end, t.to_bytes()?);
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn cancelled(flag: *mut c_void) -> bool {
    // SAFETY: always given the flag set beside it.
    unsafe { &*flag.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}

fn check(cancel: &AtomicBool) -> anyhow::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(())
}

/// Half the processor's threads, so the rest of Visor stays quick.
fn threads() -> i32 {
    let all = std::thread::available_parallelism().map_or(4, usize::from);
    (all / 2).clamp(1, 8) as i32
}

/// The engine is built for processors from about 2013 on: an older one would
/// crash.
fn can_run() -> anyhow::Result<()> {
    #[cfg(target_arch = "x86_64")]
    if !(is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("f16c")
        && is_x86_feature_detected!("bmi2"))
    {
        bail!("this computer's processor is too old to transcribe");
    }
    Ok(())
}

/// The languages it can hear: code and English name, by name.
pub fn languages() -> Vec<(&'static str, String)> {
    let mut all: Vec<_> = (0..=whisper_rs::get_lang_max_id())
        .filter_map(|id| {
            let name = whisper_rs::get_lang_str_full(id)?;
            let mut letters = name.chars();
            let first = letters.next()?.to_uppercase().to_string();
            Some((whisper_rs::get_lang_str(id)?, first + letters.as_str()))
        })
        .collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_unclear_words_are_in_the_language_heard_before() {
        let mut l = Language::default();
        assert_eq!(l.settle("en", 0.4), "en");
        assert_eq!(l.settle("cy", 0.5), "en");
        assert_eq!(l.settle("es", 0.95), "es");
        // What most of it is in stays the likely one.
        assert_eq!(l.heard.as_deref(), Some("en"));
    }
}
