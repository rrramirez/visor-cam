//! Non-destructive edit list: the ranges of the recording that are kept.
//!
//! Raw tracks are never modified; trimming and cutting only change this list,
//! and export renders it. Each range is a clip, played in the list's order,
//! which needn't be the recording's: clips can be split and moved. Ranges
//! don't overlap and aren't empty; neighbours may touch, as two clips split
//! from one do. A clip can play faster or slower ([`Speed`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Micros;

/// Half-open `[start, end)` in source time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range(pub Micros, pub Micros);

impl Range {
    pub fn len(&self) -> Micros {
        self.1.saturating_sub(self.0)
    }

    pub fn is_empty(&self) -> bool {
        self.1 <= self.0
    }
}

/// How fast a clip plays: 0.5 to 2 times, in steps of 0.25. Kept as whole
/// steps, so times map without rounding errors building up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "f64", into = "f64")]
pub struct Speed(u8);

impl Speed {
    pub const NORMAL: Self = Self(4);
    pub const STEP: f64 = 0.25;
    pub const MIN: f64 = 0.5;
    pub const MAX: f64 = 2.0;

    /// The speed nearest `speed`.
    pub fn nearest(speed: f64) -> Self {
        if speed.is_nan() {
            return Self::NORMAL;
        }
        Self((speed.clamp(Self::MIN, Self::MAX) / Self::STEP).round() as u8)
    }

    /// `speed`, if a clip can have it.
    pub fn exact(speed: f64) -> Option<Self> {
        let near = Self::nearest(speed);
        ((near.value() - speed).abs() < 1e-6).then_some(near)
    }

    pub fn value(self) -> f64 {
        f64::from(self.0) * Self::STEP
    }

    pub fn is_normal(&self) -> bool {
        *self == Self::NORMAL
    }

    /// How long `len` of the recording plays for. Rounded up, so whatever
    /// is kept plays.
    pub fn played(self, len: Micros) -> Micros {
        scale(len, 4, self.0, true)
    }

    /// How far into its play a clip is, `offset` into its recording.
    pub fn out(self, offset: Micros) -> Micros {
        // Down here and up in `source`: a time goes to the other side and
        // back unchanged whichever has fewer microseconds.
        scale(offset, 4, self.0, false)
    }

    /// How far into its recording a clip is, `offset` into its play.
    pub fn source(self, offset: Micros) -> Micros {
        scale(offset, self.0, 4, true)
    }
}

/// `n * by / over`, rounded up or down.
fn scale(n: Micros, by: u8, over: u8, up: bool) -> Micros {
    if by == over {
        return n;
    }
    let (n, over) = (u128::from(n) * u128::from(by), u128::from(over));
    let scaled = if up { n.div_ceil(over) } else { n / over };
    Micros::try_from(scaled).unwrap_or(Micros::MAX)
}

impl Default for Speed {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl From<f64> for Speed {
    fn from(speed: f64) -> Self {
        Self::nearest(speed)
    }
}

impl From<Speed> for f64 {
    fn from(speed: Speed) -> Self {
        speed.value()
    }
}

/// A stretch removed from the recording, and the edge of the clip it would
/// come back at: the end of clip `clip`, or its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub range: Range,
    pub clip: usize,
    pub end: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditList {
    keep: Vec<Range>,
    /// How much of what was removed just before a clip (by the clip's start
    /// time) was trimmed off that clip, and so shows at its start rather
    /// than after the clip before it in the recording. See [`removed`].
    ///
    /// [`removed`]: Self::removed
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lead: BTreeMap<Micros, Micros>,
    /// The speed of each clip that isn't at normal speed, by its start time.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    speeds: BTreeMap<Micros, Speed>,
}

impl EditList {
    /// Keep everything in a recording of `duration`.
    pub fn full(duration: Micros) -> Self {
        let keep = if duration > 0 {
            vec![Range(0, duration)]
        } else {
            Vec::new()
        };
        Self {
            keep,
            lead: BTreeMap::new(),
            speeds: BTreeMap::new(),
        }
    }

    /// Carries what's kept by a clip's start time over from `before` this
    /// edit: its `lead` and its speed. Every operation that changes where
    /// clips start ends with this.
    fn carry(&mut self, before: &EditList) {
        self.carry_lead(before);
        // A clip is as fast as the one it's (part of) what was.
        self.speeds = self
            .keep
            .iter()
            .filter_map(|n| {
                let was = before.keep.iter().find(|o| o.0 < n.1 && n.0 < o.1)?;
                Some((n.0, *before.speeds.get(&was.0)?))
            })
            .collect();
    }

    /// Carries each clip's `lead` over from `before` this edit: a clip whose
    /// start was trimmed in adds what was trimmed, one pulled out over what
    /// was removed before it takes that back first, and the second part of
    /// a clip cut in two has none (what was removed between them shows
    /// after the first part).
    fn carry_lead(&mut self, before: &EditList) {
        let lead_of = |t: Micros| before.lead.get(&t).copied().unwrap_or(0);
        let mut lead = BTreeMap::new();
        for n in &self.keep {
            let l = if let Some(o) = before.keep.iter().find(|o| o.0 == n.0) {
                lead_of(o.0)
            } else if let Some(o) = before.keep.iter().find(|o| o.0 < n.0 && n.0 < o.1) {
                // Still kept before it: cut in two, not trimmed.
                let split = self
                    .keep
                    .iter()
                    .any(|m| m.0 < n.0 && m.1 > o.0 && m.0 < o.1);
                if split { 0 } else { lead_of(o.0) + (n.0 - o.0) }
            } else if let Some(o) = before.keep.iter().find(|o| n.0 < o.0 && o.0 < n.1) {
                lead_of(o.0).saturating_sub(o.0 - n.0)
            } else {
                0
            };
            // No more than what's now removed before it: a clip before it
            // in the recording may have been pulled out over some.
            let prev_end = self.keep.iter().map(|m| m.1).filter(|&e| e <= n.0).max();
            let l = l.min(n.0 - prev_end.unwrap_or(0));
            if l > 0 {
                lead.insert(n.0, l);
            }
        }
        self.lead = lead;
    }

    pub fn ranges(&self) -> &[Range] {
        &self.keep
    }

    /// Where playing goes on from source time `t`: `t` itself if it's kept,
    /// else the kept time after it in the recording. `None` where the video
    /// ends: nothing recorded after it is kept.
    pub fn plays_from(&self, t: Micros) -> Option<Micros> {
        if self.clip_at(t).is_some() {
            return Some(t);
        }
        self.keep.iter().map(|r| r.0).filter(|&s| s > t).min()
    }

    /// Makes room for new clips just before source time `place` plays
    /// ([`plays_from`](Self::plays_from) if it's removed), cutting the clip
    /// it's inside of; last without one. Returns the index they go to.
    fn make_room(&mut self, place: Option<Micros>) -> usize {
        let Some(t) = place.and_then(|t| self.plays_from(t)) else {
            return self.keep.len();
        };
        self.split(t);
        self.clip_at(t).unwrap_or(self.keep.len())
    }

