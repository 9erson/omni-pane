//! The whole app as a screen reader is given it (#685): every kind of tab and
//! every overlay, with the sidebars open.

use std::path::Path;

use gpui::{Focusable as _, Role, TestAppContext, WindowHandle};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;
use crate::viewer_a11y_test::settle;

type Window = WindowHandle<gpui_component::Root>;
type Workspace = gpui::Entity<crate::Workspace>;

/// One file for each kind of tab that opens from a file.
const FILES: [&str; 18] = [
    "a.txt",
    "a.py",
    "a.md",
    "a.html",
    "a.json",
    "a.svg",
    "a.png",
    "a.csv",
    "a.docx",
    "a.odt",
    "a.epub",
    "a.pptx",
    "a.wav",
    "a.stl",
    "a.ttf",
    "a.musicxml",
    "a.mkv",
    "a.zip",
];

fn write(name: &str, path: &Path) {
    let text = match name {
        "a.txt" => "hello\n",
        "a.py" => "print(1)\n",
        "a.md" => "# Title\n\n- [ ] task\n",
        "a.html" => "<h1>Title</h1>",
        "a.json" => r#"{"a":1}"#,
        "a.svg" => r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#,
        "a.stl" => crate::media_a11y_test::STL,
        "a.musicxml" => crate::score_test::SCORE,
        "a.mkv" => "not a movie",
        "a.wav" => return crate::tab_toolbar_test::write_wav(path),
        "a.ttf" => {
            let font = omni_core::fonts::fixtures::minimal_ttf("Omni Test");
            return std::fs::write(path, font).unwrap();
        }
        _ => return crate::viewer_a11y_test::write(name, path),
    };
    std::fs::write(path, text).unwrap();
}

/// A window on `name` with the Explorer and Inspector open.
fn open(name: &str, cx: &mut TestAppContext) -> (tempfile::TempDir, Window, Workspace) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    write(name, &path);
    let (window, workspace) = open_workspace(vec![path], cx);
    let sidebars = workspace.read_with(cx, |ws, _| {
        [
            (ws.state.explorer(), Command::Explorer),
            (ws.state.inspector(), Command::Inspector),
        ]
    });
    for (open, command) in sidebars {
        if !open {
            run(window, &workspace, command, cx);
        }
    }
    settle(cx);
    AccessibilityTree::connect(window, cx);
    (dir, window, workspace)
}

fn run(window: Window, workspace: &Workspace, command: Command, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

fn focus_tab(window: Window, workspace: &Workspace, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.activate(ws.state.current(), w, cx))
        })
        .unwrap();
}

/// Reports every problem at once, by surface.
#[derive(Default)]
struct Report(Vec<String>);

impl Report {
    fn check(&mut self, surface: &str, tree: &AccessibilityTree) {
        let checks: [fn(&AccessibilityTree); 3] = [
            AccessibilityTree::assert_actionable_nodes_are_named,
            AccessibilityTree::assert_sibling_controls_are_distinct,
            AccessibilityTree::assert_focus_is_in_the_tree,
        ];
        for check in checks {
            let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(tree)));
            if let Err(panic) = checked {
                let problem = panic.downcast_ref::<String>().cloned();
                self.0
                    .push(format!("{surface}: {}", problem.unwrap_or_default()));
            }
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.0.is_empty(), "\n{}", self.0.join("\n\n"));
        }
    }
}

fn check_files(names: &[&str], cx: &mut TestAppContext) {
    let mut report = Report::default();
    for name in names {
        let (_dir, window, workspace) = open(name, cx);
        focus_tab(window, &workspace, cx);
        report.check(name, &AccessibilityTree::read(window, cx));
    }
}

#[gpui::test]
fn text_and_image_tabs_pass_every_check(cx: &mut TestAppContext) {
    check_files(&FILES[..7], cx);
}

#[gpui::test]
fn document_tabs_pass_every_check(cx: &mut TestAppContext) {
    check_files(&FILES[7..12], cx);
}

#[gpui::test]
fn media_tabs_pass_every_check(cx: &mut TestAppContext) {
    check_files(&FILES[12..], cx);
    if crate::pdf::ensure_engine_for_test().is_ok() {
        check_files(&["a.pdf"], cx);
    }
}

#[gpui::test]
fn tabs_without_a_viewer_file_pass_every_check(cx: &mut TestAppContext) {
    let mut report = Report::default();
    for command in [Command::Terminal, Command::Browser, Command::NewTab] {
        let (_dir, window, workspace) = open("a.txt", cx);
        run(window, &workspace, command, cx);
        settle(cx);
        report.check(
            &format!("{command:?}"),
            &AccessibilityTree::read(window, cx),
        );
    }
    let (dir, window, workspace) = open("a.txt", cx);
    for path in [dir.path().to_owned(), dir.path().join("missing.png")] {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.open_path(path.clone(), false, w, cx))
            })
            .unwrap();
        settle(cx);
        focus_tab(window, &workspace, cx);
        report.check(
            &path.display().to_string(),
            &AccessibilityTree::read(window, cx),
        );
    }
}

#[gpui::test]
fn overlays_pass_every_check(cx: &mut TestAppContext) {
    let mut report = Report::default();
    for (name, command) in [
        ("a.txt", Command::Palette),
        ("a.txt", Command::Settings),
        ("a.txt", Command::Shortcuts),
        ("a.txt", Command::FindAcrossRoots),
        ("a.txt", Command::ShowJobs),
        ("a.txt", Command::CreateArchive),
        ("a.png", Command::Convert),
        ("a.png", Command::EditMetadata),
        ("a.wav", Command::EditAudioMetadata),
    ] {
        let (_dir, window, workspace) = open(name, cx);
        run(window, &workspace, command, cx);
        settle(cx);
        let tree = AccessibilityTree::read(window, cx);
        assert_eq!(tree.all(Role::Dialog).len(), 1, "{command:?}");
        report.check(&format!("{command:?}"), &tree);
    }
}

/// Reading order is the order of the tree, which must match the screen: the
/// title strip, then the Explorer, the panes with their footers, the Inspector.
#[gpui::test]
fn regions_are_read_in_their_visual_order(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.txt", cx);
    run(window, &workspace, Command::SplitRight, cx);
    let tree = AccessibilityTree::read(window, cx);
    let regions: Vec<_> = (tree.all(Role::Region).iter())
        .map(|region| region.name().unwrap())
        .collect();
    assert_eq!(
        regions,
        [
            "Title Strip",
            "Explorer",
            "Pane 1 of 2",
            "Footer",
            "Pane 2 of 2",
            "Footer",
            "Inspector"
        ]
    );
}

#[gpui::test]
fn the_checks_catch_a_repeated_name_and_a_lost_focus(cx: &mut TestAppContext) {
    use gpui::prelude::*;
    struct Broken(gpui::FocusHandle);
    impl gpui::Render for Broken {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let button = |id: &'static str| {
                gpui::div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label("Same")
                    .on_click(|_, _, _| {})
            };
            gpui::div()
                .id("focused-without-a-role")
                .track_focus(&self.0)
                .child(button("one"))
                .child(button("two"))
        }
    }
    let window = cx.add_window(|window, cx| {
        let root = cx.focus_handle();
        root.focus(window, cx);
        Broken(root)
    });
    let tree = AccessibilityTree::connect(window, cx);
    let fails = |check: fn(&AccessibilityTree)| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&tree))).is_err()
    };
    assert!(fails(
        AccessibilityTree::assert_sibling_controls_are_distinct
    ));
    assert!(fails(AccessibilityTree::assert_focus_is_in_the_tree));
}
