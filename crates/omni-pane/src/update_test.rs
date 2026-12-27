//! Update checks in the window: what each result says, and that only a press
//! opens anything. The fetcher is a fixture; no test reaches the network.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, Opened, open_workspace};
use crate::commands::Command;
use crate::crash_report_test::{opener, press};
use crate::update::Fetcher;
use omni_core::update::UpdateState;

pub(crate) const DOWNLOAD: &str =
    "https://github.com/9erson/omni-pane/releases/download/v9.0.0/OmniPane-9.0.0-macos-arm64.zip";

pub(crate) fn newer_release() -> Vec<u8> {
    serde_json::json!({
        "tag_name": "v9.0.0",
        "body": "Notes for nine",
        "assets": [{
            "name": "OmniPane-9.0.0-macos-arm64.zip",
            "browser_download_url": DOWNLOAD,
        }],
    })
    .to_string()
    .into_bytes()
}

/// Answer every check with `body` and count them.
pub(crate) fn fetcher(cx: &mut TestAppContext, body: Option<Vec<u8>>) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let asked = count.clone();
    cx.update(|cx| {
        cx.set_global(Fetcher(Arc::new(move || {
            asked.fetch_add(1, Ordering::SeqCst);
            body.clone()
        })))
    });
    count
}

fn workspace(cx: &mut TestAppContext) -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![], cx);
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

const TITLE: &str = "Software Update";

fn says(tree: &AccessibilityTree, text: &str) -> bool {
    tree.within(Role::Dialog, TITLE).text().contains(text)
}

#[gpui::test]
fn a_manual_check_says_up_to_date_or_that_it_could_not_check(cx: &mut TestAppContext) {
    let current = serde_json::json!({ "tag_name": "v0.0.1" })
        .to_string()
        .into_bytes();
    for (body, expected) in [
        (Some(current), "is up to date"),
        (None, "Could not check for updates"),
        (Some(b"<html>".to_vec()), "Could not check for updates"),
    ] {
        let asked = fetcher(cx, body);
        let window = workspace(cx);
        let tree = run(&window, cx, Command::CheckForUpdates);
        assert!(says(&tree, expected), "{expected}: {}", tree.outline());
        assert!(tree.find(Role::Button, "Download").is_none());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }
}

#[gpui::test]
fn an_available_update_shows_its_notes_and_opens_only_on_download(cx: &mut TestAppContext) {
    let opened_urls = opener(cx);
    fetcher(cx, Some(newer_release()));
    let window = workspace(cx);
    let tree = run(&window, cx, Command::CheckForUpdates);
    assert!(
        says(&tree, "Omni Pane 9.0.0 is available"),
        "{}",
        tree.outline()
    );
    let notes = tree.node(Role::Document, "Release notes");
    assert_eq!(notes.property("value"), "Notes for nine");
    tree.node(Role::Button, "Later");
    assert!(opened_urls.borrow().is_empty());

    let tree = press(&window, cx, "Download", "enter");
    assert_eq!(*opened_urls.borrow(), [DOWNLOAD]);
    assert!(says(&tree, "Open Anyway"), "{}", tree.outline());

    let tree = press(&window, cx, "Close", "enter");
    assert!(tree.find(Role::Dialog, TITLE).is_none());
    // Settings shows the result without asking again.
    let tree = run(&window, cx, Command::Settings);
    let settings = tree.within(Role::Dialog, "Settings");
    settings.node(Role::Button, "Check Now");
    settings.node(Role::Button, "View Release Notes");
    settings.node(Role::Button, "Download");
    assert!(settings.text().contains("Omni Pane 9.0.0 is available"));
}

fn automatic(window: &Opened, cx: &mut TestAppContext) -> AccessibilityTree {
    cx.update(crate::update::tick);
    AccessibilityTree::read(window.1, cx)
}

fn toasts(window: &Opened, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        window
            .2
            .read(cx)
            .toasts
            .toasts()
            .iter()
            .map(|toast| toast.text.clone())
            .collect()
    })
}

/// A day later, as far as the gate can tell.
fn next_day(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let status = crate::update::status(cx);
        status.saved.last_check_ms = Some(0);
        status.saved.save(&crate::update::state_file()).unwrap();
    });
}

#[gpui::test]
fn an_offline_automatic_check_is_silent_and_waits_a_day(cx: &mut TestAppContext) {
    let asked = fetcher(cx, None);
    let window = workspace(cx);
    let tree = automatic(&window, cx);
    assert!(tree.find(Role::Dialog, TITLE).is_none());
    assert!(toasts(&window, cx).is_empty());
    automatic(&window, cx);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    cx.update(|cx| {
        assert_eq!(crate::update::status(cx).saved.last_result, None);
    });
}

#[gpui::test]
fn a_new_version_is_announced_once_and_the_toast_opens_it(cx: &mut TestAppContext) {
    let asked = fetcher(cx, Some(newer_release()));
    let window = workspace(cx);
    let tree = automatic(&window, cx);
    assert!(
        tree.find(Role::Dialog, TITLE).is_none(),
        "nothing is taken over"
    );
    assert_eq!(toasts(&window, cx), ["Omni Pane 9.0.0 is available"]);

    let id = cx.update(|cx| window.2.read(cx).toasts.toasts()[0].id);
    window
        .1
        .update(cx, |_, w, cx| {
            window.2.update(cx, |ws, cx| ws.run_toast_action(id, w, cx))
        })
        .unwrap();
    let tree = AccessibilityTree::read(window.1, cx);
    assert!(says(&tree, "Omni Pane 9.0.0 is available"));

    next_day(cx);
    automatic(&window, cx);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(toasts(&window, cx).is_empty());
}

#[gpui::test]
fn switched_off_the_app_asks_nothing_on_its_own(cx: &mut TestAppContext) {
    let asked = fetcher(cx, Some(newer_release()));
    let window = workspace(cx);
    cx.update(|cx| {
        cx.global_mut::<crate::Preferences>().0.check_for_updates = false;
    });
    automatic(&window, cx);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    // A manual check still works.
    let tree = run(&window, cx, Command::CheckForUpdates);
    assert!(says(&tree, "Omni Pane 9.0.0 is available"));
    tree.node(Role::Button, "Later");
}

/// Another running copy writes `change` to the shared state file.
fn another_copy(cx: &mut TestAppContext, change: impl FnOnce(&mut UpdateState)) {
    cx.update(|cx| {
        let mut state = crate::update::status(cx).saved.clone();
        change(&mut state);
        state.save(&crate::update::state_file()).unwrap();
    });
}

#[gpui::test]
fn another_copys_check_and_announcement_count_here(cx: &mut TestAppContext) {
    let asked = fetcher(cx, Some(newer_release()));
    let window = workspace(cx);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    another_copy(cx, |state| state.last_check_ms = Some(now));
    cx.update(|cx| crate::update::status(cx).saved.last_check_ms = None);
    automatic(&window, cx);
    assert_eq!(asked.load(Ordering::SeqCst), 0, "the other copy just asked");

    next_day(cx);
    another_copy(cx, |state| state.last_notified = Some("9.0.0".into()));
    cx.update(|cx| crate::update::status(cx).saved.last_notified = None);
    automatic(&window, cx);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(toasts(&window, cx).is_empty(), "the other copy said so");
}
