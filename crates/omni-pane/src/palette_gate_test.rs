//! Windowed tests for the `ExplorerSelection` palette gate (#306): the gate
//! resolves exactly what the `DeleteFile` / `Duplicate` / `GetInfo` dispatch
//! arms act on — a focused directory tab's selection first, else the visible
//! sidebar's — so palette rows and dispatch can never disagree. Pinned for:
//! directory selection only, sidebar selection only, a stale sidebar
//! selection alongside a focused directory tab, and neither.

use crate::text_input::SetText as _;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;

use crate::commands::Command;
use crate::{Database, Preferences, Workspace, files};

type WorkspaceSlot = Rc<RefCell<Option<Entity<Workspace>>>>;

struct Fixture {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

fn setup(cx: &mut TestAppContext) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "omni-palette-gate-{}-{}",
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
    let root = dir.canonicalize().unwrap();
    let a = a.canonicalize().unwrap();
    let b = b.canonicalize().unwrap();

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

    // Seed the sidebar tree with the fixture folder so the sidebar surface
    // has a selectable root row.
    let root_for_sidebar = root.clone();
    cx.update(|cx| {
        workspace.update(cx, |ws, cx| {
            ws.sidebar()
                .update(cx, |files, cx| files.add_root(root_for_sidebar, cx));
        });
    });
    cx.run_until_parked();

    // Open the fixture folder as a directory tab (the active tab from here
    // on) and let its listing load.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.open_path(root.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    Fixture {
        window,
        workspace,
        root,
        a,
        b,
    }
}

/// The palette's Commands-mode rows with no overlay open (empty query):
/// every gated command in the static registry.
fn palette_labels(f: &Fixture, cx: &mut TestAppContext) -> Vec<String> {
    f.window
        .update(cx, |_, w, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.palette_matches(w, cx)
                    .into_iter()
                    .map(|(label, _)| label)
                    .collect::<Vec<_>>()
            })
        })
        .unwrap()
}

fn has_row(labels: &[String], label: &str) -> bool {
    labels.iter().any(|l| l == label)
}

/// The active directory tab's Files view.
fn dir_files(f: &Fixture, cx: &gpui::App) -> Entity<files::Files> {
    let ws = f.workspace.read(cx);
    let current = ws.state.current();
    ws.views
        .get(&current)
        .and_then(|v| v.as_directory())
        .cloned()
        .expect("directory tab view")
}

#[gpui::test]
fn directory_selection_alone_shows_the_selection_rows(cx: &mut TestAppContext) {
    let f = setup(cx);
    // Read the directory view before entering the workspace update (the
    // entity borrow must not nest).
    let dir = cx.update(|cx| dir_files(&f, cx));
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                // Sidebar hidden: the gate must come from the directory tab.
                ws.state.set_explorer(false);
                let a = f.a.clone();
                let b = f.b.clone();
                dir.update(cx, |files, _cx| files.select_paths_for_test(&[a, b]));
                let handle = gpui::Focusable::focus_handle(dir.read(cx), cx);
                window.focus(&handle, cx);
            });
        })
        .unwrap();
    let labels = palette_labels(&f, cx);
    assert!(
        has_row(&labels, "Delete File")
            && has_row(&labels, "Duplicate")
            && has_row(&labels, "Get Info"),
        "a focused directory tab's selection must gate the rows in: {labels:?}"
    );
}

#[gpui::test]
fn sidebar_selection_alone_shows_the_selection_rows(cx: &mut TestAppContext) {
    let f = setup(cx);
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.state.set_explorer(true);
                // Directory tab stays active but hands keyboard focus to the
                // visible sidebar.
                let explorer_focus = ws.explorer_focus(cx);
                window.focus(&explorer_focus, cx);
                let root = f.root.clone();
                ws.sidebar()
                    .update(cx, |files, _cx| files.select_paths_for_test(&[root]));
            });
        })
        .unwrap();
    let labels = palette_labels(&f, cx);
    assert!(
        has_row(&labels, "Delete File")
            && has_row(&labels, "Duplicate")
            && has_row(&labels, "Get Info"),
        "a visible sidebar's selection must gate the rows in: {labels:?}"
    );
}

