//! Windowed GPUI tests for the Explorer Add Folder dialog (#273). Seam:
//! the real `Files` sidebar view plus the `#[cfg(test)]` accessors —
//! opening the flow shows the pre-filled dialog card, invalid submissions
//! keep it open with the text and an inline error and emit no change,
//! confirming a valid folder adds and expands the root through the
//! existing change event, duplicate submissions stay idempotent, and
//! Escape/Cancel close without mutating roots.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AppContext as _, Focusable as _, IntoElement, ParentElement as _, Render, TestAppContext,
};
use gpui_component::Root;

use crate::files::{self, FileEvent, Files};

struct Host {
    files: gpui::Entity<Files>,
}
impl Render for Host {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div().child(self.files.clone())
    }
}

#[derive(Default)]
struct Recorder {
    changed: usize,
}

fn sidebar_window(
    recorder: Rc<RefCell<Recorder>>,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    gpui::Entity<Files>,
    PathBuf,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "omni-add-folder-window-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("root")).unwrap();
    std::fs::create_dir_all(dir.join("fresh")).unwrap();
    let root = dir.join("root").canonicalize().unwrap();
    let fresh = dir.join("fresh").canonicalize().unwrap();

    // Redirect both persisted stores to a throwaway file so tests never
    // read or write real user data.
    let state_file = std::env::temp_dir().join(format!(
        "omni-add-folder-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<gpui::Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let root_for_window = root.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root_for_window.clone()], None, window, cx));
        let rec = recorder.clone();
        cx.subscribe_in(&files, window, move |_, _, event, _, _| {
            if matches!(event, FileEvent::Changed) {
                rec.borrow_mut().changed += 1;
            }
        })
        .detach();
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    (window, files, root, fresh)
}

fn state(
    files: &gpui::Entity<Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> (bool, Option<String>, String, bool) {
    window
        .update(cx, |_, _, cx| files.read(cx).add_dialog_state_for_test())
        .unwrap()
}

#[gpui::test]
fn open_prefills_from_first_root_focused_and_fully_selected(cx: &mut TestAppContext) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, _fresh) = sidebar_window(recorder, cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.open_add_dialog(window, cx))
        })
        .unwrap();
    cx.run_until_parked();

    let (open, error, value, select_all) = state(&files, &window, cx);
    assert!(open, "the Add Folder flow opens the dialog card");
    assert_eq!(error, None);
    assert_eq!(
        value,
        root.display().to_string(),
        "pre-filled with the contextual folder"
    );
    assert!(select_all, "the initial path is wholly selected");
    // The input owns keyboard focus so typing replaces the pre-fill.
    window
        .update(cx, |_, window, cx| {
            let focused = files
                .read(cx)
                .add_input_focus_handle_for_test(cx)
                .is_focused(window);
            assert!(focused, "the path input receives keyboard focus");
        })
        .unwrap();
}

#[gpui::test]
fn invalid_submit_keeps_dialog_text_and_error_and_emits_no_change(cx: &mut TestAppContext) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, _fresh) = sidebar_window(recorder.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.open_add_dialog(window, cx);
                // A real edit clears the pre-fill selection flag.
                f.add_input_set_value_for_test("/definitely/missing", window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_add_dialog_for_test("/definitely/missing", window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    let (open, error, value, _select_all) = state(&files, &window, cx);
    assert!(open, "an invalid submission keeps the dialog open");
    assert!(error.is_some(), "the inline error is shown");
    assert_eq!(value, "/definitely/missing", "the user's text is preserved");
    assert_eq!(
        recorder.borrow().changed,
        0,
        "no change event for a rejection"
    );
    window
        .update(cx, |_, _, cx| {
            assert_eq!(files.read(cx).roots(), vec![root]);
        })
        .unwrap();

    // Editing the input clears the stale error.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.add_input_set_value_for_test("/something/else", window, cx)
            })
        })
        .unwrap();
    let (open, error, value, _) = state(&files, &window, cx);
    assert!(open);
    assert_eq!(error, None, "editing clears the stale error");
    assert_eq!(value, "/something/else");
}

