//! Windowed GPUI tests for the sidebar-originated open seam (#228):
//! - Sidebar previews open/activate as the single preview tab without
//!   stealing Explorer keyboard focus and without revealing the path.
//! - Already-open tabs activate without duplication or status change.
//! - Preview replacement touches only an unpinned preview tab.
//! - Sidebar permanent opens behave like ordinary opens (permanent tab)
//!   while keeping Explorer focus.
//! - Ordinary opens keep revealing and focusing (policies unchanged).

use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext};
use omni_core::{Resource, Store};
use std::path::PathBuf;

use crate::{Database, FileEvent, Preferences, Workspace, commands};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

struct Fixture {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    a: PathBuf,
    b: PathBuf,
    c: PathBuf,
}

fn setup_workspace(cx: &mut TestAppContext) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "omni-sidebar-open-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str| {
        let p = dir.join(name);
        std::fs::write(&p, "hello").unwrap();
        p.canonicalize().unwrap()
    };
    let (a, b, c) = (make("a.txt"), make("b.txt"), make("c.txt"));

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        commands::install(cx);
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
    // Seed the sidebar tree with the fixture folder so the reveal policy has
    // a root to match against.
    let dir_for_root = dir.canonicalize().unwrap_or(dir.clone());
    let root = dir_for_root.clone();
    let ws = workspace.clone();
    cx.update(move |cx| {
        ws.update(cx, |ws, cx| {
            ws.sidebar()
                .update(cx, |files, cx| files.add_root(root, cx));
        });
    });
    Fixture {
        window,
        workspace,
        a,
        b,
        c,
    }
}

fn show_explorer(f: &Fixture, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.run(commands::Command::Explorer, window, cx);
            });
        })
        .unwrap();
}

/// Emit a sidebar event from the sidebar tree and let the subscription run.
fn emit_sidebar(f: &Fixture, event: FileEvent, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.sidebar().update(cx, |_, cx| cx.emit(event));
            });
        })
        .unwrap();
    cx.run_until_parked();
}

fn focus_explorer(f: &Fixture, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            let handle = f.workspace.read(cx).explorer_focus(cx);
            window.focus(&handle);
        })
        .unwrap();
}

/// (path, preview) for every tab, sorted.
fn open_tabs(f: &Fixture, cx: &mut TestAppContext) -> Vec<(PathBuf, bool)> {
    let mut entries = f
        .window
        .update(cx, |_, _, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.state
                    .tabs()
                    .values()
                    .filter(|tab| {
                        // The initial scratch editor has no path; skip it.
                        !matches!(
                            &tab.resource,
                            Resource::Editor(doc)
                                if ws.state.docs()[doc].path.is_none()
                        )
                    })
                    .map(|tab| {
                        let path = match &tab.resource {
                            // The initial scratch editor has no path; skip it.
                            Resource::Editor(doc) => {
                                ws.state.docs()[doc].path.clone().expect("editor path")
                            }
                            Resource::File(p) | Resource::Media { path: p, .. } => p.clone(),
                            Resource::Directory(p) => p.clone(),
                            other => panic!("unexpected terminal tab: {other:?}"),
                        };
                        (path, tab.preview)
                    })
                    .collect::<Vec<_>>()
            })
        })
        .unwrap();
    entries.sort();
    entries
}

#[gpui::test]
fn sidebar_preview_opens_preview_tab_without_stealing_focus(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);
    focus_explorer(&f, cx);
    emit_sidebar(&f, FileEvent::SidebarPreview(f.a.clone()), cx);

    assert_eq!(open_tabs(&f, cx), vec![(f.a.clone(), true)]);
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(
                ws.explorer_focus(cx).is_focused(window),
                "sidebar preview must not steal Explorer focus"
            );
            assert_eq!(
                ws.sidebar().read(cx).selected(),
                None,
                "sidebar preview must not reveal the path in the tree"
            );
        })
        .unwrap();
}

