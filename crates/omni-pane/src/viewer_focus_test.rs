//! Windowed GPUI tests for read-only viewer focus rules (#177):
//! - #181: implicit opens of media viewers keep explorer keyboard focus;
//!   implicit opens of editors move focus to the editor.
//! - #183: explicit navigation always focuses the activated view.
//! - #184: reopen follows the conditional rule; session restore keeps a
//!   defined focus target.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x62, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn setup_workspace(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    Entity<Workspace>,
    PathBuf,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "omni-viewer-focus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("pic.png");
    std::fs::write(&img, PNG_1X1).unwrap();
    let txt = dir.join("note.txt");
    std::fs::write(&txt, "hello").unwrap();
    let img = img.canonicalize().unwrap();
    let txt = txt.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    (window, workspace, img, txt)
}

#[gpui::test]
fn implicit_open_keeps_explorer_focus_for_media_and_focuses_editor(cx: &mut TestAppContext) {
    let (window, workspace, img, txt) = setup_workspace(cx);

    // Focus the explorer, then open a preview of an image: explorer keeps focus.
    window
        .update(cx, |_, window, cx| {
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            window.focus(&explorer_focus, cx);
            assert!(explorer_focus.is_focused(window));
            workspace.update(cx, |ws, cx| {
                ws.open_path(img.clone(), true, window, cx);
            });
            assert!(
                explorer_focus.is_focused(window),
                "opening an image preview must keep explorer keyboard focus"
            );
        })
        .unwrap();

    // Opening a text editor moves keyboard focus to the editor.
    window
        .update(cx, |_, window, cx| {
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            workspace.update(cx, |ws, cx| {
                ws.open_path(txt.clone(), true, window, cx);
            });
            assert!(
                !explorer_focus.is_focused(window),
                "opening an editor must move focus away from the explorer"
            );
            let editor_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("editor focus handle");
            assert!(editor_focus.is_focused(window));
        })
        .unwrap();
}

#[gpui::test]
fn explicit_navigation_always_focuses_activated_viewer_and_editor(cx: &mut TestAppContext) {
    use crate::commands::Command;
    let (window, workspace, img, txt) = setup_workspace(cx);

    window
        .update(cx, |_, window, cx| {
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            workspace.update(cx, |ws, cx| {
                // Open editor tab (1) and image viewer tab (2).
                ws.open_path(txt.clone(), false, window, cx);
                ws.open_path(img.clone(), false, window, cx);
            });

            // Helper: park focus on explorer, run command, assert active view holds focus.
            for (label, cmd) in [
                ("JumpToTab(1) editor", Command::JumpToTab(1)),
                ("JumpToTab(2) image", Command::JumpToTab(2)),
                ("PreviousTab editor", Command::PreviousTab),
                ("NextTab image", Command::NextTab),
                ("JumpToTab(1) before last", Command::JumpToTab(1)),
                ("JumpToLastTab image", Command::JumpToLastTab),
            ] {
                window.focus(&explorer_focus, cx);
                workspace.update(cx, |ws, cx| {
                    ws.run(cmd, window, cx);
                });
                let active_focus = workspace
                    .read(cx)
                    .active_view_focus(cx)
                    .expect("active view focus handle");
                assert!(
                    active_focus.is_focused(window),
                    "{label} must focus active view"
                );
            }

            // Split the image tab into a second pane and verify directional/cyclic pane focus.
            window.focus(&explorer_focus, cx);
            workspace.update(cx, |ws, cx| {
                ws.run(Command::SplitRight, window, cx);
            });
            let split_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("split image focus handle");
            assert!(
                split_focus.is_focused(window),
                "SplitRight must focus the new pane's view"
            );

            for (label, cmd) in [
                ("FocusPaneLeft", Command::FocusPaneLeft),
                ("FocusPaneRight", Command::FocusPaneRight),
                ("FocusPreviousPane", Command::FocusPreviousPane),
                ("FocusNextPane", Command::FocusNextPane),
            ] {
                window.focus(&explorer_focus, cx);
                workspace.update(cx, |ws, cx| {
                    ws.run(cmd, window, cx);
                });
                let active_focus = workspace
                    .read(cx)
                    .active_view_focus(cx)
                    .expect("active pane focus handle");
                assert!(
                    active_focus.is_focused(window),
                    "{label} must focus active pane view"
                );
            }
        })
        .unwrap();
}

