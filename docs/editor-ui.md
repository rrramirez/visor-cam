# Editor UI

The editor window (`crates/visor/src/editor.rs`, `crates/visor/ui/editor.slint`)
plays a recording, edits it and exports it. Rust owns the project and the
player; the Slint side holds view state and reports gestures through
callbacks.

## How it works

**State.** `EditorWindow` holds the `Project`, the `Player`, and undo / redo
stacks of `Step`s: a whole `EditList`, marker, blur or voiceover list as it was.
Every change goes through `apply` (edits), `change_markers` or
`change_blurs`, which push one step, save `project.json` and call
`refresh_edit_ui` to rebuild the Slint models.

**Side panel.** The rail on the right (`tools`) has a tab per tool, and the panel shows one at a
time: `tool` is the one chosen, `shown-tool` the one shown, *Clips* if the recording has no camera or
sound for it. Clicks on the rail are saved (`Settings::editor_tool`), so the next editor starts
there; what shows a tab to go with something else isn't (**M** shows *Markers*, **B** *Blur*, a
voiceover's bar *Voice*). Changing tabs keeps a line being corrected and lets go of selected ones,
or **⌫** would cut lines that aren't in sight. The panel's edge drags (`editor_panel_width`). A new
tool goes at the end of `tools`, or saved choices point at the wrong one. The rail has colors of its
own (`Theme.toolbar`), and an amber tick by the open tool.

**Look.** Every window takes its colors from `Theme` (`theme.slint`), which match the site's; add a
color there rather than in a window. Red (`record`) is for recording and the corner marks, amber
(`accent`) for what's chosen or picked, off-white (`primary`) for a window's main button, light blue
(`blurs`) for blurs. A `primary` `PillButton` turns red by itself with the record icon. Times and other numbers that change
are in B612 (`Theme.readout`), everything else in Geist, both built in from `ui/fonts`; a new window
has to set `default-font-family`. `Switch`, `Slider` and `ProgressBar` are Visor's own
(`widgets.slint`), as the Fluent ones take their color from the system's accent. A new window with a
title bar calls `platform::blend_title_bar` with the color at its top, or the bar stays gray.

**Top bar.** The name (click it to rename; Esc gives the old one back), undo and redo, and *Export…*,
which gives way to the progress while exporting. What came of an export, or why something couldn't
be added, is said in a strip below it (`notice`) until dismissed.

**Dialogs.** Export's choices, the speech model's download and the voiceover's panel are drawn over
the window. The export's has a `FocusScope` of its own around its fields that takes Esc and Tab
before they do, so that neither the shortcuts nor Tab reach the editor behind it; the others leave the
keyboard to `keys`, which checks for them first.

**Adding videos.** `add_videos` copies recordings and files in on a thread
(`import::prepare`, `Prepared::copy`; see [recording.md](recording.md)) while
the button says *Adding… n%*; `poll_adding` then adds them as one step,
`Step::Added`, which holds the source time they start at (`at`), their place,
and the edit as it was. Undoing it takes everything from `at` on out
(`Project::take_addition`) into `Step::TakenOut`, which redo puts back at the
same place, and sets the edit back to how it was, so a clip cut to make room is
whole again. So that undoing an earlier step doesn't take the addition out too,
it is put into every step below it (`add_to_steps`, at the same place, wherever
that is in each), and taken out of them again when it's undone
(`strip_from_steps`). Those edits are kept too (`steps_before`) rather than
worked out: two clips that meet at the place look the same whether the addition
or the user cut them. Recording more makes additions permanent: their `Added`
steps go, and an addition waiting to be redone can't be. Files copied in that
the recording no longer uses are deleted when the editor closes
(`remove_unused_added_files`; voiceovers' by `App::tidy_voiceovers`, see
[voiceover.md](voiceover.md)), and closing cancels a copy. Drops come from
winit's `DroppedFile`, one event per file, gathered for 100 ms.

