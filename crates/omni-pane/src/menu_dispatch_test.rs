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

/// #509: overrides apply at once, and removing one restores the default.
#[gpui::test]
fn shortcut_overrides_apply_and_revert_live(cx: &mut TestAppContext) {
    let (window, workspace, missing) = setup(cx);
    crate::set_test_settings_file(missing.with_file_name("settings.toml"));
    let tabs = |cx: &mut TestAppContext| workspace.read_with(cx, |ws, _| ws.state.tabs().len());
    let press = |key: &str, cx: &mut TestAppContext| {
        cx.simulate_keystrokes(window.into(), key);
        cx.run_until_parked();
    };
    let apply = |overrides: &[(&str, &str)], cx: &mut TestAppContext| {
        window
            .update(cx, |_, _, cx| {
                workspace.update(cx, |ws, cx| {
                    let mut settings = ws.settings.clone();
                    settings.shortcuts = overrides
                        .iter()
                        .map(|(name, key)| (name.to_string(), key.to_string()))
                        .collect();
                    ws.update_preferences(settings, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
    };
    let mut count = tabs(cx);
    apply(&[("NewTab", "cmd-shift-y")], cx);
    press("cmd-shift-y", cx);
    count += 1;
    assert_eq!(tabs(cx), count, "the new override applies");
    press("cmd-t", cx);
    assert_eq!(tabs(cx), count, "the replaced default is masked");
    apply(&[], cx);
    press("cmd-shift-y", cx);
    assert_eq!(tabs(cx), count, "the removed override is masked");
    press("cmd-t", cx);
    assert_eq!(tabs(cx), count + 1, "the default is back");
    crate::clear_test_settings_file();
}

/// #509: a removed override gives its key back to the component default, and
/// a global command moved onto a default editor key wins inside editors.
#[gpui::test]
fn removed_overrides_restore_component_keys_and_beat_editor_defaults(cx: &mut TestAppContext) {
    let (window, workspace, missing) = setup(cx);
    crate::set_test_settings_file(missing.with_file_name("settings.toml"));
    let tab = workspace.read_with(cx, |ws, _| ws.state.current());
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let (input, doc) = ws.editor_tab(tab).unwrap();
                ws.rewrite_editor_buffer(doc, "one two".into(), w, cx);
                input.update(cx, |input, cx| input.focus(w, cx));
            })
        })
        .unwrap();
    let apply = |overrides: &[(&str, &str)], cx: &mut TestAppContext| {
        window
            .update(cx, |_, _, cx| {
                workspace.update(cx, |ws, cx| {
                    let mut settings = ws.settings.clone();
                    settings.shortcuts = overrides
                        .iter()
                        .map(|(name, key)| (name.to_string(), key.to_string()))
                        .collect();
                    ws.update_preferences(settings, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
    };
    let press = |key: &str, cx: &mut TestAppContext| {
        cx.simulate_keystrokes(window.into(), key);
        cx.run_until_parked();
    };
    let state = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            let (input, _) = ws.editor_tab(tab).unwrap();
            (ws.state.tabs().len(), input.read(cx).cursor())
        })
    };
    let (tabs, _) = state(cx);
    press("cmd-right", cx);
    assert_eq!(state(cx), (tabs, 7), "component default: end of line");
    press("cmd-left", cx);
    assert_eq!(state(cx), (tabs, 0));
    for command in ["DuplicateTab", "EditorFind(Next)"] {
        apply(&[(command, "cmd-right")], cx);
        apply(&[], cx);
        press("cmd-right", cx);
        assert_eq!(state(cx), (tabs, 7), "{command} released the key");
        press("cmd-left", cx);
    }
    apply(&[("NewTab", "cmd-f")], cx);
    press("cmd-f", cx);
    assert_eq!(state(cx).0, tabs + 1, "the user's binding wins");
    workspace.read_with(cx, |ws, _| assert!(ws.find_bars.is_empty()));
    crate::clear_test_settings_file();
}

#[test]
fn external_settings_edits_debounce_and_skip_invalid_or_unchanged_files() {
    let current = omni_core::Settings::default();
    let mut watch = crate::commands::SettingsWatch::new(String::new());
    let mut poll = |text: &str| watch.poll(text.to_owned(), &current);
    assert_eq!(poll("font_size = 20"), None, "first sighting waits");
    assert_eq!(poll("font_size = 20").map(|s| s.font_size), Some(20));
    assert_eq!(poll("font_size = 20"), None);
    assert_eq!(poll("font_size = ???"), None);
    assert_eq!(poll("font_size = ???"), None, "invalid files are skipped");
    let own = toml::to_string_pretty(&current).unwrap();
    assert_eq!(poll(&own), None);
    assert_eq!(poll(&own), None, "the app's own write changes nothing");
}

/// Open With → Other… opens its picker only after the dispatching update has
/// returned: AppKit re-entering GPUI under that borrow aborts the process.
#[gpui::test]
fn open_with_other_presents_the_picker_after_the_command(cx: &mut TestAppContext) {
    let (window, workspace, missing) = setup(cx);
    let file = missing.with_file_name("a.txt");
    crate::open_with::fixture::answer(missing.with_file_name("Not An App.app"));
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.open_path(file, false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            let action = RunExplicit {
                command: Command::OpenWith,
                targets: Vec::new(),
            };
            window.dispatch_action(Box::new(action), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        crate::open_with::fixture::shown(),
        0,
        "the picker waits for its own main-queue turn"
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(1));
    cx.run_until_parked();

    assert_eq!(crate::open_with::fixture::shown(), 1);
    let reported = cx.update(|cx| toasts(&workspace, cx));
    assert!(
        reported.iter().any(|t| t.contains("Open With failed")),
        "{reported:?}"
    );
}
