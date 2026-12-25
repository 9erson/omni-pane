//! What a screen reader is given for the audio, video, score, 3D, terminal and
//! browser tabs (#684).

use gpui::{AccessibleAction, Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, ViewerCommand};

type Window = gpui::WindowHandle<gpui_component::Root>;
type Workspace = gpui::Entity<crate::Workspace>;

pub(crate) const STL: &str = "solid a\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid a\n";

fn open(name: &str, cx: &mut TestAppContext) -> (tempfile::TempDir, Window, Workspace) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    match name.rsplit('.').next().unwrap() {
        "wav" => crate::tab_toolbar_test::write_wav(&path),
        "musicxml" => std::fs::write(&path, crate::score_test::SCORE).unwrap(),
        "stl" => std::fs::write(&path, STL).unwrap(),
        _ => std::fs::write(&path, b"not a movie").unwrap(),
    }
    let (window, workspace) = open_workspace(vec![path], cx);
    settle(cx);
    (dir, window, workspace)
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    cx.run_until_parked();
}

fn run(window: Window, workspace: &Workspace, command: Command, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    settle(cx);
}

fn pane(tree: &AccessibilityTree) -> AccessibilityTree {
    tree.within(Role::Region, "Pane")
}

fn button_names(tree: &AccessibilityTree) -> Vec<String> {
    tree.all(Role::Button)
        .iter()
        .filter_map(|button| button.name())
        .collect()
}

#[gpui::test]
fn audio_transport_and_timeline_are_reachable_without_a_pointer(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.wav", cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Group, "a.wav, audio");
    let names = button_names(&tree);
    for name in [
        "Play",
        "Playback Speed 1×",
        "Volume 100%",
        "Set A",
        "Add marker",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    let position = tree.node(Role::Slider, "Playback position");
    assert_eq!(position.property("value"), "0 seconds of 0 seconds");
    for action in [
        AccessibleAction::Increment,
        AccessibleAction::Decrement,
        AccessibleAction::SetValue,
    ] {
        assert!(position.offers(action), "{action:?}");
    }
    // Time moves without being announced.
    assert!(tree.all(Role::Status).is_empty(), "{}", tree.outline());
    pane(&tree).assert_actionable_nodes_are_named();

    run(
        window,
        &workspace,
        Command::Viewer(ViewerCommand::Audio(AudioCommand::ToggleEdit)),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    tree.node(Role::Slider, "Waveform timeline");
    pane(&tree).assert_actionable_nodes_are_named();
    for step in [
        AudioCommand::GoToStart,
        AudioCommand::SetSelectionStart,
        AudioCommand::GoToEnd,
        AudioCommand::SetSelectionEnd,
    ] {
        run(
            window,
            &workspace,
            Command::Viewer(ViewerCommand::Audio(step)),
            cx,
        );
    }
    let tree = AccessibilityTree::read(window, cx);
    assert!(
        tree.all(Role::Group).iter().any(|group| group
            .name()
            .unwrap_or_default()
            .starts_with("Selection start 0 seconds, end")),
        "{}",
        tree.outline()
    );
}

#[gpui::test]
fn score_controls_are_named_with_their_states(cx: &mut TestAppContext) {
    if !crate::score_test::engine() {
        return;
    }
    let (_dir, window, _) = open("a.musicxml", cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Group, "a.musicxml, score");
    let names = button_names(&tree);
    for name in [
        "Previous Page",
        "Next Page",
        "Zoom Out",
        "Zoom In",
        "Fit Width",
        "Fit Page",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    assert!(
        names.iter().any(|name| name.starts_with("Go to Measure")),
        "{names:?}"
    );
    for name in [
        "Play/Pause",
        "Slow Down",
        "Speed Up",
        "Loop to This Measure",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    let count_in = tree.node(Role::Button, "Count In One Bar");
    assert_eq!(count_in.property("toggled"), "False");
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn a_3d_model_reads_its_renderer_and_status(cx: &mut TestAppContext) {
    let (_dir, window, _) = open("a.stl", cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Group, "a.stl, 3D model, read-only");
    assert!(
        tree.all(Role::Label)
            .iter()
            .any(|label| !label.name().unwrap_or_default().is_empty()),
        "{}",
        tree.outline()
    );
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn an_unsupported_video_is_read_in_full(cx: &mut TestAppContext) {
    let (_dir, window, _) = open("a.mkv", cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Group, "a.mkv, video");
    tree.node(
        Role::Label,
        "MKV containers can't be played by the native player. Use Open With… to hand the file to a player that can.",
    );
    tree.node(Role::Button, "Convert to MP4…");
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn the_terminal_and_browser_are_named(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.txt", cx);
    run(window, &workspace, Command::Terminal, cx);
    let tree = AccessibilityTree::connect(window, cx);
    assert!(
        tree.all(Role::Terminal)
            .iter()
            .any(|terminal| terminal.name().unwrap().ends_with(", terminal")),
        "{}",
        tree.outline()
    );
    run(window, &workspace, Command::Browser, cx);
    let tree = AccessibilityTree::read(window, cx);
    tree.node(Role::Group, "Browser");
    tree.node(Role::TextInput, "Address");
    for name in ["Back", "Forward", "Reload"] {
        tree.node(Role::Button, name);
    }
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn a_terminal_announces_that_its_process_ended(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.txt", cx);
    run(window, &workspace, Command::Terminal, cx);
    AccessibilityTree::connect(window, cx);
    let ended = |cx: &mut TestAppContext| {
        let tree = AccessibilityTree::read(window, cx);
        let said = tree.all(Role::Status).iter().any(|status| {
            let name = status.name().unwrap_or_default();
            name.to_lowercase().contains("exited") || name.contains("ended")
        });
        said.then(|| tree.node(Role::Button, "Restart").name())
    };
    assert_eq!(ended(cx), None);
    window
        .update(cx, |_, _, cx| {
            match workspace.read(cx).active_view().unwrap() {
                crate::tab_view::TabView::Terminal(terminal) => {
                    terminal.read(cx).write_for_test("exit\n")
                }
                _ => panic!("no terminal"),
            }
        })
        .unwrap();
    for _ in 0..40 {
        settle(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        if ended(cx).is_some() {
            return;
        }
    }
    panic!("{}", AccessibilityTree::read(window, cx).outline());
}
