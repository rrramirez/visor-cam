# Transcripts

What's said in a recording, as lines of text that follow the edit: to read, search, correct and
cut by, and to export as subtitles. Everything is heard on this computer.

| Where | What |
|---|---|
| `visor-core` `transcript.rs` | `Transcript`, saved as `transcript.json`; where its lines play; SRT |
| `visor-media` `listen.rs` | `Listener`: a recording's sound, or a voiceover's, as 16 kHz mono |
| `visor-speech` | whisper.cpp (`Speech`), the models and their download (`Model`), `transcribe` |
| `visor` `app/speech.rs` | the background job, downloads, Preferences |
| `visor` `editor/transcript.rs` | the editor's *Transcript* tab |

## How it works

**What's kept.** A line's times are source time, like a marker's, or its own voice file's for a
voiceover (`Line::voice`). The transcript also says what was listened to: `covered` stretches of
the recording and `voices`. So `missing` is what has sound and wasn't: everything at first, later
only what was added. It's a file of its own beside `project.json`, so older versions ignore it, and
one that can't be read counts as none.

**Where lines play.** `placed` works out where each line is in the edited video, through cuts,
order and clip speeds. A line half cut or more is left out; one cut less plays for what's left of
it. Where a voiceover speaks, the recorded words under it are left out, since its own words are
what's meant to be heard. The editor's list, `srt`, `find`, `text` and agents all use this one list.
Times in it are before the whole video's speed, which each of them applies.

**Cutting by lines.** `pieces` gives the stretches of the recording under the chosen lines, with
the pause between lines that follow each other, and they're deleted like any selection.

**Hearing** (`Speech::hear`). A minute of sound at a time goes through a small model that tells
speech from everything else (Silero VAD). What's speech is packed into stretches of up to 28
seconds (`packs.rs`) with short gaps, since whisper always works on 30 seconds whatever it gets,
and the times it gives are mapped back. Words become lines in `lines.rs`: a new one at a sentence's
end or a pause, and long sentences split near a comma or their middle (84 characters at most, two
subtitle rows).

**Language.** One the user picked, else told from the first speech of each take and voiceover
(`Language`), as they can differ. If it isn't sure, it's the one heard before.

**Jobs.** `speech::transcribe` runs one at a time (`TURN`): each takes hundreds of MB and all the
processor it gets. The model is loaded for each and dropped after. A job works on a copy of the
project; `speech::keep` adds the result to the transcript as it is by then, unless what's recorded
there is something else now (`same_sound`). Two jobs can hear the same thing (an agent's, and the
editor's opened meanwhile); what's covered already isn't added again. Closing the editor cancels its
job.

**Models.** `Model::Small` (Whisper small, 190 MB) and `Model::Accurate` (large-v3-turbo, 574 MB),
quantized, from Hugging Face, in the data folder's `Visor/models`. Each file is pinned to a
revision and used only if its SHA-256 matches. A download that breaks off goes on where it was;
one that's cancelled leaves nothing. Downloading starts only from the user's click, in the editor
or Preferences, never from an agent or the setting that transcribes new recordings. In the editor
it's a dialog (`model-dialog`, up while `tr-stage` is asking or downloading): *Keep editing* or Esc
puts it away while the download goes on, with its progress in the tab. If the download fails while
it's up, it says why and offers to try again; once put away it doesn't come back, and the tab says so.

**Export with subtitles.** If they're wanted and something isn't transcribed
(`ExportChoice::waits_for_transcript`, which ignores gaps under a second as the *Transcribe the
rest* note does), or it's being transcribed again, the choice waits in `export_after` while the recording is transcribed, downloading
the model first if it has to; then the export starts. To the rest of the editor it's an export
already: `exporting` is set, `is_busy` is true and an agent's export is refused. *Cancel* stops
both, *Not now* goes back to the export's choices, and a failure says why instead of exporting
without them. An agent's export never waits: it has no subtitles if there's no transcript.

**Corrections.** `correct` marks a line `edited`. Undo is a `Step::Line` with the line's voice, start and
text, not its index, as lines may have been added since. Transcribing everything again loses
corrections (the editor asks first) and drops those steps; lines can't be corrected while that runs or waits
for its model.

**Undo.** Undoing an addition or a voiceover leaves its lines in memory, so redo has them, but not in
the file (`Transcript::kept`): every save of the project saves the transcript too if what's kept of
it changed. Before something new is added at the end, what was undone there is forgotten
(`forget_after`), as it would get the new one's times.

## Invariants

- Nothing about a recording is sent anywhere; the only request is for the model's file.
- Lines are stored in recorded time, never the video's: cuts, moves and speeds don't touch
  `transcript.json`.
- What's in `transcript.json` is of what's in `project.json`: lines left from something taken out would
  show up on whatever is added there next.
- `transcribe` listens to the original sound, not the edited video's, so what's cut and brought
  back has its lines.
- The engine must not be running when the process ends (it crashes on macOS), so quitting cancels
  and waits (`speech::stop_all`).

## Gotchas

- Given silence or noise, whisper makes words up ("Thank you."), and it puts a line's start at the
  end of the last one, before a pause. Its own speech filter gives up when it finds no speech, and
  hears it all. That's why the filter runs here and only speech is passed on.
- Told the wrong language, whisper translates instead of failing. Don't carry one take's language
  over to the next.
- `whisper-rs`'s safe abort callback passes a pointer of another type. The raw one is used.
- FFmpeg's stereo to mono makes sound that's the same on both sides louder; `Listener` averages the channels.
- `GGML_NATIVE=OFF` (`.cargo/config.toml`): otherwise a build only runs on processors like the one
  it was built on. On x86 it needs AVX2, checked before loading (`can_run`).
- `MACOSX_DEPLOYMENT_TARGET` (`.cargo/config.toml`) has to be the oldest macOS Visor runs on:
  otherwise the engine is built for the build machine's, links a Metal class older ones lack, and
  Visor doesn't even start there. `package-macos.sh` checks it. The checks of the
  running macOS this turns on call into clang's runtime, which `visor-speech/build.rs` links.
- On Windows, Visor links the C runtime in (`+crt-static`), so the engine must too:
  `CMAKE_MSVC_RUNTIME_LIBRARY` in `windows.yml`. CMake variables in the environment reach its build.
- In a language `ComboBox`, arrow keys change the choice at each press, so picking one doesn't
  start anything.

## Tests

`transcript.rs`, `lines.rs` and `packs.rs` have unit tests, and `visor-media/tests/listen.rs`
listens to made-up recordings. `visor-speech/tests/hear.rs` needs the real models and is ignored by
default; its first lines say how to run it. The editor's keys are in `editor_keys_tests.rs`.
