//! Images as clips. An image is a take of its own whose footage, the same
//! picture throughout, is longer than it may ever show, so either edge of
//! its clip can be pulled out. What it doesn't show was never recorded by
//! anyone: it isn't something removed, nor part of how long the recording
//! is.

use crate::edit::{EditList, Range, Removed, Speed};
use crate::project::{Blur, MAX_SPEED, Part, Project, TrackKind};
use crate::{Layout, Micros};

/// How long an image shows when it's added.
pub const STILL_SHOWN: Micros = 3_000_000;
/// How long an image can show, in all its clips.
pub const STILL_MAX: Micros = 60_000_000;
/// How long an image's footage is: enough on both sides of what it shows
/// at first for either edge alone to take it to [`STILL_MAX`].
pub const STILL_LEN: Micros = 2 * STILL_MAX - STILL_SHOWN;

/// The edit of an image as it's added, over its own footage.
pub fn still_edit() -> EditList {
    let mut edit = EditList::full(STILL_LEN);
    edit.trim(STILL_MAX - STILL_SHOWN, STILL_MAX);
    edit
}

/// How long a frame of an image is up, as far as its blurs go.
const STILL_FRAME: Micros = 1_000_000 / 30;

/// The frame of the video at source time `t` in one of the images' footage
/// `stills`: from when, and until when, it's up. An image's file repeats
/// its picture far less often than a video shows frames, so a blur over
/// part of it goes by these.
pub fn still_frame(stills: &[Range], t: Micros) -> Option<(Micros, Micros)> {
    let still = stills.iter().find(|s| (s.0..s.1).contains(&t))?;
    let start = t - (t - still.0) % STILL_FRAME;
    Some((start, start + STILL_FRAME))
}

/// Whether what was removed next to `clip` (`range`) comes back as more of
/// it, not as a clip of its own: it's right by it, and in the same image
/// (of those with footage `stills`) or both in none.
pub(crate) fn joins(clip: Range, range: Range, stills: &[Range]) -> bool {
    let still = |t: Micros| stills.iter().find(|s| (s.0..s.1).contains(&t));
    (clip.1 == range.0 || clip.0 == range.1) && still(clip.0) == still(range.0)
}

/// `range` without the parts of it in `holes` (in order).
fn without(range: Range, holes: &[Range]) -> Vec<Range> {
    let mut out = Vec::new();
    let mut at = range.0;
    for h in holes.iter().filter(|h| h.0 < range.1 && h.1 > range.0) {
        out.push(Range(at, h.0.max(at)));
        at = h.1.max(at);
    }
    out.push(Range(at, range.1.max(at)));
    out.retain(|r| !r.is_empty());
    out
}

impl Project {
    /// The images' footage, in source time, in order.
    pub fn stills(&self) -> Vec<Range> {
        self.takes
            .iter()
            .filter(|t| t.still)
            .map(|t| Range(t.start_us, t.start_us + t.duration_us))
            .collect()
    }

    /// The footage of the image at source time `t`, if one is there.
    pub fn still_at(&self, t: Micros) -> Option<Range> {
        self.stills().into_iter().find(|s| (s.0..s.1).contains(&t))
    }

    /// What the clips show of the image with footage `still`, in order.
    fn shown_of(&self, still: Range) -> Vec<Range> {
        Self::shown_in(&self.edit, still)
    }

    /// Likewise the clips of `edit`.
    fn shown_in(edit: &EditList, still: Range) -> Vec<Range> {
        let mut shown: Vec<Range> = edit
            .ranges()
            .iter()
            .map(|r| Range(r.0.max(still.0), r.1.min(still.1)))
            .filter(|r| !r.is_empty())
            .collect();
        shown.sort_by_key(|r| r.0);
        shown
    }

    /// What an image shows when it's added, in source time.
    fn shown_at_first(still: Range) -> Range {
        let start = (still.0 + STILL_MAX - STILL_SHOWN).min(still.1.saturating_sub(STILL_SHOWN));
        let start = start.max(still.0);
        Range(start, (start + STILL_SHOWN).min(still.1))
    }

