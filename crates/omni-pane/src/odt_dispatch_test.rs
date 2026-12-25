//! Windowed ODT dispatch tests (#402): a workspace tab opened on an `.odt`
//! file materializes the shared document viewer with an ODT summary, and
//! the shared save/edit verbs dispatch on it. DOCX-only row gating is
//! covered by the registry and menu-filter unit tests.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{MediaState, Session, Store};
use std::{fs, io::Write as _, path::PathBuf, sync::Arc};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{DocCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// A minimal editable ODT package.
pub(crate) fn write_odt(path: &std::path::Path) {
    let body = r#"<text:p>hello odt</text:p>"#;
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
    );
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(omni_core::odt::ODT_MIMETYPE.as_bytes())
        .unwrap();
    zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(content.as_bytes()).unwrap();
    zip.finish().unwrap();
}

/// A windowed workspace opened on an ODT file (single pane).
fn odt_workspace(cx: &mut TestAppContext) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!("omni-odt-dispatch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.odt");
    write_odt(&path);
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
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace)
}

fn run_in_window(
    window: &gpui::WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
    command: Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(command, window, cx);
            });
        })
        .unwrap();
}

#[gpui::test]
fn odt_tab_opens_the_document_viewer_and_dispatches_shared_verbs(cx: &mut TestAppContext) {
    let (window, workspace) = odt_workspace(cx);

    let (tab, summary) = cx.update(|cx| {
        let workspace = workspace.read(cx);
        let tab = workspace.state.current();
        let summary = match workspace.views.get(&tab) {
            Some(TabView::Doc(view)) => view.read(cx).summary(),
            other => panic!("expected a doc view for the odt tab, found another view kind"),
        };
        (tab, summary)
    });
    // The footer summary keeps the doc shape with the ODT label.
    match &summary {
        omni_core::tab_footer::TabSummary::Doc { format, .. } => {
            assert_eq!(format, "ODT");
        }
        other => panic!("expected a doc summary, found {other:?}"),
    }

    // The edit/preview toggle dispatches through the shared command path.
    let editing_before = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(TabView::Doc(view)) => view.read(cx).is_editing(),
        _ => panic!("doc view disappeared"),
    });
    assert!(!editing_before);
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit)),
    );
    cx.run_until_parked();
    let editing_after = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(TabView::Doc(view)) => view.read(cx).is_editing(),
        _ => panic!("doc view disappeared"),
    });
    assert!(editing_after, "toggle edit dispatched on the odt tab");

    // Saving with no edits is a clean no-op, not an error.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Doc(DocCommand::SaveEdits)),
    );
    cx.run_until_parked();
    let dirty = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(TabView::Doc(view)) => view.read(cx).is_dirty(cx),
        _ => panic!("doc view disappeared"),
    });
    assert!(!dirty);

    let dir =
        cx.update(|cx| {
            workspace.read(cx).views.get(&tab).map(|_| {
                std::env::temp_dir().join(format!("omni-odt-dispatch-{}", std::process::id()))
            })
        });
    if let Some(dir) = dir {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Keep the `MediaState` import honest: the seam under test is the doc
/// viewer routing for `MediaState::Doc` tabs.
const _: fn() -> MediaState = || MediaState::Doc {
    position: Default::default(),
    zoom: Default::default(),
};
