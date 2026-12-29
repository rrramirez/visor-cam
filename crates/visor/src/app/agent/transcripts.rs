//! What agents do with a recording's transcript: make it, read and search
//! it, and correct its lines.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use visor_core::transcript::Placed;
use visor_core::{Micros, Project, Transcript};
use visor_speech::{Heard, Language};

use super::{App, Reply, agent_edits, arg, post, seconds, send};
use crate::app::speech::{self, ModelState};

/// What `language` asks for: `None` if it isn't given, `Some(None)` to
/// detect it, else its code, from that or its name.
fn language_arg(args: &Value) -> Result<Option<Option<String>>, String> {
    let Some(given) = arg(args, "language") else {
        return Ok(None);
    };
    let given = given
        .as_str()
        .ok_or("language is a name or code, or \"detect\".")?;
    let wanted = given.trim().to_lowercase();
    if wanted == "detect" {
        return Ok(Some(None));
    }
    visor_speech::languages()
        .into_iter()
        .find(|(code, name)| *code == wanted || name.to_lowercase() == wanted)
        .map(|(code, _)| Some(Some(code.to_string())))
        .ok_or_else(|| {
            format!("There's no language \"{given}\": give its name in English, its code (es), or \"detect\".")
        })
}

/// The recorded stretches that the lines `rows` (of `placed`) play over, as
/// `remove_from_recording` takes them.
fn recorded(project: &Project, placed: &[Placed], rows: &[usize]) -> Value {
    Transcript::pieces(&project.edit, placed, rows)
        .iter()
        .map(|r| json!([seconds(r.0), seconds(r.1)]))
        .collect()
}

/// A transcript as agents read it: its lines as they play in the video, or
/// where `find` is said.
fn transcript_json(dir: &Path, project: &Project, t: &Transcript, find: Option<&str>) -> Value {
    let placed = t.placed(project);
    let speed = project.speed();
    let in_video = |us: Micros| seconds((us as f64 / speed).round() as Micros);
    let missing = t.missing(project);
    let mut v = json!({
        "folder": dir.display().to_string(),
        "transcribed": t.is_made(),
        "language": t.heard,
    });
    if t.is_made() && !missing.is_empty() {
        let left: Micros = missing.recorded.iter().map(|r| r.len()).sum();
        v["not_transcribed"] = json!({
            "recorded_seconds": seconds(left),
            "voiceovers": missing.voices.len(),
        });
    }
    let line = |i: usize| {
        let (p, l) = (&placed[i], &t.lines[placed[i].line]);
        let mut v = json!({
            "number": i + 1,
            "start_seconds": in_video(p.start),
            "end_seconds": in_video(p.end),
            "recorded": recorded(project, &placed, &[i]),
            "text": l.text,
        });
        if l.voice.is_some() {
            v["voiceover"] = true.into();
        }
        v
    };
    match find {
        Some(phrase) => {
            v["found"] = t
                .find(&placed, phrase)
                .into_iter()
                .map(|(first, last)| {
                    let rows: Vec<usize> = (first..=last).collect();
                    json!({
                        "recorded": recorded(project, &placed, &rows),
                        "lines": rows.into_iter().map(line).collect::<Vec<_>>(),
                    })
                })
                .collect();
        }
        None => v["lines"] = (0..placed.len()).map(line).collect(),
    }
    v
}

impl App {
    /// A recording's project and transcript, as its editor has them if it's
    /// open.
    fn agent_transcript(
        &self,
        dir: &Path,
    ) -> Result<
        (
            Option<std::rc::Rc<crate::editor::EditorWindow>>,
            Project,
            Transcript,
        ),
        String,
    > {
        let (editor, project) = self.agent_project(dir)?;
        let t = match &editor {
            Some(e) => e.transcript(),
            None => Transcript::load(dir, &project).unwrap_or_default(),
        };
        Ok((editor, project, t))
    }

    pub(crate) fn is_agent_transcribing(&self, dir: &Path) -> bool {
        self.agent
            .borrow()
            .transcribing
            .iter()
            .any(|(d, _)| d == dir)
    }

    /// Whether all of it is being transcribed again, so its lines are about
    /// to be replaced.
    pub(crate) fn is_agent_remaking(&self, dir: &Path) -> bool {
        self.agent
            .borrow()
            .transcribing
            .iter()
            .any(|(d, again)| d == dir && *again)
    }

