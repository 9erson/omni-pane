//! Windowed Inspector tests (issue #255): the Transforms section dispatches
//! through the workspace's unified command runner (single-undo buffer edit,
//! ⌘K-identical MRU), and section collapse state is runtime-only per window
//! — default expanded, toggling never touches persistence.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::inspector::{InspectorSection, inspector_transforms};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn take_workspace(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

/// A windowed workspace opened on an unsorted plain-text file, Inspector on.
fn text_workspace(
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, PathBuf, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!("omni-inspector-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.txt");
    std::fs::write(&path, b"banana\napple\nbanana\n").unwrap();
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
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.state.set_inspector(true);
            cx.notify();
        });
    });
    (window, path, workspace)
}

fn editor_buffer(workspace: &Entity<Workspace>, cx: &mut gpui::App) -> String {
    workspace.update(cx, |workspace, cx| {
        let current = workspace.state.current();
        let doc = match &workspace.state.tabs()[&current].resource {
            omni_core::Resource::Editor(id) => *id,
            other => panic!("expected an editor tab, got {other:?}"),
        };
        workspace
            .views
            .get(&current)
            .and_then(|v| v.as_editor())
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| {
                workspace
                    .buffers
                    .get(doc)
                    .map(|b| b.text().to_string())
                    .unwrap_or_default()
            })
    })
}

/// Dispatch a command the same way an Inspector Transforms button does:
/// through the workspace's unified `run`.
fn run_as_button_does(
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
fn transforms_dispatch_through_the_unified_runner_with_single_undo(cx: &mut TestAppContext) {
    let (window, _path, workspace) = text_workspace(cx);
    cx.run_until_parked();

    // The active tab is a text editor: the descriptor offers exactly the
    // 8 text transforms and four export choices.
    let labels = cx.update(|cx| {
        workspace.update(cx, |workspace, _cx| {
            let current = workspace.state.current();
            let tab = workspace.state.tab(current);
            let (sniffed, pathed) = match tab.map(|t| &t.resource) {
                Some(omni_core::Resource::Editor(doc)) => workspace.json_gate_languages(*doc),
                _ => (String::new(), String::new()),
            };
            inspector_transforms(tab, Some(sniffed.as_str()), Some(pathed.as_str()), None)
                .into_iter()
                .map(|(label, _)| label.to_owned())
                .collect::<Vec<_>>()
        })
    });
    assert_eq!(labels.len(), 12, "text editor transforms: {labels:?}");

    // Dispatching Sort Lines sorts the buffer and records the same MRU
    // entry ⌘K would.
    run_as_button_does(&window, &workspace, cx, Command::SortLines);
    cx.run_until_parked();
    let buffer = cx.update(|cx| editor_buffer(&workspace, cx));
    assert_eq!(buffer, "apple\nbanana\nbanana\n");
    let rank = cx
        .update(|cx| workspace.update(cx, |workspace, _| workspace.command_mru.rank("Sort Lines")));
    assert_eq!(rank, Some(0), "MRU identical to ⌘K");

    // One undo step reverts the whole transform (single-undo semantics).
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.route_editor_history(false, window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let buffer = cx.update(|cx| editor_buffer(&workspace, cx));
    assert_eq!(buffer, "banana\napple\nbanana\n");
}

#[gpui::test]
fn sections_default_expanded_and_collapse_only_in_memory(cx: &mut TestAppContext) {
    let (_window, _path, workspace) = text_workspace(cx);
    cx.run_until_parked();

    let (default_all_expanded, transforms_after_toggle) = cx.update(|cx| {
        workspace.update(cx, |workspace, _| {
            let sections = workspace.inspector_sections();
            let expanded = sections.preview && sections.transforms && sections.metadata;
            (
                expanded,
                workspace.toggle_inspector_section(InspectorSection::Transforms),
            )
        })
    });
    assert!(default_all_expanded, "all sections default expanded");
    assert!(
        !transforms_after_toggle,
        "Transforms collapsed after toggle"
    );

    // Collapse state is runtime-only: a fresh snapshot (what any new window
    // starts from — nothing was persisted) is fully expanded again.
    let fresh = crate::inspector::InspectorSections::default();
    assert!(fresh.preview && fresh.transforms && fresh.metadata);
}
