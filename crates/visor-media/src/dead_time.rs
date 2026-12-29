//! Finding dead time: stretches where nothing changes on screen and nothing
//! is heard, which make a demo drag. The editor offers to cut them, and
//! agents can ask for them.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::bail;

use ffmpeg_next::format;
use visor_core::{EditList, Micros, Part, Project, Range, TrackKind};

use crate::decode::{AudioReader, VideoReader};

/// Screen frames are compared this wide, in grey: enough to see typing or
/// the pointer move, little enough to be quick.
const SCAN_WIDTH: u32 = 640;
/// A pixel changed if its grey level moved by more than this (out of 255),
/// past compression noise.
const PIXEL_CHANGE: u8 = 24;
/// The screen changed if this many pixels did since it last changed: a
/// few typed characters, or the pointer moving (where it was, and where it
/// is). A spinner turning or a clock ticking in place differs from the
/// last change by its few pixels only, however long it goes on.
const CHANGED_PIXELS: usize = 32;
/// Screen frames are compared at most this often: a change of the
/// screen shows in its next frame anyway, and it's quicker.
const SAMPLE: Micros = 100_000;
/// A change that adds up to `CHANGED_PIXELS` began with its first changed
/// pixel, at most this long before: typing is busy from its first key, not
/// only every few keys.
const LOOKBACK: Micros = 1_500_000;
/// A smaller change of at least this many pixels (a box ticked) happened
/// if the screen then stays still this long. A spinner turning or a clock
/// ticking seconds never does; a clock showing only minutes does, once a
/// minute, which keeps a moment of dead time around each tick.
const SMALL_PIXELS: usize = 3;
const SETTLE: Micros = 1_500_000;
/// Sound is measured in windows this long.
const WINDOW: Micros = 50_000;
/// Sound counts once it lasts this many windows, so a lone click doesn't.
const MIN_SOUND_WINDOWS: usize = 2;
/// Sound is heard if its level is this many times its track's quietest (its
/// background noise), and at least `MIN_LEVEL`.
const ABOVE_NOISE: f32 = 4.0;
const MIN_LEVEL: f32 = 0.004;
/// Kept on each side of something happening, so cuts don't clip it.
const MARGIN: Micros = 300_000;
/// The shortest dead time worth cutting, unless asked otherwise.
pub const MIN_LEN: Micros = 2_000_000;

/// The stretches of the recording in `dir` that play for at least `min_len`
/// (at their clips' own speeds) where
/// the screen stays still and nothing is heard, leaving out what the edit
/// already cuts, and images. Decodes the whole recording, so run it off the UI thread;
/// it fails soon after `cancel` is set.
pub fn find(
    dir: &Path,
    project: &Project,
    min_len: Micros,
    cancel: &AtomicBool,
) -> anyhow::Result<Vec<Range>> {
    // An image shows for as long as it was asked to.
    let mut active = project.stills();
    if project.has_track(TrackKind::Screen) {
        let size = project
            .tracks
            .screen
            .as_ref()
            .and_then(|t| t.width.zip(t.height));
        let parts = project.parts(TrackKind::Screen);
        screen_changes(dir, &parts, size, cancel, &mut active)?;
    }
    let audio: Vec<_> = [TrackKind::Mic, TrackKind::System, TrackKind::Voice]
        .into_iter()
        .filter(|&k| project.has_track(k))
        .map(|k| (k, project.parts(k)))
        .collect();
    sounds(dir, project, &audio, cancel, &mut active)?;
    Ok(quiet_stretches(
        active,
        project.duration_us,
        &project.edit,
        min_len,
    ))
}

fn check(cancel: &AtomicBool) -> anyhow::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(())
}