#[gpui::test]
fn stale_sidebar_with_focused_directory_shows_rows_and_acts_on_the_directory(
    cx: &mut TestAppContext,
) {
    let f = setup(cx);
    let dir = cx.update(|cx| dir_files(&f, cx));
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.state.set_explorer(true);
                // Stale sidebar selection (a) + focused directory selection
                // (b): rows appear and dispatch must act on the directory.
                let a = f.a.clone();
                ws.sidebar()
                    .update(cx, |files, _cx| files.select_paths_for_test(&[a]));
                let b = f.b.clone();
                dir.update(cx, |files, _cx| files.select_paths_for_test(&[b]));
                let handle = gpui::Focusable::focus_handle(dir.read(cx), cx);
                window.focus(&handle, cx);
            });
        })
        .unwrap();
    assert!(
        has_row(&palette_labels(&f, cx), "Delete File"),
        "the focused directory selection keeps the rows visible"
    );

    // The palette-gated dispatch deletes the directory tab's selection (b),
    // never the stale sidebar selection (a).
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.run(Command::DeleteFile, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!f.b.exists(), "directory selection b must be trashed");
    assert!(f.a.exists(), "stale sidebar selection a must survive");
}

#[gpui::test]
fn no_selection_anywhere_hides_the_rows(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = cx.update(|cx| dir_files(&f, cx));
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.state.set_explorer(true);
                dir.update(cx, |files, _cx| files.select_paths_for_test(&[]));
                ws.sidebar()
                    .update(cx, |files, _cx| files.select_paths_for_test(&[]));
                let handle = gpui::Focusable::focus_handle(dir.read(cx), cx);
                window.focus(&handle, cx);
            });
        })
        .unwrap();
    let labels = palette_labels(&f, cx);
    assert!(
        !has_row(&labels, "Delete File")
            && !has_row(&labels, "Duplicate")
            && !has_row(&labels, "Get Info"),
        "no selection on any surface must hide the rows: {labels:?}"
    );
}

/// Run a command the way ⌘K does: open the palette (focus moves to its
/// input), then execute the row (#494).
fn run_from_palette(f: &Fixture, command: Command, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.run(Command::Palette, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.run_palette_command(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// Put keyboard focus on the directory tab, sidebar hidden.
fn focus_directory(f: &Fixture, cx: &mut TestAppContext) -> Entity<files::Files> {
    let dir = cx.update(|cx| dir_files(f, cx));
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, _| ws.state.set_explorer(false));
            let handle = gpui::Focusable::focus_handle(dir.read(cx), cx);
            window.focus(&handle, cx);
        })
        .unwrap();
    cx.run_until_parked();
    dir
}

#[gpui::test]
fn files_surface_rows_need_no_selection(cx: &mut TestAppContext) {
    let f = setup(cx);
    focus_directory(&f, cx);
    let labels = palette_labels(&f, cx);
    for label in ["New File…", "New Folder…", "Paste"] {
        assert!(has_row(&labels, label), "{label} missing: {labels:?}");
    }
    assert!(!has_row(&labels, "Delete File"));
}

#[gpui::test]
fn palette_new_file_opens_a_focused_inline_edit_in_the_directory(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = focus_directory(&f, cx);
    for (command, kind) in [
        (Command::NewFile, files::EditKind::NewFile),
        (Command::NewFolder, files::EditKind::NewFolder),
    ] {
        run_from_palette(&f, command, cx);
        let edit = cx.update(|cx| dir.read(cx).inline_edit_for_test());
        assert_eq!(edit, Some((kind, f.root.clone())));
        let focused = f
            .window
            .update(cx, |_, w, cx| dir.read(cx).inline_edit_focused(w, cx))
            .unwrap();
        assert!(focused, "dispatch must not pull focus off the input");
        focus_directory(&f, cx);
    }
}

