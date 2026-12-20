//! Value-level dispatch tests for the wrapped viewer commands (issue #62):
//! a wrapped image command forwarded through the workspace run() while an
//! image tab is active produces the expected zoom effect; the applicability
//! guard makes the same command a no-op with a non-matching or absent tab.

use gpui::{AppContext, Entity, Render, TestAppContext, Window};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

/// The window root must be the component `Root`; the workspace entity is
/// captured through a slot for direct `run` calls in tests.
type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn take_workspace(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

fn image_workspace(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    let dir = std::env::temp_dir().join(format!("omni-image-cmd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 1x1 transparent PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x62, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let path = dir.join("dot.png");
    std::fs::write(&path, PNG).unwrap();
    let path: PathBuf = path.canonicalize().unwrap();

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
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);
    (window, path, workspace)
}

fn wrapped(command: ImageViewCommand) -> Command {
    Command::Viewer(ViewerCommand::Image(command))
}

fn zoom_label(
    cx: &mut TestAppContext,
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
) -> String {
    cx.update(|cx| {
        window
            .update(cx, |_, _, cx| {
                let mut label = String::new();
                workspace.update(cx, |workspace, cx| {
                    // The active tab is the image; its metadata carries the
                    // zoom row.
                    let current = workspace.state.current();
                    if let Some(view) = workspace.views.get(&current) {
                        for (key, value) in view.inspector_metadata(cx) {
                            if key == "Zoom" {
                                label = value;
                            }
                        }
                    }
                });
                label
            })
            .unwrap()
    })
}

#[gpui::test]
fn zoom_in_moves_the_zoom_label(cx: &mut TestAppContext) {
    let (window, _path, workspace) = image_workspace(cx);
    cx.run_until_parked();
    let before = zoom_label(cx, &window, &workspace);
    window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(wrapped(ImageViewCommand::ZoomIn), window, cx);
        });
    });
    cx.run_until_parked();
    let after = zoom_label(cx, &window, &workspace);
    assert_ne!(before, after, "ZoomIn must change the zoom label");
}

#[gpui::test]
fn zoom_by_moves_the_zoom_label(cx: &mut TestAppContext) {
    let (window, _path, workspace) = image_workspace(cx);
    cx.run_until_parked();
    let before = zoom_label(cx, &window, &workspace);
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(wrapped(ImageViewCommand::ZoomBy(1.5)), window, cx);
        });
    });
    cx.run_until_parked();
    let after = zoom_label(cx, &window, &workspace);
    assert_ne!(before, after, "ZoomBy must change the zoom label");
}

/// The applicability guard makes wrapped commands no-ops outside their
/// owning viewer: the editor tab's text is untouched by an image pan.
#[gpui::test]
fn image_commands_are_noops_on_non_image_tabs(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-image-noop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let txt = dir.join("note.txt");
    std::fs::write(&txt, "hello world").unwrap();
    let txt: PathBuf = txt.canonicalize().unwrap();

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
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![txt.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);
    window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(wrapped(ImageViewCommand::PanUp), window, cx);
            workspace.run(wrapped(ImageViewCommand::ZoomIn), window, cx);
            workspace.run(wrapped(ImageViewCommand::ZoomBy(1.5)), window, cx);
        });
    });
    cx.run_until_parked();
    let text = std::fs::read_to_string(&txt).unwrap();
    assert_eq!(text, "hello world", "no-op on an editor tab");
    std::fs::remove_dir_all(dir).ok();
}
