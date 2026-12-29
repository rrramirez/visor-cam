# Edit model

Edits never touch the recorded tracks. Everything the editor, an agent or the
CLI changes about which parts of a recording play, and in what order, lives in
`EditList` (`crates/visor-core/src/edit.rs`), saved in `project.json` as
`"edit": {"keep": [[start, end], ...]}` in microseconds.

## How it works

**Clips.** Each kept range is a clip: a half-open `Range(start, end)` of
*source* time, the time in the recording. Clips play in the list's order,
which need not be the recording's: `EditList::split` cuts a clip in two at a
source time, and `EditList::move_clip` plays a clip elsewhere. Two clips split
from one touch (`[0, 5)`, `[5, 10)`) and stay separate clips.

**Two timelines.** *Source time* is where something is in the recording;
markers, blurs, the thumbnail and agent tool arguments use it. *Output time*
is where it plays in the edited video, at its clip's speed but before the whole
video's. The mappings:

| Function | Maps |
|---|---|
| `to_source(out)` | output → source; `None` past the end |
| `to_output(src)` | source → output; `None` if cut |
| `kept_before(src)` | source → output, and inside a cut, the output time of the next kept part *in the recording* (the end of the video if none) |
| `clip_span(i)` | where clip `i` plays, in output time |
| `duration()` | how long the clips play for; `kept()` is how much of the recording they are |
| `pieces(a, b)` | the source ranges that play over output `[a, b)`, in play order |

`Project::output_time` divides `kept_before` by the speed: that is the time
in the exported file, which clocks, labels and chapters show.

**Speed.** A clip can have a speed of its own (`set_clip_speed`,
`clip_speed`), 0.5× to 2×, which the whole video's (`Project::speed`)
multiplies. `EditList::speeds` keeps them by the clip's start time and only
where they aren't 1×, saved as `"speeds"`; `carry` takes them (and `lead`)
over each operation, so a clip keeps its speed when it's moved, trimmed or
brought back, and both parts have it when it's cut in two. New footage goes in
at 1×; an added recording's clips keep theirs. `Speed` counts quarter steps, so
times convert in whole-number maths: `played` (how long a stretch plays,
rounded up), `out` (source offset → output offset, rounded down) and `source`
(back, rounded up). A time taken to the side with more microseconds and back is
the same time: from output to source and back for a clip at 1× or faster. The
other way round (from output, for a slower clip) it's the same to within a
microsecond. The whole video's speed is set in the same steps, but a project saved
with another value keeps it until it's changed.

**Operations.** In source time: `cut`, `trim`, and the agent variants
`cut_joining` / `trim_joining`, which also drop what's left next to the cut
if it plays for less than `SLIVER` (0.25 s), counting the clips it plays
straight on with (split but not moved apart) as one, at their speeds. In output time:
`pieces` gives the parts of the recording that play over an output stretch. `with_clip_edge_moved` moves one edge of a clip:
out as far as the nearest other clip's part of the recording (or either end of
it), in until the clip is gone. Nothing merges clips, so deleting inside a
clip leaves a clip on each side. Every operation closes up: clips always play
back to back.

