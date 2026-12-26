//! Windowed tests for the editor find bar (#502/#511).

use crate::text_input::SetText as _;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Id, Store};

use crate::commands::Command;
use crate::editor_find::FindVerb;
use crate::{Database, Preferences, Workspace};

fn setup(
    text: &str,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Entity<Workspace>, Id, PathBuf) {
    static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "omni-editor-find-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("note.txt");
    std::fs::write(&path, text).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let paths = vec![path.clone()];
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    let tab = workspace.read_with(cx, |ws, _| ws.state.current());
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let (input, _) = ws.editor_tab(tab).expect("editor tab");
                input.update(cx, |input, cx| input.focus(w, cx));
            })
        })
        .unwrap();
    cx.run_until_parked();
    (window, workspace, tab, path)
}

fn run(
    window: &gpui::WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    command: Command,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

fn status(workspace: &Entity<Workspace>, tab: Id, cx: &mut TestAppContext) -> Option<String> {
    workspace.read_with(cx, |ws, _| ws.find_bars.get(&tab).map(|bar| bar.status()))
}

fn keys(window: &gpui::WindowHandle<Root>, keys: &str, cx: &mut TestAppContext) {
    cx.simulate_keystrokes((*window).into(), keys);
    cx.run_until_parked();
}

#[gpui::test]
fn cmd_f_opens_the_app_bar_counts_cycles_and_clears(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("Cat cat\nconcat\n", cx);
    keys(&window, "cmd-f", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("0 of 0"));
    // Focus moved to the find field, so typing edits the query.
    keys(&window, "c a t", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("1 of 3"));
    keys(&window, "enter", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("2 of 3"));
    keys(&window, "shift-enter shift-enter", cx);
    assert_eq!(
        status(&workspace, tab, cx).as_deref(),
        Some("3 of 3"),
        "wraps"
    );
    run(
        &window,
        &workspace,
        Command::EditorFind(FindVerb::ToggleCase),
        cx,
    );
    assert!(status(&workspace, tab, cx).unwrap().ends_with("of 2"));

    // Matches follow the live buffer.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let (_, doc) = ws.editor_tab(tab).unwrap();
                ws.rewrite_editor_buffer(doc, "cat cat cat cat".into(), w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(status(&workspace, tab, cx).unwrap().ends_with("of 4"));

    let highlights = workspace.read_with(cx, |ws, _| ws.find_bars[&tab].highlights.clone());
    keys(&window, "escape", cx);
    assert_eq!(status(&workspace, tab, cx), None);
    cx.update(|cx| assert!(highlights.get(cx).0.is_empty()));
}

#[gpui::test]
fn replace_advances_and_replace_all_is_one_undo_step(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("a a a\n", cx);
    let text = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, _| {
            let (_, doc) = ws.editor_tab(tab).unwrap();
            ws.buffers.text(doc).unwrap().to_owned()
        })
    };
    keys(&window, "cmd-f a", cx);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let replacement = ws.find_bars[&tab].replacement.clone();
                replacement.update(cx, |field, cx| field.set_text("aa", w, cx));
            })
        })
        .unwrap();
    run(
        &window,
        &workspace,
        Command::EditorFind(FindVerb::Replace),
        cx,
    );
    assert_eq!(text(cx), "aa a a\n");
    // The active match skips the inserted text: third of four.
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("3 of 4"));
    run(
        &window,
        &workspace,
        Command::EditorFind(FindVerb::ReplaceAll),
        cx,
    );
    assert_eq!(text(cx), "aaaa aa aa\n");
    keys(&window, "cmd-z", cx);
    assert_eq!(text(cx), "aa a a\n", "one undo reverts the whole rewrite");
}

