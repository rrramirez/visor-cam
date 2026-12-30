# Changelog

What's new in each version of Visor. The release script publishes the
section for the version being released as its GitHub release notes, which
is also what the update window shows.

## 0.10.0-rc.3

### Improved
- **A new look:** Visor is slate with off-white buttons now, and matches its new site. Red is for recording, amber for what's chosen, and red corner marks frame the video in the editor. The countdown shows what will be recorded: marks close in on the screen, window or area as it counts down (they're never in the video).

### Fixed
- **Area** recorded a little above what you drew on a screen with the menu bar, and couldn't reach the bottom of it.
- Dark colors looked slightly green in the editor. They now show as they were recorded.
- **macOS 14 and 15:** the video libraries inside Visor were built for the newest macOS, with no promise that they'd run on older ones. They're now built for macOS 14, the oldest Visor supports.

## 0.10.0-rc.2

### New
- **More room in the editor:** the side panel shows one tool at a time, picked from the icons on the right: *Clips* (cutting, adding, speed), *Voice*, *Transcript*, *Markers*, *Blur*, *Camera* and *Cover* (the thumbnail). Each gets the panel's whole height, and you can drag the panel wider; Visor remembers the width and the last tool you used. Undo and redo are at the top, and you rename a recording by clicking its name there.
- **Export has its own window:** *Export…*, at the top right, asks for the format, size, sound and subtitles. Your last choices are still there.
- **Transcripts:** see what's said in a recording as text, under *Transcript* in the editor. Click a line to go there, double-click to correct it, and select lines and press **⌫** to cut them from the video (they stay on the timeline, dimmed, to bring back). It hears your microphone, the computer's sound, videos you added and voiceovers, in about a hundred languages; it tells which on its own, or you pick one. *Copy* takes the whole text. Everything happens on your computer: Visor downloads a speech model once (191 MB), after asking, while you go on editing if you like, and your recordings are never sent anywhere. In Preferences you can choose a more accurate, slower model (575 MB), delete it, or have new recordings transcribed as they open.
- **Subtitles:** turn on *Subtitle file (.srt)* when you export and the transcript is saved beside the video with the same name, for YouTube, VLC and other players. It follows your cuts, clip order and speed. If the recording isn't transcribed yet, Visor does that first. Not for GIF.
- **Agents can use the transcript:** `transcribe_recording`, `get_transcript` (whole, or where something is said, with the times to cut it by), `edit_transcript`, and `subtitles` in `export_recording`; or `visor transcribe`, `visor transcript` and `visor export --subtitles on`. Agents can't start the model's download.
- **A speed per clip:** hurry through an install or a long load without cutting it. Cut around it, click the clip, and pick 0.5× to 2× under *Speed*. Its sound keeps its pitch, the clip gets as short on the timeline as it plays, with its speed on it, and **⌘Z** undoes it. The whole video's speed still applies on top, so a 2× clip in a 1.5× video plays at 3×. A voiceover already over the clip speeds up with it; one you record over it afterwards plays as you spoke it. Agents can do it too: `edit_clips` with `speed`, or `visor speed`.
- **Add images:** a title card, a logo or a screenshot can now be a clip. Pick PNG, JPEG or WebP images from *Add video…*, or drop them on the editor, with videos too if you like. An image shows for 3 seconds; drag either edge of its clip to make that shorter or longer, up to 60 seconds (hold the edge past the end of the timeline to keep going). The whole image fits in the frame, with black where it doesn't reach or is transparent, and phone photos show upright. It's silent, and you can cut, move, blur and narrate it like any clip; a blur to its edge goes on when you make it longer. Images are copied in, so the originals can go. Agents can add them too, with `add_video` or `visor add`.
- **Record more or add video at the playhead:** choose *At the playhead* under *Record more* or in the *Add video…* menu, and the next piece goes right where the playhead is instead of at the end, cutting the clip there if it's in the middle of one. It works for files you drop on the editor too, and Visor remembers the choice. **⌘Z** after adding a video takes it out and makes the clip whole again; a take you discard leaves nothing cut. Agents can say where as well: `before_seconds` for `add_video` and `start_recording`, or `--before` for `visor add` and `visor start --folder`.
- **Voiceovers on the timeline:** a lane under the clips shows where each voiceover plays, so you can see what's narrated and what a cut will affect. The bars move with their clips, split around what you delete and come back with it. Where voiceovers overlap, each has its own row, dimmed where a later one plays instead. Click a bar to go to where it starts and find it under *Voice*, where voiceovers are now numbered.

### Improved
- **One window at a time:** opening *Recordings* puts the recorder away, and opening a recording leaves only the editor. When you close the editor you're back in *Recordings*, if you came from there.
- **Speed goes in steps of 0.25**, for the whole video too. A recording you had set to something in between keeps it until you change it. Agents have to give one of the steps.
- **Voiceovers come with Add video:** a recording you add to another now brings its voiceovers, voice and camera, over the same moments and at the same *Clip sound*. They're listed after the recording's own, and **⌘Z** takes them out with the rest. Agents' `add_video` and `visor add` bring them too.

