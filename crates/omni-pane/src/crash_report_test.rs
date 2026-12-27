//! The crash dialog: what it shows, what each press does, and that nothing is
//! opened before one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{KeyUpEvent, Keystroke, Role, TestAppContext, VisualTestContext};
use omni_core::crash::{CrashKind, CrashReport, CrashStore, Marker, RunId};

use crate::accessibility_tree::{AccessibilityTree, Opened, open_workspace};
use crate::commands::Command;
use crate::external::Opener;

pub(crate) fn report() -> CrashReport {
    CrashReport {
        kind: CrashKind::Panic,
        version: "0.1.0".into(),
        commit: Some("abc1234".into()),
        macos: "15.1.0".into(),
        arch: "aarch64".into(),
        message: Some("called `Option::unwrap()` on a `None` value".into()),
        location: Some("crates/omni-pane/src/a.rs:1:2".into()),
        exception: None,
        symbols: vec!["omni_pane::a::b".into()],
        excerpt: vec!["1970-01-01T00:00:00.000Z info omni_pane::main startup".into()],
    }
}

/// Records what would have gone to the browser.
pub(crate) fn opener(cx: &mut TestAppContext) -> Rc<RefCell<Vec<String>>> {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let record = opened.clone();
    cx.update(|cx| {
        cx.set_global(Opener(Rc::new(move |url| {
            record.borrow_mut().push(url.to_owned())
        })))
    });
    opened
}

fn show(opened: &Opened, cx: &mut TestAppContext) -> AccessibilityTree {
    opened
        .1
        .update(cx, |_, w, cx| {
            opened
                .2
                .update(cx, |ws, cx| ws.show_crash_report(report(), w, cx))
        })
        .unwrap();
    AccessibilityTree::read(opened.1, cx)
}

/// A whole key press: buttons act as the key comes up.
pub(crate) fn key_press(opened: &Opened, cx: &mut TestAppContext, key: &'static str) {
    cx.simulate_keystrokes(opened.1.into(), key);
    VisualTestContext::from_window(opened.1.into(), cx).simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
    cx.run_until_parked();
}

/// Tab to the control named `name` and press `key` on it.
pub(crate) fn press(
    opened: &Opened,
    cx: &mut TestAppContext,
    name: &str,
    key: &'static str,
) -> AccessibilityTree {
    for _ in 0..60 {
        cx.simulate_keystrokes(opened.1.into(), "tab");
        let tree = AccessibilityTree::read(opened.1, cx);
        if tree
            .focused()
            .and_then(|node| node.name())
            .is_some_and(|focused| focused == name)
        {
            key_press(opened, cx, key);
            return AccessibilityTree::read(opened.1, cx);
        }
    }
    panic!("the keyboard never reaches {name}");
}

fn workspace(cx: &mut TestAppContext) -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![], cx);
    AccessibilityTree::connect(window, cx);
    (dir, window, workspace)
}

const TITLE: &str = "Omni Pane quit unexpectedly";

fn shown(tree: &AccessibilityTree) -> String {
    let preview = tree.node(Role::Document, "Crash report");
    preview.property("value").as_str().unwrap().to_owned()
}

#[gpui::test]
fn the_dialog_shows_the_report_and_only_a_press_opens_it(cx: &mut TestAppContext) {
    let opened_urls = opener(cx);
    let window = workspace(cx);
    let tree = show(&window, cx);
    tree.within(Role::Dialog, TITLE)
        .assert_actionable_nodes_are_named();
    let draft = report().draft(true);
    assert_eq!(
        shown(&tree),
        format!("Title: {}\n\n{}", draft.title, draft.body)
    );
    assert!(opened_urls.borrow().is_empty());

    press(&window, cx, "Copy Report", "enter");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, Some(shown(&tree)));
    assert!(opened_urls.borrow().is_empty());

    press(&window, cx, "Open GitHub Draft", "enter");
    assert_eq!(*opened_urls.borrow(), [draft.url]);
}

#[gpui::test]
fn the_switch_takes_the_excerpt_out_of_what_is_shared(cx: &mut TestAppContext) {
    let opened_urls = opener(cx);
    let window = workspace(cx);
    assert!(shown(&show(&window, cx)).contains("Log excerpt"));
    let tree = press(&window, cx, "Include log excerpt", "space");
    assert!(!shown(&tree).contains("Log excerpt"));
    press(&window, cx, "Open GitHub Draft", "enter");
    assert_eq!(*opened_urls.borrow(), [report().draft(false).url]);
}

