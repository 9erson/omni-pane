//! Windowed viewer-menu dispatch tests: a viewer context menu (or error
//! card) invoked in a background split pane dispatches through the owning
//! tab's activation-before-dispatch path — it acts on that pane's tab, never
//! on the previously-active pane's tab.
//!
//! Seam: the real two-pane Workspace and the image viewer's stored
//! `workspace_run` callback — the exact dispatcher every image-viewer
//! context-menu item (zoom verbs and the #326 `Show in Finder` /
//! `Open With…` entries alike) and error-card button invokes. The command is
//! provably aimed at the background pane's tab: its zoom changes while the
//! foreground pane's twin stays untouched, and the pane activates first.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Id, MediaState, Resource, Session, Store, ZoomState};
use std::{path::PathBuf, sync::Arc};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// A windowed workspace opened on an image file (single pane).
fn image_workspace(cx: &mut TestAppContext) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!("omni-viewer-menu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photo.png");
    std::fs::write(&path, b"not really a png").unwrap();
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

/// Dispatch a command through the same window the workspace renders in.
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

/// The image viewer's persisted zoom for one tab's view.
fn image_zoom(workspace: &Entity<Workspace>, tab: Id, cx: &mut TestAppContext) -> ZoomState {
    cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(TabView::Image(view)) => match view.read(cx).resource() {
            Resource::Media {
                state: MediaState::Image { zoom, view: _ },
                ..
            } => zoom,
            other => panic!("expected an image media state, got {other:?}"),
        },
        Some(_) => panic!("expected an image view for tab {tab}, found another tab kind"),
        None => panic!("no view materialized for tab {tab}"),
    })
}

fn active_pane_and_tab(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> (Id, Id) {
    cx.update(|cx| {
        let workspace = workspace.read(cx);
        (workspace.state.active(), workspace.state.current())
    })
}

#[gpui::test]
fn background_pane_viewer_menu_dispatches_to_its_own_tab(cx: &mut TestAppContext) {
    let (window, workspace) = image_workspace(cx);

    // Split the image tab into a second pane: pane A keeps the original,
    // pane B gets the duplicate with its own independent viewer view.
    let pane_a = cx.update(|cx| workspace.read(cx).state.active());
    run_in_window(&window, &workspace, cx, Command::SplitRight);
    cx.run_until_parked();

    // Identify the two tabs, then bring pane A back to the foreground so
    // pane B's viewer is background — the defect's exact starting state.
    let (tab_a, tab_b, pane_b) = cx.update(|cx| {
        let workspace = workspace.read(cx);
        let panes = workspace.state.layout().panes();
        let pane_b = panes
            .iter()
            .find(|p| p.id != pane_a)
            .expect("split created a second pane");
        let tab_b = pane_b.active;
        let tab_a = panes
            .iter()
            .find(|p| p.id == pane_a)
            .map(|p| p.active)
            .expect("original pane still present");
        (tab_a, tab_b, pane_b.id)
    });
    assert_ne!(tab_a, tab_b, "the split duplicate is its own tab");
    run_in_window(&window, &workspace, cx, Command::Activate(tab_a));
    let (active, current) = active_pane_and_tab(&workspace, cx);
    assert_eq!(
        (active, current),
        (pane_a, tab_a),
        "setup: pane A foreground, pane B background"
    );

    // The zoom verbs start identical on both twins.
    let zoom_a_before = image_zoom(&workspace, tab_a, cx);
    let zoom_b_before = image_zoom(&workspace, tab_b, cx);
    assert_eq!(zoom_a_before, zoom_b_before);
    assert_eq!(zoom_a_before, ZoomState::default());

    // Invoke the background pane's viewer exactly as its context menu does:
    // every item rides the view's own dispatch path.
    let run_b: Arc<dyn Fn(Command, &mut gpui::Window, &mut gpui::App)> = window
        .update(cx, |_, _window, cx| {
            workspace.update(cx, |workspace, cx| match workspace.views.get(&tab_b) {
                Some(TabView::Image(view)) => view
                    .read(cx)
                    .shell
                    .dispatch_callback()
                    .expect("viewer dispatch callback wired"),
                _ => panic!("expected an image view for the background tab"),
            })
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            run_b(
                Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomIn)),
                window,
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();

    // The background pane's tab received the verb and became active; the
    // foreground twin's zoom is untouched.
    let (active, current) = active_pane_and_tab(&workspace, cx);
    assert_eq!(
        (active, current),
        (pane_b, tab_b),
        "dispatching from a background pane's viewer menu activates and acts on its own tab"
    );
    let zoom_a_after = image_zoom(&workspace, tab_a, cx);
    let zoom_b_after = image_zoom(&workspace, tab_b, cx);
    assert_eq!(zoom_a_after, zoom_a_before, "foreground twin untouched");
    assert_ne!(zoom_b_after, zoom_b_before, "background tab zoomed");
}