    /// Adds `range`, recorded after everything else, as a clip that plays
    /// just before source time `place` does, or last without one.
    pub fn insert(&mut self, range: Range, place: Option<Micros>) {
        if !range.is_empty() {
            let i = self.make_room(place);
            self.keep.insert(i, range);
        }
    }

    /// Puts back `range`, which no clip has, as clip `index`.
    pub(crate) fn insert_clip(&mut self, index: usize, range: Range) {
        let before = self.clone();
        self.keep.insert(index.min(self.keep.len()), range);
        self.carry_lead(&before);
    }

    /// Adds the clips of `other`, another recording's edit, in its order,
    /// just before source time `place` plays or last without one: that
    /// recording put at source time `offset`, past every clip here. What it
    /// removed comes back where it did there, what it trimmed off its start
    /// included.
    pub fn insert_edit(&mut self, other: &EditList, offset: Micros, place: Option<Micros>) {
        if other.keep.is_empty() {
            return;
        }
        let i = self.make_room(place);
        self.keep.splice(
            i..i,
            other.keep.iter().map(|r| Range(r.0 + offset, r.1 + offset)),
        );
        self.lead
            .extend(other.lead.iter().map(|(&t, &l)| (t + offset, l)));
        self.speeds
            .extend(other.speeds.iter().map(|(&t, &s)| (t + offset, s)));
        if let Some(first) = other.keep.iter().map(|r| r.0).min().filter(|&f| f > 0) {
            self.lead.entry(first + offset).or_insert(first);
        }
    }

    /// Takes the clips from source time `at` on off this edit, as an edit
    /// of their own from `at` ([`insert_edit`] puts them back).
    ///
    /// [`insert_edit`]: Self::insert_edit
    pub fn split_off(&mut self, at: Micros) -> EditList {
        let (off, keep) = self.keep.iter().partition(|r| r.0 >= at);
        self.keep = keep;
        let off: Vec<Range> = off;
        let lead = self.lead.split_off(&at);
        let speeds = self.speeds.split_off(&at);
        EditList {
            keep: off.iter().map(|r| Range(r.0 - at, r.1 - at)).collect(),
            lead: lead.into_iter().map(|(t, l)| (t - at, l)).collect(),
            speeds: speeds.into_iter().map(|(t, s)| (t - at, s)).collect(),
        }
    }

    /// The recorded stretches that play from source time `from` for `len`
    /// (output time), across clips in play order, each with how far into
    /// that play it starts. `from` outside every clip: none.
    pub fn play_span(&self, from: Micros, len: Micros) -> Vec<(Range, Micros)> {
        let Some(first) = self.clip_at(from) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut done = 0;
        for (i, r) in self.keep.iter().enumerate().skip(first) {
            if done >= len {
                break;
            }
            let speed = self.clip_speed(i);
            let start = if i == first { from } else { r.0 };
            let into = speed.out(start - r.0);
            let left = speed.played(r.len()) - into;
            let end = if len - done < left {
                (r.0 + speed.source(into + (len - done))).min(r.1)
            } else {
                r.1
            };
            if end > start {
                out.push((Range(start, end), done));
            }
            done += left.min(len - done);
        }
        out
    }

    /// Whether the ranges are non-overlapping, non-empty and end by
    /// `duration`, as the edit operations keep them. Lists loaded from disk
    /// are checked with this.
    pub fn is_valid(&self, duration: Micros) -> bool {
        let mut prev_end = 0;
        self.in_recording_order().iter().all(|r| {
            let ok = !r.is_empty() && r.0 >= prev_end && r.1 <= duration;
            prev_end = r.1;
            ok
        })
    }

    /// The ranges in the order they were recorded.
    fn in_recording_order(&self) -> Vec<Range> {
        let mut sorted = self.keep.clone();
        sorted.sort_by_key(|r| r.0);
        sorted
    }

    /// Whether the clips play in the order they were recorded.
    pub fn in_order(&self) -> bool {
        self.keep.windows(2).all(|w| w[0].1 <= w[1].0)
    }

    /// How fast clip `index` plays (normal speed without such a clip).
    pub fn clip_speed(&self, index: usize) -> Speed {
        self.keep
            .get(index)
            .and_then(|r| self.speeds.get(&r.0))
            .copied()
            .unwrap_or_default()
    }

    /// Plays clip `index` at `speed`. False if there's no such clip.
    pub fn set_clip_speed(&mut self, index: usize, speed: Speed) -> bool {
        let Some(r) = self.keep.get(index) else {
            return false;
        };
        if speed.is_normal() {
            self.speeds.remove(&r.0);
        } else {
            self.speeds.insert(r.0, speed);
        }
        true
    }

    /// The clips in the order they play, each with its speed and where it
    /// plays: its output start and end.
    fn placed(&self) -> impl Iterator<Item = (Range, Speed, Micros, Micros)> + '_ {
        let mut at = 0;
        self.keep.iter().enumerate().map(move |(i, &r)| {
            let speed = self.clip_speed(i);
            let start = at;
            at += speed.played(r.len());
            (r, speed, start, at)
        })
    }

    /// Where clip `index` plays: its output start and end.
    pub fn clip_span(&self, index: usize) -> Option<(Micros, Micros)> {
        self.placed().nth(index).map(|(_, _, a, b)| (a, b))
    }

    /// When source time `t` of clip `index` plays, its very end included
    /// (the output time at which the next clip starts).
    pub fn output_in_clip(&self, index: usize, t: Micros) -> Option<Micros> {
        let (r, speed, start, end) = self.placed().nth(index)?;
        if t >= r.1 {
            return Some(end);
        }
        Some(start + speed.out(t.saturating_sub(r.0)))
    }

    /// How long what's kept of source `range` plays for.
    pub fn played(&self, range: Range) -> Micros {
        (0..self.keep.len())
            .filter_map(|i| {
                let r = self.keep[i];
                let (a, b) = (range.0.max(r.0), range.1.min(r.1));
                (b > a).then_some(())?;
                Some(self.output_in_clip(i, b)? - self.output_in_clip(i, a)?)
            })
            .sum()
    }

    /// The source time `by` on from (or before) `t` along the recording,
    /// going on into the clip that plays next (or before) at a clip's edge,
    /// and stopping at either end of the video. From a removed part, it
    /// starts where playing goes on.
    pub fn step_from(&self, t: Micros, by: i64) -> Micros {
        let Some(from) = self
            .plays_from(t)
            .or_else(|| self.keep.last().map(|r| r.1 - 1))
        else {
            return t;
        };
        let mut i = self.clip_at(from).unwrap_or(0);
        let edges = |i: usize| (self.keep[i].0 as i64, self.keep[i].1 as i64);
        let mut to = from as i64 + by;
        loop {
            let (start, end) = edges(i);
            if to >= end && i + 1 < self.keep.len() {
                i += 1;
                to = edges(i).0 + (to - end);
            } else if to < start && i > 0 {
                i -= 1;
                to = edges(i).1 - (start - to);
            } else {
                return to.clamp(start, end - 1) as Micros;
            }
        }
    }

