//! User preferences, stored as JSON in the platform config directory.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub save_dir: PathBuf,
    pub fps: u32,
    pub countdown_secs: u32,
    pub show_cursor: bool,
    /// Global shortcuts for recording (see `shortcuts`).
    pub shortcuts: bool,
    /// Lets AI agents control recording (see `app::agent`). Off until the
    /// user turns it on: any program they run could then record the screen.
    pub agent_control: bool,
    /// Whether updates include release candidates. `None` until the user, or
    /// running a release candidate, chooses (see `settle_release_candidates`).
    pub release_candidates: Option<bool>,
    /// Index into the editor's export format list (0 MP4, 1 VP9, 2 AV1, 3 GIF).
    /// The editor starts with the last one exported.
    pub export_format: i32,
    /// Index into the editor's export size list (0 original, 1 1080p, 2 720p),
    /// likewise remembered. 1080p by default: full Retina size costs ~4x the
    /// encoding for little visible gain when shared.
    pub export_resolution: i32,
    /// Export audio cleanup, likewise remembered.
    pub export_denoise: bool,
    pub export_normalize: bool,
    /// Whether exports get a subtitle file beside them (once there's a
    /// transcript), likewise.
    pub export_subtitles: bool,
    /// Transcribe with the larger, more accurate model.
    pub accurate_transcripts: bool,
    /// Transcribe recordings when they open in the editor for the first
    /// time, if the model is there.
    pub transcribe_new: bool,
    /// The language last picked to transcribe in, a two-letter code; `None`
    /// to detect it.
    pub transcript_language: Option<String>,
    pub last_camera: Option<String>,
    pub last_mic: Option<String>,
    pub system_audio: bool,
    /// Whether *Add video*, drops and *Record more* put what's new at the
    /// editor's playhead, rather than at the end.
    pub insert_at_playhead: bool,
    /// The editor's tool last chosen from its side panel: an index into
    /// its tabs (0 Clips, 1 Voice, 2 Transcript…).
    pub editor_tool: i32,
    /// How wide that panel was dragged, in pixels.
    pub editor_panel_width: f32,
    /// The voiceover panel's own choices, once it has been used (the
    /// recorder's aren't changed by it).
    pub voiceover: Option<VoiceoverDevices>,
}

/// What the voiceover panel records from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceoverDevices {
    pub voice: bool,
    pub mic: Option<String>,
    pub camera_on: bool,
    pub camera: Option<String>,
}

impl VoiceoverDevices {
    /// The panel's choices: as last left, or the first time, the
    /// recorder's (voice on, the camera if it records one).
    pub fn current(s: &Settings) -> Self {
        s.voiceover.clone().unwrap_or_else(|| Self {
            voice: true,
            mic: s.last_mic.clone(),
            camera_on: s.last_camera.is_some(),
            camera: s.last_camera.clone(),
        })
    }
}

impl Default for Settings {
    fn default() -> Self {
        let videos = dirs::video_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Movies")))
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            save_dir: videos.join("Visor"),
            fps: 30,
            countdown_secs: 3,
            show_cursor: true,
            shortcuts: true,
            agent_control: false,
            release_candidates: None,
            export_format: 0,
            export_resolution: 1,
            export_denoise: false,
            export_normalize: false,
            export_subtitles: false,
            accurate_transcripts: false,
            transcribe_new: false,
            transcript_language: None,
            last_camera: None,
            last_mic: None,
            system_audio: false,
            insert_at_playhead: false,
            editor_tool: 0,
            editor_panel_width: 300.0,
            voiceover: None,
        }
    }
}

impl Settings {
    /// The model to transcribe with.
    pub fn speech_model(&self) -> visor_speech::Model {
        if self.accurate_transcripts {
            visor_speech::Model::Accurate
        } else {
            visor_speech::Model::Small
        }
    }

    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("Visor").join("settings.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("ignoring unreadable settings ({e}); using defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn wants_release_candidates(&self) -> bool {
        self.release_candidates.unwrap_or(false)
    }

    /// Turns release candidates on for someone running one (`version`) who
    /// hasn't chosen, so they get the next ones too. True if that changed the
    /// settings: saved, it lasts once they're on the final version.
    pub fn settle_release_candidates(&mut self, version: &str) -> bool {
        let on = self.release_candidates.is_none() && version.contains("-rc.");
        if on {
            self.release_candidates = Some(true);
        }
        on
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::write(&path, serde_json::to_vec_pretty(self).unwrap_or_default())
            });
        if let Err(e) = result {
            tracing::warn!("could not save settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_candidate_turns_release_candidates_on_once() {
        let mut s = Settings::default();
        assert!(s.settle_release_candidates("0.10.0-rc.1"));
        assert_eq!(s.release_candidates, Some(true));
        // Kept by the final version, so there's nothing left to save.
        assert!(!s.settle_release_candidates("0.10.0"));
        assert!(s.wants_release_candidates());
    }

    #[test]
    fn a_stable_version_leaves_release_candidates_off() {
        let mut s: Settings = serde_json::from_str("{}").unwrap();
        assert!(!s.settle_release_candidates("0.9.1"));
        assert_eq!(s.release_candidates, None);
        assert!(!s.wants_release_candidates());
    }

    #[test]
    fn a_release_candidate_keeps_the_users_choice() {
        let mut s: Settings = serde_json::from_str(r#"{"release_candidates": false}"#).unwrap();
        assert!(!s.settle_release_candidates("0.10.0-rc.2"));
        assert!(!s.wants_release_candidates());
    }

    #[test]
    fn missing_fields_use_defaults() {
        let s: Settings = serde_json::from_str(r#"{"fps": 60}"#).unwrap();
        assert_eq!(s.fps, 60);
        assert_eq!(s.countdown_secs, 3);
        assert!(s.shortcuts);
        assert!(!s.agent_control);
        assert!(!s.export_denoise);
        assert!(!s.transcribe_new && !s.export_subtitles);
        assert_eq!(s.speech_model(), visor_speech::Model::Small);
        // What's added goes at the end, as it did before there was a choice.
        assert!(!s.insert_at_playhead);
        assert!(s.save_dir.ends_with("Visor"));
    }

    #[test]
    fn the_voiceover_panel_keeps_its_own_choices() {
        let mut s = Settings {
            last_mic: Some("usb".into()),
            ..Settings::default()
        };
        // First time: the recorder's, voice on, no camera as it has none.
        let first = VoiceoverDevices::current(&s);
        assert_eq!(
            first,
            VoiceoverDevices {
                voice: true,
                mic: Some("usb".into()),
                camera_on: false,
                camera: None
            }
        );
        // Then its own, camera off included, whatever the recorder uses.
        s.voiceover = Some(VoiceoverDevices {
            voice: false,
            camera_on: false,
            camera: Some("cam".into()),
            ..first
        });
        s.last_camera = Some("other".into());
        let again = VoiceoverDevices::current(&s);
        assert!(!again.voice && !again.camera_on);
        assert_eq!(again.camera.as_deref(), Some("cam"));
    }
}
