//! The editor's keyboard shortcuts, pressed in its window without a screen.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::platform::{Key, WindowEvent, update_timers_and_animations};

use crate::Editor;

/// An editor window with the keyboard, and what its keys asked for.
fn editor() -> (Editor, Rc<RefCell<Vec<&'static str>>>) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Editor::new().unwrap();
    let done = Rc::new(RefCell::new(Vec::new()));
    macro_rules! note {
        ($($on:ident $name:literal ($($arg:ident),*);)*) => {$(
            let d = done.clone();
            ui.$on(move |$($arg),*| {
                $(let _ = $arg;)*
                d.borrow_mut().push($name);
            });
        )*};
    }
    note! {
        on_toggle_play "play" ();
        on_set_in "in" ();
        on_set_out "out" ();
        on_trim_to_selection "trim" ();
        on_record_more "record" ();
        on_cut_at_playhead "cut" ();
        on_add_marker "marker" ();
        on_add_blur "blur" ();
        on_delete_selection "delete" ();
        on_step "step" (_n);
        on_undo "undo" ();
        on_redo "redo" ();
        on_title_edited "title" (_t);
        on_rename_marker "rename" (_i, _t);
        on_cancel_voiceover "cancel voiceover" ();
        on_stop_voiceover "stop voiceover" ();
        on_delete_lines "delete lines" ();
        on_step_line "step line" (_by, _shift);
        on_clear_lines "clear lines" ();
        on_correct_line "correct" (_i, _t);
        on_export "export" ();
        on_tool_chosen "tool chosen" ();
        on_download_model "download" (_yes);
    }
    ui.show().unwrap();
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    update_timers_and_animations();
    (ui, done)
}

fn press(ui: &Editor, text: impl Into<slint::SharedString>) {
    let text = text.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    update_timers_and_animations();
}

/// Every key that does something in the editor.
fn press_all(ui: &Editor) {
    for key in [" ", "i", "o", "t", "r", "c", "m", "b"] {
        press(ui, key);
    }
    for key in [Key::Backspace, Key::LeftArrow, Key::RightArrow] {
        press(ui, key);
    }
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Meta.into(),
    });
    press(ui, "z");
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Meta.into(),
    });
}

#[test]
fn only_escape_does_anything_while_the_export_message_is_open() {
    let (ui, done) = editor();
    press_all(&ui);
    let all = [
        "play", "in", "out", "trim", "record", "cut", "marker", "blur", "delete", "step", "step",
        "undo",
    ];
    assert_eq!(done.take(), all);

    ui.set_export_card(true);
    update_timers_and_animations();
    press_all(&ui);
    assert_eq!(done.take(), [""; 0]);
    press(&ui, Key::Escape);
    assert!(!ui.get_export_card());
    press_all(&ui);
    assert_eq!(done.take(), all);

    // Typing a name when the message opens: it has the keyboard then.
    ui.invoke_focus_name();
    press(&ui, "N");
    assert_eq!(done.take(), ["title"]);
    ui.set_export_card(true);
    update_timers_and_animations();
    press_all(&ui);
    assert_eq!(done.take(), [""; 0]);
    press(&ui, Key::Escape);
    assert!(!ui.get_export_card());

    // Over a voiceover being recorded, Escape closes the message and
    // keeps the voiceover.
    ui.set_vo_recording(true);
    ui.set_export_card(true);
    update_timers_and_animations();
    press(&ui, Key::Escape);
    press(&ui, " ");
    assert!(!ui.get_export_card());
    assert_eq!(done.take(), ["stop voiceover"]);
}

#[test]
fn no_key_takes_the_keyboard_from_the_export_message() {
    let (ui, done) = editor();
    for tab in [Key::Tab, Key::Backtab] {
        ui.set_export_card(true);
        update_timers_and_animations();
        let format = ui.get_export_format();
        // Far enough to go through the whole editor.
        for _ in 0..40 {
            press(&ui, tab);
            press(&ui, "x");
            press(&ui, Key::DownArrow);
        }
        assert_eq!(done.take(), [""; 0]);
        assert_eq!(ui.get_export_format(), format);
        press(&ui, Key::Escape);
        assert!(!ui.get_export_card());
    }

    // M let go after the message opened: its new marker isn't named then.
    ui.set_new_marker(0);
    ui.set_markers(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::MarkerMark::default(),
    ])));
    ui.set_tool(3);
    let window = ui.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: "m".into() });
    ui.set_export_card(true);
    update_timers_and_animations();
    window.dispatch_event(WindowEvent::KeyReleased { text: "m".into() });
    update_timers_and_animations();
    press(&ui, "x");
    assert_eq!(done.take(), ["marker"]);
    press(&ui, Key::Escape);
    assert!(!ui.get_export_card());
}