### Fixed
- **Recording something that doesn't move:** a window or screen that stayed completely still while it was recorded came out with no picture. It's now recorded as it looked. The same goes for one that changed during a pause and then stayed still: the video goes on with how it looks now, not how it looked before the pause.
- Keys edited the video behind the "Your video is ready" message: **⌫** deleted the selection, **C** cut, **R** started *Record more*. Only **Esc**, which closes it, does anything there now.
- Keyboard shortcuts (**Space**, **C**, **⌘Z**) stopped working in the editor after changing the whole video's speed, until you clicked elsewhere.
- A voiceover recorded over several clips could click where it went from one to the next and fall behind the picture, a little more with every clip. A few milliseconds of sound from the end of a take could also be heard at the start of what was recorded after it.
- Sound could go missing for the rest of a video, played or exported, after a piece without any sound (recorded with *Record more* without a microphone, say) that plays before earlier ones. A voiceover could go silent in the editor too, once you had put the playhead well past it and gone back.
- **← →** on a clip's edge moves it a single frame everywhere: right at the end of a recording it stayed put, and on a two-frame clip it deleted the clip.
- If Visor quit while adding a long video or recording, files already copied could stay in the recording's folder unused. Opening the recording now removes what such a copy left.

## 0.10.0

### New
- **Start from a video:** *New from Video…* in the menu bar, or "or start from a video…" in the recorder, makes a new recording from one or more video files (say a screen recording from your phone), as clips in the order you picked them, named after the first. Build on it like any recording: add clips, record more, or record a voiceover over it. Agents can do it too: `create_recording`, or `visor import`.
- **Voiceover:** narrate a video after the fact. *Record voiceover…* in the editor records your voice, your camera or both while the selection (or, without one, from the playhead to the end) plays without its sound, after a 3-2-1 countdown; Stop when you're done, or Esc to throw it away. The voice plays over the video, whose own sound drops to a quarter under it (adjustable per voiceover with *Clip sound*, down to silent), and your camera shows in the bubble there, instead of any camera recorded with it. A voiceover stays with the moments it was recorded over when you move or delete clips. The Voiceovers section lists them, to jump to or delete, and **⌘Z** undoes them. Agents see them in `get_recording` and can delete one (`edit_voiceovers`, `visor voiceover delete`).
- **Agents can finish a video:** besides recording and cutting, agents can now read everything about a recording (`get_recording`), split, move and bring back clips, add, rename and delete markers on a stopped recording, blur areas, set the name, speed, thumbnail and camera bubble, remove several stretches in one step, and export (`export_recording`, with your last export choices unless they say otherwise). If the recording is open in the editor, you see each change there and can undo it with **⌘Z**, and an export runs there, where you can cancel it. When an export in the editor is done (yours or an agent's), it says what it was made with (format, size and sound options). The command line has them too: `visor info`, `split`, `move`, `bring-back`, `marker`, `blur`, `set` and `export`.
- **Recordings window:** all your recordings in one place, newest first, each with its thumbnail, date and length. Open it from the recorder's folder button or *Recordings…* in the menu bar. Double-click one to open it in the editor, click its name to rename it, show it in Finder or its exports, or select several and move them to the Trash. Recordings being recorded or open in an editor are marked, and stay out of the Trash. Agents can list recordings too: `list_recordings`, or `visor list`.

## 0.9.1

### New
- **Release candidates:** try the next version before it's finished. Turn on *Get release candidates* in Preferences and updates include them; leave it off and nothing changes. You get the finished version too, when it's out. If you install a release candidate yourself, it's on already, and you can turn it off.

## 0.9.0

### New
- **Record more:** forgot a step? In the editor, *Record more* (**R**) records another piece with the same screen, window or area, camera and microphone, right after a countdown, and brings you back with it as the last clip, ready to drag where it belongs. Undo still works on what you did before. A piece of another size fits in the frame with black bars, discarding it leaves the recording as it was, and a crash keeps what was recorded. If a source is gone (a closed window, an unplugged camera), the recorder opens so you can pick another. Agents can do it too: `start_recording` with `folder`, or `visor start --folder`.
- **Add video:** bring another Visor recording (an intro you recorded separately) or a video file (MP4, MOV, M4V, MKV or VP8/VP9 WebM, say from your phone) into the one you're editing. *Add video…* in the editor offers your recent recordings and file pickers, or drop files on the editor. They land as clips at the end, ready to drag where they belong; a Visor recording comes as you edited it, with its markers and blurs, a phone video shows upright, and a different size fits with black bars. Files are copied in, so the originals stay as they are, and **⌘Z** takes the whole addition out again. Agents can do it too: `add_video`, or `visor add`.
- **Clips:** cut the video into clips with **C** or **⌘B** (*Cut at playhead*) and drag a clip to play it somewhere else, while the others make room; blurs and markers go with it, and chapters follow the new order. Above the clips, a ruler is where you click to seek and drag to select. What you delete stays on the timeline, dimmed, next to the clip it came from, and moves with it; playing and exporting skip it.
- **Bring back what you deleted:** hover a dimmed part and click *Bring back* to put just that part back, without undoing everything you did since. You can still drag a clip's edge to bring back some of it, and *Restore the whole recording* puts everything back as it was recorded.

### Improved
- **Esc cancels the countdown** on macOS, when the countdown says so: it doesn't take the keyboard from another app you're in, and there **⌥⇧R** cancels it, as before.

### Changed
- The editor's words: *Cut selection* is now *Delete selection*, and *Cut pauses* is now *Remove pauses*. For agents, `cut_recording` is now `remove_from_recording`, and on the command line `visor cut` is now `visor remove`.

### Fixed
- The sound wave under the timeline was squeezed into its middle; it spans the timeline again.

## 0.8.0

### New
- **Blur an area:** hide a password, an email address or a notification. Press **B** or *Blur an area* in the editor, drag the box over what to hide, and resize it from its corners. To blur only part of the video, select that part on the timeline first, then drag the blur's edges on the timeline or nudge them with **← →** to start and end it on the exact frame. Exports, the thumbnail and what agents see are all blurred, and the text underneath can't be read.

## 0.7.0

### Fixed
- **Crash recovery:** if Visor crashed or was force-quit while recording, little or nothing could be recovered when the screen barely changed, because most of the recording was still in memory. Visor now saves it at least every half second, even while the screen is still or recording is paused, and a recovered recording keeps all the narration. A power cut or a crash of the Mac itself can still lose the last few seconds.

### Improved
- Agents see times to the millisecond, so a cut at a marker lands on it, well within a frame. They used to be rounded to a tenth of a second, which could leave a moment of what should have been cut.
- When an agent's cut leaves less than a quarter second between it and another cut, or the start or end, that bit is cut too, rather than flashing by in the video.

## 0.6.0

### New
- **Markers:** mark each step while you record, with **⌥⇧M** or the flag button on the control bar, and name them afterwards in the editor's new Markers section. Add markers there too (**M** or *Add marker*), jump to them, or delete them. Exports get a chapter at each one.
- **Chapters:** MP4 and WebM exports have a chapter at each marker, named after it, which QuickTime, VLC and other players list so viewers can jump straight to a step. Chapters follow your cuts and the speed you chose.

### Fixed
- The times shown for markers in the editor now match the clock under the video (time in the export, after cuts and speed), and update when you cut. They used to show the time in the recording.

## 0.5.0

### New
- **Agents can see what they recorded:** an agent can look at the frame at any moment of a recording, as the export would show it, to check a stretch before cutting it. On the command line, `visor frame SECONDS` saves it as a JPEG.
- **Cut pauses:** one button in the editor finds every stretch of 2 seconds or more where the screen stays still and nothing is heard, and cuts them all in one step you can undo. It leaves a moment around what happens, and isn't fooled by a spinner turning or a clock ticking seconds on screen. Agents can find these stretches too, and decide what to cut.

## 0.4.0

### New
- **Adjust cuts:** drag either edge of a cut on the timeline to make it longer or shorter, watching the frame under it, or click an edge and move it a frame at a time with the arrow keys. Works for your cuts and an agent's alike.
- **Agents can cut their recordings:** after stopping, an agent can remove stretches that went wrong or trim the ends, then open the result in the editor for you. If the recording is already open, its cuts show there and you can undo them.

### Fixed
- On a Mac, agent commands Visor answers at once, like `status`, sometimes failed with "Invalid argument".

## 0.3.0

### New
- **Let AI agents record for you:** agents like Claude Code, Claude Desktop and Cursor can start, pause, mark and stop recordings through Visor's MCP server or the `visor` command. It's off until you turn it on in Preferences, and recordings an agent starts say *Agent* on the control bar. Agents can name the recording when they start it, and pause whenever nothing worth watching is happening.
- **Markers:** notes an agent adds while recording ("Step 2: open settings") show on the editor's timeline; click one to jump there.

### Improved
- With several displays on a Mac, the one with the menu bar is now always the main one: the recorder panel opens there and records it by default.

## 0.2.0

### New
- **Keyboard shortcuts that work from any app:** ⌥⇧R starts a recording with your last choices, or stops one; ⌥⇧P pauses or resumes; ⌥⇧⌫ discards (Alt+Shift+R, P and Backspace on Windows and Linux). You can turn them off in Preferences, which also tells you when another app already uses one.
- **Name your recordings:** when a recording stops, the editor opens ready for you to type a name. Exports are named after it, and the recording's folder is renamed to match when you close the editor.
- **Thumbnail:** pick the frame that MP4 exports show as their cover in Finder, Explorer and video players, or save it as a full-size image.
- **Cleaner audio:** *Reduce background noise* and *Even out volume* in the export options. They apply to the exported file, not the preview, and Visor remembers your choice.

### Improved
- The Recent recordings menu lists recordings in the order they were made, including recordings recovered after a crash.
