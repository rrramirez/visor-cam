//! A project's sound as speech recognition wants it: one channel at 16 kHz.

use std::path::Path;

use visor_core::{Micros, Part, Project, Speed};

use crate::Resampler;
use crate::audio_writer::{CHANNELS, SAMPLE_RATE};
use crate::decode::AudioReader;
use crate::timeline::{AudioMix, micros_to_samples};

/// Samples per second of what [`Listener::read`] gives.
pub const LISTEN_RATE: u32 = 16_000;

pub struct Listener(AudioMix);

impl Listener {
    /// What was recorded or added (microphone and computer sound together),
    /// in source time. At its full level under voiceovers too: they can be
    /// taken out again. `None` if there's no such sound.
    pub fn recorded(dir: &Path, project: &Project) -> anyhow::Result<Option<Self>> {
        let mut project = project.clone();
        project.voiceovers.clear();
        Ok(AudioMix::recorded(dir, &project)?.map(Self))
    }

    /// A sound file in `dir`, such as a voiceover's, and how long it is.
    pub fn file(dir: &Path, file: &str) -> anyhow::Result<(Self, Micros)> {
        let len = AudioReader::open(&dir.join(file))?.duration();
        let whole = Part {
            start: 0,
            end: len,
            file: Some(file.into()),
            offset: 0,
            speed: Speed::NORMAL,
        };
        Ok((Self(AudioMix::voices(dir, &[whole])?), len))
    }

    /// The sound from `at` on, for `len`; silent where there's none.
    pub fn read(&mut self, at: Micros, len: Micros) -> anyhow::Result<Vec<f32>> {
        let from = micros_to_samples(at);
        let frames = (micros_to_samples(at + len) - from).max(0) as usize;
        let stereo = self.0.read(from, frames)?;
        // FFmpeg would make one channel louder than either of the two.
        let one: Vec<f32> = stereo
            .chunks_exact(usize::from(CHANNELS))
            .map(|c| c.iter().sum::<f32>() / f32::from(CHANNELS))
            .collect();
        let mut mono = Vec::with_capacity(frames / 3 + 16);
        let mut to = Resampler::new(SAMPLE_RATE, 1, LISTEN_RATE, 1)?;
        to.process(&one, &mut mono)?;
        to.flush(&mut mono)?;
        // Exactly as long as asked, so what's read in turn stays in time.
        mono.resize(frames * LISTEN_RATE as usize / SAMPLE_RATE as usize, 0.0);
        Ok(mono)
    }
}