#[test]
fn selected_transcript_lines_take_the_keys_that_act_on_them() {
    let (ui, done) = editor();
    let lines = vec![crate::TranscriptLine::default(); 3];
    ui.set_tr_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
    ui.set_tr_made(true);
    ui.set_has_audio(true);
    ui.set_tool(2);
    // None selected: the keys do what they always do.
    press(&ui, Key::Backspace);
    assert_eq!(done.take(), ["delete"]);

    ui.set_tr_chosen(1);
    ui.set_tr_one(1);
    update_timers_and_animations();
    for key in [Key::UpArrow, Key::DownArrow, Key::Backspace] {
        press(&ui, key);
    }
    press(&ui, " ");
    assert_eq!(
        done.take(),
        ["step line", "step line", "delete lines", "play"]
    );
    press(&ui, Key::Escape);
    assert_eq!(done.take(), ["clear lines"]);

    // Return corrects the one selected, and only with one.
    ui.set_tr_chosen(2);
    ui.set_tr_one(-1);
    press(&ui, Key::Return);
    assert_eq!(ui.get_tr_editing(), -1);
    ui.set_tr_chosen(1);
    ui.set_tr_one(1);
    press(&ui, Key::Return);
    assert_eq!(ui.get_tr_editing(), 1);
    press(&ui, "x");
    // Something else takes the keyboard: what was typed is kept.
    ui.invoke_focus_name();
    update_timers_and_animations();
    assert_eq!(done.take(), ["correct"]);
    assert_eq!(ui.get_tr_editing(), -1);

    // Before the lines are used or change, what's typed so far is kept.
    press(&ui, Key::Return); // out of the field
    done.take();
    press(&ui, Key::Return);
    press(&ui, "y");
    ui.invoke_finish_correcting(true);
    assert_eq!(done.take(), ["correct"]);
    // Given up with Escape, it isn't.
    press(&ui, Key::Return); // out of the field
    done.take();
    press(&ui, Key::Return);
    press(&ui, "z");
    press(&ui, Key::Escape);
    assert_eq!(done.take(), [""; 0]);

    // Nor while they're all about to be replaced.
    ui.set_tr_remaking(true);
    press(&ui, Key::Return);
    assert_eq!(ui.get_tr_editing(), -1);
}

/// Chooses the tab at `i`.
fn choose(ui: &Editor, i: i32) {
    ui.invoke_choose_tool(i);
    update_timers_and_animations();
}

#[test]
fn the_side_panel_shows_only_tools_the_recording_has() {
    let (ui, done) = editor();
    ui.set_has_audio(true);
    ui.set_has_camera(true);
    choose(&ui, 5);
    assert_eq!((ui.get_tool(), ui.get_shown_tool()), (5, 5));
    assert_eq!(done.take(), ["tool chosen"]);
    // The keyboard stays the editor's.
    press(&ui, " ");
    assert_eq!(done.take(), ["play"]);
    // Without a camera, another; the choice is kept for one with it.
    ui.set_has_camera(false);
    assert_eq!((ui.get_tool(), ui.get_shown_tool()), (5, 0));
    ui.set_tool(2);
    ui.set_has_audio(false);
    assert_eq!(ui.get_shown_tool(), 0);
    // Saved by another version, with tools this one doesn't have.
    ui.set_tool(42);
    assert_eq!(ui.get_shown_tool(), 0);
}

#[test]
fn changing_tools_keeps_a_correction_and_lets_go_of_lines() {
    let (ui, done) = editor();
    ui.set_has_audio(true);
    ui.set_tr_made(true);
    ui.set_tool(2);
    let lines = vec![crate::TranscriptLine::default(); 3];
    ui.set_tr_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
    ui.set_tr_chosen(1);
    ui.set_tr_one(1);
    update_timers_and_animations();
    press(&ui, Key::Return);
    press(&ui, "x");
    choose(&ui, 0);
    let done = done.take();
    assert!(done.contains(&"correct"), "{done:?}");
    assert!(done.contains(&"clear lines"), "{done:?}");
    assert_eq!(ui.get_tr_editing(), -1);
}