#[test]
fn find_rows_are_editor_scoped_listed_and_rebindable() {
    use crate::command_registry::{CommandScope, PALETTE_COMMANDS, rebindable_shortcuts};
    for verb in [
        FindVerb::Open,
        FindVerb::Next,
        FindVerb::Previous,
        FindVerb::ToggleCase,
        FindVerb::Replace,
        FindVerb::ReplaceAll,
        FindVerb::Close,
    ] {
        assert!(PALETTE_COMMANDS.iter().any(|spec| {
            spec.command == Command::EditorFind(verb) && spec.scope == CommandScope::Editor
        }));
    }
    let open = Command::EditorFind(FindVerb::Open);
    assert!(rebindable_shortcuts().contains(&("cmd-f", open)));
    let overrides = [(format!("{open:?}"), "cmd-shift-h".to_owned())].into();
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&overrides);
    let row = sheet
        .iter()
        .flat_map(|section| &section.entries)
        .find(|entry| entry.action == "Find in Editor")
        .expect("cheatsheet row");
    assert_eq!(row.raw_keys, ["cmd-shift-h"]);
}

#[gpui::test]
fn zoom_keys_persist_the_size_and_a_failed_write_changes_nothing(cx: &mut TestAppContext) {
    let (window, _, _, path) = setup("zoom\n", cx);
    let file = path.with_file_name("settings.toml");
    crate::set_test_settings_file(file.clone());
    let size = |cx: &mut TestAppContext| cx.update(|cx| cx.global::<Preferences>().0.font_size);
    keys(&window, "cmd-= cmd-+", cx);
    assert_eq!(size(cx), 15);
    keys(&window, "cmd--", cx);
    assert_eq!(size(cx), 14);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("font_size = 14")
    );
    keys(&window, "cmd-0", cx);
    assert_eq!(size(cx), 13);
    // A file where the settings directory should be makes the write fail.
    crate::set_test_settings_file(path.join("settings.toml"));
    keys(&window, "cmd-=", cx);
    assert_eq!(size(cx), 13);
    crate::clear_test_settings_file();
}

#[test]
fn zoom_rows_are_editor_scoped_and_on_the_cheatsheet() {
    use crate::command_registry::{CommandScope, PALETTE_COMMANDS};
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    for command in [
        Command::IncreaseEditorFontSize,
        Command::DecreaseEditorFontSize,
        Command::ResetEditorFontSize,
    ] {
        let spec = PALETTE_COMMANDS
            .iter()
            .find(|spec| spec.command == command)
            .expect("palette row");
        assert_eq!(spec.scope, CommandScope::Editor);
        assert!(
            sheet
                .iter()
                .flat_map(|section| &section.entries)
                .any(|entry| entry.action == spec.label && !entry.shortcut.is_empty())
        );
    }
}

#[gpui::test]
fn typed_pairs_are_one_undo_step_wrap_and_skip(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("abc", cx);
    let text = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, _| {
            let (_, doc) = ws.editor_tab(tab).unwrap();
            ws.buffers.text(doc).unwrap().to_owned()
        })
    };
    keys(&window, "(", cx);
    assert_eq!(text(cx), "()abc");
    keys(&window, "x )", cx);
    assert_eq!(text(cx), "(x)abc", "the closer is skipped, not doubled");
    keys(&window, "[", cx);
    assert_eq!(text(cx), "(x)[]abc");
    keys(&window, "cmd-z", cx);
    assert_eq!(text(cx), "(x)abc", "opener and closer undo together");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let (input, _) = ws.editor_tab(tab).unwrap();
                input.update(cx, |input, cx| {
                    input.focus(w, cx);
                    input.set_selected_range(3..6, cx);
                });
            })
        })
        .unwrap();
    keys(&window, "\"", cx);
    assert_eq!(text(cx), "(x)\"abc\"");
}

/// Clicking the replace field must keep focus there, not in the editor.
#[gpui::test]
fn clicking_the_replace_field_focuses_it(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("a\n", cx);
    keys(&window, "cmd-f a", cx);
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    let bounds = visual
        .debug_bounds("editor-replace")
        .expect("replace field");
    visual.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    keys(&window, "b", cx);
    workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.find_bars[&tab].replacement.read(cx).value(), "b");
        let (_, doc) = ws.editor_tab(tab).unwrap();
        assert_eq!(ws.buffers.text(doc), Some("a\n"));
    });
}

/// Byte offsets: 150 lines of `filler\n` are 1050 bytes, `needle\n` is 7 more,
/// then 29 more filler lines (203 bytes) precede the second needle.
fn two_needles() -> String {
    let filler = |lines| "filler\n".repeat(lines);
    format!("{}needle\n{}needle\n", filler(150), filler(29))
}