#[gpui::test]
fn palette_paste_transfers_into_the_focused_directory(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = focus_directory(&f, cx);
    let sub = f.root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let source = sub.join("c.txt");
    std::fs::write(&source, b"c").unwrap();
    f.window
        .update(cx, |_, window, cx| {
            dir.update(cx, |files, cx| {
                files.run_verb(Command::CopyFiles, source.clone(), window, cx)
            });
        })
        .unwrap();
    run_from_palette(&f, Command::PasteFiles, cx);
    assert!(
        f.root.join("c.txt").exists(),
        "pasted into the tab's folder"
    );
    assert!(source.exists());
}

fn select(f: &Fixture, files: &Entity<files::Files>, paths: &[PathBuf], cx: &mut TestAppContext) {
    let paths = paths.to_vec();
    f.window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, _| files.select_paths_for_test(&paths))
        })
        .unwrap();
}

#[gpui::test]
fn palette_selection_verbs_act_on_the_directory_selection(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = focus_directory(&f, cx);
    select(&f, &dir, std::slice::from_ref(&f.b), cx);

    run_from_palette(&f, Command::QuickLook, cx);
    let previewed = files::QUICK_LOOKED.with_borrow(Clone::clone);
    assert_eq!(previewed, vec![f.b.clone()]);

    focus_directory(&f, cx);
    run_from_palette(&f, Command::CopyName, cx);
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("b.txt"));

    for (command, kind) in [
        (Command::RenameFile, files::EditKind::Rename),
        (Command::MoveToFolder, files::EditKind::Move),
    ] {
        focus_directory(&f, cx);
        select(&f, &dir, std::slice::from_ref(&f.b), cx);
        run_from_palette(&f, command, cx);
        let edit = cx.update(|cx| dir.read(cx).inline_edit_for_test());
        assert_eq!(edit, Some((kind, f.b.clone())));
    }
}

#[gpui::test]
fn rows_follow_the_context_menus_enablement(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = focus_directory(&f, cx);
    select(&f, &dir, &[f.a.clone(), f.b.clone()], cx);
    let labels = palette_labels(&f, cx);
    assert!(has_row(&labels, "Move to Folder…") && has_row(&labels, "Copy Name"));
    assert!(
        !has_row(&labels, "Rename…") && !has_row(&labels, "Quick Look"),
        "single-item verbs hide on a multi-selection: {labels:?}"
    );
}

#[gpui::test]
fn palette_copy_cut_and_terminal_here_use_the_selection(cx: &mut TestAppContext) {
    let f = setup(cx);
    let dir = focus_directory(&f, cx);
    for (command, cut) in [(Command::CopyFiles, false), (Command::CutFiles, true)] {
        focus_directory(&f, cx);
        select(&f, &dir, &[f.a.clone(), f.b.clone()], cx);
        run_from_palette(&f, command, cx);
        assert_eq!(
            files::clipboard_for_test(),
            Some((vec![f.a.clone(), f.b.clone()], cut))
        );
    }

    focus_directory(&f, cx);
    select(&f, &dir, std::slice::from_ref(&f.a), cx);
    run_from_palette(&f, Command::TerminalHere, cx);
    cx.update(|cx| {
        let ws = f.workspace.read(cx);
        assert!(
            matches!(
                &ws.state.tabs()[&ws.state.current()].resource,
                omni_core::Resource::Terminal(folder) if *folder == f.root
            ),
            "a terminal rooted at the selection's folder is active"
        );
    });
}