/// Adds the times the screen changed, against the last frame that did, so
/// slow changes add up too. `size` is the track's, if known.
fn screen_changes(
    dir: &Path,
    parts: &[Part],
    size: Option<(u32, u32)>,
    cancel: &AtomicBool,
    active: &mut Vec<Range>,
) -> anyhow::Result<()> {
    let (w, h) = match size {
        Some(size) => size,
        None => VideoReader::open_parts(dir, parts, None)?.size(),
    };
    let sw = SCAN_WIDTH.min(w.max(2)) & !1;
    let sh = ((u64::from(h) * u64::from(sw) / u64::from(w.max(1))) as u32).max(2) & !1;
    let mut reader = VideoReader::open_parts(dir, parts, Some((format::Pixel::GRAY8, sw, sh)))?;
    let (sw, sh) = (sw as usize, sh as usize);
    let mut scan = ScreenScan::default();
    let mut pixels = vec![0u8; sw * sh];
    let mut next_sample = 0;
    while let Some((at, raw)) = reader.next_decoded()? {
        if at < next_sample {
            continue;
        }
        check(cancel)?;
        next_sample = at + SAMPLE;
        let frame = reader.convert(raw)?;
        let (data, stride) = (frame.data(0), frame.stride(0));
        for (row, out) in pixels.chunks_exact_mut(sw).enumerate() {
            out.copy_from_slice(&data[row * stride..row * stride + sw]);
        }
        scan.sample(at, &pixels, active);
    }
    Ok(())
}

/// Finds when the screen changed, from frames in order.
#[derive(Default)]
struct ScreenScan {
    /// The frame when the screen last changed.
    reference: Option<Vec<u8>>,
    /// The frame before.
    previous: Vec<u8>,
    /// When the screen first differed from the reference, and has since.
    first_change: Option<Micros>,
    /// When a small change was made, if the screen has kept still since.
    settling: Option<Micros>,
}

impl ScreenScan {
    fn sample(&mut self, at: Micros, pixels: &[u8], active: &mut Vec<Range>) {
        let Some(reference) = &self.reference else {
            // The first frame is where it starts, not something happening.
            self.reference = Some(pixels.to_vec());
            self.previous = pixels.to_vec();
            return;
        };
        let changed = differing(reference, pixels, CHANGED_PIXELS);
        let moved = differing(&self.previous, pixels, 1) > 0;
        self.previous.copy_from_slice(pixels);
        if changed == CHANGED_PIXELS {
            let from = self
                .first_change
                .unwrap_or(at)
                .max(at.saturating_sub(LOOKBACK));
            active.push(Range(from, at));
            self.reference = Some(pixels.to_vec());
            (self.first_change, self.settling) = (None, None);
        } else if changed == 0 {
            // Back as it was (a cursor blinking): nothing changed after all.
            (self.first_change, self.settling) = (None, None);
        } else {
            self.first_change.get_or_insert(at);
            if moved {
                self.settling = (changed >= SMALL_PIXELS).then_some(at);
            } else if let Some(since) = self.settling.filter(|&t| at - t >= SETTLE) {
                active.push(Range(since, since));
                self.settling = None;
            }
        }
    }
}

/// How many pixels differ between two frames, counting up to `max`.
fn differing(a: &[u8], b: &[u8], max: usize) -> usize {
    a.iter()
        .zip(b)
        .filter(|(a, b)| a.abs_diff(**b) > PIXEL_CHANGE)
        .take(max)
        .count()
}