    /// The images' footage that isn't part of the recording: all their
    /// clips don't show, or of one deleted, all it didn't show at first.
    fn unused(&self) -> Vec<Range> {
        self.stills()
            .into_iter()
            .flat_map(|still| {
                let mut shown = self.shown_of(still);
                if shown.is_empty() {
                    shown = vec![Self::shown_at_first(still)];
                }
                without(still, &shown)
            })
            .collect()
    }

    /// How long all that was recorded and added is, removed or not, with
    /// images as long as they show: the length of the timeline.
    pub fn recorded_len(&self) -> Micros {
        self.duration_us - self.unused().iter().map(Range::len).sum::<Micros>()
    }

    /// What was removed from the recording and where each stretch would come
    /// back ([`EditList::removed`]), leaving out images' unused footage.
    pub fn removed(&self) -> Vec<Removed> {
        let unused = self.unused();
        self.edit
            .removed(self.duration_us)
            .into_iter()
            .flat_map(|r| {
                without(r.range, &unused)
                    .into_iter()
                    .map(move |range| Removed { range, ..r })
            })
            .collect()
    }

    /// The edit with the removed stretch `range` (one of
    /// [`removed`](Self::removed)) back: joined to its clip, or as a clip of
    /// its own next to it if that's another image or footage. `None` if it
    /// isn't one.
    pub fn bring_back(&self, range: Range) -> Option<EditList> {
        let r = self.removed().into_iter().find(|r| r.range == range)?;
        let clip = *self.edit.ranges().get(r.clip)?;
        if joins(clip, range, &self.stills()) {
            let to = if r.end { range.1 } else { range.0 };
            return self
                .edit
                .with_clip_edge_moved(self.duration_us, r.clip, r.end, to);
        }
        let mut edit = self.edit.clone();
        edit.insert_clip(r.clip + usize::from(r.end), range);
        Some(edit)
    }

    /// How far clip `index`'s end (or start) can go: an image's as far as
    /// lets it show for [`STILL_MAX`] in all, and a recorded clip's up to
    /// the images' footage. Other clips may stop it sooner.
    pub fn edge_bounds(&self, index: usize, end: bool) -> Option<Range> {
        let r = *self.edit.ranges().get(index)?;
        Some(match self.still_at(r.0) {
            Some(still) => {
                let shows: Micros = self.shown_of(still).iter().map(Range::len).sum();
                let spare = STILL_MAX.saturating_sub(shows);
                if end {
                    Range(still.0, (r.1 + spare).min(still.1).max(r.1))
                } else {
                    Range(r.0.saturating_sub(spare).max(still.0), still.1)
                }
            }
            None => {
                let stills = self.stills();
                let before = stills.iter().map(|s| s.1).filter(|&e| e <= r.0).max();
                let after = stills.iter().map(|s| s.0).filter(|&s| s >= r.1).min();
                Range(before.unwrap_or(0), after.unwrap_or(self.duration_us))
            }
        })
    }

    /// The edit with one edge of a clip moved
    /// ([`EditList::with_clip_edge_moved`]), within
    /// [`edge_bounds`](Self::edge_bounds).
    pub fn with_clip_edge_moved(&self, index: usize, end: bool, t: Micros) -> Option<EditList> {
        let bounds = self.edge_bounds(index, end)?;
        self.edit.with_clip_edge_moved_within(bounds, index, end, t)
    }

    /// The edit with everything removed back, in the order it was recorded,
    /// at normal speed. Images keep how much of them shows now, or if
    /// deleted, showed at first.
    pub fn restored(&self) -> EditList {
        let mut edit = EditList::default();
        let mut at = 0;
        for still in self.stills() {
            edit.insert(Range(at, still.0), None);
            let shown = self.shown_of(still);
            let shown = match (shown.first(), shown.last()) {
                (Some(a), Some(b)) => Range(a.0, b.1.min(a.0 + STILL_MAX)),
                _ => Self::shown_at_first(still),
            };
            let mut image = EditList::full(still.len());
            image.trim(shown.0 - still.0, shown.1 - still.0);
            edit.insert_edit(&image, still.0, None);
            at = still.1;
        }
        edit.insert(Range(at, self.duration_us), None);
        edit
    }