**New footage.** What's recorded or added later always goes at the end of
source time, so nothing already recorded moves on it; only its place in the
clip order is chosen. `insert` (a take) and `insert_edit` (another recording's
clips) take a *place*: a source time that the new clips play just before,
cutting the clip it's inside of, or `None` for last. If that moment is removed,
`plays_from` gives where playing goes on (the next kept time in the recording,
as the player's `snap_to_kept`), or `None` where the video ends. A place is a
moment of the recording rather than a clip's index, so it still holds after the
edit changes, and means the same in any other edit of that recording (each undo
step's).

**Bringing back.** `removed` lists each stretch taken out with the clip edge
it would come back at, so it shows on the side of the clip it was taken
from. What was trimmed off a clip's start (as a selection deleting it does)
is that clip's `lead`, kept by the clip's start time and shown at its start;
the rest of a gap shows after the clip before it in the recording, and all
of the gap before the first clip in the recording at that clip's start.
Operations carry `lead` over (`carry_lead`): trimming a start in adds to it,
pulling a start out takes from it first, a clip cut in two gives its
second part none, and no clip keeps more than is removed before it now (a
clip before it may have been pulled out over some). The agent operations
carry it over once, from before the whole change. Without it, a part trimmed off a moved clip's start would
show after whichever clip it follows in the recording, somewhere else on the
timeline. `bring_back` moves that edge out over the whole stretch. A stretch
stays with its clip however the clips move.

**Layout.** `Layout` (`layout.rs`) is the editor's timeline: each clip in
play order with its removed stretches before or after it, so it covers the
whole recording once. A clip is as wide as it plays, and what's removed next
to it is drawn at the same speed (`Segment::speed`), so pulling its edge out
doesn't change the scale under the pointer. `Layout::duration` is therefore the
timeline's length, not the recording's. `display` and `source` map between timeline time and
source time one to one; `kept_pieces` gives what plays over a stretch of the
timeline, which the editor deletes (`EditList::delete`) or keeps
(`EditList::keep_only`).

**Images.** An image is a take flagged `Take::still` (`still.rs`): `STILL_LEN`
(117 s) of the same picture, of which its clip shows 3 s from the 57th second,
so that either edge alone can be pulled out to `STILL_MAX` (60 s, over all of
its clips). The rest was never recorded, so it isn't "removed". `EditList`
doesn't know about images; `Project` has the versions of its operations that
do, and everything that shows or changes a recording uses those:

| Instead of | Use | Because |
|---|---|---|
| `EditList::removed` | `Project::removed` | leaves out images' unused footage |
| `EditList::bring_back` | `Project::bring_back` | a deleted image comes back as its own clip, not joined to the one before |
| `EditList::with_clip_edge_moved` | `Project::with_clip_edge_moved` | an image stops at 60 s in all, and a recorded clip at an image's footage (`edge_bounds`) |
| `EditList::full` (to restore) | `Project::restored` | images stay as long as they are |
| `duration_us` (as the timeline's length) | `Project::recorded_len` | `duration_us` is where source time ends, unused footage included; as a time (the end to trim or blur to, agents' `recorded_seconds`) it's still the one to use |
| setting `edit` alone | `Project::carried_blurs` with it | a blur to the edge of an image goes on over what more the image shows |
| `Layout::new` | `Layout::of` | the timeline has no place for unused footage; `display` gives the nearest edge of the image |

An image can have a speed like any clip; its 60 s are of its footage, so at 2× it plays
for 30 s at most. One deleted whole is drawn, and comes back, at 1× whatever the speed of
the clip it's next to (`still::joins`).

An image whose clips are all deleted counts as its first 3 s, removed. What's
deleted from the middle of one that still shows is simply unused.

**Blurs over images.** An image shows the same picture throughout, so showing
more of it without its blur would give away what the blur hides. Every change
of the edit (the editor's `apply`, and the agent tools' without an editor)
passes the blurs through `Project::carried_blurs`: one that reaches the edge of
what shows, or hides all of it, goes on over what's added there, and over a deleted
image that comes back, all of them do, as where it showed is no longer known.
The blurs change in the same undo step (`Step::EditAndBlurs`). They don't
shrink again with the image. An image's file has a frame a second only, so
blurs in it go by `still_frame`'s 30 a second instead of the file's.

**Chapters.** `Project::chapters` starts one at each marker, at its output
time, sorted by when it plays, so moved clips reorder them.

## Invariants

- Clips are non-empty and don't overlap in source time, in any order
  (`EditList::is_valid`, checked when `project.json` is loaded). Overlap would
  make `to_output` ambiguous: a marker or blur would belong to two places.
- A clip is all inside one image's footage or all outside any: nothing joins
  the two.
- Only the clip list holds the order. Anything that needs "the first kept
  frame" means the first clip (`ranges().first()`); anything that needs "the
  next kept time after a cut" means the next in the recording (the smallest
  `r.0` after it), as `kept_before` and the player's `snap_to_kept` do.
- Operations that remove nothing new change nothing (`cut_joining` keeps short
  pieces then), and the last clip always stays.

## Gotchas

- Code written when clips were always in recording order used
  `partition_point`, `ranges().first().0` as the earliest kept time, or summed
  `clamp`s for `kept_before`. With moved clips those give wrong answers
  without failing. Use the recording-order helpers instead.
- `lead` is saved as `"lead"` and speeds as `"speeds"` (only when not empty);
  older versions ignore them, so they play every clip at 1×.
- Output time isn't source time minus what was cut: a length or an offset in
  one has to go through the clip's `Speed` to be one in the other.
- Saved projects with moved clips don't load in Visor 0.8.0 and earlier, whose
  `is_valid` required sorted ranges.

## Tests

Unit tests in `edit.rs` cover split and move, new footage at a place, bringing
back, clip edges, speeds, output-time cuts and trims, and joins on reordered clips.
Those in `still.rs` cover images.
`visor-media/tests/export.rs` (`moved_clips_export_in_their_order`) checks
frames and chapters of an export with a moved clip, and
`clips_export_at_their_own_speeds` the length, chapters and sound of one whose
clips have different speeds. `soundtrack.rs` covers the sound at clip edges.
