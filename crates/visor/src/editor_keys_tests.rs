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
        on_cancel_voiceover "cancel voiceover" ();
        on_stop_voiceover "stop voiceover" ();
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
