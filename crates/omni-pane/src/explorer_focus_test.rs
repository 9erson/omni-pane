//! Windowed GPUI tests for Explorer keyboard-focus rules (#227):
//! - Toggle Explorer (hidden→visible) immediately focuses the Explorer;
//!   visible→hidden returns focus to the active pane's view.
//! - Focus Explorer reveals and focuses when hidden, focuses without
//!   collapsing when visible.
//! - Clicking empty space inside the Explorer surface gives it focus.

use gpui::{AppContext, Entity, ParentElement as _, Styled as _, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace, files};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn setup_workspace(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    Entity<Workspace>,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "omni-explorer-focus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let txt = dir.join("note.txt");
    std::fs::write(&txt, "hello").unwrap();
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
    (window, workspace, txt)
}

#[gpui::test]
fn toggle_explorer_hands_focus_between_sidebar_and_active_view(cx: &mut TestAppContext) {
    use crate::commands::Command;
    let (window, workspace, txt) = setup_workspace(cx);

    window
        .update(cx, |_, window, cx| {
            // Open a text editor so the close direction has a real active view.
            workspace.update(cx, |ws, cx| {
                ws.open_path(txt.clone(), false, window, cx);
            });
            let active_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("editor focus handle");
            window.focus(&active_focus, cx);
            assert!(!workspace.read(cx).state.explorer());

            // Hidden → visible: focus moves into the Explorer immediately.
            workspace.update(cx, |ws, cx| {
                ws.run(Command::Explorer, window, cx);
            });
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            assert!(workspace.read(cx).state.explorer());
            assert!(
                explorer_focus.is_focused(window),
                "toggling the Explorer open must focus it"
            );

            // Visible → hidden: focus returns to the active view, never stranded.
            workspace.update(cx, |ws, cx| {
                ws.run(Command::Explorer, window, cx);
            });
            assert!(!workspace.read(cx).state.explorer());
            let active_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("editor focus handle");
            assert!(
                active_focus.is_focused(window),
                "toggling the Explorer closed must return focus to the active view"
            );
        })
        .unwrap();
}

#[gpui::test]
fn focus_explorer_reveals_when_hidden_and_refocuses_when_visible(cx: &mut TestAppContext) {
    use crate::commands::Command;
    let (window, workspace, txt) = setup_workspace(cx);

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_path(txt.clone(), false, window, cx);
            });
            let active_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("editor focus handle");
            window.focus(&active_focus, cx);

            // Hidden: Focus Explorer reveals it and takes focus.
            workspace.update(cx, |ws, cx| {
                ws.run(Command::FocusExplorer, window, cx);
            });
            let explorer_focus = workspace.read(cx).explorer_focus(cx);
            assert!(workspace.read(cx).state.explorer());
            assert!(
                explorer_focus.is_focused(window),
                "Focus Explorer must reveal and focus the Explorer"
            );

            // Visible but focus elsewhere: focuses without collapsing.
            let active_focus = workspace
                .read(cx)
                .active_view_focus(cx)
                .expect("editor focus handle");
            window.focus(&active_focus, cx);
            workspace.update(cx, |ws, cx| {
                ws.run(Command::FocusExplorer, window, cx);
            });
            assert!(workspace.read(cx).state.explorer());
            assert!(explorer_focus.is_focused(window));
        })
        .unwrap();
}

#[gpui::test]
fn empty_space_click_focuses_explorer_surface(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!("omni-empty-click-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.txt"), b"hi").unwrap();
    let root = root.canonicalize().unwrap();
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<files::Files>>>> = Default::default();
    let slot2 = slot.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| files::Files::new(vec![root.clone()], None, window, cx));
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| EmptySpaceHost {
            files: files.clone(),
        });
        gpui_component::Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();

    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);

    // Click far below any row: empty space inside the surface.
    vtc.simulate_event(gpui::MouseDownEvent {
        position: gpui::point(gpui::px(20.), gpui::px(400.)),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position: gpui::point(gpui::px(20.), gpui::px(400.)),
        button: gpui::MouseButton::Left,
        click_count: 1,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            let handle = gpui::Focusable::focus_handle(files.read(cx), cx);
            assert!(
                handle.is_focused(window),
                "clicking empty space inside the Explorer must give it keyboard focus"
            );
        })
        .unwrap();
}