    /// The clip that source time `source` is in.
    pub fn clip_at(&self, source: Micros) -> Option<usize> {
        self.keep.iter().position(|r| (r.0..r.1).contains(&source))
    }

    /// Splits the clip that `source` is inside of in two there. False if it
    /// is in no clip, or at a clip's start.
    pub fn split(&mut self, source: Micros) -> bool {
        match self.clip_at(source) {
            Some(i) if self.keep[i].0 < source => {
                let before = self.clone();
                let r = self.keep[i];
                self.keep[i] = Range(r.0, source);
                self.keep.insert(i + 1, Range(source, r.1));
                self.carry(&before);
                true
            }
            _ => false,
        }
    }

    /// Moves clip `from` to play before clip `to` (counted before it moves),
    /// or last if `to` is past the end.
    pub fn move_clip(&mut self, from: usize, to: usize) {
        if from >= self.keep.len() {
            return;
        }
        let clip = self.keep.remove(from);
        let to = if to > from { to - 1 } else { to };
        self.keep.insert(to.min(self.keep.len()), clip);
    }

    /// This edit with the start (or `end`) of clip `index` moved to source
    /// time `t`: out to show more of the recording, up to where another
    /// clip's part of it begins, or in to show less. A clip moved onto its
    /// other edge goes away, unless it's the last one. `None` if there's
    /// no such clip.
    pub fn with_clip_edge_moved(
        &self,
        duration: Micros,
        index: usize,
        end: bool,
        t: Micros,
    ) -> Option<Self> {
        self.with_clip_edge_moved_within(Range(0, duration), index, end, t)
    }

    /// [`with_clip_edge_moved`](Self::with_clip_edge_moved), going out no
    /// further than `bounds` (which the clip is inside of).
    pub(crate) fn with_clip_edge_moved_within(
        &self,
        bounds: Range,
        index: usize,
        end: bool,
        t: Micros,
    ) -> Option<Self> {
        let r = *self.keep.get(index)?;
        let others = self.keep.iter().enumerate().filter(|&(i, _)| i != index);
        let mut edit = self.clone();
        if end {
            let limit = others.map(|(_, o)| o.0).filter(|&s| s >= r.1).min();
            edit.keep[index].1 = t.clamp(r.0, limit.unwrap_or(bounds.1).min(bounds.1));
        } else {
            let limit = others.map(|(_, o)| o.1).filter(|&e| e <= r.0).max();
            edit.keep[index].0 = t.clamp(limit.unwrap_or(0).max(bounds.0), r.1);
        }
        if edit.keep[index].is_empty() {
            if edit.keep.len() == 1 {
                return Some(self.clone());
            }
            edit.keep.remove(index);
        }
        edit.carry(self);
        Some(edit)
    }

    /// The source pieces that play over output time `[start, end)`, in the
    /// order they play.
    pub fn pieces(&self, start: Micros, end: Micros) -> Vec<Range> {
        self.placed()
            .filter_map(|(r, speed, at, to)| {
                let (a, b) = (start.max(at), end.min(to));
                (b > a).then_some(())?;
                let from = r.0 + speed.source(a - at);
                let until = if b == to {
                    r.1
                } else {
                    (r.0 + speed.source(b - at)).min(r.1)
                };
                (until > from).then_some(Range(from, until))
            })
            .collect()
    }

    /// `pieces` (in the order they play) with each one that goes on where
    /// the one before it ends, in the recording as in the video, joined to
    /// it: the parts of clips split but not moved apart.
    pub fn joined(pieces: Vec<Range>) -> Vec<Range> {
        let mut out: Vec<Range> = Vec::with_capacity(pieces.len());
        for p in pieces {
            match out.last_mut() {
                Some(last) if last.1 == p.0 => last.1 = p.1,
                _ => out.push(p),
            }
        }
        out
    }

    /// Removes these parts of the recording.
    pub fn delete(&mut self, pieces: &[Range]) {
        for p in pieces {
            self.cut(p.0, p.1);
        }
    }

    /// Keeps only these parts of the recording, which play now (as
    /// [`pieces`] or [`Layout::kept_pieces`] give them), in this order.
    ///
    /// [`pieces`]: Self::pieces
    /// [`Layout::kept_pieces`]: crate::Layout::kept_pieces
    pub fn keep_only(&mut self, pieces: Vec<Range>) {
        let pieces: Vec<Range> = pieces.into_iter().filter(|p| !p.is_empty()).collect();
        if !pieces.is_empty() {
            let before = self.clone();
            self.keep = pieces;
            self.carry(&before);
        }
    }

    /// Length of the edited output, its clips at their speeds.
    pub fn duration(&self) -> Micros {
        self.placed().last().map_or(0, |(_, _, _, end)| end)
    }

    /// How much of the recording is kept, whatever speed it plays at.
    pub fn kept(&self) -> Micros {
        self.keep.iter().map(Range::len).sum()
    }

    /// Remove `[start, end)` (source time) from the output.
    pub fn cut(&mut self, start: Micros, end: Micros) {
        if end <= start {
            return;
        }
        let before = self.clone();
        let mut out = Vec::with_capacity(self.keep.len() + 1);
        for &r in &self.keep {
            if r.1 <= start || r.0 >= end {
                out.push(r);
                continue;
            }
            if r.0 < start {
                out.push(Range(r.0, start));
            }
            if r.1 > end {
                out.push(Range(end, r.1));
            }
        }
        self.keep = out;
        self.carry(&before);
    }

    /// Like [`cut`], and also cuts the pieces kept either side of the gap
    /// it leaves (with any cuts it joins) if shorter than `min`, so cuts
    /// close together join rather than leave a flash of video between them.
    /// A cut that removes nothing new changes nothing, and the last kept
    /// piece always stays.
    ///
    /// [`cut`]: Self::cut
    pub fn cut_joining(&mut self, start: Micros, end: Micros, min: Micros) {
        let before = self.clone();
        self.cut_joining_pieces(start, end, min);
        // As one change: a piece dropped after the cut takes what was
        // trimmed off its clip's start to what's left of the clip.
        self.carry(&before);
    }

    fn cut_joining_pieces(&mut self, start: Micros, end: Micros, min: Micros) {
        let kept = self.kept();
        self.cut(start, end);
        if self.kept() == kept || self.keep.len() < 2 {
            return;
        }
        // The pieces either side of the gap in the recording, wherever
        // they play.
        let after = self.keep.iter().filter(|r| r.1 > start).map(|r| r.0).min();
        let before = self.keep.iter().filter(|r| r.1 <= start).map(|r| r.1).max();
        for edge in [after.map(|s| (false, s)), before.map(|e| (true, e))]
            .into_iter()
            .flatten()
        {
            let i = self
                .keep
                .iter()
                .position(|r| if edge.0 { r.1 == edge.1 } else { r.0 == edge.1 });
            if let Some(i) = i {
                self.drop_short_run(i, min);
            }
        }
    }

