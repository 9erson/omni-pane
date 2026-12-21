//! Windowed GPUI tests for Explorer keyboard-focus rules (#227):
//! - Toggle Explorer (hidden→visible) immediately focuses the Explorer;
//!   visible→hidden returns focus to the active pane's view.
//! - Focus Explorer reveals and focuses when hidden, focuses without
//!   collapsing when visible.
//! - Clicking empty space inside the Explorer surface gives it focus.

use gpui::{AppContext, Entity, Focusable as _, ParentElement as _, Styled as _, TestAppContext};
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
            window.focus(&active_focus);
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
            window.focus(&active_focus);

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
            window.focus(&active_focus);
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