    /// The blurs as they're to be once the edit is `after`: what an image
    /// shows is the same picture however long it does, so a blur that lasts
    /// to the edge of what it shows goes on over what's shown past that
    /// edge. So does one that ends a little short of it, but over the last
    /// frame seen: else the picture would show what it hid all along. Of an image shown again after being deleted,
    /// any blur over it does, as where it showed isn't known any more.
    pub fn carried_blurs(&self, after: &EditList) -> Vec<Blur> {
        let mut blurs = self.blurs.clone();
        let fps = self.tracks.screen.as_ref().and_then(|t| t.fps);
        // The last frame seen is up to one of the video's before the edge,
        // at the fastest it plays (its clip's
        // speed times the whole video's), and a blur touching the image's frame
        // there is over all of that.
        let frame = 1e6 / f64::from(fps.unwrap_or(30).max(1));
        let near = (frame * MAX_SPEED * MAX_SPEED).ceil() as Micros + STILL_FRAME;
        for still in self.stills() {
            let shown = Self::shown_in(&self.edit, still);
            for new in Self::shown_in(after, still)
                .into_iter()
                .flat_map(|r| without(r, &shown))
            {
                let after_shown = shown.iter().any(|s| s.1 == new.0);
                let before_shown = shown.iter().any(|s| s.0 == new.1);
                for b in &mut blurs {
                    let over = b.start_us < still.1 && b.end_us > still.0;
                    // Next to nothing that showed: as if all of it had.
                    let apart = over && !after_shown && !before_shown;
                    let from_before = after_shown && b.start_us < new.0 && b.end_us + near >= new.0;
                    let from_after = before_shown && b.end_us > new.1 && b.start_us <= new.1 + near;
                    if apart || from_before || from_after {
                        b.start_us = b.start_us.min(new.0);
                        b.end_us = b.end_us.max(new.1);
                    }
                }
            }
        }
        blurs
    }

    /// Whether [`restored`](Self::restored) would change anything.
    pub fn is_cut(&self) -> bool {
        let edit = &self.edit;
        (0..edit.ranges().len()).any(|i| edit.clip_speed(i) != Speed::NORMAL)
            || edit.ranges() != self.restored().ranges()
    }

    /// How long what was recorded is, without the images: the editor's
    /// filmstrip and waveform are made of that ("footage time").
    pub fn footage_len(&self) -> Micros {
        self.footage_time(self.duration_us)
    }

    /// Source time `t` in footage time; in an image, where it is.
    pub fn footage_time(&self, t: Micros) -> Micros {
        let images: Micros = self.stills().iter().map(|s| t.clamp(s.0, s.1) - s.0).sum();
        t - images
    }

    /// The source time at footage time `t`.
    pub fn footage_source(&self, t: Micros) -> Micros {
        self.stills()
            .iter()
            .fold(t, |t, s| if t >= s.0 { t + s.len() } else { t })
    }

    /// The files of track `kind` ([`parts`](Self::parts)) over footage time.
    pub fn footage_parts(&self, kind: TrackKind) -> Vec<Part> {
        let stills = self.stills();
        self.parts(kind)
            .into_iter()
            .flat_map(|p| {
                without(Range(p.start, p.end), &stills)
                    .into_iter()
                    .map(move |r| Part {
                        start: r.0,
                        end: r.1,
                        offset: p.offset + (r.0 - p.start),
                        ..p.clone()
                    })
            })
            .map(|p| Part {
                start: self.footage_time(p.start),
                end: self.footage_time(p.end),
                ..p
            })
            .collect()
    }
}