#[gpui::test]
fn confirming_valid_folder_adds_expands_emits_change_and_closes(cx: &mut TestAppContext) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, fresh) = sidebar_window(recorder.clone(), cx);
    assert_eq!(recorder.borrow().changed, 0);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.open_add_dialog(window, cx);
                f.submit_add_dialog_for_test(&fresh.display().to_string(), window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();

    let (open, error, _, _) = state(&files, &window, cx);
    assert!(!open, "a valid submission closes the dialog");
    assert_eq!(error, None);
    window
        .update(cx, |_, _, cx| {
            let f = files.read(cx);
            assert_eq!(f.roots(), vec![root, fresh.clone()], "the root is appended");
            assert!(
                f.expanded_dirs().contains(&fresh),
                "the new root is expanded immediately"
            );
        })
        .unwrap();
    assert_eq!(
        recorder.borrow().changed,
        1,
        "the change event drives session persistence"
    );
}

#[gpui::test]
fn duplicate_submission_is_idempotent(cx: &mut TestAppContext) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, fresh) = sidebar_window(recorder.clone(), cx);
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.open_add_dialog(window, cx);
                f.submit_add_dialog_for_test(&fresh.display().to_string(), window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(recorder.borrow().changed, 1);

    // Submitting the same root again expands and refreshes without a
    // duplicate entry and without a second change event.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.open_add_dialog(window, cx);
                f.submit_add_dialog_for_test(&fresh.display().to_string(), window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();

    let (open, _, _, _) = state(&files, &window, cx);
    assert!(!open);
    window
        .update(cx, |_, _, cx| {
            let f = files.read(cx);
            assert_eq!(f.roots(), vec![root, fresh.clone()], "no duplicate entry");
            assert!(f.expanded_dirs().contains(&fresh));
        })
        .unwrap();
    assert_eq!(
        recorder.borrow().changed,
        1,
        "a duplicate emits no additional change event"
    );
}

#[gpui::test]
fn escape_and_cancel_close_without_mutating_roots(cx: &mut TestAppContext) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, fresh) = sidebar_window(recorder.clone(), cx);

    // Escape while the dialog is open.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.open_add_dialog(window, cx))
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            // Route Escape through the dialog input's real focus path: the
            // opened dialog keeps the add input focused.
            let focus = files.read(cx).add_input_focus_handle_for_test(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    // Dispatch outside the window update so the draw it triggers never
    // re-enters the Root lease.
    cx.dispatch_keystroke(
        window.clone().into(),
        gpui::Keystroke::parse("escape").unwrap(),
    );
    let (open, _, _, _) = state(&files, &window, cx);
    assert!(!open, "Escape closes the dialog");
    window
        .update(cx, |_, _, cx| {
            assert_eq!(files.read(cx).roots(), vec![root.clone()]);
        })
        .unwrap();

    // Cancel on a freshly opened dialog with a stale error.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.open_add_dialog(window, cx);
                f.submit_add_dialog_for_test("not/absolute", window, cx);
            })
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.cancel_add_dialog(window, cx))
        })
        .unwrap();
    let (open, error, _, _) = state(&files, &window, cx);
    assert!(!open, "Cancel closes the dialog");
    assert_eq!(error, None, "Cancel clears the stale error");
    window
        .update(cx, |_, window, cx| {
            let f = files.read(cx);
            assert_eq!(f.roots(), vec![root.clone()]);
            assert!(
                !f.expanded_dirs().contains(&fresh),
                "Cancel never expands or adds"
            );
            assert!(
                f.focus_handle(cx).is_focused(window),
                "focus returns to the Explorer"
            );
        })
        .unwrap();
    assert_eq!(
        recorder.borrow().changed,
        0,
        "no change event on Escape or Cancel"
    );
}