**Where new clips go.** *At the playhead* or *At the end* (`PlaceChoice`, under
*Record more* and in the *Add video…* menu) is one saved setting,
`Settings::insert_at_playhead`, shown in every open editor and used by *Add
video*, drops and *Record more*; agents say where themselves. `chosen_place`
reads the playhead when the user picks, drops or starts recording, so playing
on during a copy doesn't change it. `insert_place` rounds it to a frame, as
*Cut at playhead* does, takes a clip's edge when it's within half a frame (no
sliver of a clip is left) and the end when it's within the last 50 ms, where
playing would start over. The place is a moment of the recording, so edits made
during the copy keep it where it belongs; if the addition holding that moment
is undone meanwhile, the new one goes where that one was.

**Voiceovers.** *Record voiceover…*, its panel, countdown and recording, and
the *Voice* tab are described in [voiceover.md](voiceover.md); each
recording, deletion or *Clip sound* change is one `Step::Voiceovers`.

**Transcript.** The tab's state and buttons are in `editor/transcript.rs`,
described in [transcripts.md](transcripts.md); each corrected line is one
`Step::Line`, and cutting lines is an ordinary edit.

**Timeline.** It shows the whole recording laid out by `visor_core::Layout`:
each clip in the order it plays, with what was deleted next to it (dimmed)
where it would come back. Every source time has one place on it, so a
position (a fraction of the timeline's length, `Layout::duration`) maps one to one to a source
time (`timeline_pos`, `source_at`, `display_at`). Nothing shifts when a part is
deleted or brought back next to a clip of the same speed. Next to one of another
speed (a 2× clip deleted whole, beside a clip at 1×), the part is drawn at that
clip's speed, so its width changes and what's after it moves. Each clip is a `Clip` row: where it plays,
its block (with what was deleted next to it, which moves with it), and where
its part of the recording starts. The thumbnails and waveform are made once
for the whole recording; each clip and dimmed part draws them shifted so its
part shows, and clips the rest. They're made of the footage without images
(`Project::footage_parts`, "footage time"), or an image's long unused footage
would leave the rest a few thumbnails. They're drawn as wide as all of it would
be at that clip's speed (`content-width`). An image's clip repeats its own picture (`still-thumbs`) instead, and
has no waveform.

The timeline is `Layout::duration` long, which images make shorter than
`duration_us`: fractions of it are always of the former.

**Speed.** *Speed*, under *Clips*, sets the selected clip's speed and the whole
video's, both with a `SpeedRow` in steps of 0.25. The clip is the one the
selection covers exactly (`selected_clip`), so clicking a clip offers it and
any other selection doesn't. `set_clip_speed` is one undo step and selects the
clip again at its new width, to try another speed. A clip not at 1× starts its
label with its speed ("2×"), and is as wide as it plays; the whole video's
speed changes the times shown but no widths. Labels and "Selected" say how long
something plays, after both speeds; "Keeping X of Y" is about the recording.

- The ruler (a strip above the clips): click to seek, drag to select. The
  selection (also **I / O**) is in timeline time; deleting or trimming uses
  only what plays in it (`Layout::kept_pieces`).
- A clip: drag it to move it, or click it to seek there and select it. While
  one moves its block is drawn under the pointer (`moving-x`), `clip-slot`
  asks Rust which slot its middle is over, and `shift` slides the other
  blocks aside to open that slot (`landing`); letting go calls `move-clip`.
- Dimmed parts (`Gone`, the layout's segments that don't play): hover one for
  a card with its length and *Bring back* (`bring-back` sends its index in
  timeline order, which `bring_back_shown` looks up in the same `Layout`;
  `EditList::removed` lists them in recording order instead; one undo step). The part and the card each have a
  `TouchArea`, and the card stays open while either is hovered. Clicking the
  part seeks to what plays after it on the timeline.
- clip edges (`CutEdge` with `inside: true`): drag to show less of the
  recording or more of what was deleted next to it (over its dimmed part), previewing the clip's first
  or last frame. An image has no dimmed part to drag over: its edge goes over
  the clips beside it, and held past the timeline's end it keeps going
  (a timer adds to `drag-extra`, `IMAGE_STEP` at a time). As its picture
  doesn't change, a label by the edge says how long it will show;
  click one and **← →** nudges it a frame (held nudges are one
  undo step, via `nudged`);
- blur bands (`BlurBand`, one per part of a blur that plays) and the picked
  blur's edges, marker flags and the thumbnail mark, placed by
  `Layout::display`; ruler ticks are times in the video, placed where they
  play;
- the voiceovers' lane, under the clips while the recording has voiceovers.
  The timeline is taller by its height, so the clips keep theirs. Its bars
  (`voice_bars`) are described in [voiceover.md](voiceover.md). `track.clips`
  is the height of the clips alone; the selection, markers and playhead span
  the lane too.

**Shortcuts.** Space play/pause, ← → step (into the next or previous clip at
a clip's end), I / O selection, ⌫ delete the selection, T trim, C or ⌘B cut
at the playhead (as Premiere's razor and Final Cut's blade), M marker, B blur,
⌘Z / ⇧⌘Z undo / redo, R record more (see [recording.md](recording.md)), Esc
lets go of what's picked.

**Words.** *Cut* only means cutting a clip in two. Taking video out is
*Delete* in the editor (leaving it dimmed, to bring back) and *Remove* for pauses
and agents (`remove_from_recording`, `visor remove`); all of them close up the
space.

## Invariants

- What's drawn on a clip belongs to one clip (its index), so that it can
  follow `shift` while a clip is dragged: something that goes on across two
  clips is two rows, one for each.
- A picked voiceover is the only thing picked. Otherwise ⌫ or ← → would act on
  a selection or an edge right after a click on a voiceover's bar.
  `pick-voiceover` lets go of the selection, edges and blur, and picking one
  of those lets go of it (`changed` callbacks).
- The player's position is always source time. Convert at the boundary:
  `timeline_pos` to show it, `source_at` for a click.
- An edit change clears the selection (`set_edit`): its fractions refer to the
  old timeline.
- A step to undo holds a whole list, so undo restores the order of clips
  along with their ranges.
- Only one addition copies at a time, and none while exporting, finding pauses
  or recording a voiceover (a drop can come during any of them); while it
  copies, Export, *Remove pauses* and *Record more* wait (`is_busy`), as each
  would act on the recording without it. An agent's copy that finishes after
  the editor was opened is refused if the editor is busy.

## Gotchas

- Slint's `Path` keeps its proportions unless told otherwise; the waveform
  needs `fit: fill` or it shrinks into the middle of the timeline.
- Later siblings in Slint get pointer events first. The selection handles and
  clip edges come after the clips and dimmed parts, so they win over them; an
  open card raises its part with `z`.
- A property that depends on `root.width` can't set the width of something in the window's layout
  (a binding loop): the panel has a `preferred-width` and a `min-width`, and the layout shrinks it.
- An element with one child takes its size limits from it unless the child is placed by hand (`x`,
  `y`, `width`, `height`). The rail's `Flickable` is, or the window couldn't be taller than the rail.
- The *Add video…* menu stays open while choosing the place
  (`close-on-click-outside`), so its rows close it themselves, as their last
  statement: closing drops the menu's elements. File pickers open after that
  (`choose_files_soon`), as they block.
- A `TouchArea` loses `has-hover` when another on top of it takes the
  pointer, so a hover card needs its own `TouchArea`, and stays open while
  either is hovered.

## Tests

The editor's logic is tested where it lives (`visor-core` for edits,
`visor-media` for player and export), plus a few pure helpers in `editor.rs`.
Keyboard shortcuts are tested in the window itself, without a screen
(`editor_keys_tests.rs`, with Slint's testing backend, whose version has to
match `slint`'s exactly). Changes to the timeline are checked live by
opening a recording in a test home (`HOME=<temp> visor --edit <folder>`) and
looking at a screenshot.