#[test]
fn the_export_dialog_has_the_keyboard_until_it_closes() {
    let (ui, done) = editor();
    ui.set_has_audio(true);
    ui.set_export_panel(true);
    update_timers_and_animations();
    press_all(&ui);
    // Nor does Tab lead to what's behind it.
    for _ in 0..10 {
        press(&ui, Key::Tab);
        press(&ui, "x");
    }
    assert_eq!(done.take(), [""; 0]);
    press(&ui, Key::Escape);
    assert!(!ui.get_export_panel());
    press(&ui, " ");
    assert_eq!(done.take(), ["play"]);

    ui.set_export_panel(true);
    update_timers_and_animations();
    press(&ui, Key::Return);
    assert!(!ui.get_export_panel());
    assert_eq!(done.take(), ["export"]);
}

#[test]
fn escape_puts_the_model_download_away_but_does_not_stop_it() {
    let (ui, done) = editor();
    ui.set_tr_stage(1);
    update_timers_and_animations();
    press_all(&ui);
    assert_eq!(done.take(), [""; 0]);
    press(&ui, Key::Escape);
    assert_eq!(done.take(), ["download"]);

    ui.set_tr_stage(2);
    update_timers_and_animations();
    press_all(&ui);
    assert_eq!(done.take(), [""; 0]);
    press(&ui, Key::Escape);
    assert!(ui.get_tr_download_hidden());
    // It goes on, and so does editing.
    press(&ui, " ");
    assert_eq!(done.take(), ["play"]);
}

#[test]
fn escape_gives_the_old_name_back() {
    let (ui, _) = editor();
    ui.set_project_title("Demo".into());
    let titles = Rc::new(RefCell::new(Vec::new()));
    let (t, weak) = (titles.clone(), ui.as_weak());
    ui.on_title_edited(move |title| {
        weak.unwrap().set_project_title(title.clone());
        t.borrow_mut().push(title.to_string());
    });
    ui.invoke_focus_name();
    press(&ui, "N");
    assert_eq!(titles.take(), ["N"]);
    press(&ui, Key::Escape);
    assert_eq!(titles.take(), ["Demo"]);
}

#[test]
fn renaming_starts_from_the_name_shown_and_ends_with_tab() {
    let (ui, done) = editor();
    let titles = Rc::new(RefCell::new(Vec::new()));
    let t = titles.clone();
    ui.on_title_edited(move |title| t.borrow_mut().push(title.to_string()));
    ui.set_project_title("Demo".into());
    ui.invoke_focus_name();
    press(&ui, Key::Return);
    // Renamed elsewhere meanwhile: in the Recordings window, say.
    ui.set_project_title("Library".into());
    ui.invoke_focus_name();
    press(&ui, Key::RightArrow);
    press(&ui, "x");
    assert_eq!(titles.take(), ["Libraryx"]);
    press(&ui, Key::Tab);
    press(&ui, " ");
    assert_eq!(done.take(), ["play"]);
    // Nor does a marker's name leave it open.
    ui.set_tool(3);
    ui.set_markers(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::MarkerMark::default(),
    ])));
    ui.invoke_focus_name();
    update_timers_and_animations();
    assert!(ui.get_renaming());
    ui.set_focus_marker(0);
    update_timers_and_animations();
    press(&ui, "y");
    assert_eq!(done.take(), ["rename"]);
    assert!(!ui.get_renaming());
}

#[test]
fn a_name_being_typed_goes_on_after_switching_apps() {
    let (ui, done) = editor();
    ui.invoke_focus_name();
    press(&ui, "N");
    assert_eq!(done.take(), ["title"]);
    for active in [false, true] {
        ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
        update_timers_and_animations();
    }
    press(&ui, "x");
    assert_eq!(done.take(), ["title"]);
    // Return hands the keyboard back, for good.
    press(&ui, Key::Return);
    press(&ui, " ");
    assert_eq!(done.take(), ["play"]);
}