#[gpui::test]
fn palette_directory_navigation_steps_the_tab_history(cx: &mut TestAppContext) {
    let f = setup(cx);
    // Step down first: the fixture's parent is the crowded system temp dir.
    let sub = f.root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(sub.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    let dir = focus_directory(&f, cx);
    let current = |cx: &mut TestAppContext| cx.update(|cx| dir.read(cx).directory().unwrap());
    let labels = palette_labels(&f, cx);
    assert!(has_row(&labels, "Open Enclosing Folder"));
    assert!(
        !has_row(&labels, "Go Back") && !has_row(&labels, "Go Forward"),
        "no history yet: {labels:?}"
    );

    run_from_palette(&f, Command::DirectoryUp, cx);
    assert_eq!(current(cx), f.root);
    run_from_palette(&f, Command::DirectoryBack, cx);
    assert_eq!(current(cx), sub);
    run_from_palette(&f, Command::DirectoryForward, cx);
    assert_eq!(current(cx), f.root);

    let glyph = f
        .window
        .update(cx, |_, w, _| {
            crate::commands::resolved_shortcut(Command::DirectoryBack, w)
        })
        .unwrap();
    assert_eq!(glyph.as_deref(), Some("⌘["));
}

#[gpui::test]
fn palette_batch_close_protects_unsaved_tabs(cx: &mut TestAppContext) {
    let f = setup(cx);
    let open = |path: &PathBuf, cx: &mut TestAppContext| {
        let path = path.clone();
        f.window
            .update(cx, |_, window, cx| {
                f.workspace.update(cx, |ws, cx| {
                    ws.open_path(path, false, window, cx);
                    ws.state.current()
                })
            })
            .unwrap()
    };
    let first = open(&f.a, cx);
    let second = open(&f.b, cx);
    cx.run_until_parked();
    let activate = |id, cx: &mut TestAppContext| {
        f.window
            .update(cx, |_, window, cx| {
                f.workspace
                    .update(cx, |ws, cx| ws.run(Command::Activate(id), window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    };
    let alive =
        |id, cx: &mut TestAppContext| cx.update(|cx| f.workspace.read(cx).state.tab(id).is_some());

    activate(first, cx);
    run_from_palette(&f, Command::CloseTabsRight, cx);
    assert!(alive(first, cx) && !alive(second, cx));
    assert!(!cx.has_pending_prompt(), "clean tabs close silently");

    // A dirty tab must prompt instead of closing.
    let second = open(&f.b, cx);
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            let input = f.workspace.read(cx).views[&second]
                .as_editor()
                .expect("editor view")
                .clone();
            input.update(cx, |input, cx| input.set_text("unsaved", window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    activate(first, cx);
    run_from_palette(&f, Command::CloseOtherTabs, cx);
    assert!(cx.has_pending_prompt(), "dirty target prompts");
    assert!(alive(second, cx) && alive(first, cx));
}

#[gpui::test]
fn palette_undo_and_redo_reach_the_editor(cx: &mut TestAppContext) {
    let f = setup(cx);
    let input = f
        .window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.open_path(f.a.clone(), false, window, cx);
                let id = ws.state.current();
                ws.views[&id].as_editor().expect("editor view").clone()
            })
        })
        .unwrap();
    cx.run_until_parked();
    let value = |cx: &mut TestAppContext| cx.update(|cx| input.read(cx).value().to_string());
    f.window
        .update(cx, |_, window, cx| {
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.insert("x", window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let edited = value(cx);
    assert_ne!(edited, "a");

    run_from_palette(&f, Command::Undo, cx);
    assert_eq!(value(cx), "a");
    run_from_palette(&f, Command::Redo, cx);
    assert_eq!(value(cx), edited);

    let glyphs = f
        .window
        .update(cx, |_, w, _| {
            [Command::Undo, Command::Redo]
                .map(|command| crate::commands::resolved_shortcut(command, w))
        })
        .unwrap();
    assert_eq!(glyphs, [Some("⌘Z".to_owned()), Some("⇧⌘Z".to_owned())]);
}

#[gpui::test]
fn palette_toggle_word_wrap_flips_its_own_tab_only(cx: &mut TestAppContext) {
    let f = setup(cx);
    let settings_path = f.root.join("settings.toml");
    crate::set_test_settings_file(settings_path.clone());
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| {
                ws.open_path(f.a.clone(), false, window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(has_row(&palette_labels(&f, cx), "Toggle Word Wrap"));

    // A duplicate gives a second tab on the same file. Every tab starts
    // wrapped, and each keeps its own runtime state.
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.run(Command::DuplicateTab, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    let tabs = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = f.workspace.read(cx);
            let mut tabs: Vec<_> = ws
                .state
                .tabs()
                .iter()
                .filter(|(_, tab)| matches!(tab.resource, omni_core::Resource::Editor(_)))
                .map(|(&id, _)| id)
                .collect();
            tabs.sort();
            tabs
        })
    };
    let [first, second] = tabs(cx)[..] else {
        panic!("two editor tabs");
    };
    let wrapped = |cx: &mut TestAppContext, tab: omni_core::Id| {
        cx.update(|cx| f.workspace.read(cx).tab_wrapped(tab))
    };
    assert!(
        wrapped(cx, first) && wrapped(cx, second),
        "both start wrapped"
    );

    run_from_palette(&f, Command::ToggleWordWrap, cx);
    assert!(!wrapped(cx, second), "the active tab unwrapped");
    assert!(wrapped(cx, first), "the other tab keeps its own state");

    run_from_palette(&f, Command::ToggleWordWrap, cx);
    assert!(wrapped(cx, second), "toggling again wraps it back");

    // Nothing about wrapping is written anywhere.
    assert!(!settings_path.exists(), "no settings file");
    crate::clear_test_settings_file();
}

/// Select `a` in the visible sidebar and `b` in the directory tab, with
/// keyboard focus on the directory tab.
fn select_both_surfaces(f: &Fixture, cx: &mut TestAppContext) -> Entity<files::Files> {
    let dir = focus_directory(f, cx);
    let sidebar = f
        .window
        .update(cx, |_, _, cx| {
            f.workspace.update(cx, |ws, _| {
                ws.state.set_explorer(true);
                ws.sidebar().clone()
            })
        })
        .unwrap();
    select(f, &sidebar, std::slice::from_ref(&f.a), cx);
    select(f, &dir, std::slice::from_ref(&f.b), cx);
    dir
}

fn run(f: &Fixture, command: Command, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            f.workspace.update(cx, |ws, cx| ws.run(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn focus_sidebar(f: &Fixture, cx: &mut TestAppContext) {
    f.window
        .update(cx, |_, window, cx| {
            let handle = f.workspace.read(cx).explorer_focus(cx);
            window.focus(&handle, cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// The surface remembered for the palette must not outlive the overlay: a
/// later sidebar command would otherwise act on the directory tab.
#[gpui::test]
fn closing_find_across_roots_forgets_the_palette_surface(cx: &mut TestAppContext) {
    let f = setup(cx);
    select_both_surfaces(&f, cx);
    run_from_palette(&f, Command::FindAcrossRoots, cx);
    run(&f, Command::CloseFindRoots, cx);

    focus_sidebar(&f, cx);
    run(&f, Command::Duplicate, cx);
    assert!(f.root.join("a copy.txt").exists(), "sidebar selection");
    assert!(!f.root.join("b copy.txt").exists(), "directory untouched");
}

/// Pressing ⌘K again keeps the surface focused before the first press.
#[gpui::test]
fn reopening_the_palette_keeps_the_focused_surface(cx: &mut TestAppContext) {
    let f = setup(cx);
    select_both_surfaces(&f, cx);
    run(&f, Command::Palette, cx);
    run_from_palette(&f, Command::Duplicate, cx);
    assert!(f.root.join("b copy.txt").exists(), "directory selection");
    assert!(!f.root.join("a copy.txt").exists(), "sidebar untouched");
}

#[gpui::test]
fn palette_opened_from_the_sidebar_acts_on_the_sidebar(cx: &mut TestAppContext) {
    let f = setup(cx);
    select_both_surfaces(&f, cx);
    focus_sidebar(&f, cx);
    run_from_palette(&f, Command::Duplicate, cx);
    assert!(f.root.join("a copy.txt").exists(), "sidebar selection");
    assert!(!f.root.join("b copy.txt").exists(), "directory untouched");
}

/// The palette's rows without the preset and pipeline projections, which
/// have no registry entry.
fn registry_rows(mut rows: Vec<(String, Command)>) -> Vec<(String, Command)> {
    rows.retain(|(_, command)| !matches!(command, Command::RunPreset(_) | Command::RunPipeline(_)));
    rows
}

#[gpui::test]
fn shared_command_gate_evaluates_with_palette_closed(cx: &mut TestAppContext) {
    let f = setup(cx);
    let png = f.root.join("sample.png");
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
    img.save(&png).unwrap();

    // 1. Directory tab with selection, palette closed.
    let dir = focus_directory(&f, cx);
    select(&f, &dir, std::slice::from_ref(&f.a), cx);
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(ws.overlay().is_none(), "palette overlay must be closed");
            let gate = ws.command_gate(window, cx);
            let from_gate: Vec<_> = crate::command_registry::palette_iter()
                .filter(|(_, cmd)| gate.allows(cmd))
                .map(|(label, cmd)| (label.to_owned(), cmd))
                .collect();
            assert_eq!(from_gate, registry_rows(ws.palette_matches(window, cx)));
            assert!(gate.allows(&Command::NewTab));
            assert!(gate.allows(&Command::DeleteFile));
            assert!(!gate.allows(&Command::Convert));
            assert!(!gate.allows(&Command::Optimize));
        })
        .unwrap();

    // 2. Editor tab (text file), palette closed: both Convert… and Optimize
    // (line-ending / encoding normalization) are offered.
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(f.a.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(ws.overlay().is_none());
            let gate = ws.command_gate(window, cx);
            let from_gate: Vec<_> = crate::command_registry::palette_iter()
                .filter(|(_, cmd)| gate.allows(cmd))
                .map(|(label, cmd)| (label.to_owned(), cmd))
                .collect();
            assert_eq!(from_gate, registry_rows(ws.palette_matches(window, cx)));
            assert!(gate.allows(&Command::Convert));
            assert!(gate.allows(&Command::Optimize));
            assert!(!gate.allows(&Command::DeleteFile));
        })
        .unwrap();

    // 3. PNG image tab, palette closed: both Convert… and Optimize are offered,
    // and evaluating twice keeps the exact same rows and order.
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(png.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            let ws = f.workspace.read(cx);
            assert!(ws.overlay().is_none());
            let first = ws.command_gate(window, cx);
            let first_rows: Vec<_> = crate::command_registry::palette_iter()
                .filter(|(_, cmd)| first.allows(cmd))
                .map(|(label, cmd)| (label.to_owned(), cmd))
                .collect();
            drop(first);
            let second = ws.command_gate(window, cx);
            let second_rows: Vec<_> = crate::command_registry::palette_iter()
                .filter(|(_, cmd)| second.allows(cmd))
                .map(|(label, cmd)| (label.to_owned(), cmd))
                .collect();
            assert_eq!(first_rows, second_rows);
            assert_eq!(second_rows, registry_rows(ws.palette_matches(window, cx)));
            assert!(second.allows(&Command::Convert));
            assert!(second.allows(&Command::Optimize));
            assert!(second.allows(&Command::Viewer(
                crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::ConvertToJpeg,
                ),
            )));
            assert!(!second.allows(&Command::Viewer(
                crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::ConvertToPng,
                ),
            )));
        })
        .unwrap();
}
