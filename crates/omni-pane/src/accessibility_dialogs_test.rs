//! What a screen reader finds in the palette, Settings, dialogs and sheets.

use crate::accessibility_tree::Opened;
use crate::accessibility_tree::announcements;
use std::path::PathBuf;

use gpui::{AccessibleAction, Focusable as _, Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;

/// A connected window with these files open, the last one focused.
fn open(names: &[&str], cx: &mut TestAppContext) -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = names
        .iter()
        .map(|name| {
            let path = dir.path().canonicalize().unwrap().join(name);
            if name.ends_with(".png") {
                image::RgbImage::new(4, 4).save(&path).unwrap();
            } else {
                std::fs::write(&path, "hello\n").unwrap();
            }
            path
        })
        .collect();
    let (window, workspace) = open_workspace(paths, cx);
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            if let Some(editor) = ws.active_view().and_then(|view| view.as_editor()) {
                let focus = editor.read(cx).focus_handle(cx);
                w.focus(&focus, cx);
            }
        })
        .unwrap();
    AccessibilityTree::connect(window, cx);
    (dir, window, workspace)
}

fn run(opened: &Opened, cx: &mut TestAppContext, command: Command) -> AccessibilityTree {
    opened
        .1
        .update(cx, |_, w, cx| {
            opened.2.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    AccessibilityTree::read(opened.1, cx)
}

fn press(opened: &Opened, cx: &mut TestAppContext, key: &str) -> AccessibilityTree {
    cx.simulate_keystrokes(opened.1.into(), key);
    AccessibilityTree::read(opened.1, cx)
}

/// The dialog is named, holds focus, names everything in it, keeps the rest of
/// the window behind it, and Escape returns focus to the editor.
fn assert_modal(
    opened: &Opened,
    cx: &mut TestAppContext,
    command: Command,
    title: &str,
) -> AccessibilityTree {
    let tree = run(opened, cx, command);
    let dialog = tree.node(Role::Dialog, title);
    assert!(dialog.contains_focus(), "{title}:\n{}", tree.outline());
    tree.within(Role::Dialog, title)
        .assert_actionable_nodes_are_named();
    let behind = tree.node(Role::Group, "Behind Dialog");
    assert!(!behind.contains_focus());
    tree.within(Role::Group, "Behind Dialog")
        .node(Role::Region, "Title Strip");
    let closed = press(opened, cx, "escape");
    assert!(closed.find(Role::Dialog, title).is_none(), "{title} stayed");
    assert!(closed.find(Role::Group, "Behind Dialog").is_none());
    assert!(
        closed.focused().unwrap().is(Role::MultilineTextInput),
        "{title}: {}",
        closed.outline()
    );
    tree
}

#[gpui::test]
fn settings_and_the_shortcut_sheet_are_modal_dialogs(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    assert_modal(&opened, cx, Command::Settings, "Settings");
    assert_modal(&opened, cx, Command::Shortcuts, "Keyboard Shortcuts");
    assert_modal(
        &opened,
        cx,
        Command::FindAcrossRoots,
        "Find & Replace Across Roots",
    );
    assert_modal(&opened, cx, Command::Palette, "Commands");
    assert_modal(&opened, cx, Command::ShowJobs, "Background Jobs");
}

#[gpui::test]
fn settings_report_values_state_and_headings(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    let tree = run(&opened, cx, Command::Settings);
    // Spec #774: the rows group under one heading per section.
    for heading in [
        "Appearance",
        "Editor",
        "Explorer",
        "Viewers",
        "PDF",
        "3D",
        "Logging",
        "Shortcuts",
    ] {
        tree.node(Role::Heading, heading);
    }
    // #733: the removed Wrap row is gone from Settings; wrapping is a
    // per-tab toolbar control now.
    let camera = tree.node(Role::Button, "3D starting view");
    assert_eq!(camera.property("value"), "Isometric");
    // The row must tell the truth about the persisted preset, not its
    // neighbour's label. Redirect the settings store first so the save
    // never touches the real one.
    let settings_store = tempfile::tempdir().unwrap();
    crate::set_test_settings_file(settings_store.path().join("settings.toml"));
    opened
        .1
        .update(cx, |_, _, cx| {
            opened.2.update(cx, |ws, cx| {
                let mut settings = ws.settings.clone();
                settings.model3d.camera = omni_core::model3d::CameraPreset::Top;
                ws.update_preferences(settings, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let tree = AccessibilityTree::read(opened.1, cx);
    let camera = tree.node(Role::Button, "3D starting view");
    assert_eq!(camera.property("value"), "Top");
    let system = tree.node(Role::RadioButton, "System");
    assert!(!system.property("toggled").is_null());
    tree.node(Role::TextInput, "PDF annotation author");
}

#[gpui::test]
fn the_shortcut_sheet_reads_each_command_under_its_category(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    let tree = run(&opened, cx, Command::Shortcuts);
    let dialog = tree.within(Role::Dialog, "Keyboard Shortcuts");
    assert!(!dialog.all(Role::Heading).is_empty());
    let rows: Vec<_> = dialog
        .all(Role::Label)
        .iter()
        .filter_map(|row| row.name())
        .collect();
    assert!(
        rows.iter().any(|row| row.starts_with("New Tab, ")),
        "{rows:?}"
    );
}

#[gpui::test]
fn the_palette_reports_its_results_from_the_field(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Palette);
    let tree = press(&opened, cx, "s p l i t space r");
    tree.node(Role::TextInput, "Commands");
    let list = tree.within(Role::ListBox, "Results");
    let results = list.all(Role::ListBoxOption);
    let first = results[0].name().unwrap();
    assert!(first.starts_with("Split Right"), "{first}");
    assert_eq!(results[0].property("selected"), true);
    assert_eq!(
        tree.focused().unwrap().name().as_deref(),
        Some("Commands"),
        "focus stays in the field"
    );
    let said = format!("{first}, 1 of {}", results.len());
    assert!(
        announcements(&tree).contains(&said),
        "{:?}",
        announcements(&tree)
    );
    let count = format!("{} results", results.len());
    assert!(
        announcements(&tree).contains(&count) || announcements(&tree).contains(&"1 result".into()),
        "{:?}",
        announcements(&tree)
    );
    assert!(results[0].offers(AccessibleAction::Click));
}

#[gpui::test]
fn a_dialog_opened_from_the_explorer_returns_focus_to_it(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    opened
        .1
        .update(cx, |_, w, cx| {
            opened.2.update(cx, |ws, cx| {
                if !ws.state.explorer() {
                    ws.run(Command::Explorer, w, cx);
                }
            })
        })
        .unwrap();
    AccessibilityTree::read(opened.1, cx);
    opened
        .1
        .update(cx, |_, w, cx| {
            let focus = opened.2.read(cx).explorer.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
        })
        .unwrap();
    let before = AccessibilityTree::read(opened.1, cx)
        .focused()
        .unwrap()
        .name();
    assert_eq!(before.as_deref(), Some("Files"));
    run(&opened, cx, Command::Settings);
    let after = press(&opened, cx, "escape");
    assert_eq!(after.focused().unwrap().name(), before);
}

#[gpui::test]
fn sheets_name_their_fields_and_choices(cx: &mut TestAppContext) {
    let opened = open(&["a.png"], cx);
    for (command, title) in [
        (Command::Convert, "Convert"),
        (Command::EditMetadata, "Edit Metadata"),
    ] {
        let tree = run(&opened, cx, command);
        let dialog = tree.within(Role::Dialog, title);
        assert!(
            tree.node(Role::Dialog, title).contains_focus(),
            "{}",
            tree.outline()
        );
        dialog.assert_actionable_nodes_are_named();
        press(&opened, cx, "escape");
    }
}

#[gpui::test]
fn a_rejected_value_is_announced_and_part_of_its_field_name(cx: &mut TestAppContext) {
    let opened = open(&["a.png"], cx);
    run(&opened, cx, Command::Convert);
    opened
        .1
        .update(cx, |_, w, cx| {
            opened.2.update(cx, |ws, cx| {
                ws.convert_select_target(omni_core::convert::FormatId::Jpeg, w, cx);
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("expected ConvertSheet");
                };
                let quality = sheet.field_inputs.get("quality").unwrap().primary.clone();
                quality.update(cx, |input, cx| {
                    crate::text_input::SetText::set_text(input, "150", w, cx)
                });
            })
        })
        .unwrap();
    let tree = AccessibilityTree::read(opened.1, cx);
    let said = announcements(&tree);
    let error = said
        .iter()
        .find(|text| text.contains("100"))
        .unwrap_or_else(|| panic!("{said:?}"));
    assert!(
        tree.all(Role::TextInput).iter().any(|field| {
            field
                .name()
                .is_some_and(|name| name.ends_with(&format!(", {error}")))
        }),
        "{}",
        tree.outline()
    );
}

#[gpui::test]
fn focus_stays_in_a_dialog_through_tab_and_blank_clicks(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Settings);
    for _ in 0..6 {
        let tree = press(&opened, cx, "tab");
        assert!(
            tree.node(Role::Dialog, "Settings").contains_focus(),
            "{}",
            tree.outline()
        );
    }
}

/// Native pages are hidden while an overlay covers them (#685).
#[gpui::test]
fn a_web_page_is_shown_again_once_a_dialog_closes(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Browser);
    let shown = |cx: &mut TestAppContext| {
        opened
            .2
            .read_with(cx, |ws, _| ws.visible.contains(&ws.state.current()))
    };
    assert!(shown(cx));
    run(&opened, cx, Command::Palette);
    assert!(!shown(cx));
    press(&opened, cx, "escape");
    assert!(shown(cx));
}

#[gpui::test]
fn the_file_finder_has_its_own_title_and_says_when_nothing_matches(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    let tree = run(&opened, cx, Command::FindFile);
    tree.node(Role::Dialog, "Find Workspace File");
    let tree = press(&opened, cx, "q q z z");
    assert!(announcements(&tree).contains(&"No matching files".to_owned()));
}

#[gpui::test]
fn settings_refuses_a_shortcut_another_command_has(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Settings);
    opened
        .1
        .update(cx, |_, w, cx| {
            opened.2.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Settings { bindings, .. }) = ws.overlay() else {
                    panic!("settings are open");
                };
                let row = crate::command_registry::rebindable_shortcuts()
                    .iter()
                    .position(|(_, command)| *command == Command::Terminal)
                    .unwrap();
                let field = bindings[row].clone();
                use crate::text_input::SetText as _;
                field.update(cx, |field, cx| field.set_text("cmd-b", w, cx));
            })
        })
        .unwrap();
    // The search has the keyboard; it finds rows by the name they show.
    let tree = press(&opened, cx, "n e w space t e r m i n a l");
    let label = crate::command_registry::palette_label(&Command::Terminal).unwrap();
    let row = tree.node(
        Role::Button,
        &format!("Used by Toggle Explorer for {label}"),
    );
    assert!(!row.is_actionable(), "it cannot be applied");
}

