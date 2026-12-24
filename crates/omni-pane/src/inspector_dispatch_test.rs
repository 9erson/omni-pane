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
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("omni-inspector-{}-{seq}", std::process::id()));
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

#[gpui::test]
fn quick_actions_dispatch_on_inspected_override_not_active_tab(cx: &mut TestAppContext) {
    let (window, active_path, workspace) = text_workspace(cx);
    cx.run_until_parked();

    let override_path = active_path.parent().unwrap().join("other-inspected.txt");
    std::fs::write(&override_path, b"override content\n").unwrap();
    let override_path = override_path.canonicalize().unwrap();

    // Bind the Inspector override to `override_path` while `active_path` stays active.
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.bind_inspected(override_path.clone(), cx);
        });
    });

    // 1. Show in Finder receives exactly the override path, never the active tab's.
    crate::finder_reveal::begin_reveal_capture();
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run_with_targets(
                    Command::ShowInFinder,
                    Some(vec![override_path.clone()]),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    let revealed = crate::finder_reveal::take_reveal_capture();
    assert_eq!(revealed, vec![override_path.clone()]);
    assert!(!revealed.contains(&active_path));

    // 2. Quick Look receives exactly the override path, never the active tab's.
    crate::files::QUICK_LOOKED.with_borrow_mut(|log| log.clear());
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run_with_targets(
                    Command::QuickLook,
                    Some(vec![override_path.clone()]),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    let quick_looked = crate::files::QUICK_LOOKED.with_borrow(|log| log.clone());
    assert_eq!(quick_looked, vec![override_path.clone()]);

    // 3. Trash prompts before deleting; cancelling leaves the file intact.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run_with_targets(
                    Command::DeleteFile,
                    Some(vec![override_path.clone()]),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    assert!(
        override_path.exists(),
        "nothing is deleted before confirmation"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(
        override_path.exists(),
        "cancelling Trash keeps the inspected file"
    );
    assert!(active_path.exists(), "active tab file untouched");

    // 4. Confirming Trash moves the inspected override file, leaving active_path untouched.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run_with_targets(
                    Command::DeleteFile,
                    Some(vec![override_path.clone()]),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.simulate_prompt_answer("Move to Trash");
    cx.run_until_parked();
    assert!(
        !override_path.exists(),
        "confirmed Trash removes the inspected override"
    );
    assert!(active_path.exists(), "active tab file remains untouched");
}

#[gpui::test]
fn pinned_inspected_target_survives_tab_activation_and_keeps_history(cx: &mut TestAppContext) {
    let (window, active_path, workspace) = text_workspace(cx);
    cx.run_until_parked();

    let other = active_path.parent().unwrap().join("pinned-target.txt");
    std::fs::write(&other, b"pinned\n").unwrap();
    let other = other.canonicalize().unwrap();

    // Bind and pin `other`.
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.bind_inspected(other.clone(), cx);
            assert!(workspace.toggle_inspected_pin(cx));
        });
    });

    // Opening a new tab activates it, but the pinned target stays bound.
    run_as_button_does(&window, &workspace, cx, Command::NewTab);
    cx.run_until_parked();
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.inspected(), Some(other.as_path()));
        assert!(ws.inspected_state().is_pinned());
        assert_eq!(ws.inspected_state().history(), &[other.clone()]);
    });

    // Unpinning and activating another tab clears the override while keeping history.
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            assert!(!workspace.toggle_inspected_pin(cx));
        });
    });
    run_as_button_does(&window, &workspace, cx, Command::NewTab);
    cx.run_until_parked();
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert_eq!(ws.inspected(), None);
        assert_eq!(ws.inspected_state().history(), &[other.clone()]);
    });
}

#[gpui::test]
fn click_to_copy_metadata_writes_full_value_and_toast_but_skips_notice_and_heading(
    cx: &mut TestAppContext,
) {
    let (_window, _path, workspace) = text_workspace(cx);
    cx.run_until_parked();

    let long_path = "/Users/example/very/long/path/that/will/truncate/in/sidebar/document.rs";
    let copied = cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.copy_inspector_metadata("Path", long_path, cx)
        })
    });
    assert!(copied, "standard metadata row must be copyable");
    let clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(clip, long_path, "copies full untruncated text");
    let has_toast = cx.update(|cx| {
        workspace
            .read(cx)
            .toasts
            .toasts()
            .iter()
            .any(|t| t.text == "Path copied")
    });
    assert!(has_toast, "raises confirmation pill");

    // Heading and failure-notice rows copy nothing and raise no toast.
    let (heading_copied, notice_copied) = cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            let h = workspace.copy_inspector_metadata("3 items selected", "", cx);
            let n = workspace.copy_inspector_metadata(
                crate::inspector::UNREADABLE_METADATA_LABEL,
                "2",
                cx,
            );
            (h, n)
        })
    });
    assert!(!heading_copied);
    assert!(!notice_copied);
    let clip_after = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(
        clip_after, long_path,
        "clipboard unchanged by non-copyable rows"
    );
}

#[gpui::test]
fn outline_jump_activates_split_tab_and_lands_cursor_on_symbol(cx: &mut TestAppContext) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "omni-inspector-outline-{}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let rs_path = dir.join("lib.rs");
    let source = "struct First;\n\npub fn target_fn() {}\n";
    std::fs::write(&rs_path, source).unwrap();
    let rs_path = rs_path.canonicalize().unwrap();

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
                vec![rs_path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);

    let (rs_tab, rs_doc, rs_rev, target_offset) = cx.update(|cx| {
        workspace.update(cx, |workspace, _| {
            let tab = workspace.state.current();
            let doc = match &workspace.state.tabs()[&tab].resource {
                omni_core::Resource::Editor(id) => *id,
                other => panic!("expected editor tab, got {other:?}"),
            };
            let buf = workspace.buffers.get(doc).unwrap();
            let outline = workspace.source_info.outline("rust", buf.text());
            let entry = outline
                .entries
                .iter()
                .find(|e| e.label == "pub target_fn")
                .expect("target_fn in outline");
            (tab, doc, buf.revision(), entry.byte_offset)
        })
    });

    // Split right so focus moves to a different pane and tab.
    run_as_button_does(&window, &workspace, cx, Command::SplitRight);
    cx.run_until_parked();
    let current_after_split = cx.update(|cx| workspace.read(cx).state.current());
    assert_ne!(current_after_split, rs_tab, "split focused the new pane");

    // Clicking the outline entry activates `rs_tab` across the split and lands cursor on line 3.
    let jumped = window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.jump_to_editor_outline(rs_tab, rs_doc, rs_rev, target_offset, window, cx)
            })
        })
        .unwrap();
    assert!(jumped);
    cx.run_until_parked();

    let (active_tab, cursor_line) = cx.update(|cx| {
        let ws = workspace.read(cx);
        let tab = ws.state.current();
        let line = ws
            .views
            .get(&tab)
            .and_then(|v| v.as_editor())
            .map(|input| input.read(cx).cursor_position().line)
            .unwrap();
        (tab, line)
    });
    assert_eq!(active_tab, rs_tab, "outline jump activated the source tab");
    assert_eq!(
        cursor_line, 2,
        "0-based line 2 == 1-based line 3 (pub fn target_fn)"
    );
}