#[gpui::test]
fn report_last_crash_reopens_the_dialog_while_a_record_exists(cx: &mut TestAppContext) {
    let window = workspace(cx);
    let run = |cx: &mut TestAppContext| {
        window
            .1
            .update(cx, |_, w, cx| {
                window
                    .2
                    .update(cx, |ws, cx| ws.run(Command::ReportLastCrash, w, cx))
            })
            .unwrap();
        AccessibilityTree::read(window.1, cx)
    };
    let offered = |cx: &mut TestAppContext| {
        window
            .1
            .update(cx, |_, w, cx| {
                window
                    .2
                    .read(cx)
                    .command_gate(w, cx)
                    .allows(&Command::ReportLastCrash)
            })
            .unwrap()
    };
    assert!(!offered(cx));
    assert!(run(cx).find(Role::Dialog, TITLE).is_none());

    let store = crate::crash_report::store();
    std::fs::create_dir_all(store.last_path().parent().unwrap()).unwrap();
    std::fs::write(store.last_path(), serde_json::to_vec(&report()).unwrap()).unwrap();
    assert!(offered(cx));
    let tree = run(cx);
    assert_eq!(
        shown(&tree).lines().next().unwrap(),
        format!("Title: {}", report().draft(true).title)
    );
    press(&window, cx, "Dismiss", "enter");
    assert!(run(cx).find(Role::Dialog, TITLE).is_some());
}

#[gpui::test]
fn dismiss_and_escape_close_it_without_opening_anything(cx: &mut TestAppContext) {
    let opened_urls = opener(cx);
    let window = workspace(cx);
    show(&window, cx);
    let tree = press(&window, cx, "Dismiss", "enter");
    assert!(tree.find(Role::Dialog, TITLE).is_none());
    show(&window, cx);
    cx.simulate_keystrokes(window.1.into(), "escape");
    let tree = AccessibilityTree::read(window.1, cx);
    assert!(tree.find(Role::Dialog, TITLE).is_none());
    assert!(opened_urls.borrow().is_empty());
}

#[gpui::test]
fn a_report_found_at_launch_waits_for_the_open_dialog(cx: &mut TestAppContext) {
    let window = workspace(cx);
    window
        .1
        .update(cx, |_, w, cx| {
            window.2.update(cx, |ws, cx| {
                ws.run(Command::Settings, w, cx);
                ws.offer_crash_report(report(), w, cx);
            })
        })
        .unwrap();
    let tree = AccessibilityTree::read(window.1, cx);
    assert!(tree.find(Role::Dialog, "Settings").is_some());
    assert!(tree.find(Role::Dialog, TITLE).is_none());
    cx.simulate_keystrokes(window.1.into(), "escape");
    let tree = AccessibilityTree::read(window.1, cx);
    assert!(
        tree.find(Role::Dialog, TITLE).is_some(),
        "{}",
        tree.outline()
    );
}

#[gpui::test]
fn the_marker_outlasts_every_other_quit_observer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let store = CrashStore::new(dir.path());
    let marker = Marker {
        pid: 1,
        started_ms: 1,
        version: "0.1.0".into(),
        commit: None,
        macos: "15.0.0".into(),
        arch: "aarch64".into(),
    };
    store.write_marker(&marker).unwrap();
    let file = dir.path().join("1-1.marker");
    let marked_while_saving = Rc::new(Cell::new(false));
    cx.update(|cx| {
        crate::crash_report::remove_on_quit(store, marker.run(), cx);
        // Registered later, as each window's save on quit is.
        let (seen, file) = (marked_while_saving.clone(), file.clone());
        cx.on_app_quit(move |_| {
            seen.set(file.exists());
            async {}
        })
        .detach();
        cx.shutdown();
    });
    assert!(marked_while_saving.get());
    assert!(!file.exists());
}

#[test]
fn a_process_id_reused_after_the_run_began_is_not_that_run() {
    let mut other = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let run = |started_ms| RunId {
        pid: other.id(),
        started_ms,
    };
    let reused = crate::crash_report::alive(run(1));
    let own = crate::crash_report::alive(run(u64::MAX));
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(!reused);
    assert!(own);
}
