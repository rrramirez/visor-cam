//! Which windows make room for another, and come back after it: one of
//! Visor's shows at a time, besides several editors.

/// What was put away for the window that shows now.
#[derive(Debug, Default)]
pub(super) struct PutAway {
    /// The recorder panel, for the Recordings window.
    panel: bool,
    /// The Recordings window, for an editor.
    library: bool,
}

impl PutAway {
    /// The Recordings window opens, with the recorder panel showing or not.
    pub fn library_opened(&mut self, panel_showing: bool) {
        self.panel |= panel_showing;
        self.library = false;
    }

    /// The user closed it: whether the recorder panel comes back.
    pub fn library_closed(&mut self) -> bool {
        std::mem::take(&mut self.panel)
    }

    /// An editor opens, with the Recordings window showing or not. The
    /// recorder panel is done with: a recording was chosen instead.
    pub fn editor_opened(&mut self, library_showing: bool) {
        self.panel = false;
        self.library |= library_showing;
    }

    /// The last editor closed: whether the Recordings window comes back. It
    /// doesn't, then or later, if the user is `recording` or about to.
    pub fn editors_closed(&mut self, recording: bool) -> bool {
        std::mem::take(&mut self.library) && !recording
    }

    /// The recorder panel opens by itself.
    pub fn panel_opened(&mut self) {
        self.panel = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_recordings_brings_the_panel_back_if_it_was_open() {
        let mut p = PutAway::default();
        p.library_opened(true);
        // Asked for again while it shows.
        p.library_opened(false);
        assert!(p.library_closed());
        // Once.
        p.library_opened(false);
        assert!(!p.library_closed());
    }

    #[test]
    fn a_recording_opened_from_recordings_goes_back_there_without_the_panel() {
        let mut p = PutAway::default();
        p.library_opened(true);
        p.editor_opened(true);
        // Another one, opened from the menu bar meanwhile.
        p.editor_opened(false);
        assert!(p.editors_closed(false));
        p.library_opened(false);
        assert!(!p.library_closed());
    }

    #[test]
    fn a_recording_opened_any_other_way_goes_back_to_nothing() {
        let mut p = PutAway::default();
        p.editor_opened(false);
        assert!(!p.editors_closed(false));
        // Recordings opened beside the editor, and closed again: it isn't
        // put away any more.
        p.editor_opened(true);
        p.library_opened(false);
        assert!(!p.library_closed());
        assert!(!p.editors_closed(false));
    }

    #[test]
    fn recordings_stays_away_once_the_user_goes_on_to_record() {
        let mut p = PutAway::default();
        p.editor_opened(true);
        p.panel_opened();
        assert!(!p.editors_closed(true));
        // Nor after an editor opened later, from elsewhere.
        p.editor_opened(false);
        assert!(!p.editors_closed(false));
    }
}