struct EmptySpaceHost {
    files: Entity<files::Files>,
}

impl gpui::Render for EmptySpaceHost {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::div().size_full().child(self.files.clone())
    }
}

/// Pick `label` in `⌘K` with the keyboard, then type a letter.
fn pick_then_type(
    window: gpui::WindowHandle<gpui_component::Root>,
    label: &str,
    cx: &mut TestAppContext,
) {
    cx.simulate_keystrokes(window.into(), "cmd-k");
    cx.simulate_input(window.into(), label);
    cx.simulate_keystrokes(window.into(), "enter");
    cx.run_until_parked();
    cx.simulate_input(window.into(), "z");
    cx.run_until_parked();
}

/// Focus a command moved stays there: the palette sent it back to the editor,
/// where the next keys changed the document.
#[gpui::test]
fn palette_commands_that_move_focus_keep_it(cx: &mut TestAppContext) {
    let (window, workspace, txt) = setup_workspace(cx);
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.open_path(txt.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    let text = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            let (input, _) = ws.editor_tab(ws.state.current()).unwrap();
            input.read(cx).value().to_string()
        })
    };
    let explorer_focused = |cx: &mut TestAppContext| {
        window
            .update(cx, |_, w, cx| {
                workspace.read(cx).explorer_focus(cx).is_focused(w)
            })
            .unwrap()
    };

    pick_then_type(window, "Toggle Explorer", cx);
    assert!(explorer_focused(cx), "Toggle Explorer");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.focus_current(w, cx))
        })
        .unwrap();
    pick_then_type(window, "Focus Explorer", cx);
    assert!(explorer_focused(cx), "Focus Explorer");
    assert_eq!(text(cx), "hello");

    let find = crate::command_registry::palette_label(&crate::commands::Command::EditorFind(
        crate::editor_find::FindVerb::Open,
    ))
    .unwrap();
    pick_then_type(window, find, cx);
    assert_eq!(text(cx), "hello");
    let query = workspace.read_with(cx, |ws, cx| {
        let bar = &ws.find_bars[&ws.state.current()];
        bar.query.read(cx).value().to_string()
    });
    assert_eq!(query, "z", "typing goes to the find field");

    // A command that leaves focus alone still returns it to the editor.
    pick_then_type(window, "Toggle Inspector", cx);
    assert!(text(cx).contains('z'));
}

/// A file moved to the Trash closes its clean tabs and keeps the Explorer's
/// keyboard; unsaved edits keep their tab.
#[gpui::test]
fn trashing_a_file_closes_only_its_clean_tabs(cx: &mut TestAppContext) {
    let (window, workspace, txt) = setup_workspace(cx);
    let edited = txt.with_file_name("edited.txt");
    std::fs::write(&edited, "old").unwrap();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_path(edited.clone(), false, w, cx);
                let (_, doc) = ws.editor_tab(ws.state.current()).unwrap();
                ws.rewrite_editor_buffer(doc, "new".into(), w, cx);
                ws.open_path(txt.clone(), true, w, cx);
                ws.run(crate::commands::Command::FocusExplorer, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let removed = |path: &PathBuf, cx: &mut TestAppContext| {
        let path = path.clone();
        workspace.update(cx, |ws, cx| {
            ws.sidebar()
                .update(cx, |_, cx| cx.emit(files::FileEvent::Removed(path)))
        });
        cx.run_until_parked();
    };
    removed(&txt, cx);
    removed(&edited, cx);
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.state.tab_for_path(&txt), None);
            assert!(ws.state.tab_for_path(&edited).is_some());
            assert!(ws.explorer_focus(cx).is_focused(w));
        })
        .unwrap();
}
