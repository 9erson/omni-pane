//! Windowed tests for real-time Favorites synchronization (#272):
//! - A star in one surface propagates to every sibling Files surface in the
//!   same window (sidebar → directory tab).
//! - A star propagates across open windows (window A sidebar → window B
//!   sidebar), and a reorder in B flows back to A.
//! - Only the mutating surface writes the store: receivers apply the carried
//!   list in memory, and the store content matches after the last mutation.
//!
//! Seam: the real `Files` view and `Workspace` shell pointed at a temporary
//! favorites store (`set_test_state_file`), so mutations round-trip through
//! the real persistence without touching the user's store.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::Store;

use crate::{Database, Preferences, Workspace, commands, files};
use omni_core::favorites::Favorites;

type WorkspaceSlot = Rc<RefCell<Option<Entity<Workspace>>>>;

struct Win {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-fav-sync-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Open one window with a real `Workspace` shell; capture the workspace
/// entity through a slot because `add_window`'s closure cannot return it.
fn add_workspace_window(
    id: i64,
    slot: WorkspaceSlot,
    cx: &mut TestAppContext,
) -> gpui::WindowHandle<gpui_component::Root> {
    cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(id, omni_core::Session::default(), Vec::new(), window, cx));
        *slot.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    })
}

fn workspace_of(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

/// Common fixture: globals, a seeded store, and `windows` shell windows.
struct Fixture {
    store: PathBuf,
    dir: PathBuf,
    seed: PathBuf,
    target: PathBuf,
    a: Win,
    b: Option<Win>,
}

fn setup(tag: &str, windows: usize, cx: &mut TestAppContext) -> Fixture {
    // Canonicalize so /var/folders spellings match what the store records.
    let dir = temp_dir(tag).canonicalize().unwrap();
    let store = dir.join("favorites.json");
    // Seed a known base entry so star/reorder outcomes are deterministic.
    let seed = dir.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    let target = dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    Favorites::from_paths(vec![seed.clone()])
        .save(&store)
        .unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        commands::install(cx);
        files::set_test_state_file(store.clone());
    });

    let mut wins = Vec::new();
    for id in 1..=windows as i64 {
        let slot: WorkspaceSlot = Default::default();
        let handle = add_workspace_window(id, slot.clone(), cx);
        wins.push(Win {
            window: handle,
            workspace: workspace_of(&slot),
        });
    }
    cx.run_until_parked();
    let b = (windows > 1).then(|| wins.pop().unwrap());
    Fixture {
        store,
        dir,
        seed,
        target,
        a: wins.remove(0),
        b,
    }
}

fn favorites(win: &Win, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| win.workspace.read(cx).sidebar().read(cx).favorite_paths())
}

fn sidebar(
    win: &Win,
    op: impl FnOnce(&mut files::Files, &mut gpui::Context<files::Files>),
    cx: &mut TestAppContext,
) {
    win.window
        .update(cx, |_, _w, cx| {
            win.workspace.update(cx, |ws, cx| {
                ws.sidebar().update(cx, op);
            });
        })
        .unwrap();
}

#[gpui::test]
fn star_in_sidebar_propagates_to_directory_tabs_same_window(cx: &mut TestAppContext) {
    let f = setup("star", 1, cx);

    // Open a directory tab so the window has two Files surfaces.
    let workspace = f.a.workspace.clone();
    let target = f.target.clone();
    f.a.window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.open_path(target, false, w, cx));
        })
        .unwrap();
    cx.run_until_parked();

    // Toggle the star in the sidebar; the directory tab must see it too.
    let target = f.target.clone();
    sidebar(&f.a, |files, cx| files.toggle_favorite(&target, cx), cx);
    cx.run_until_parked();
    let expected = vec![f.seed.clone(), f.target.clone()];
    assert_eq!(favorites(&f.a, cx), expected, "sidebar must hold the star");
    let workspace = f.a.workspace.clone();
    let tabs = cx.update(|cx| {
        workspace
            .read(cx)
            .directory_files()
            .into_iter()
            .map(|files| files.read(cx).favorite_paths())
            .collect::<Vec<_>>()
    });
    assert!(
        !tabs.is_empty(),
        "the opened directory tab must be a synchronized surface"
    );
    assert!(
        tabs.iter().all(|tab| *tab == expected),
        "every directory tab must receive the star in memory: {tabs:?}"
    );

    // The store holds the starred list, written by the mutator alone.
    assert_eq!(Favorites::load(&f.store, &f.dir).paths(), expected);
}

#[gpui::test]
fn favorites_flow_across_windows_and_back(cx: &mut TestAppContext) {
    let f = setup("cross", 2, cx);
    let b = f.b.as_ref().unwrap();

    // Star in window A → window B sees it without a store reload.
    let target = f.target.clone();
    sidebar(&f.a, |files, cx| files.toggle_favorite(&target, cx), cx);
    cx.run_until_parked();
    let expected = vec![f.seed.clone(), f.target.clone()];
    assert_eq!(favorites(b, cx), expected, "window B must see the star");

    // Reorder in window B → flows back to window A.
    let (source, dest) = (f.target.clone(), f.seed.clone());
    sidebar(
        b,
        |files, cx| files.reorder_favorites(&source, &dest, cx),
        cx,
    );
    cx.run_until_parked();
    let reordered = vec![f.target.clone(), f.seed.clone()];
    assert_eq!(
        favorites(&f.a, cx),
        reordered,
        "window A must see the reorder"
    );
    assert_eq!(favorites(b, cx), reordered);

    // Unstar in window B → both windows and the store converge.
    let target = f.target.clone();
    sidebar(b, |files, cx| files.toggle_favorite(&target, cx), cx);
    cx.run_until_parked();
    assert_eq!(favorites(&f.a, cx), vec![f.seed.clone()]);
    assert_eq!(
        Favorites::load(&f.store, &f.dir).paths(),
        vec![f.seed.clone()],
        "the store must match after the last mutation"
    );
}
