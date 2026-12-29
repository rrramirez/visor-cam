//! Gathers the stretches where someone speaks into packs as long as the
//! speech engine takes at once, and remembers where each came from. The
//! engine never gets silence, which it would "hear" words in, and its times
//! are put back where they were said.

use visor_core::Micros;

/// Samples per millisecond.
const MS: usize = visor_media::listen::LISTEN_RATE as usize / 1000;
/// The engine takes 30 s at once; a little less leaves its end quiet.
pub const LONGEST: usize = 28_000 * MS;
/// Between stretches, enough for the engine to hear a pause.
const BETWEEN: usize = 300 * MS;

/// Speech from here and there, one after the other.
#[derive(Default)]
pub struct Pack {
    pub samples: Vec<f32>,
    /// In order, without overlaps.
    stretches: Vec<Stretch>,
}

struct Stretch {
    /// Its first sample in the pack, and in the sound it's from.
    at: usize,
    from: usize,
    len: usize,
}

impl Pack {
    pub fn is_empty(&self) -> bool {
        self.stretches.is_empty()
    }

    pub fn fits(&self, len: usize) -> bool {
        self.is_empty() || self.samples.len() + BETWEEN + len <= LONGEST
    }

    /// Adds the sound that starts at sample `from` of what it's from.
    pub fn add(&mut self, from: usize, samples: &[f32]) {
        if !self.is_empty() {
            self.samples.resize(self.samples.len() + BETWEEN, 0.0);
        }
        self.stretches.push(Stretch {
            at: self.samples.len(),
            from,
            len: samples.len(),
        });
        self.samples.extend_from_slice(samples);
    }

    /// Where a word heard over `start`–`end` (in hundredths of a second of
    /// the pack) was said. The engine's times are approximate, so a word
    /// belongs to the stretch its middle is in or nearest to, and stays
    /// within it.
    pub fn said_at(&self, start: i64, end: i64) -> (Micros, Micros) {
        let sample = |cs: i64| cs.max(0) as usize * 10 * MS;
        let (start, end) = (sample(start), sample(end.max(start)));
        let middle = usize::midpoint(start, end);
        let s = self
            .stretches
            .iter()
            .min_by_key(|s| s.at.saturating_sub(middle) + middle.saturating_sub(s.at + s.len));
        let Some(s) = s else { return (0, 0) };
        let us = |sample: usize| {
            let within = sample.clamp(s.at, s.at + s.len) - s.at;
            ((s.from + within) * 1000 / MS) as Micros
        };
        (us(start), us(end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_put_back_where_they_were_said() {
        let mut p = Pack::default();
        // 2 s of speech from 10 s on, and 1 s from 60 s on: at 2.3 s of
        // the pack, after the pause between them.
        p.add(10_000 * MS, &vec![0.1; 2000 * MS]);
        p.add(60_000 * MS, &vec![0.1; 1000 * MS]);
        assert_eq!(p.samples.len(), 3300 * MS);
        assert_eq!(p.said_at(50, 100), (10_500_000, 11_000_000));
        assert_eq!(p.said_at(250, 300), (60_200_000, 60_700_000));
        // A word that runs into the pause ends with its stretch, one that
        // starts in it starts with the next, and none goes past the end.
        assert_eq!(p.said_at(150, 220), (11_500_000, 12_000_000));
        assert_eq!(p.said_at(210, 280), (60_000_000, 60_500_000));
        assert_eq!(p.said_at(320, 900), (60_900_000, 61_000_000));
    }

    #[test]
    fn a_pack_takes_what_the_engine_can_at_once() {
        let mut p = Pack::default();
        // Even a stretch that's too long has to go somewhere.
        assert!(p.fits(LONGEST + 1));
        p.add(0, &vec![0.1; 20_000 * MS]);
        assert!(p.fits(7_700 * MS));
        assert!(!p.fits(7_701 * MS));
    }
}
