# Agent tools

Agents control Visor through MCP tools (`visor mcp`, `crates/visor/src/mcp.rs`) or the same
commands on the command line (`crates/visor/src/cli.rs`). Both send a JSON command to the
running app (`crate::instance`), which answers in `crates/visor/src/app/agent.rs`; what edits
do is worked out in `app/agent_edits.rs`, and transcripts are in `app/agent/transcripts.rs`. Off until the user turns on agent control.

## How it works

**Commands.** Every tool is a JSON object whose `command` names it; the CLI builds the same
objects (`edit_args`, `finish_args`, `add_args`, `start_args`) and resolves paths and `~`
before sending (`with_absolute_folder`). Replies are JSON with `ok` and the fields, or `ok:
false` and an `error` written for the agent to act on. A command the app answers later
(starting, stopping, rendering a frame, finding dead time, adding videos, exporting,
transcribing) keeps
its `Reply` channel until then; the client waits up to 10 minutes.

**Which recording.** Edits take `folder`, else the recording the agent last stopped.
`agent_recording` resolves it to a real path (`project::real_path`), keeps it inside the save
folder, and refuses one being recorded or recorded more onto (whose take would overwrite the
edit), or one whose cancelled take is being put back.

**Times.** All times are recorded (source) seconds, as markers and `status` report them, so
they don't shift when something is removed or clips move. Things are addressed by time: a clip
by a moment it plays or its start as reported (rounded to the millisecond, that can fall just
before it, so `agent_edits::clip_at` looks for a start first), a removed stretch by a moment in it, a marker by its time (nearest within
0.5 s, `MARKER_REACH`), a blur by a moment it covers or by `number`, its place in
`get_recording`'s list (checked against the time when both are given).

**Where new clips go.** `add_video` and `start_recording` with `folder` take `before_seconds`,
which means what it does for `edit_clips` move: just before the clip playing at that moment
(`place_before`). It never cuts a clip; to go inside one, an agent splits it there first.
Without it they go last, whatever the user chose in the editor. A moment that's removed or past
the end is refused, before anything is recorded or copied.

**Images.** `add_video` takes them too. An image's clip has recorded times like any other,
with room around it for its edges to be dragged; `added` gives the part that shows.
`recorded_seconds` is always where recorded time ends (`duration_us`), that room included, as
agents pass it back as a time (to trim, remove or blur up to the end). How much of the
recording is kept is `kept_seconds`, and how long the video plays `video_seconds`. Its unused footage isn't in `removed`. Agents can shorten an image by removing part of it, but
not make it longer.

**Reading.** `get_recording` (`recording_json`) gives the whole state: clips in play order,
removed stretches and the clip each comes back next to (`EditList::removed`), markers, blurs
(fractions of the frame), the camera bubble, thumbnail, speed, exports and whether the editor
is open. `clip_speeds` lists each clip's own speed, in the order of `clips`. `kept_seconds` is how
much of the recording is kept, `video_seconds` how long the video plays. Edit tools answer with the same, so an agent sees the result of each step.

**Speeds.** `edit_clips` with `speed` (`visor speed TIME X`) sets a clip's own, and
`set_recording` the whole video's, which multiplies it. Both take 0.5 to 2 in the editor's
steps of 0.25 and refuse anything else (`speed_step`) rather than round it. To speed up part of
a clip, an agent splits it first.

**Changing.** `agent_change` makes a change through the recording's editor when it's open, so
it shows at once and the user can undo it like their own: the edit, markers and blurs are one
undo step each (`apply_agent_edit`, `apply_agent_markers`, `apply_agent_blurs`); name, speed,
thumbnail and bubble are set as the editor's controls set them, not undoable
(`apply_agent_looks`). Without an editor the change is saved to `project.json`, and a new name
renames the folder at once (`rename_to_title`), refused while something uses it: a copy,
export or dead-time search (`App::copies`). `remove_from_recording` with `ranges` removes
several stretches as one step. Voiceovers can be deleted (`edit_voiceovers`, one undo step in
the editor) but not recorded; see [voiceover.md](voiceover.md).

**Starting from videos.** `create_recording {paths, name?}` (`visor import FILE…`) makes a new
recording from video files (`import::new_recording`, see [recording.md](recording.md)) on a
thread, then answers with its state and makes it the recording later edits act on.

**Transcripts.** `transcribe_recording` listens to what isn't transcribed yet, or everything
`again`: in the recording's editor when it's open (`EditorWindow::agent_transcribe`, shown and
cancellable), else on a thread, holding the folder as an export does. The project can change
meanwhile, and an editor can open: what was heard is added to whichever has the recording once
it's done (`agent_transcribed`). It refuses when the speech model isn't here, since only the user
can start that download. `get_transcript` numbers the lines as they play in the edited video:
`start_seconds` and `end_seconds` are the video's (the one place agents get those), `recorded`
the stretches to give `remove_from_recording`. With `find` it gives only where something is said.
Numbers change with every cut, so `edit_transcript` goes by the latest. See
[transcripts.md](transcripts.md).

**Exporting.** `export_recording` takes the user's last export choices for anything not given
(`ExportChoice::last`, `export_choice`). With the editor open it runs there
(`EditorWindow::agent_export`), shown and cancellable, and refused while the editor exports or
adds videos. Its choices aren't put in the editor's pickers (which keep the user's own); the
card when it's done says what it was made with (`ExportChoice::summary`), as for any export; the reply comes from `poll_export`, or an error if the editor closes first.
Otherwise it runs on a thread into `exports/`, one per recording at a time, written under a
hidden name (`.name.mp4`) and renamed when done, so one cut short by quitting never looks
finished; a rename held meanwhile (`App::copies`, `App::held_renames`) happens when it's written
(`copy_finished`).
New export names skip those still being set up (`App::exports_writing`), whose files may not
exist yet, and `get_recording` lists them with `in_progress` (bytes 0 until the file appears).

## Invariants

- An agent's edit through the editor is undoable exactly when the same edit by the user is.
- Edits never apply while a recording is being recorded onto: its final save would overwrite
  them.
- Agents can't delete recordings, and nothing they do leaves the computer except the frames
  they ask for with `view_frame` and the text of a transcript, which go to the agent.

## Gotchas

- A tool's reply shape is part of its contract: `remove_from_recording` with `ranges` answers
  with the same `kept` field as with `start_seconds`/`end_seconds`.
- `thumbnail_seconds: null` means "first kept frame", unlike other arguments, where null means
  left out; `looks_arg` reads it before `arg` drops nulls.

## Tests

`app/agent_edits.rs` (each edit and its refusals, export choices, the state JSON), `cli.rs`
(every command's arguments), `instance.rs` (commands reach the app). The tools end to end are
checked live with `ui.sh cli` against a test instance (the `ui-test` skill).