    /// Removes clip `i` with the clips either side of it that go on from
    /// it, in the recording as in the video (split but not moved apart),
    /// if together they play less than `min` and aren't all that's kept.
    fn drop_short_run(&mut self, i: usize, min: Micros) {
        let k = &self.keep;
        let (mut a, mut b) = (i, i);
        while a > 0 && k[a - 1].1 == k[a].0 {
            a -= 1;
        }
        while b + 1 < k.len() && k[b].1 == k[b + 1].0 {
            b += 1;
        }
        let len: Micros = (a..=b).map(|i| self.clip_speed(i).played(k[i].len())).sum();
        if len < min && b - a + 1 < k.len() {
            let before = self.clone();
            self.keep.drain(a..=b);
            self.carry(&before);
        }
    }

    /// The stretches removed from a recording of `duration`, in order: the
    /// gaps between kept ranges, including any trimmed at either end.
    pub fn cuts(&self, duration: Micros) -> Vec<Range> {
        let mut cuts = Vec::new();
        let mut last = 0;
        for r in &self.in_recording_order() {
            if r.0 > last {
                cuts.push(Range(last, r.0));
            }
            last = r.1;
        }
        if last < duration {
            cuts.push(Range(last, duration));
        }
        cuts
    }

    /// The stretches removed from a recording of `duration`, each with
    /// where it would come back: at the start of the clip it was trimmed
    /// off (its `lead`, and all that was removed before the first clip in
    /// the recording), or else at the end of the clip before it in the
    /// recording. A stretch between two clips can be both: part trimmed
    /// off the end of one, part off the start of the other.
    pub fn removed(&self, duration: Micros) -> Vec<Removed> {
        let mut out = Vec::new();
        for gap in self.cuts(duration) {
            let before = self.keep.iter().position(|r| r.1 == gap.0);
            let after = self.keep.iter().position(|r| r.0 == gap.1);
            let lead = match (before, after) {
                (None, _) => gap.len(),
                (Some(_), Some(_)) => self.lead.get(&gap.1).copied().unwrap_or(0).min(gap.len()),
                (Some(_), None) => 0,
            };
            let split = gap.1 - lead;
            if let Some(clip) = before.filter(|_| split > gap.0) {
                out.push(Removed {
                    range: Range(gap.0, split),
                    clip,
                    end: true,
                });
            }
            if let Some(clip) = after.filter(|_| lead > 0) {
                out.push(Removed {
                    range: Range(split, gap.1),
                    clip,
                    end: false,
                });
            }
        }
        out
    }

    /// Puts back the stretch `range` removed from a recording of
    /// `duration`, joined to its clip (see [`removed`]). False if it isn't
    /// one removed.
    ///
    /// [`removed`]: Self::removed
    pub fn bring_back(&mut self, duration: Micros, range: Range) -> bool {
        let Some(r) = self
            .removed(duration)
            .into_iter()
            .find(|r| r.range == range)
        else {
            return false;
        };
        let to = if r.end { range.1 } else { range.0 };
        match self.with_clip_edge_moved(duration, r.clip, r.end, to) {
            Some(edit) => {
                *self = edit;
                true
            }
            None => false,
        }
    }

    /// Keep only `[start, end)` (source time), dropping everything outside it.
    pub fn trim(&mut self, start: Micros, end: Micros) {
        self.cut(0, start);
        self.cut(end, Micros::MAX);
    }

    /// Like [`trim`], and also drops the first or last piece it keeps if
    /// shorter than `min` and the trim removed something before or after
    /// it, as [`cut_joining`] does. The last kept piece always stays.
    ///
    /// [`trim`]: Self::trim
    /// [`cut_joining`]: Self::cut_joining
    pub fn trim_joining(&mut self, start: Micros, end: Micros, min: Micros) {
        let before = self.clone();
        self.trim_joining_pieces(start, end, min);
        self.carry(&before);
    }

    fn trim_joining_pieces(&mut self, start: Micros, end: Micros, min: Micros) {
        let (first, last) = match (
            self.keep.iter().map(|r| r.0).min(),
            self.keep.iter().map(|r| r.1).max(),
        ) {
            (Some(first), Some(last)) => (first, last),
            _ => return,
        };
        self.trim(start, end);
        // The first and last pieces in the recording, wherever they play.
        if last > end
            && let Some(i) = (0..self.keep.len()).max_by_key(|&i| self.keep[i].1)
        {
            self.drop_short_run(i, min);
        }
        if first < start
            && let Some(i) = (0..self.keep.len()).min_by_key(|&i| self.keep[i].0)
        {
            self.drop_short_run(i, min);
        }
    }

    /// Map an output (timeline) time to source time.
    pub fn to_source(&self, output: Micros) -> Option<Micros> {
        self.placed()
            .find(|&(.., end)| output < end)
            // Its last moment may round up to its end, which isn't in it.
            .map(|(r, speed, start, _)| (r.0 + speed.source(output - start)).min(r.1 - 1))
    }

    /// Where source time `source` plays: its output time, and inside a
    /// cut, that of the kept time after it in the recording (the end, if
    /// none is).
    pub fn kept_before(&self, source: Micros) -> Micros {
        if let Some(out) = self.to_output(source) {
            return out;
        }
        let next = (0..self.keep.len())
            .filter(|&i| self.keep[i].0 > source)
            .min_by_key(|&i| self.keep[i].0);
        next.and_then(|i| self.clip_span(i))
            .map_or(self.duration(), |(start, _)| start)
    }

