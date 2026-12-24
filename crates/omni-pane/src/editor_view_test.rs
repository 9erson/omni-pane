//! Cursor and scroll survive a session round trip (#504).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::{Root, input::Position};
use omni_core::{Session, Store};

use crate::{Database, Preferences, Workspace};

type Opened = (gpui::WindowHandle<Root>, Entity<Workspace>);

fn open(session: Session, paths: Vec<std::path::PathBuf>, cx: &mut TestAppContext) -> Opened {
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, session, paths, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace)
}

fn position(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> (usize, f32) {
    workspace.read_with(cx, |ws, cx| {
        let (input, _) = ws.editor_tab(ws.state.current()).expect("editor tab");
        let view = crate::editor::view_of(input.read(cx));
        (view.cursor as usize, view.scroll_y)
    })
}

#[gpui::test]
fn a_reopened_document_keeps_its_cursor_and_scroll(cx: &mut TestAppContext) {
    round_trip("plain", false, "line", cx);
}

/// The first layout measures text unwrapped, so a deep scroll must survive
/// until the wrapped height is known.
#[gpui::test]
fn a_reopened_wrapped_document_keeps_its_scroll(cx: &mut TestAppContext) {
    round_trip("wrapped", true, &"long words ".repeat(120), cx);
}

fn round_trip(tag: &str, wrap: bool, words: &str, cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-view-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("long.txt");
    let text: String = (0..400).map(|i| format!("{words} {i}\n")).collect();
    std::fs::write(&path, &text).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(omni_core::Settings {
            wrap,
            ..Default::default()
        }));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let (window, workspace) = open(Session::default(), vec![path.clone()], cx);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let (input, _) = ws.editor_tab(ws.state.current()).unwrap();
                input.update(cx, |input, cx| {
                    input.set_cursor_position(Position::new(380, 2), w, cx)
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    window.update(cx, |_, w, _| w.refresh()).unwrap();
    cx.run_until_parked();
    let left = position(&workspace, cx);
    assert!(
        left.0 > 0 && left.1 < 0.0,
        "caret moved and scrolled: {left:?}"
    );

    let session = workspace.read_with(cx, |ws, _| ws.state.clone());
    let json = serde_json::to_string(&session).unwrap();
    let (_, reopened) = open(serde_json::from_str(&json).unwrap(), Vec::new(), cx);
    assert_eq!(position(&reopened, cx), left);

    // A shorter file on disk clamps instead of landing out of range.
    std::fs::write(&path, "short\n").unwrap();
    let (_, shorter) = open(serde_json::from_str(&json).unwrap(), Vec::new(), cx);
    assert_eq!(position(&shorter, cx), (6, 0.0));
    let _ = std::fs::remove_dir_all(&dir);
}