#[gpui::test]
fn reopen_closed_keeps_focus_for_media_and_focuses_editor(cx: &mut TestAppContext) {
    use crate::commands::Command;
    let (window, workspace, img, txt) = setup_workspace(cx);

    // Close an editor and reopen while explorer holds focus -> editor gets focus.
    window
        .update(cx, |_, window, cx| {
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            workspace.update(cx, |ws, cx| {
                ws.open_path(txt.clone(), false, window, cx);
                ws.run(Command::Close, window, cx);
            });
            window.focus(&explorer_focus, cx);
            workspace.update(cx, |ws, cx| {
                ws.run(Command::ReopenClosedTab, window, cx);
            });
            let editor_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("reopened editor focus handle");
            assert!(
                editor_focus.is_focused(window),
                "reopening a closed editor must focus it"
            );
        })
        .unwrap();

    // Close a media tab and reopen while explorer holds focus -> explorer keeps focus.
    window
        .update(cx, |_, window, cx| {
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            workspace.update(cx, |ws, cx| {
                ws.open_path(img.clone(), false, window, cx);
                ws.run(Command::Close, window, cx);
            });
            window.focus(&explorer_focus, cx);
            workspace.update(cx, |ws, cx| {
                ws.run(Command::ReopenClosedTab, window, cx);
            });
            assert!(
                explorer_focus.is_focused(window),
                "reopening a closed media tab must leave keyboard focus unchanged"
            );
        })
        .unwrap();
}

#[gpui::test]
fn session_restore_focuses_active_tab_for_media_and_editor(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-restore-focus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("pic.png");
    std::fs::write(&img, PNG_1X1).unwrap();
    let txt = dir.join("note.txt");
    std::fs::write(&txt, "hello").unwrap();
    let img = img.canonicalize().unwrap();
    let txt = txt.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });

    // Session with media active ends with the viewer handle focused (defined focus target).
    let mut media_session = omni_core::Session::default();
    let (_tab, _) = media_session.append_to_active(
        omni_core::Resource::Media {
            path: img.clone(),
            state: omni_core::MediaState::for_kind(omni_core::ViewerKind::Image),
        },
        false,
    );
    let slot: WorkspaceSlot = Default::default();
    let slot_w = slot.clone();
    let media_win = cx.add_window(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(10, media_session, Vec::new(), window, cx));
        *slot_w.borrow_mut() = Some(ws.clone());
        gpui_component::Root::new(ws, window, cx)
    });
    let media_ws = slot.borrow_mut().take().unwrap();
    cx.run_until_parked();
    media_win
        .update(cx, |_, window, cx| {
            let focus = media_ws
                .read(cx)
                .active_view_focus(cx)
                .expect("restored media focus handle");
            assert!(
                focus.is_focused(window),
                "restoring a media-active session must leave a defined focus target"
            );
        })
        .unwrap();

    // Session with editor active focuses the editor.
    let mut editor_session = omni_core::Session::default();
    let doc = editor_session.create_document(txt.clone());
    let (_tab, _) = editor_session.append_to_active(omni_core::Resource::Editor(doc), false);
    let slot_e: WorkspaceSlot = Default::default();
    let slot_ew = slot_e.clone();
    let editor_win = cx.add_window(|window, cx| {
        let ws = cx.new(|cx| Workspace::new(11, editor_session, Vec::new(), window, cx));
        *slot_ew.borrow_mut() = Some(ws.clone());
        gpui_component::Root::new(ws, window, cx)
    });
    let editor_ws = slot_e.borrow_mut().take().unwrap();
    cx.run_until_parked();
    editor_win
        .update(cx, |_, window, cx| {
            let focus = editor_ws
                .read(cx)
                .active_view_focus(cx)
                .expect("restored editor focus handle");
            assert!(
                focus.is_focused(window),
                "restoring an editor-active session must focus the editor"
            );
        })
        .unwrap();
}