#[gpui::test]
fn every_match_is_highlighted_and_next_moves_the_active_one(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup(&two_needles(), cx);
    let highlights = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| ws.find_bars[&tab].highlights.get(cx))
    };
    keys(&window, "cmd-f n e e d l e", cx);
    assert_eq!(highlights(cx), (vec![1050..1056, 1260..1266], Some(0)));
    keys(&window, "enter", cx);
    assert_eq!(highlights(cx), (vec![1050..1056, 1260..1266], Some(1)));
}

#[gpui::test]
fn moving_to_a_match_scrolls_without_moving_the_cursor_or_focus(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup(&two_needles(), cx);
    keys(&window, "cmd-f n e e d l e enter", cx);
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let (input, _) = ws.editor_tab(tab).unwrap();
            let view = crate::editor::view_of(input.read(cx));
            assert!(view.scroll_y < 0.0, "scrolled to the match: {view:?}");
            assert_eq!(view.cursor, 0, "the caret stays put");
            let query = ws.find_bars[&tab].query.read(cx);
            assert!(gpui::Focusable::focus_handle(query, cx).is_focused(w));
        })
        .unwrap();
}

#[gpui::test]
fn restoring_a_view_takes_no_focus_and_does_not_chase_the_cursor(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup(&two_needles(), cx);
    keys(&window, "cmd-f", cx);
    // Line 180 is far below the fold; the saved scroll is only 40px down.
    let saved = omni_core::EditorView {
        cursor: 1260,
        scroll_x: 0.0,
        scroll_y: -40.0,
    };
    window
        .update(cx, |_, _, cx| {
            let (input, _) = workspace.read(cx).editor_tab(tab).unwrap();
            input.update(cx, |input, cx| {
                crate::editor::restore_view(input, saved, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    window.update(cx, |_, w, _| w.refresh()).unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let (input, _) = ws.editor_tab(tab).unwrap();
            assert_eq!(crate::editor::view_of(input.read(cx)), saved);
            let query = ws.find_bars[&tab].query.read(cx);
            assert!(gpui::Focusable::focus_handle(query, cx).is_focused(w));
        })
        .unwrap();
}

#[gpui::test]
fn cmd_g_and_shift_cmd_g_cycle_from_the_field_and_the_editor(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("cat cat cat\n", cx);
    keys(&window, "cmd-f c a t cmd-g", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("2 of 3"));
    keys(&window, "cmd-shift-g", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("1 of 3"));
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.focus_current(w, cx))
        })
        .unwrap();
    keys(&window, "cmd-shift-g", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("3 of 3"));
}

#[gpui::test]
fn cmd_g_repeats_the_last_search_after_the_bar_closes(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("cat dog cat dog cat\n", cx);
    let selected = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            let (input, _) = ws.editor_tab(tab).unwrap();
            input.read(cx).selected_range()
        })
    };
    // Goes on from the match the bar was closed on.
    keys(&window, "cmd-f c a t cmd-g escape cmd-g", cx);
    assert_eq!(status(&workspace, tab, cx), None, "the bar stays closed");
    assert_eq!(selected(cx), 16..19);
    keys(&window, "cmd-g", cx);
    assert_eq!(selected(cx), 0..3, "wraps");
    keys(&window, "cmd-shift-g cmd-shift-g", cx);
    assert_eq!(selected(cx), 8..11);

    // A moved caret is where the search goes on from.
    workspace.update(cx, |ws, cx| {
        let (input, _) = ws.editor_tab(tab).unwrap();
        input.update(cx, |input, cx| input.set_selected_range(1..1, cx));
    });
    keys(&window, "cmd-g", cx);
    assert_eq!(selected(cx), 8..11);
}

#[gpui::test]
fn cmd_g_opens_the_bar_when_there_is_nothing_to_repeat(cx: &mut TestAppContext) {
    let (window, workspace, tab, _) = setup("cat\n", cx);
    keys(&window, "cmd-g", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("0 of 0"));
    keys(&window, "d o g escape cmd-g", cx);
    assert_eq!(status(&workspace, tab, cx).as_deref(), Some("0 of 0"));
    workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.find_bars[&tab].query.read(cx).value(), "dog");
    });
}