    pub(super) fn agent_get_transcript(&self, args: &Value) -> Result<Value, String> {
        let find = match arg(args, "find") {
            None => None,
            Some(f) => Some(
                f.as_str()
                    .filter(|f| !f.trim().is_empty())
                    .ok_or("find is the words to look for.")?,
            ),
        };
        let dir = self.agent_recording(args)?;
        let (editor, project, t) = self.agent_transcript(&dir)?;
        let mut v = transcript_json(&dir, &project, &t, find);
        if self.is_agent_transcribing(&dir) || editor.is_some_and(|e| e.transcribing()) {
            v["in_progress"] = true.into();
        }
        Ok(v)
    }

    pub(super) fn agent_edit_transcript(&self, args: &Value) -> Result<Value, String> {
        super::action_arg(args, &["correct"])?;
        let number = arg(args, "number")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .ok_or("number is 1, 2, … as get_transcript lists the lines.")?;
        let text = arg(args, "text")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .ok_or("text is what the line says; to take it out of the video, use remove_from_recording.")?;
        let dir = self.agent_recording(args)?;
        let (editor, project, mut t) = self.agent_transcript(&dir)?;
        if self.is_agent_remaking(&dir) || editor.as_ref().is_some_and(|e| e.remaking()) {
            return Err(
                "It's being transcribed again, which replaces its lines; correct them once it's done."
                    .into(),
            );
        }
        let placed = t.placed(&project);
        let line = usize::try_from(number - 1)
            .ok()
            .and_then(|i| placed.get(i))
            .ok_or_else(|| match placed.len() {
                0 => "It has no transcript lines.".to_string(),
                n => format!("There's no line {number}: it has {n}."),
            })?
            .line;
        match editor {
            Some(e) => {
                e.correct_line(line, text);
                t = e.transcript();
            }
            None => {
                if t.correct(line, text) {
                    t.save(&dir, &project).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(transcript_json(&dir, &project, &t, None))
    }

    /// Transcribes a recording: in its editor when open, where the user sees
    /// it and can cancel it, else in the background.
    pub(super) fn agent_transcribe(&self, args: &Value, reply: Reply) {
        let model = self.settings.borrow().speech_model();
        let request = self.agent_recording(args).and_then(|dir| {
            let language = language_arg(args)?;
            let again = match arg(args, "again") {
                None => false,
                Some(a) => a.as_bool().ok_or("again is true or false.")?,
            };
            let (editor, project, t) = self.agent_transcript(&dir)?;
            if !project.has_sound() {
                return Err("That recording has no sound.".into());
            }
            if self.is_agent_transcribing(&dir) || editor.as_ref().is_some_and(|e| e.transcribing())
            {
                return Err("It's already being transcribed; get_transcript has it once done.".into());
            }
            if let (Some(Some(wanted)), Some(heard)) = (&language, &t.heard)
                && wanted != heard
                && !again
            {
                return Err(format!(
                    "It's transcribed already, in another language ({heard}). To make it anew, with lines corrected by hand lost, set again."
                ));
            }
            Ok((dir, language, again, editor, project, t))
        });
        let (dir, language, again, editor, project, t) = match request {
            Ok(r) => r,
            Err(e) => return send(reply, Err(e)),
        };
        let missing = if again {
            Transcript::default().missing(&project)
        } else {
            t.missing(&project)
        };
        if missing.is_empty() {
            return send(reply, Ok(transcript_json(&dir, &project, &t, None)));
        }
        // Only the user can have it downloaded.
        match self.model_state(model) {
            ModelState::Ready => {}
            ModelState::Downloading(percent) => {
                return send(
                    reply,
                    Err(format!(
                        "Visor's speech model is still being downloaded ({percent}%); try again once it's here."
                    )),
                );
            }
            ModelState::Missing => {
                return send(
                    reply,
                    Err(format!(
                        "Visor needs its speech model first, a download of {}. Ask the user to download it in Visor's Preferences (Transcripts).",
                        speech::size_label(model)
                    )),
                );
            }
        }
        if let Some(editor) = editor {
            editor.agent_transcribe(
                language,
                again,
                Box::new(move |result| {
                    let result =
                        result.map(|(dir, project, t)| transcript_json(&dir, &project, &t, None));
                    send(reply, result);
                }),
            );
            return;
        }
        let language = language.unwrap_or(t.language);
        let heard = if again { None } else { t.heard };
        self.copy_started(&dir);
        self.agent
            .borrow_mut()
            .transcribing
            .push((dir.clone(), again));
        speech::transcribe(
            dir.clone(),
            project.clone(),
            missing,
            model,
            Language {
                picked: language.clone(),
                heard,
            },
            Arc::default(),
            |_| {},
            move |result| {
                post(move |app| {
                    app.agent
                        .borrow_mut()
                        .transcribing
                        .retain(|(d, _)| *d != dir);
                    let mut answer = result
                        .map_err(|e| format!("Couldn't transcribe it: {e}"))
                        .and_then(|heard| {
                            app.agent_transcribed(&dir, &project, heard, language, again)
                        });
                    if let (Err(e), Some(editor)) = (&answer, app.editor_for(&dir)) {
                        editor.agent_transcribing_failed(e);
                    }
                    // A rename held meanwhile may move the folder now.
                    if let (Ok(v), Some(to)) = (&mut answer, app.copy_finished(&dir)) {
                        agent_edits::moved(v, &dir, &to);
                    }
                    send(reply, answer);
                });
            },
        );
    }

    /// Keeps what was heard in the background in the recording as it now
    /// is: edited since, perhaps, or open in the editor.
    fn agent_transcribed(
        &self,
        dir: &Path,
        of: &Project,
        heard: Heard,
        language: Option<String>,
        again: bool,
    ) -> Result<Value, String> {
        let (editor, project, mut t) = self.agent_transcript(dir)?;
        match editor {
            Some(e) => {
                e.take_heard(of, heard, language, again)?;
                t = e.transcript();
            }
            None => {
                speech::keep(&mut t, of, &project, heard, language, again)?;
                t.save(dir, &project).map_err(|e| e.to_string())?;
            }
        }
        Ok(transcript_json(dir, &project, &t, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use visor_core::Range;
    use visor_core::transcript::Line;

    const S: Micros = 1_000_000;

    fn line(start: Micros, end: Micros, text: &str) -> Line {
        Line {
            start_us: start * S,
            end_us: end * S,
            text: text.into(),
            voice: None,
            edited: false,
        }
    }

    fn said() -> (Project, Transcript) {
        let p = Project::new("Demo", "", 20 * S);
        let mut t = Transcript::default();
        t.add_recorded(
            Range(0, 20 * S),
            vec![
                line(1, 3, "Hello there."),
                line(5, 7, "Um, wait."),
                line(7, 10, "Click the button."),
            ],
        );
        (p, t)
    }

    #[test]
    fn lines_have_their_place_in_the_video_and_the_recording() {
        let (mut p, t) = said();
        p.edit.cut(3 * S, 5 * S);
        p.speed = 2.0;
        let v = transcript_json(Path::new("/r"), &p, &t, None);
        let l = &v["lines"][1];
        assert_eq!(l["number"], 2);
        assert_eq!(l["text"], "Um, wait.");
        assert_eq!(
            (l["start_seconds"].as_f64(), l["end_seconds"].as_f64()),
            (Some(1.5), Some(2.5))
        );
        assert_eq!(l["recorded"], json!([[5.0, 7.0]]));
        assert!(l.get("voiceover").is_none());
    }

    #[test]
    fn a_phrase_is_found_across_lines_with_what_to_cut() {
        let (p, t) = said();
        let v = transcript_json(Path::new("/r"), &p, &t, Some("wait click"));
        assert!(v.get("lines").is_none());
        assert_eq!(v["found"].as_array().unwrap().len(), 1);
        assert_eq!(v["found"][0]["recorded"], json!([[5.0, 10.0]]));
        assert_eq!(v["found"][0]["lines"][0]["number"], 2);
        let none = transcript_json(Path::new("/r"), &p, &t, Some("goodbye"));
        assert_eq!(none["found"], json!([]));
    }

    #[test]
    fn a_recording_without_a_transcript_says_so() {
        let (p, _) = said();
        let v = transcript_json(Path::new("/r"), &p, &Transcript::default(), None);
        assert_eq!(v["transcribed"], false);
        assert_eq!(v["lines"], json!([]));
    }

    #[test]
    fn a_language_is_a_name_or_a_code() {
        let of = |l: &str| language_arg(&json!({ "language": l }));
        assert_eq!(language_arg(&json!({})), Ok(None));
        assert_eq!(of("detect"), Ok(Some(None)));
        assert_eq!(of("Spanish"), Ok(Some(Some("es".into()))));
        assert_eq!(of("ES"), Ok(Some(Some("es".into()))));
        assert!(of("Klingon").is_err());
    }
}