/// Adds the stretches where any of the audio tracks is heard, each above
/// its own background noise: music playing doesn't drown out talking.
fn sounds(
    dir: &Path,
    project: &Project,
    tracks: &[(TrackKind, Vec<Part>)],
    cancel: &AtomicBool,
    active: &mut Vec<Range>,
) -> anyhow::Result<()> {
    let stills = project.stills();
    let windows = (project.duration_us / WINDOW) as usize + 1;
    let mut heard = vec![false; windows];
    for (kind, parts) in tracks {
        let mut sums = vec![(0f64, 0u32); windows];
        let mut reader = AudioReader::open_parts(dir, parts)?;
        while let Some((at, samples)) = reader.next_chunk()? {
            check(cancel)?;
            for (i, pair) in samples.as_chunks::<2>().0.iter().enumerate() {
                let t = at + i as u64 * 1_000_000 / 48_000;
                let w = ((t / WINDOW) as usize).min(windows - 1);
                let s = f64::from((pair[0] + pair[1]) / 2.0);
                sums[w].0 += s * s;
                sums[w].1 += 1;
            }
        }
        let levels: Vec<f32> = sums
            .into_iter()
            .map(|(sum, n)| (sum / f64::from(n.max(1))).sqrt() as f32)
            .collect();
        // An image, or a take without this track, is silent as nothing was
        // recorded there: that says nothing of the noise where it was. The
        // silence around a voiceover is its quiet, though.
        let measured = |w: Range| {
            !stills.iter().any(|s| s.0 < w.1 && w.0 < s.1)
                && (*kind == TrackKind::Voice
                    || parts
                        .iter()
                        .any(|p| p.file.is_some() && p.start <= w.0 && w.1 <= p.end))
        };
        let recorded: Vec<f32> = (0u64..)
            .zip(&levels)
            .filter(|(i, _)| measured(Range(i * WINDOW, (i + 1) * WINDOW)))
            .map(|(_, &level)| level)
            .collect();
        add_heard(&levels, loudness_threshold(&recorded), &mut heard);
    }
    let mut run_start = None;
    for (i, &heard) in heard.iter().chain([&false]).enumerate() {
        match (heard, run_start) {
            (true, None) => run_start = Some(i),
            (false, Some(start)) => {
                if i - start >= MIN_SOUND_WINDOWS {
                    active.push(Range(start as u64 * WINDOW, i as u64 * WINDOW));
                }
                run_start = None;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Marks where a track with these `levels` is heard, above `threshold`.
fn add_heard(levels: &[f32], threshold: f32, heard: &mut [bool]) {
    for (heard, &level) in heard.iter_mut().zip(levels) {
        *heard |= level > threshold;
    }
}

/// The level above which something is heard: well over the background
/// noise, taken as the level of the quietest tenth of what was recorded.
fn loudness_threshold(levels: &[f32]) -> f32 {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let noise = sorted.get(sorted.len() / 10).copied().unwrap_or(0.0);
    (noise * ABOVE_NOISE).max(MIN_LEVEL)
}

/// The gaps between `active` stretches, less a margin by each, within
/// what `edit` keeps and at least `min_len` long as its clips play (at
/// their own speeds).
fn quiet_stretches(
    mut active: Vec<Range>,
    duration: Micros,
    edit: &EditList,
    min_len: Micros,
) -> Vec<Range> {
    active.sort_by_key(|r| r.0);
    let mut gaps = Vec::new();
    // The start of the recording, before anything happens, can go whole.
    let mut quiet_from = 0;
    for r in &active {
        let to = r.0.saturating_sub(MARGIN);
        if to > quiet_from {
            gaps.push(Range(quiet_from, to));
        }
        quiet_from = quiet_from.max(r.1 + MARGIN);
    }
    if quiet_from < duration {
        gaps.push(Range(quiet_from, duration));
    }
    // Clips split but not moved apart are one stretch of video here.
    let kept = EditList::joined(edit.ranges().to_vec());
    let mut out = Vec::new();
    for gap in gaps {
        for kept in &kept {
            let piece = Range(gap.0.max(kept.0), gap.1.min(kept.1));
            if piece.1 > piece.0 && edit.played(piece) >= min_len {
                out.push(piece);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Micros = 1_000_000;

    #[test]
    fn gaps_between_activity_less_margins() {
        let edit = EditList::full(20 * S);
        // Busy 1–2 s, a click at 8 s, talking 9–10 s.
        let active = vec![Range(9 * S, 10 * S), Range(S, 2 * S), Range(8 * S, 8 * S)];
        assert_eq!(
            quiet_stretches(active, 20 * S, &edit, 2 * S),
            [
                // 2.3–7.7 s, and the end; not the 0.7 s before 1 s, nor
                // the 0.4 s between the click and the talking.
                Range(2 * S + MARGIN, 8 * S - MARGIN),
                Range(10 * S + MARGIN, 20 * S),
            ]
        );
    }

    #[test]
    fn the_start_and_what_is_cut_already() {
        let mut edit = EditList::full(20 * S);
        edit.cut(4 * S, 6 * S);
        let active = vec![Range(10 * S, 10 * S)];
        // Quiet until 9.7 s, less the cut 4–6 s, and after 10.3 s.
        assert_eq!(
            quiet_stretches(active, 20 * S, &edit, 3 * S),
            [
                Range(0, 4 * S),
                Range(6 * S, 10 * S - MARGIN),
                Range(10 * S + MARGIN, 20 * S),
            ]
        );
        // Nothing happens at all: all of it, around the cut.
        assert_eq!(
            quiet_stretches(Vec::new(), 20 * S, &edit, 3 * S),
            [Range(0, 4 * S), Range(6 * S, 20 * S)]
        );
    }

    #[test]
    fn a_split_doesnt_hide_a_pause() {
        // Still from 4 s to 7 s, split at 5.5 s: still one 2 s+ stretch.
        let mut edit = EditList::full(20 * S);
        edit.split(5 * S + S / 2);
        let active = vec![Range(0, 4 * S - MARGIN), Range(7 * S + MARGIN, 20 * S)];
        assert_eq!(
            quiet_stretches(active, 20 * S, &edit, 2 * S),
            [Range(4 * S, 7 * S)]
        );
    }

    #[test]
    fn heard_means_well_above_the_noise() {
        let mut levels = vec![0.002; 90];
        levels.extend([0.05; 10]);
        let threshold = loudness_threshold(&levels);
        assert!(threshold > 0.002 && threshold < 0.05);
        // Digital silence: the floor still applies.
        assert_eq!(loudness_threshold(&[0.0; 10]), MIN_LEVEL);
    }

    #[test]
    fn talking_is_heard_over_louder_music() {
        let mut heard = vec![false; 100];
        // Music playing throughout, then talking, quieter, now and then.
        add_heard(&[0.1; 100], loudness_threshold(&[0.1; 100]), &mut heard);
        let talk: Vec<f32> = (0..100)
            .map(|i| if i % 10 < 3 { 0.03 } else { 0.001 })
            .collect();
        add_heard(&talk, loudness_threshold(&talk), &mut heard);
        let expected: Vec<bool> = (0..100).map(|i| i % 10 < 3).collect();
        assert_eq!(heard, expected);
    }

    /// Feeds `scan` a frame every 100 ms from `from` to `to` seconds,
    /// made by `frame` from the time.
    fn frames(
        scan: &mut ScreenScan,
        from: f64,
        to: f64,
        frame: impl Fn(f64) -> Vec<u8>,
        active: &mut Vec<Range>,
    ) {
        for tenth in (from * 10.0) as u64..(to * 10.0) as u64 {
            scan.sample(tenth * 100_000, &frame(tenth as f64 / 10.0), active);
        }
    }

    fn screen(lit: usize) -> Vec<u8> {
        let mut pixels = vec![0; 1000];
        pixels[..lit].fill(255);
        pixels
    }

    #[test]
    fn a_box_ticked_counts_a_clock_ticking_doesnt() {
        // Still, then a box ticked at 2 s (5 pixels), nothing after.
        let (mut scan, mut active) = (ScreenScan::default(), Vec::new());
        frames(
            &mut scan,
            0.0,
            6.0,
            |t| screen(if t < 2.0 { 0 } else { 5 }),
            &mut active,
        );
        assert_eq!(active, [Range(2 * S, 2 * S)]);

        // A clock ticking every second (5 pixels, back and forth), then
        // something happening at 6 s: only that counts, from the clock's
        // last tick at the most.
        let (mut scan, mut active) = (ScreenScan::default(), Vec::new());
        let clock = |t: f64| {
            let mut pixels = screen(if t < 6.0 { 0 } else { 100 });
            pixels[500 + (t as usize % 2) * 5..][..5].fill(255);
            pixels
        };
        frames(&mut scan, 0.0, 8.0, clock, &mut active);
        assert_eq!(active, [Range(5 * S, 6 * S)]);
    }

    #[test]
    fn a_pause_is_as_long_as_it_plays() {
        // Quiet for 3 s in each half, the second at 2×.
        let mut edit = EditList::full(20 * S);
        edit.split(10 * S);
        edit.set_clip_speed(1, visor_core::Speed::nearest(2.0));
        let active = vec![
            Range(0, 4 * S),
            Range(7 * S + 2 * MARGIN, 14 * S),
            Range(17 * S + 2 * MARGIN, 20 * S),
        ];
        let first = Range(4 * S + MARGIN, 7 * S + MARGIN);
        assert_eq!(
            quiet_stretches(active.clone(), 20 * S, &edit, 2 * S),
            [first]
        );
        // Across the edge between them: both, for as long as they play.
        let edge = vec![Range(0, 8 * S), Range(11 * S + 2 * MARGIN, 20 * S)];
        let over = |min| quiet_stretches(edge.clone(), 20 * S, &edit, min).len();
        // 1.7 s, then 1.3 s at 2×.
        assert_eq!((over(2 * S), over(2 * S + S / 2)), (1, 0));
        // At normal speed it's 3 s.
        edit.set_clip_speed(1, visor_core::Speed::NORMAL);
        assert_eq!(quiet_stretches(active, 20 * S, &edit, 2 * S).len(), 2);
    }
}