impl Layout {
    /// The timeline of `project`: what [`Layout::new`] shows, with images
    /// only as long as they show.
    pub fn of(project: &Project) -> Self {
        let removed = project.removed();
        Self::with_removed(
            &project.edit,
            &removed,
            project.stills(),
            project.recorded_len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Addition, Take, Tracks};

    const S: Micros = 1_000_000;

    fn image() -> Addition {
        Addition {
            duration_us: STILL_LEN,
            pieces: vec![Take {
                start_us: 0,
                duration_us: STILL_LEN,
                tracks: Tracks::default(),
                added: true,
                still: true,
            }],
            edit: still_edit(),
            markers: Vec::new(),
            blurs: Vec::new(),
            voiceovers: Vec::new(),
            size: None,
        }
    }

    /// 20 s recorded, then an image added at `place`: it starts at source
    /// 20 s and shows from `SHOWN`.
    fn demo(place: Option<Micros>) -> Project {
        let mut p = Project::new("Demo", "", 20 * S);
        p.add_at(image(), place);
        p
    }
    const SHOWN: Range = Range(77 * S, 80 * S);

    fn shown(p: &Project) -> Vec<(Range, bool)> {
        Layout::of(p)
            .segments()
            .iter()
            .map(|s| (s.range, s.kept))
            .collect()
    }

    fn removed(p: &Project) -> Vec<Range> {
        p.removed().iter().map(|r| r.range).collect()
    }

    #[test]
    fn an_image_shows_for_3_s_and_hides_the_rest_of_its_footage() {
        for place in [None, Some(5 * S)] {
            let p = demo(place);
            assert!(p.edit.is_valid(p.duration_us));
            assert_eq!(p.edit.duration(), 23 * S);
            assert_eq!(removed(&p), []);
            assert_eq!(p.recorded_len(), 23 * S);
            assert_eq!(Layout::of(&p).duration(), 23 * S);
            assert!(shown(&p).iter().all(|&(_, kept)| kept));
        }
        // Where its unused footage would be is its clip's nearest edge.
        let l = Layout::of(&demo(Some(5 * S)));
        assert_eq!(l.display(SHOWN.0), 5 * S);
        assert_eq!(l.display(21 * S), 5 * S);
        assert_eq!(l.display(SHOWN.1), 8 * S);
        assert_eq!(l.display(136 * S), 8 * S);
        assert_eq!(l.source(6 * S), (78 * S, true));
        assert_eq!(l.source(22 * S), (19 * S, true));
    }

    #[test]
    fn either_edge_of_an_image_goes_out_to_60_s_in_all() {
        let mut p = demo(None);
        let pull = |p: &mut Project, i: usize, end, t| {
            p.edit = p.with_clip_edge_moved(i, end, t).unwrap();
            assert!(p.edit.is_valid(p.duration_us));
            assert_eq!(removed(p), []);
            p.edit.ranges()[i].len()
        };
        assert_eq!(pull(&mut p, 1, true, Micros::MAX), 60 * S);
        assert_eq!(pull(&mut p, 1, false, 0), 60 * S);
        assert_eq!(pull(&mut p, 1, true, 78 * S), S);
        assert_eq!(pull(&mut p, 1, false, 0), 58 * S, "to its footage's start");
        // The other way round from 3 s.
        let mut p = demo(None);
        assert_eq!(pull(&mut p, 1, false, 0), 60 * S);
        // Cut in two, both parts count.
        let mut p = demo(None);
        p.edit.split(78 * S);
        assert_eq!(pull(&mut p, 1, false, 0), 58 * S);
        assert_eq!(pull(&mut p, 1, false, 75 * S), 3 * S);
        assert_eq!(pull(&mut p, 2, true, Micros::MAX), 57 * S);
        assert_eq!(p.edit.duration(), 80 * S);
    }

    #[test]
    fn a_recorded_clip_never_goes_on_into_an_image() {
        // An image between two pieces: 20 s, the image, 10 s more.
        let mut p = demo(None);
        p.add_at(
            Addition {
                duration_us: 10 * S,
                pieces: Vec::new(),
                edit: EditList::full(10 * S),
                ..image()
            },
            None,
        );
        let after = 20 * S + STILL_LEN;
        p.edit.cut(15 * S, 20 * S);
        p.edit.cut(after, after + 4 * S);
        assert_eq!(
            removed(&p),
            [Range(15 * S, 20 * S), Range(after, after + 4 * S)]
        );
        let edge = |i, end, t| p.with_clip_edge_moved(i, end, t).unwrap().ranges()[i];
        assert_eq!(edge(0, true, Micros::MAX), Range(0, 20 * S));
        assert_eq!(edge(1, true, Micros::MAX), Range(77 * S, 137 * S));
        assert_eq!(edge(2, false, 0), Range(after, after + 10 * S));

        // The image deleted: what it showed is what's removed.
        p.edit.cut(20 * S, after);
        assert_eq!(
            removed(&p),
            [Range(15 * S, 20 * S), SHOWN, Range(after, after + 4 * S)]
        );
        assert_eq!(p.recorded_len(), 33 * S);
        assert_eq!(Layout::of(&p).duration(), 33 * S);
        // Each comes back alone, the image as a clip of its own.
        let ranges = |r| p.bring_back(r).unwrap().ranges().to_vec();
        let (a, c) = (Range(0, 15 * S), Range(after + 4 * S, after + 10 * S));
        assert_eq!(ranges(SHOWN), [a, SHOWN, c]);
        assert_eq!(ranges(Range(15 * S, 20 * S)), [Range(0, 20 * S), c]);
        // Trimmed off its clip's start, so back there.
        assert_eq!(
            ranges(Range(after, after + 4 * S)),
            [a, Range(after, after + 10 * S)]
        );
        assert_eq!(p.bring_back(Range(20 * S, 30 * S)), None);
    }

    #[test]
    fn restoring_leaves_an_image_as_long_as_it_is() {
        let mut p = demo(None);
        assert!(!p.is_cut());
        assert_eq!(p.restored(), p.edit);
        p.edit = p.with_clip_edge_moved(1, true, 82 * S).unwrap();
        assert!(!p.is_cut());
        p.edit.cut(2 * S, 4 * S);
        p.edit.split(79 * S);
        p.edit.move_clip(3, 0);
        assert!(p.is_cut());
        assert_eq!(
            p.restored().ranges(),
            [Range(0, 20 * S), Range(77 * S, 82 * S)]
        );
        // Deleted: back as it was added.
        p.edit.cut(20 * S, 137 * S);
        assert_eq!(p.restored().ranges(), [Range(0, 20 * S), SHOWN]);
        // Without images, everything.
        let mut p = Project::new("Demo", "", 20 * S);
        assert!(!p.is_cut());
        p.edit.cut(0, S);
        assert_eq!((p.is_cut(), p.restored()), (true, EditList::full(20 * S)));
    }

    #[test]
    fn an_image_taken_out_and_put_back_is_still_one() {
        let mut p = demo(Some(5 * S));
        let before = p.clone();
        let part = p.take_addition(20 * S);
        assert_eq!(removed(&p), []);
        p.edit = EditList::full(20 * S);
        p.add_at(part, Some(5 * S));
        assert_eq!(p, before);
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
        assert!(
            !serde_json::to_string(&Project::new("", "", S))
                .unwrap()
                .contains("still")
        );
    }

    #[test]
    fn previews_are_made_of_what_was_recorded_without_the_images() {
        use crate::Track;
        let mic = |file: &str| Tracks {
            mic: Some(Track {
                file: file.into(),
                ..Track::default()
            }),
            ..Tracks::default()
        };
        let mut p = demo(None);
        p.tracks = mic("mic.m4a");
        p.begin_take(mic("mic-3.m4a"));
        p.finish_take(10 * S, Vec::new());
        assert_eq!(p.footage_len(), 30 * S);
        assert_eq!(p.footage_time(12 * S), 12 * S);
        assert_eq!(p.footage_time(78 * S), 20 * S);
        assert_eq!(p.footage_time(138 * S), 21 * S);
        assert_eq!(p.footage_source(12 * S), 12 * S);
        assert_eq!(p.footage_source(21 * S), 138 * S);
        let parts: Vec<_> = p
            .footage_parts(TrackKind::Mic)
            .into_iter()
            .map(|p| (p.start, p.end, p.file.unwrap(), p.offset))
            .collect();
        assert_eq!(
            parts,
            [
                (0, 20 * S, "mic.m4a".to_string(), 0),
                (20 * S, 30 * S, "mic-3.m4a".to_string(), 0)
            ]
        );
    }

    /// `demo` with an area blurred over each of `times`.
    fn blurred(times: &[Range]) -> Project {
        let mut p = demo(None);
        p.blurs = times
            .iter()
            .map(|r| Blur {
                start_us: r.0,
                end_us: r.1,
                x: 0.1,
                y: 0.1,
                width: 0.5,
                height: 0.5,
            })
            .collect();
        p
    }

    fn times(blurs: &[Blur]) -> Vec<Range> {
        blurs.iter().map(|b| Range(b.start_us, b.end_us)).collect()
    }

    /// Makes `p`'s edit `after`, its blurs going on as they're to.
    fn change(p: &mut Project, after: EditList) {
        p.blurs = p.carried_blurs(&after);
        p.edit = after;
    }

    fn drag(p: &mut Project, end: bool, t: Micros) {
        let after = p.with_clip_edge_moved(1, end, t).unwrap();
        change(p, after);
    }

    #[test]
    fn a_blur_to_an_images_edge_goes_on_as_far_as_the_image_does() {
        // Over all it shows, to less than a frame before its end, and over
        // a part in the middle, which stays where it is.
        let near = Range(78 * S, 80 * S - 20_000);
        let middle = Range(78 * S, 79 * S);
        let mut p = blurred(&[SHOWN, near, middle]);
        drag(&mut p, true, 90 * S);
        let (all, near) = (Range(77 * S, 90 * S), Range(78 * S, 90 * S));
        assert_eq!(times(&p.blurs), [all, near, middle]);
        drag(&mut p, false, 70 * S);
        assert_eq!(times(&p.blurs), [Range(70 * S, 90 * S), near, middle]);
        // Shorter, the blurs stay; longer again, they still cover it.
        drag(&mut p, true, 78 * S + S / 2);
        assert_eq!(times(&p.blurs), [Range(70 * S, 90 * S), near, middle]);
        drag(&mut p, true, 100 * S);
        assert_eq!(times(&p.blurs)[0], Range(70 * S, 100 * S));
        assert_eq!(times(&p.blurs)[1], Range(78 * S, 100 * S));
        // At the edge then, so over what's shown again too.
        assert_eq!(times(&p.blurs)[2], Range(78 * S, 100 * S));
    }

    #[test]
    fn a_blur_over_every_frame_an_image_shows_goes_on() {
        // It ends (or starts) a little short of the edge, but the frame
        // there is blurred, so nothing of the image is seen without it.
        for (fps, speed) in [(30, 1.0), (60, 1.0), (60, 2.0), (24, 2.0)] {
            let frame = (1e6 * speed / f64::from(fps)) as Micros;
            for short in [1, 16_667, 33_333, 33_334, frame + 33_000] {
                let mut p =
                    blurred(&[Range(77 * S, 80 * S - short), Range(77 * S + short, 80 * S)]);
                p.speed = speed;
                p.tracks.screen = Some(crate::Track {
                    fps: Some(fps),
                    ..crate::Track::default()
                });
                drag(&mut p, true, 85 * S);
                assert_eq!(times(&p.blurs)[0], Range(77 * S, 85 * S), "{fps} {short}");
                drag(&mut p, false, 70 * S);
                assert_eq!(times(&p.blurs)[1], Range(70 * S, 85 * S), "{fps} {short}");
            }
        }
    }

    #[test]
    fn a_blur_covers_what_comes_back_of_an_image() {
        // Its middle deleted, and what's before that blurred.
        let mut p = blurred(&[Range(77 * S, 78 * S)]);
        p.edit.cut(78 * S, 80 * S);
        p.edit.insert(Range(79 * S, 80 * S), None);
        let after = p.restored();
        change(&mut p, after);
        assert_eq!(p.edit.duration(), 23 * S);
        // What comes back is blurred; what showed unblurred still does.
        assert_eq!(times(&p.blurs), [Range(77 * S, 79 * S)]);

        // Moved along its footage and blurred, then deleted: it comes back
        // showing another part.
        let mut p = blurred(&[]);
        drag(&mut p, false, 60 * S);
        drag(&mut p, true, 63 * S);
        p.blurs = blurred(&[Range(60 * S, 63 * S)]).blurs;
        let mut gone = p.edit.clone();
        gone.cut(20 * S, p.duration_us);
        change(&mut p, gone);
        assert_eq!(times(&p.blurs), [Range(60 * S, 63 * S)]);
        let back = p.bring_back(SHOWN).unwrap();
        change(&mut p, back);
        assert_eq!(times(&p.blurs), [Range(60 * S, 80 * S)]);
    }

    #[test]
    fn a_blur_next_to_an_image_stays_as_it_is() {
        // Over the recorded part before the image only, and over that and
        // the whole image.
        let mut p = blurred(&[Range(0, 20 * S), Range(5 * S, 80 * S)]);
        drag(&mut p, false, 60 * S);
        drag(&mut p, true, 90 * S);
        assert_eq!(times(&p.blurs), [Range(0, 20 * S), Range(5 * S, 90 * S)]);
        // Recorded footage shown again isn't one picture: nothing goes on.
        let mut p = blurred(&[Range(0, 5 * S)]);
        p.edit.cut(5 * S, 20 * S);
        let after = p.restored();
        change(&mut p, after);
        assert_eq!(times(&p.blurs), [Range(0, 5 * S)]);
    }

    #[test]
    fn an_image_deleted_next_to_a_sped_up_clip_comes_back_at_its_own_length() {
        let mut p = demo(None);
        p.edit.set_clip_speed(0, Speed::nearest(2.0));
        let before = Layout::of(&p).duration();
        assert_eq!(before, 13 * S);
        p.edit.cut(SHOWN.0, SHOWN.1);
        // Drawn as it would come back, so nothing moves.
        let l = Layout::of(&p);
        assert_eq!(l.duration(), before);
        assert_eq!(l.display(SHOWN.0 + S), 11 * S);
        p.edit = p.bring_back(SHOWN).unwrap();
        assert_eq!(p.edit.ranges(), [Range(0, 20 * S), SHOWN]);
        assert_eq!(p.edit.clip_speed(0), Speed::nearest(2.0));
        assert_eq!(p.edit.clip_speed(1), Speed::NORMAL);
        assert_eq!(Layout::of(&p).duration(), before);
    }

    #[test]
    fn a_sped_up_image_is_as_wide_as_it_plays_and_keeps_its_speed() {
        let mut p = demo(Some(5 * S));
        p.edit.set_clip_speed(1, Speed::nearest(2.0));
        let l = Layout::of(&p);
        assert_eq!(l.clip_span(1), Some((5 * S, 6 * S + S / 2)));
        assert_eq!(l.source(6 * S), (79 * S, true));
        // What it doesn't show is still at its nearest edge.
        assert_eq!(l.display(136 * S), 6 * S + S / 2);
        // Dragged out by its start, which its speed is kept by.
        p.edit = p.with_clip_edge_moved(1, false, 75 * S).unwrap();
        assert_eq!(p.edit.clip_speed(1), Speed::nearest(2.0));
        assert_eq!(Layout::of(&p).clip_span(1), Some((5 * S, 7 * S + S / 2)));
    }

    #[test]
    fn a_blur_over_every_frame_of_an_image_at_4x_goes_on() {
        // At 4×, 30 frames a second are 133 ms of the image apart: the last
        // one seen can be that long before its edge.
        let mut p = blurred(&[Range(SHOWN.0, SHOWN.1 - 130_000)]);
        let i = p.edit.ranges().iter().position(|r| *r == SHOWN).unwrap();
        p.edit.set_clip_speed(i, Speed::nearest(2.0));
        p.speed = MAX_SPEED;
        let after = p.with_clip_edge_moved(i, true, SHOWN.1 + 2 * S).unwrap();
        assert_eq!(
            times(&p.carried_blurs(&after)),
            [Range(SHOWN.0, SHOWN.1 + 2 * S)]
        );
    }

    #[test]
    fn a_recording_with_only_a_clips_speed_changed_can_be_restored() {
        for clip in [0, 1] {
            let mut p = demo(None);
            assert!(!p.is_cut());
            p.edit.set_clip_speed(clip, Speed::nearest(2.0));
            assert!(p.is_cut(), "clip {clip}");
            p.edit = p.restored();
            assert_eq!(p.edit.clip_speed(clip), Speed::NORMAL);
            assert!(!p.is_cut());
        }
    }
}
