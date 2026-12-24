//! Windowed tests for the menu-sourced unified dispatch (#306/#321/#322):
//! a context menu dispatches the same `Command` with explicit targets
//! (`RunExplicit`) through the identical `Workspace` runner, so the
//! clipboard format, the transient toast and the MRU record match the
//! shortcut and palette sources exactly — no inline clipboard writes, no
//! error-banner failures.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;

use crate::commands::{Command, RunExplicit};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = Rc<RefCell<Option<Entity<Workspace>>>>;

fn setup(cx: &mut TestAppContext) -> (gpui::WindowHandle<Root>, Entity<Workspace>, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "omni-menu-dispatch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let _a = a.canonicalize().unwrap();
    let _b = b.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    (window, workspace, dir.join("missing.txt"))
}

/// Dispatch a menu-sourced command exactly as the Explorer menus do: the
/// `RunExplicit` action through the window dispatcher.
fn dispatch_menu(
    window: &gpui::WindowHandle<Root>,
    command: Command,
    targets: Vec<PathBuf>,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(RunExplicit { command, targets }), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn toasts(workspace: &Entity<Workspace>, cx: &gpui::App) -> Vec<String> {
    workspace
        .read(cx)
        .toasts
        .toasts()
        .iter()
        .map(|t| t.text.clone())
        .collect()
}

fn mru_rank(workspace: &Entity<Workspace>, name: &str, cx: &gpui::App) -> Option<usize> {
    workspace.read(cx).command_mru.rank(name)
}

#[gpui::test]
fn explicit_copy_path_matches_the_shortcut_pill_and_mru(cx: &mut TestAppContext) {
    let (window, workspace, _missing) = setup(cx);

    // A multi-selection menu dispatch: same clipboard format, same
    // "N paths copied" pill, same MRU entry as the ⌥⌘C shortcut.
    dispatch_menu(
        &window,
        Command::CopyPath,
        vec![PathBuf::from("/x/a"), PathBuf::from("/x/b")],
        cx,
    );
    cx.update(|cx| {
        let clipboard = cx
            .read_from_clipboard()
            .map(|item| item.text().unwrap_or_default())
            .unwrap_or_default();
        assert_eq!(
            clipboard, "/x/a\n/x/b",
            "multi-selection copies the formatted slice like the shortcut path"
        );
        assert_eq!(
            toasts(&workspace, cx),
            vec!["2 paths copied".to_owned()],
            "the transient pill matches the unified copy toast"
        );
        assert_eq!(
            mru_rank(&workspace, "Copy Path", cx),
            Some(0),
            "menu dispatch records the same MRU entry as ⌘K"
        );
    });
}

#[gpui::test]
fn explicit_copy_name_matches_the_shortcut_pill(cx: &mut TestAppContext) {
    let (window, workspace, _missing) = setup(cx);
    dispatch_menu(
        &window,
        Command::CopyName,
        vec![PathBuf::from("/x/a.txt"), PathBuf::from("/x/b.txt")],
        cx,
    );
    cx.update(|cx| {
        let clipboard = cx
            .read_from_clipboard()
            .map(|item| item.text().unwrap_or_default())
            .unwrap_or_default();
        assert_eq!(clipboard, "a.txt\nb.txt", "names newline-joined");
        assert_eq!(
            toasts(&workspace, cx),
            vec!["2 names copied".to_owned()],
            "the count pill reflects the whole selection"
        );
    });
}

#[gpui::test]
fn explicit_show_in_finder_with_only_missing_targets_is_a_quiet_no_op(cx: &mut TestAppContext) {
    let (window, workspace, missing) = setup(cx);
    dispatch_menu(&window, Command::ShowInFinder, vec![missing.clone()], cx);
    cx.update(|cx| {
        assert!(
            toasts(&workspace, cx).is_empty(),
            "nothing existing to reveal: the unified gate is a quiet no-op"
        );
        assert_eq!(
            mru_rank(&workspace, "Show in Finder", cx),
            Some(0),
            "the dispatch still records the same MRU entry as the shortcut"
        );
    });
}

/// #508: an Open Recent row opens its file and ranks it newest, even when
/// the file already has a tab.
#[gpui::test]
fn open_recent_rows_open_and_rerank(cx: &mut TestAppContext) {
    let (window, workspace, missing) = setup(cx);
    let dir = missing.parent().unwrap().canonicalize().unwrap();
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    for path in [&a, &b, &a] {
        dispatch_menu(&window, Command::OpenRecent, vec![path.clone()], cx);
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.path(ws.state.current()), Some(path));
            assert_eq!(ws.state.recents().first(), Some(path));
        });
    }
    dispatch_menu(&window, Command::OpenRecent, vec![missing], cx);
    workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.path(ws.state.current()), Some(&a))
    });
}