#[gpui::test]
fn sidebar_preview_activates_already_open_tab_without_status_change(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);

    // Preview A twice: activates in place, still a single preview tab.
    emit_sidebar(&f, FileEvent::SidebarPreview(f.a.clone()), cx);
    emit_sidebar(&f, FileEvent::SidebarPreview(f.a.clone()), cx);
    assert_eq!(open_tabs(&f, cx), vec![(f.a.clone(), true)]);

    // A permanent tab keeps its status when previewed from the sidebar.
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(f.a.clone(), false, window, cx));
        })
        .unwrap();
    emit_sidebar(&f, FileEvent::SidebarPreview(f.a.clone()), cx);
    assert_eq!(
        open_tabs(&f, cx),
        vec![(f.a.clone(), false)],
        "already-open permanent tab must not turn into a preview"
    );
}

#[gpui::test]
fn sidebar_preview_replaces_only_the_unpinned_preview_tab(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);

    // Preview A, then open B permanently, then preview C: A's preview tab
    // is replaced, B's permanent tab is untouched.
    emit_sidebar(&f, FileEvent::SidebarPreview(f.a.clone()), cx);
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(f.b.clone(), false, window, cx));
        })
        .unwrap();
    emit_sidebar(&f, FileEvent::SidebarPreview(f.c.clone()), cx);

    let mut expected = vec![(f.b.clone(), false), (f.c.clone(), true)];
    expected.sort();
    assert_eq!(
        open_tabs(&f, cx),
        expected,
        "only the preview tab was replaced"
    );
}

#[gpui::test]
fn sidebar_permanent_open_keeps_focus_and_skips_reveal(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);
    focus_explorer(&f, cx);
    emit_sidebar(&f, FileEvent::SidebarOpen(f.a.clone()), cx);

    assert_eq!(open_tabs(&f, cx), vec![(f.a.clone(), false)]);
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(
                ws.explorer_focus(cx).is_focused(window),
                "sidebar open must keep Explorer focus per its focus policy"
            );
            assert_eq!(
                ws.sidebar().read(cx).selected(),
                None,
                "sidebar open must skip the reveal"
            );
        })
        .unwrap();
}

#[gpui::test]
fn ordinary_open_still_reveals_and_focuses(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);

    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(f.a.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(open_tabs(&f, cx), vec![(f.a.clone(), false)]);
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(
                ws.active_view_focus(cx)
                    .expect("editor focus handle")
                    .is_focused(window),
                "an ordinary open focuses the interactive tab"
            );
            assert_eq!(
                ws.sidebar().read(cx).selected(),
                Some(f.a.as_path()),
                "an ordinary open reveals the path in the sidebar"
            );
        })
        .unwrap();
}

#[gpui::test]
fn sidebar_tree_folder_navigation_reuses_tab_and_records_recent(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    show_explorer(&f, cx);
    // A folder inside the seeded sidebar root: the double-click ExpandNavigateTree
    // outcome emits Navigate, which the workspace routes through navigate_explorer.
    let sub = f.a.parent().unwrap().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let sub = sub.canonicalize().unwrap();

    emit_sidebar(&f, FileEvent::Navigate(sub.clone()), cx);
    assert_eq!(
        open_tabs(&f, cx),
        vec![(sub.clone(), false)],
        "a tree folder navigation must open one directory tab (replacing the scratch)"
    );
    assert!(
        f.window
            .update(cx, |_, _, cx| f
                .workspace
                .read(cx)
                .state
                .recents()
                .contains(&sub))
            .unwrap(),
        "the navigated folder must be recorded in recents"
    );

    // A second navigation to the same folder reuses the directory tab
    // instead of duplicating it.
    emit_sidebar(&f, FileEvent::Navigate(sub.clone()), cx);
    assert_eq!(
        open_tabs(&f, cx),
        vec![(sub.clone(), false)],
        "repeat navigation must reuse the directory tab"
    );
}
