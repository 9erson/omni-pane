//! What a screen reader finds in the Inspector, the footer, job surfaces and
//! toasts.

use gpui::{AccessibleAction, AppContext as _, Role, TestAppContext};
use omni_core::jobs::{ConcurrencyClass, Job, JobKind};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;
use crate::jobs::JobManager;

type Opened = (
    tempfile::TempDir,
    gpui::WindowHandle<gpui_component::Root>,
    gpui::Entity<crate::Workspace>,
);

fn open(cx: &mut TestAppContext) -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("a.txt");
    std::fs::write(&path, "hello\n").unwrap();
    let (window, workspace) = open_workspace(vec![path], cx);
    (dir, window, workspace)
}

fn update(
    opened: &Opened,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut crate::Workspace, &mut gpui::Window, &mut gpui::Context<crate::Workspace>),
) -> AccessibilityTree {
    opened
        .1
        .update(cx, |_, w, cx| opened.2.update(cx, |ws, cx| f(ws, w, cx)))
        .unwrap();
    AccessibilityTree::read(opened.1, cx)
}

fn announcements(tree: &AccessibilityTree) -> Vec<String> {
    tree.all(Role::Status)
        .iter()
        .filter_map(|node| node.property("value").as_str())
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

#[gpui::test]
fn inspector_sections_are_headings_and_copyable_rows_say_so(cx: &mut TestAppContext) {
    let opened = open(cx);
    AccessibilityTree::connect(opened.1, cx);
    let tree = update(&opened, cx, |ws, w, cx| {
        if !ws.state.inspector() {
            ws.run(Command::Inspector, w, cx);
        }
    });
    let inspector = tree.within(Role::Region, "Inspector");
    for section in ["Preview", "Metadata"] {
        let heading = inspector.node(Role::Heading, section);
        assert_eq!(heading.property("expanded"), true);
        assert!(heading.offers(AccessibleAction::Click));
    }
    let copyable: Vec<_> = inspector
        .all(Role::Button)
        .iter()
        .filter_map(|node| node.name())
        .filter(|name| name.ends_with(", copyable"))
        .collect();
    assert!(
        copyable.iter().any(|name| name.starts_with("Name: ")
            || name.starts_with("Path: ")
            || name.starts_with("Size: ")),
        "{}",
        inspector.outline()
    );
    for name in ["Finder", "Quick Look", "Trash"] {
        inspector.node(Role::Button, name);
    }
    inspector.node(Role::Button, "Rename");
    assert!(
        inspector
            .all(Role::Heading)
            .iter()
            .all(|node| node.name().as_deref() != Some("Transforms")),
        "Transforms section must be gone from the Inspector:\n{}",
        inspector.outline()
    );
    assert!(
        inspector
            .all(Role::Button)
            .iter()
            .all(|node| node.name().as_deref() != Some("Edit…")),
        "Edit Metadata button must be gone from the Inspector:\n{}",
        inspector.outline()
    );
    inspector.assert_actionable_nodes_are_named();
}

#[gpui::test]
fn image_inspector_omits_file_changing_actions_except_keywords_and_trash(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("geotagged.jpg");
    std::fs::write(
        &path,
        include_bytes!("../../omni-core/tests/fixtures/geotagged.jpg"),
    )
    .unwrap();
    cx.executor().allow_parking();
    let (window, workspace) = open_workspace(vec![path], cx);
    AccessibilityTree::connect(window, cx);
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let tree = update(&(dir, window, workspace), cx, |ws, w, cx| {
        if !ws.state.inspector() {
            ws.run(Command::Inspector, w, cx);
        }
    });
    let inspector = tree.within(Role::Region, "Inspector");
    assert!(
        inspector
            .all(Role::Heading)
            .iter()
            .all(|node| node.name().as_deref() != Some("Transforms")),
        "{}",
        inspector.outline()
    );
    for forbidden in ["Edit…", "Remove Location Info…"] {
        assert!(
            inspector
                .all(Role::Button)
                .iter()
                .all(|node| node.name().as_deref() != Some(forbidden)),
            "{forbidden} must not appear in the Inspector:\n{}",
            inspector.outline()
        );
    }
    inspector.node(Role::Button, "Trash");
}

#[gpui::test]
fn a_footer_reads_as_static_text(cx: &mut TestAppContext) {
    let opened = open(cx);
    let tree = AccessibilityTree::connect(opened.1, cx);
    let footer = tree.within(Role::Region, "Footer");
    let text: Vec<_> = footer
        .all(Role::Label)
        .iter()
        .filter_map(|node| node.name())
        .collect();
    assert!(!text.is_empty(), "{}", footer.outline());
    assert!(footer.all(Role::Status).is_empty());
}

#[gpui::test]
fn toasts_are_announced_without_moving_focus(cx: &mut TestAppContext) {
    let opened = open(cx);
    let before = AccessibilityTree::connect(opened.1, cx)
        .focused()
        .map(|node| node.name());
    let tree = update(&opened, cx, |ws, _, cx| {
        ws.report_toast("Saved a copy", cx);
        ws.report_toast_action(
            "Moved a.txt to Trash",
            "Undo",
            omni_core::ToastAction::Undo(1),
            60_000,
            cx,
        );
    });
    assert_eq!(
        announcements(&tree),
        ["Saved a copy", "Moved a.txt to Trash"]
    );
    assert!(
        // The toolbar has an Undo of its own.
        tree.all(Role::Button)
            .iter()
            .any(|button| button.name().as_deref() == Some("Undo")
                && button.offers(AccessibleAction::Click))
    );
    assert_eq!(tree.focused().map(|node| node.name()), before);
}

#[gpui::test]
fn jobs_are_announced_at_start_and_finish_and_name_their_controls(cx: &mut TestAppContext) {
    let opened = open(cx);
    AccessibilityTree::connect(opened.1, cx);
    let run = cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            let job = Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                "Convert a.txt",
                vec![opened.0.path().join("a.txt")],
                |ctx, _| {
                    ctx.skip("already converted");
                    Ok(())
                },
            );
            jobs.start_held(job, cx)
        })
    });
    let id = run.id();
    let tree = AccessibilityTree::read(opened.1, cx);
    assert_eq!(announcements(&tree), ["Convert a.txt started"]);
    let pill = tree
        .all(Role::Button)
        .into_iter()
        .filter_map(|node| node.name())
        .find(|name| name.ends_with(", 1 active job"));
    assert!(pill.is_some(), "{}", tree.outline());
    tree.node(Role::Button, "Cancel");

    let tree = update(&opened, cx, |ws, w, cx| ws.run(Command::ShowJobs, w, cx));
    let card = tree.within(Role::Group, "Convert a.txt, Running");
    card.node(Role::Button, "Cancel");
    card.node(Role::ProgressIndicator, "Convert a.txt");
    card.assert_actionable_nodes_are_named();

    let report = run.run();
    cx.update(|cx| JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(id, report, cx)));
    let tree = AccessibilityTree::read(opened.1, cx);
    assert_eq!(announcements(&tree), ["Convert a.txt finished"]);
}