    /// Map a source time to output time, or `None` if it was cut.
    pub fn to_output(&self, source: Micros) -> Option<Micros> {
        self.placed()
            .find(|(r, ..)| (r.0..r.1).contains(&source))
            .map(|(r, speed, start, _)| start + speed.out(source - r.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(e: &mut EditList, clip: usize, speed: f64) {
        assert!(e.set_clip_speed(clip, Speed::nearest(speed)));
    }

    fn speeds(e: &EditList) -> Vec<f64> {
        (0..e.ranges().len())
            .map(|i| e.clip_speed(i).value())
            .collect()
    }

    #[test]
    fn a_sped_up_clip_plays_for_less_time() {
        // 0–20, 20–80 at 2×, 80–100.
        let mut e = EditList::full(100);
        e.split(20);
        e.split(80);
        at(&mut e, 1, 2.0);
        assert_eq!((e.duration(), e.kept()), (70, 100));
        assert_eq!(e.clip_span(1), Some((20, 50)));
        assert_eq!(e.clip_span(2), Some((50, 70)));
        assert_eq!(e.to_output(40), Some(30));
        assert_eq!(e.to_source(30), Some(40));
        assert_eq!(e.to_source(50), Some(80));
        assert_eq!(e.to_source(70), None);
        assert_eq!(e.kept_before(90), 60);
        assert_eq!(e.output_in_clip(1, 80), Some(50));
        assert_eq!(
            e.pieces(10, 60),
            [Range(10, 20), Range(20, 80), Range(80, 90)]
        );
        assert_eq!(e.pieces(25, 35), [Range(30, 50)]);
        assert_eq!(e.played(Range(10, 90)), 50);
        assert_eq!(
            e.play_span(10, 45),
            [(Range(10, 20), 0), (Range(20, 80), 10), (Range(80, 85), 40)]
        );
        assert_eq!(e.play_span(40, 10), [(Range(40, 60), 0)]);
        // In a cut, where the video goes on.
        e.cut(70, 85);
        assert_eq!(e.kept_before(75), e.clip_span(2).unwrap().0);
        // A slow one plays for longer.
        at(&mut e, 0, 0.5);
        assert_eq!(e.clip_span(0), Some((0, 40)));
        assert_eq!(e.to_source(39), Some(19));
        // Back to normal: as if it had never been set.
        at(&mut e, 0, 1.0);
        at(&mut e, 1, 1.0);
        assert!(!serde_json::to_string(&e).unwrap().contains("speeds"));
        assert!(!e.set_clip_speed(9, Speed::NORMAL));
    }

    #[test]
    fn times_go_to_the_video_and_back_at_every_speed() {
        // Lengths no speed divides evenly.
        for quarters in 2..=8 {
            let speed = f64::from(quarters) / 4.0;
            let mut e = EditList::full(1_009);
            e.split(101);
            e.split(604);
            e.move_clip(2, 0);
            at(&mut e, 1, speed);
            at(&mut e, 2, speed);
            // Every moment of the video is one of the recording.
            let mut last = None;
            for out in 0..e.duration() {
                let src = e.to_source(out).unwrap();
                let back = e.to_output(src).unwrap();
                assert!(back.abs_diff(out) <= 1, "{speed}×: {out} → {src} → {back}");
                let clip = e.clip_at(src).unwrap();
                assert!(last <= Some(clip), "clips play in order");
                last = Some(clip);
            }
            // And back, to within what plays in a microsecond.
            for src in 0..1_009 {
                let out = e.to_output(src).unwrap();
                assert!(out < e.duration());
                let back = e.to_source(out).unwrap();
                assert!(
                    back.abs_diff(src) as f64 <= speed.max(1.0),
                    "{speed}×: {src} → {back}"
                );
            }
            // The clips' spans join up, and add up.
            assert_eq!(e.clip_span(0).unwrap().1, e.clip_span(1).unwrap().0);
            assert_eq!(e.clip_span(2).unwrap().1, e.duration());
        }
    }

    #[test]
    fn a_clip_keeps_its_speed_through_edits() {
        let mut e = EditList::full(100);
        e.split(40);
        at(&mut e, 1, 2.0);
        // Split: both parts. Moved: with it.
        let mut cut = e.clone();
        cut.split(70);
        assert_eq!(speeds(&cut), [1.0, 2.0, 2.0]);
        cut.move_clip(2, 0);
        assert_eq!(cut.ranges()[0], Range(70, 100));
        assert_eq!(speeds(&cut), [2.0, 1.0, 2.0]);
        // Trimmed at either side, by its edge or by deleting, and back.
        let t = e.with_clip_edge_moved(100, 1, false, 50).unwrap();
        assert_eq!(speeds(&t), [1.0, 2.0]);
        let mut t = t.with_clip_edge_moved(100, 1, true, 90).unwrap();
        assert_eq!(speeds(&t), [1.0, 2.0]);
        assert!(t.bring_back(100, Range(40, 50)) && t.bring_back(100, Range(90, 100)));
        assert_eq!(t, e);
        let mut d = e.clone();
        d.delete(&[Range(35, 50), Range(60, 70)]);
        assert_eq!(d.ranges(), [Range(0, 35), Range(50, 60), Range(70, 100)]);
        assert_eq!(speeds(&d), [1.0, 2.0, 2.0]);
        d.keep_only(vec![Range(52, 58)]);
        assert_eq!(speeds(&d), [2.0]);
        let mut a = e.clone();
        a.cut_joining(40, 60, 5);
        assert_eq!(
            (a.ranges()[1], speeds(&a)),
            (Range(60, 100), vec![1.0, 2.0])
        );
        a.trim_joining(10, 90, 5);
        assert_eq!(speeds(&a), [1.0, 2.0]);
        // One gone takes its speed with it.
        let mut gone = e.clone();
        gone.cut(40, 100);
        assert_eq!(gone, {
            let mut only = EditList::full(100);
            only.cut(40, 100);
            only
        });
    }

    #[test]
    fn what_goes_inside_a_sped_up_clip_plays_at_its_own_speed() {
        let mut e = EditList::full(100);
        at(&mut e, 0, 1.5);
        let mut take = e.clone();
        take.insert(Range(100, 120), Some(30));
        assert_eq!(
            take.ranges(),
            [Range(0, 30), Range(100, 120), Range(30, 100)]
        );
        assert_eq!(speeds(&take), [1.5, 1.0, 1.5]);
        // Another recording's clips keep theirs, and take them along.
        let mut other = EditList::full(50);
        other.cut(0, 10);
        other.split(20);
        at(&mut other, 1, 0.5);
        let mut both = e.clone();
        both.insert_edit(&other, 100, Some(30));
        assert_eq!(speeds(&both), [1.5, 1.0, 0.5, 1.5]);
        assert_eq!(speeds(&both.split_off(100)), [1.0, 0.5]);
        assert_eq!(speeds(&both), [1.5, 1.5]);
    }

    #[test]
    fn what_is_too_short_to_keep_goes_by_how_long_it_plays() {
        // 8 left before the cut: at 2× it plays for 4.
        let mut e = EditList::full(100);
        let mut fast = e.clone();
        at(&mut fast, 0, 2.0);
        e.cut_joining(8, 50, 5);
        fast.cut_joining(8, 50, 5);
        assert_eq!(e.ranges(), [Range(0, 8), Range(50, 100)]);
        assert_eq!(fast.ranges(), [Range(50, 100)]);
    }

    #[test]
    fn steps_go_on_into_the_next_clip_whatever_its_speed() {
        // Plays 50–100 at 2×, then 0–40 at 0.5×; 40–50 is removed.
        let mut e = EditList::full(100);
        e.cut(40, 50);
        e.move_clip(1, 0);
        at(&mut e, 0, 2.0);
        at(&mut e, 1, 0.5);
        assert_eq!(e.step_from(60, 5), 65);
        assert_eq!(e.step_from(98, 5), 3);
        assert_eq!(e.step_from(3, -5), 98);
        // Not past either end of the video.
        assert_eq!(e.step_from(51, -5), 50);
        assert_eq!(e.step_from(38, 5), 39);
        // From a removed part: from what's recorded next.
        assert_eq!(e.step_from(45, 2), 52);
    }

    #[test]
    fn clip_speeds_are_saved_as_numbers_and_taken_as_the_nearest_step() {
        let mut e = EditList::full(100);
        e.split(40);
        at(&mut e, 1, 1.25);
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(json, r#"{"keep":[[0,40],[40,100]],"speeds":{"40":1.25}}"#);
        assert_eq!(serde_json::from_str::<EditList>(&json).unwrap(), e);
        let odd: EditList =
            serde_json::from_str(r#"{"keep":[[0,40],[40,100]],"speeds":{"0":9,"40":1.3}}"#)
                .unwrap();
        assert_eq!(speeds(&odd), [2.0, 1.25]);
        assert_eq!(Speed::exact(1.75).map(Speed::value), Some(1.75));
        for no in [0.25, 1.1, 2.25, f64::NAN] {
            assert_eq!(Speed::exact(no), None);
        }
    }

    #[test]
    fn a_stretch_plays_on_across_clips() {
        let mut e = EditList::full(20);
        e.cut(5, 8);
        e.split(12);
        e.move_clip(2, 0);
        // Plays 12–20, 0–5, 8–12.
        assert_eq!(e.play_span(15, 7), [(Range(15, 20), 0), (Range(0, 2), 5)]);
        assert_eq!(e.play_span(3, 100), [(Range(3, 5), 0), (Range(8, 12), 2)]);
        assert!(e.play_span(6, 3).is_empty());
    }

    #[test]
    fn new_footage_goes_in_where_a_moment_plays() {
        // Plays 12–20, 0–5, 8–12; 5–8 is removed.
        let mut e = EditList::full(20);
        e.cut(5, 8);
        e.split(12);
        e.move_clip(2, 0);
        let new = Range(20, 25);
        let at = |place| {
            let mut e = e.clone();
            e.insert(new, place);
            assert!(e.is_valid(25));
            e.ranges().to_vec()
        };
        let (a, b, c) = (Range(12, 20), Range(0, 5), Range(8, 12));
        // Inside a clip: it's cut there.
        assert_eq!(at(Some(3)), [a, Range(0, 3), new, Range(3, 5), c]);
        // Where a clip starts: between it and the one before, or first.
        assert_eq!(at(Some(0)), [a, new, b, c]);
        assert_eq!(at(Some(12)), [new, a, b, c]);
        // Removed: before what's recorded next, as playing goes on there.
        assert_eq!(e.plays_from(6), Some(8));
        assert_eq!(at(Some(6)), [a, b, new, c]);
        // Nowhere given, or past everything: last.
        assert_eq!(at(None), [a, b, c, new]);
        assert_eq!(e.plays_from(20), None);
        assert_eq!(at(Some(20)), [a, b, c, new]);
        // Nothing is nothing, and cuts nothing.
        let mut same = e.clone();
        same.insert(Range(20, 20), Some(3));
        assert_eq!(same, e);
    }

    #[test]
    fn another_edit_goes_in_whole_and_the_rest_stays_as_it_was() {
        // The start trimmed to 2: it still comes back at the first part.
        let mut e = EditList::full(20);
        e.cut(0, 2);
        let mut other = EditList::full(10);
        other.cut(0, 1);
        other.split(5);
        other.move_clip(1, 0);
        e.insert_edit(&other, 20, Some(10));
        assert_eq!(
            e.ranges(),
            [Range(2, 10), Range(25, 30), Range(21, 25), Range(10, 20)]
        );
        let removed: Vec<_> = e
            .removed(30)
            .iter()
            .map(|r| (r.range, r.clip, r.end))
            .collect();
        assert_eq!(
            removed,
            [(Range(0, 2), 0, false), (Range(20, 21), 2, false)]
        );
        // An edit that keeps nothing cuts nothing.
        let same = e.clone();
        e.insert_edit(&EditList::full(0), 30, Some(5));
        assert_eq!(e, same);
    }

    #[test]
    fn an_appended_edit_keeps_its_order_and_what_it_removed() {
        // This one: 0–20, its end trimmed to 15.
        let mut e = EditList::full(20);
        e.cut(15, 20);
        // Another recording, 10 long: its start trimmed to 2, cut 5–6,
        // split at 8 and its last clip played first.
        let mut other = EditList::full(10);
        other.cut(0, 2);
        other.cut(5, 6);
        other.split(8);
        other.move_clip(2, 0);
        e.insert_edit(&other, 20, None);
        assert_eq!(
            e.ranges(),
            [Range(0, 15), Range(28, 30), Range(22, 25), Range(26, 28)]
        );
        // Taken off again, and put back: the same.
        let mut back = e.clone();
        let off = back.split_off(20);
        assert_eq!(back.ranges(), [Range(0, 15)]);
        back.insert_edit(&off, 20, None);
        assert_eq!(back, e);
        assert!(e.is_valid(30));
        let removed: Vec<_> = e
            .removed(30)
            .iter()
            .map(|r| (r.range, r.clip, r.end))
            .collect();
        assert_eq!(
            removed,
            [
                // This one's trimmed end still comes back after its clip,
                (Range(15, 20), 0, true),
                // the other's trimmed start at its clip,
                (Range(20, 22), 2, false),
                // and its cut where it was.
                (Range(25, 26), 2, true),
            ]
        );
        assert!(e.bring_back(30, Range(20, 22)));
        assert_eq!(e.ranges()[2], Range(20, 25));
    }

    #[test]
    fn clips_split_move_and_play_in_their_order() {
        let mut e = EditList::full(100);
        assert!(e.split(40));
        assert!(!e.split(40), "already a clip's start");
        assert!(e.in_order());
        // The second clip first: it plays first.
        e.move_clip(1, 0);
        assert_eq!(e.ranges(), [Range(40, 100), Range(0, 40)]);
        assert!(!e.in_order() && e.is_valid(100));
        assert_eq!(e.to_source(0), Some(40));
        assert_eq!(e.to_source(60), Some(0));
        assert_eq!(e.to_output(10), Some(70));
        assert_eq!(e.clip_span(1), Some((60, 100)));
        // Moved to the end, counting from before it moves.
        e.move_clip(0, 2);
        assert_eq!(e.ranges(), [Range(0, 40), Range(40, 100)]);
    }

    #[test]
    fn what_is_trimmed_off_a_clip_stays_on_that_side_of_it() {
        // [0, 4) [6, 10) [10, 20), [4, 6) removed after the first; then the
        // second played first: [6, 10) [0, 4) [10, 20).
        let mut e = EditList::full(20);
        e.split(10);
        e.cut(4, 6);
        e.move_clip(1, 0);
        assert_eq!(e.ranges(), [Range(6, 10), Range(0, 4), Range(10, 20)]);
        // Trimming the last clip's start: what goes shows before it, not
        // after [6, 10), which it follows in the recording.
        let trimmed = e.with_clip_edge_moved(20, 2, false, 12).unwrap();
        assert_eq!(
            trimmed.removed(20),
            [
                Removed {
                    range: Range(4, 6),
                    clip: 1,
                    end: true
                },
                Removed {
                    range: Range(10, 12),
                    clip: 2,
                    end: false
                },
            ]
        );
        // Bringing some of it back takes it from there.
        let back = trimmed.with_clip_edge_moved(20, 2, false, 11).unwrap();
        assert_eq!(back.removed(20)[1].range, Range(10, 11));
        assert!(!back.removed(20)[1].end);
        // So does pulling the clip before it in the recording out over it.
        let mut over = trimmed.clone();
        assert!(over.bring_back(20, Range(10, 12)));
        assert_eq!(over.ranges()[2], Range(10, 20));
        // Deleting at a clip's start, as a selection does, is trimming it.
        let mut del = e.clone();
        del.delete(&[Range(10, 13)]);
        assert_eq!(del.removed(20)[1].clip, 2);
        assert!(!del.removed(20)[1].end);
        // Deleting inside a clip leaves it after the first part.
        let mut mid = e.clone();
        mid.delete(&[Range(14, 15)]);
        assert!(mid.removed(20).contains(&Removed {
            range: Range(14, 15),
            clip: 2,
            end: true
        }));
        // Moving clips keeps it with its clip.
        let mut moved = trimmed.clone();
        moved.move_clip(2, 0);
        assert!(moved.removed(20).contains(&Removed {
            range: Range(10, 12),
            clip: 0,
            end: false
        }));
    }

    #[test]
    fn a_clip_pulled_out_over_what_was_trimmed_off_another_takes_it() {
        // [0, 40) and [50, 100): a selection across a cut deleted [40, 45)
        // from the end of one and [45, 50) from the start of the other.
        let mut e = EditList::full(100);
        e.split(45);
        e.cut(40, 50);
        assert_eq!(e.ranges(), [Range(0, 40), Range(50, 100)]);
        assert_eq!(e.removed(100)[1].range, Range(45, 50));
        assert!(!e.removed(100)[1].end);
        e.move_clip(1, 0);
        // The first recorded pulled out over it, then its last 5 deleted:
        // they show at its end.
        let mut e = e.with_clip_edge_moved(100, 1, true, 50).unwrap();
        assert_eq!(e.ranges(), [Range(50, 100), Range(0, 50)]);
        e.delete(&[Range(45, 50)]);
        assert_eq!(
            e.removed(100),
            [Removed {
                range: Range(45, 50),
                clip: 1,
                end: true
            }]
        );
    }

    #[test]
    fn an_agent_removal_keeps_what_was_trimmed_off_a_clip_at_it() {
        // [45, 50) trimmed off the start of [50, 100), moved first.
        let mut e = EditList::full(100);
        e.split(45);
        e.cut(45, 50);
        e.move_clip(1, 0);
        // Removing from just after its start drops the sliver left.
        e.cut_joining(51, 70, 5);
        assert_eq!(e.ranges(), [Range(70, 100), Range(0, 45)]);
        assert_eq!(
            e.removed(100),
            [Removed {
                range: Range(45, 70),
                clip: 0,
                end: false
            }]
        );
    }

    #[test]
    fn deleted_parts_come_back_where_their_clip_is() {
        let mut e = EditList::full(100);
        e.cut(0, 10);
        e.split(50);
        e.cut(60, 70);
        e.cut(90, 100);
        e.move_clip(0, 3);
        // Plays [50, 60) [70, 90) then [10, 50).
        assert_eq!(e.ranges(), [Range(50, 60), Range(70, 90), Range(10, 50)]);
        let removed = e.removed(100);
        assert_eq!(
            removed,
            [
                // Trimmed off the start: at the start of the clip after it.
                Removed {
                    range: Range(0, 10),
                    clip: 2,
                    end: false
                },
                // Otherwise at the end of the clip it was cut from.
                Removed {
                    range: Range(60, 70),
                    clip: 0,
                    end: true
                },
                Removed {
                    range: Range(90, 100),
                    clip: 1,
                    end: true
                },
            ]
        );

        let mut back = e.clone();
        assert!(back.bring_back(100, Range(60, 70)));
        assert_eq!(back.ranges(), [Range(50, 70), Range(70, 90), Range(10, 50)]);
        assert!(back.bring_back(100, Range(0, 10)));
        assert_eq!(back.ranges(), [Range(50, 70), Range(70, 90), Range(0, 50)]);
        // Only what was deleted.
        assert!(!back.bring_back(100, Range(60, 70)));
        assert!(!back.bring_back(100, Range(92, 100)));
        assert_eq!(back.removed(100).len(), 1);
    }

    #[test]
    fn pieces_that_go_on_from_each_other_join() {
        let mut e = EditList::full(100);
        e.split(50);
        assert_eq!(
            EditList::joined(e.pieces(40, 60)),
            [Range(40, 60)],
            "split but not moved"
        );
        e.move_clip(1, 0);
        assert_eq!(
            EditList::joined(e.pieces(40, 60)),
            [Range(90, 100), Range(0, 10)]
        );
    }

    #[test]
    fn a_split_isnt_a_cut_to_join() {
        // What goes on from a split, in the recording and the video, isn't
        // a short piece left by the cut or trim.
        let mut e = EditList::full(100);
        e.split(40);
        e.cut_joining(42, 60, 5);
        assert_eq!(e.ranges(), [Range(0, 40), Range(40, 42), Range(60, 100)]);
        let mut t = EditList::full(100);
        t.split(96);
        t.trim_joining(5, 98, 5);
        assert_eq!(t.ranges(), [Range(5, 96), Range(96, 98)]);
        // A short run of split pieces goes whole, leaving no flash.
        let mut e = EditList::full(100);
        e.cut(50, 60);
        e.split(61);
        e.split(62);
        e.cut_joining(63, 90, 5);
        assert_eq!(e.ranges(), [Range(0, 50), Range(90, 100)]);
        let mut t = EditList::full(100);
        t.cut(90, 95);
        t.split(96);
        t.trim_joining(0, 97, 5);
        assert_eq!(t.ranges(), [Range(0, 90)]);
    }

    #[test]
    fn output_cuts_and_trims_span_clips() {
        let mut e = EditList::full(100);
        e.split(50);
        e.move_clip(1, 0);
        // Plays 50–100, then 0–50: output 40–60 is 90–100 and 0–10.
        assert_eq!(e.pieces(40, 60), [Range(90, 100), Range(0, 10)]);
        let mut cut = e.clone();
        cut.delete(&e.pieces(40, 60));
        assert_eq!(cut.ranges(), [Range(50, 90), Range(10, 50)]);
        e.keep_only(e.pieces(40, 60));
        assert_eq!(e.ranges(), [Range(90, 100), Range(0, 10)]);
    }

    #[test]
    fn clip_edges_show_more_up_to_other_clips_or_less() {
        let mut e = EditList::full(100);
        e.cut(40, 60);
        e.move_clip(1, 0);
        // [60, 100) then [0, 40): the first clip's start goes back to 40 at
        // most, where the other clip's part ends.
        let more = e.with_clip_edge_moved(100, 0, false, 10).unwrap();
        assert_eq!(more.ranges(), [Range(40, 100), Range(0, 40)]);
        let less = e.with_clip_edge_moved(100, 1, true, 30).unwrap();
        assert_eq!(less.ranges(), [Range(60, 100), Range(0, 30)]);
        let end = e.with_clip_edge_moved(100, 1, true, 90).unwrap();
        assert_eq!(end.ranges(), [Range(60, 100), Range(0, 60)]);
        // Onto its other edge: gone, unless it's the only clip.
        let gone = e.with_clip_edge_moved(100, 1, false, 40).unwrap();
        assert_eq!(gone.ranges(), [Range(60, 100)]);
        let only = gone.with_clip_edge_moved(100, 0, true, 60).unwrap();
        assert_eq!(only, gone);
        assert!(e.with_clip_edge_moved(100, 2, true, 10).is_none());
    }

    #[test]
    fn reordered_clips_join_cuts_and_trim_by_the_recording() {
        let mut e = EditList::full(100);
        e.split(50);
        e.move_clip(1, 0);
        // A short piece left next to a cut, in the recording, goes.
        e.cut_joining(52, 60, 5);
        assert_eq!(e.ranges(), [Range(60, 100), Range(0, 50)]);
        let mut t = e.clone();
        t.trim_joining(3, 98, 5);
        assert_eq!(t.ranges(), [Range(60, 98), Range(3, 50)]);
        // Inside a cut, a time plays where the video goes on after it.
        assert_eq!(e.kept_before(55), 0);
        assert_eq!(e.kept_before(100), 90);
    }

    #[test]
    fn cuts_close_together_join() {
        let mut e = EditList::full(100);
        e.cut_joining(20, 30, 5);
        e.cut_joining(33, 40, 5);
        assert_eq!(e.cuts(100), [Range(20, 40)]);
        // At the very start too; far enough away, kept.
        e.cut_joining(3, 10, 5);
        e.cut_joining(46, 50, 5);
        assert_eq!(e.cuts(100), [Range(0, 10), Range(20, 40), Range(46, 50)]);
        // Only pieces next to the cut go; short ones elsewhere stay.
        let mut e = EditList::full(100);
        e.cut(20, 22);
        e.cut(24, 30);
        e.cut_joining(60, 70, 5);
        assert_eq!(e.cuts(100), [Range(20, 22), Range(24, 30), Range(60, 70)]);
        // Next to the gap a cut joins, not only its own edges.
        let mut joined = e.clone();
        joined.cut_joining(25, 50, 5);
        assert_eq!(joined.cuts(100), [Range(20, 50), Range(60, 70)]);
        // A cut that removes nothing new leaves short pieces alone.
        let mut same = e.clone();
        same.cut_joining(24, 30, 5);
        assert_eq!(same, e);
        // The last kept piece stays, however short: a short trim works.
        let mut e = EditList::full(100);
        e.cut_joining(0, 10, 5);
        e.cut_joining(12, Micros::MAX, 5);
        assert_eq!(e.ranges(), [Range(10, 12)]);
        let mut e = EditList::full(100);
        e.cut(2, 50);
        e.cut_joining(50, 100, 5);
        assert_eq!(e.ranges(), [Range(0, 2)]);
    }

    #[test]
    fn trims_drop_short_ends_but_never_everything() {
        let mut e = EditList::full(100);
        e.cut(20, 22);
        e.cut(24, 30);
        // Short pieces at either end of the trim go.
        let mut t = e.clone();
        t.trim_joining(18, 50, 5);
        assert_eq!(t.ranges(), [Range(22, 24), Range(30, 50)]);
        let mut t = e.clone();
        t.trim_joining(10, 31, 5);
        assert_eq!(t.ranges(), [Range(10, 20), Range(22, 24)]);
        // Unless that is all the trim keeps.
        let mut t = e.clone();
        t.trim_joining(21, 25, 5);
        assert_eq!(t.ranges(), [Range(22, 24)]);
        let mut t = EditList::full(100);
        t.trim_joining(10, 12, 5);
        assert_eq!(t.ranges(), [Range(10, 12)]);
        // Nothing removed on a side: its piece stays, however short.
        let mut t = e.clone();
        t.cut(2, 20);
        t.trim_joining(0, 50, 5);
        assert_eq!(t.ranges(), [Range(0, 2), Range(22, 24), Range(30, 50)]);
    }

    #[test]
    fn kept_before_counts_kept_time_even_in_cuts() {
        let mut e = EditList::full(100);
        e.cut(20, 30);
        assert_eq!(e.kept_before(10), 10);
        assert_eq!(e.kept_before(25), 20);
        assert_eq!(e.kept_before(40), 30);
        assert_eq!(e.kept_before(100), 90);
        assert_eq!(e.to_output(40), Some(e.kept_before(40)));
    }

    #[test]
    fn cut_middle_splits_range() {
        let mut e = EditList::full(100);
        e.cut(40, 60);
        assert_eq!(e.ranges(), &[Range(0, 40), Range(60, 100)]);
        assert_eq!(e.duration(), 80);
    }

    #[test]
    fn trim_keeps_inner_span() {
        let mut e = EditList::full(100);
        e.cut(40, 60);
        e.trim(10, 90);
        assert_eq!(e.ranges(), &[Range(10, 40), Range(60, 90)]);
    }

    #[test]
    fn cut_spanning_multiple_ranges() {
        let mut e = EditList::full(100);
        e.cut(20, 30);
        e.cut(50, 60);
        e.cut(25, 55);
        assert_eq!(e.ranges(), &[Range(0, 20), Range(60, 100)]);
    }

    #[test]
    fn validity() {
        let mut e = EditList::full(100);
        e.cut(40, 60);
        assert!(e.is_valid(100));
        assert!(!e.is_valid(90));
        let reversed: EditList = serde_json::from_str(r#"{"keep":[[10,5]]}"#).unwrap();
        assert!(!reversed.is_valid(100));
        let overlapping: EditList = serde_json::from_str(r#"{"keep":[[0,50],[40,60]]}"#).unwrap();
        assert!(!overlapping.is_valid(100));
    }

    #[test]
    fn time_mapping_roundtrips() {
        let mut e = EditList::full(100);
        e.cut(40, 60);
        assert_eq!(e.to_source(39), Some(39));
        assert_eq!(e.to_source(40), Some(60));
        assert_eq!(e.to_source(80), None);
        assert_eq!(e.to_output(50), None);
        assert_eq!(e.to_output(60), Some(40));
    }
}