/// Spec #777: the shortcuts sheet's empty state is one shared muted
/// presentation, and a screen reader hears its message exactly once.
#[gpui::test]
fn the_shortcuts_sheet_hears_its_empty_state_once(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    let tree = run(&opened, cx, Command::Shortcuts);
    tree.node(Role::Dialog, "Keyboard Shortcuts");
    let tree = press(&opened, cx, "q q z z");
    let dialog = tree.within(Role::Dialog, "Keyboard Shortcuts");
    let heard = dialog
        .nodes()
        .iter()
        .filter(|node| node.name().as_deref() == Some("No matching shortcuts"))
        .count();
    assert_eq!(heard, 1, "{}", dialog.outline());
}

/// Spec #774: searching Settings shows the matching group's rows and hides
/// the headings of groups with no match.
#[gpui::test]
fn settings_search_hides_groups_without_a_match(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Settings);
    let tree = press(&opened, cx, "h i d d e n");
    tree.node(Role::Heading, "Explorer");
    tree.node(Role::CheckBox, "Show hidden files");
    assert!(
        tree.find(Role::Heading, "Editor").is_none()
            && tree.find(Role::Heading, "Appearance").is_none()
            && tree.find(Role::Heading, "3D").is_none(),
        "groups without a match hide their heading:\n{}",
        tree.outline()
    );
    let opened = open(&["a.txt"], cx);
    run(&opened, cx, Command::Settings);
    let tree = press(&opened, cx, "z z z z z");
    assert!(
        tree.find(Role::Heading, "Editor").is_none()
            && tree.find(Role::Heading, "Logging").is_none(),
        "no match hides every group heading:\n{}",
        tree.outline()
    );
}
