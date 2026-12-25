//! Value-level dispatch tests for the wrapped viewer commands (issue #62):
//! a wrapped image command forwarded through the workspace run() while an
//! image tab is active produces the expected zoom effect; the applicability
//! guard makes the same command a no-op with a non-matching or absent tab.

use crate::tab_capabilities::ZoomGesture;
use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::viewer_commands::{DocCommand, ImageViewCommand, SheetCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

/// The window root must be the component `Root`; the workspace entity is
/// captured through a slot for direct `run` calls in tests.
type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn take_workspace(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

/// Shared scaffolding for media-tab command tests (issue #62, #217): one file
/// opened as the active tab in a fresh windowed workspace.
fn media_workspace(
    cx: &mut TestAppContext,
    tag: &str,
    write_file: impl FnOnce(&std::path::Path),
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    let dir = std::env::temp_dir().join(format!("omni-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(PathBuf::from(tag).file_name().unwrap());
    write_file(&path);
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

/// Zoom label of the active tab's inspector metadata ("" when absent).
fn zoom_label_of(
    cx: &mut TestAppContext,
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
) -> String {
    cx.update(|cx| {
        window
            .update(cx, |_, _, cx| {
                let mut label = String::new();
                workspace.update(cx, |workspace, cx| {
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

/// A minimal single-part DOCX package: `word/document.xml` only.
fn write_minimal_docx(path: &std::path::Path) {
    use std::io::Write;
    let file = std::fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(crate::docx_edit::build_document_xml("Hello pinch").as_bytes())
        .unwrap();
    zip.finish().unwrap();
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
    let _ = window.update(cx, |_, window, cx| {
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
    let _ = window.update(cx, |_, window, cx| {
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

/// Spreadsheet pinch zoom (issue #217): continuous multiplication from the
/// current scale, clamped to 50%–300%, with actual size resetting to 1:1.
#[gpui::test]
fn sheet_pinch_zoom_updates_label_within_bounds(cx: &mut TestAppContext) {
    let (window, _path, workspace) = media_workspace(cx, "sheet-pinch.csv", |path| {
        std::fs::write(path, "a,b\n1,2\n").unwrap();
    });
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "100% (1:1)");

    let run = |factor: f64, cx: &mut TestAppContext| {
        let _ = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(
                    Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomBy(factor))),
                    window,
                    cx,
                );
            });
        });
    };

    run(1.5, cx);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "150%");

    // Continuous: 1.5 x 1.2 = 1.8, not a step value.
    run(1.2, cx);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "180%");

    // Clamped high at 300%.
    run(100.0, cx);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "300%");

    // Malformed deltas leave the zoom untouched.
    for factor in [0.0, -2.0, f64::NAN, 1.0] {
        run(factor, cx);
    }
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "300%");

    // Actual size resets to 1:1.
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(
                Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomActual)),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "100% (1:1)");

    // Clamped low at 50%.
    run(0.01, cx);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "50%");
}

/// Word pinch zoom (issue #217): same continuous/clamped behavior on a DOCX
/// tab.
#[gpui::test]
fn doc_pinch_zoom_updates_label_within_bounds(cx: &mut TestAppContext) {
    let (window, path, workspace) = media_workspace(cx, "doc-pinch.docx", write_minimal_docx);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "100% (1:1)");

    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomBy(1.5))),
                window,
                cx,
            );
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomBy(100.0))),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        zoom_label_of(cx, &window, &workspace),
        "300%",
        "clamped high"
    );

    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomActual)),
                window,
                cx,
            );
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomBy(0.01))),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "50%", "clamped low");
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}

/// Sheet/Doc commands are no-ops outside their owning viewer: an editor tab's
/// text is untouched by a spreadsheet pinch zoom.
#[gpui::test]
fn sheet_doc_zoom_commands_are_noops_on_non_matching_tabs(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-sheet-noop-{}", std::process::id()));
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
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.run(
                Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomBy(1.5))),
                window,
                cx,
            );
            workspace.run(
                Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomActual)),
                window,
                cx,
            );
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomBy(1.5))),
                window,
                cx,
            );
            workspace.run(
                Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomActual)),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let text = std::fs::read_to_string(&txt).unwrap();
    assert_eq!(text, "hello world", "no-op on an editor tab");
    std::fs::remove_dir_all(dir).ok();
}

/// One AppKit pinch event is one zoom step: 100% × 1.25, not 156% (#675).
#[gpui::test]
fn one_pinch_event_zooms_once_and_smart_magnify_resets(cx: &mut TestAppContext) {
    let (window, _path, workspace) = media_workspace(cx, "one-pinch.csv", |path| {
        std::fs::write(path, "a,b\n1,2\n").unwrap();
    });
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    crate::gestures::broadcast(ZoomGesture::Magnify(1.25));
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "125%");

    crate::gestures::broadcast(ZoomGesture::SmartMagnify);
    cx.run_until_parked();
    assert_eq!(zoom_label_of(cx, &window, &workspace), "100% (1:1)");
}
