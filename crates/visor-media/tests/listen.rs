mod common;

use common::*;
use visor_media::listen::{LISTEN_RATE, Listener};

const S: u64 = 1_000_000;

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0f32, |m, s| m.max(s.abs()))
}

#[test]
fn everything_recorded_is_heard_together_in_time() {
    // Mic 0.4 and system 0.2, the same tone.
    let (dir, p) = project("listen", 4);
    let mut l = Listener::recorded(&dir, &p).unwrap().unwrap();
    let one = l.read(S, S).unwrap();
    assert_eq!(one.len(), LISTEN_RATE as usize);
    let heard = peak(&one[1000..15_000]);
    assert!((0.5..0.7).contains(&heard), "{heard}");
    // Past the end is silence, not an error, and going back works.
    let after = l.read(10 * S, S).unwrap();
    assert_eq!((after.len(), peak(&after)), (LISTEN_RATE as usize, 0.0));
    assert!(peak(&l.read(0, S).unwrap()) > 0.5);
    cleanup(&dir);
}

#[test]
fn a_voiceovers_file_is_heard_on_its_own() {
    let dir = temp_dir("listen-voice");
    // Quiet for a second, then a tone.
    write_tone_with(&dir.join("voice-1.m4a"), 3 * S, |us| {
        if us < S { 0.0 } else { 0.5 }
    });
    let (mut l, len) = Listener::file(&dir, "voice-1.m4a").unwrap();
    assert!(len.abs_diff(3 * S) < 60_000, "{len}");
    let all = l.read(0, len).unwrap();
    let rate = LISTEN_RATE as usize;
    assert!(peak(&all[..rate * 9 / 10]) < 0.05);
    assert!(peak(&all[rate * 11 / 10..rate * 2]) > 0.4);
    cleanup(&dir);
}

#[test]
fn a_recording_without_sound_has_nothing_to_listen_to() {
    let (dir, mut p) = project("listen-mute", 2);
    p.tracks.mic = None;
    p.tracks.system = None;
    assert!(Listener::recorded(&dir, &p).unwrap().is_none());
    cleanup(&dir);
}
