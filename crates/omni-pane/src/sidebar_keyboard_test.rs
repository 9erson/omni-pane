//! Windowed GPUI tests for Explorer sidebar keyboard tree navigation (#229):
//! - Plain arrow steps across mixed text and media files emit a
//!   `SidebarPreview` per newly selected file through #228's
//!   non-focus-stealing seam while keyboard focus stays in the Explorer.
//! - Stepping onto a folder selects it without previewing, navigating or
//!   altering expansion.
//! - Enter on a file promotes it permanently (`SidebarOpen`); Enter on a
//!   folder toggles expansion without navigation.
//! - ⌘Down on a folder still opens it in a directory tab (`Navigate`);
//!   modifier-bearing arrows (⌃/⌥) pass through without moving selection.
//! - Pure selection moves perform zero refreshes (`Changed` never fires
//!   during stepping).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::files::{self, FileEvent, Files};

/// root/{a.txt, clip.mp4, pic.png, sub/{deep.txt}}
fn temp_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "omni-sbkbd-{tag}-{:?}-{}",
        std::thread::current().id(),
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("clip.mp4"), b"c").unwrap();
    std::fs::write(root.join("pic.png"), b"p").unwrap();
    std::fs::write(root.join("sub").join("deep.txt"), b"d").unwrap();
    root.canonicalize().unwrap()
}

struct Host {
    files: Entity<Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

#[derive(Default)]
struct Recorder {
    previews: Vec<PathBuf>,
    opens: Vec<PathBuf>,
    navigated: Vec<PathBuf>,
    changed: usize,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::SidebarPreview(p) => self.previews.push(p.clone()),
            FileEvent::SidebarOpen(p) => self.opens.push(p.clone()),
            FileEvent::Navigate(p) => self.navigated.push(p.clone()),
            FileEvent::Changed => self.changed += 1,
            _ => {}
        }
    }
}

fn sidebar_window(
    tag: &str,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    Entity<Files>,
    Rc<RefCell<Recorder>>,
    PathBuf,
) {
    let root = temp_tree(tag);
    let state_file = std::env::temp_dir().join(format!(
        "omni-sbkbd-state-{tag}-{:?}.json",
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let rec = recorder.clone();
    let directory = None; // sidebar tree over roots
    let root_for_new = root.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root_for_new.clone()], directory, window, cx));
        cx.subscribe_in(&files, window, move |_, _, event, _, _| {
            rec.borrow_mut().record(event)
        })
        .detach();
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus);
        })
        .unwrap();
    (window, files, recorder, root)
}

fn press(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, key: &str) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse(key).unwrap(),
        is_held: false,
    });
    cx.run_until_parked();
}

fn press_n(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, key: &str, n: usize) {
    for _ in 0..n {
        press(window, cx, key);
    }
}

fn selected(files: &Entity<Files>, cx: &TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf))
}

fn selectable(files: &Entity<Files>, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| {
        files
            .read(cx)
            .rows_for_test()
            .into_iter()
            .filter(|p| !p.as_os_str().is_empty())
            .collect()
    })
}

fn at(rows: &[PathBuf], name: &str) -> PathBuf {
    rows.iter()
        .find(|p| p.ends_with(name))
        .cloned()
        .unwrap_or_else(|| panic!("row {name} not visible"))
}

/// Step Down until `name` is selected (the favorites' height varies, so
/// absolute step counts are fragile).
fn step_until(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    files: &Entity<Files>,
    name: &str,
) {
    for _ in 0..16 {
        if selected(files, cx).is_some_and(|p| p.ends_with(name)) {
            return;
        }
        press(window, cx, "down");
    }
    panic!("never stepped onto {name}");
}

/// Jump to the fixture root (End) and expand it with Enter so its rows are
/// visible; selection stays on the root.
fn expand_root(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    files: &Entity<Files>,
    root: &Path,
) {
    press(window, cx, "end");
    assert_eq!(
        selected(files, cx),
        Some(root.to_path_buf()),
        "End lands on the last selectable row, the fixture root"
    );
    press(window, cx, "enter");
}

#[gpui::test]
fn arrow_steps_preview_files_and_keep_focus(cx: &mut TestAppContext) {
    let (window, files, rec, root) = sidebar_window("step-preview", cx);

    // Down from empty selection lands on the first visible row (a seeded
    // favorite): select-only, no preview.
    press(&window, cx, "down");
    assert_eq!(
        selected(&files, cx),
        selectable(&files, cx).first().cloned()
    );
    assert!(rec.borrow().previews.is_empty());

    // Jump to the root and expand it so the fixture tree is visible.
    expand_root(&window, cx, &files, &root);

    // Stepping onto sub (folder): no preview, no navigation, no expansion.
    step_until(&window, cx, &files, "sub");
    assert!(rec.borrow().previews.is_empty());
    assert!(rec.borrow().navigated.is_empty());
    assert!(
        !selectable(&files, cx)
            .iter()
            .any(|p| p.ends_with("deep.txt")),
        "stepping onto a folder never expands it"
    );

    // Across the mixed text and media files: each newly selected file
    // previews through the sidebar seam, in step order.
    let rows = selectable(&files, cx);
    let expected = [
        at(&rows, "a.txt"),
        at(&rows, "clip.mp4"),
        at(&rows, "pic.png"),
    ];
    press_n(&window, cx, "down", 3);
    assert_eq!(
        rec.borrow().previews.clone(),
        expected,
        "each file step emits exactly one SidebarPreview"
    );

    // Clamping at the last row emits no redundant preview.
    press(&window, cx, "down");
    assert_eq!(rec.borrow().previews.len(), 3);

    // Keyboard focus stayed in the Explorer throughout.
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            assert!(focus.is_focused(window), "Explorer keeps focus");
        })
        .unwrap();

    // Pure selection moves perform zero Explorer refreshes.
    assert_eq!(rec.borrow().changed, 0, "no refresh during selection moves");
}

#[gpui::test]
fn enter_and_command_down_routes(cx: &mut TestAppContext) {
    let (window, files, rec, root) = sidebar_window("enter-cmd", cx);

    // Jump to the root and expand it so `sub` is visible.
    expand_root(&window, cx, &files, &root);

    // Select `sub`, then Enter toggles expansion, never navigating.
    step_until(&window, cx, &files, "sub");
    press(&window, cx, "enter");
    assert!(
        selectable(&files, cx)
            .iter()
            .any(|p| p.ends_with("deep.txt")),
        "Enter on a folder expands it in place"
    );
    assert!(rec.borrow().navigated.is_empty());
    // Enter again collapses: children vanish.
    press(&window, cx, "enter");
    assert!(
        !selectable(&files, cx)
            .iter()
            .any(|p| p.ends_with("deep.txt")),
        "Enter on an expanded folder collapses it"
    );

    // ⌘Down on the folder still opens it in a directory tab.
    let sub = at(&selectable(&files, cx), "sub");
    press(&window, cx, "cmd-down");
    assert_eq!(rec.borrow().navigated, vec![sub.clone()]);

    // Step onto a.txt and Enter: permanent open through the seam.
    step_until(&window, cx, &files, "a.txt");
    let a = at(&selectable(&files, cx), "a.txt");
    press(&window, cx, "enter");
    assert_eq!(
        rec.borrow().opens.clone(),
        vec![a],
        "Enter on a file opens permanently"
    );
}

#[gpui::test]
fn modifier_bearing_arrows_pass_through(cx: &mut TestAppContext) {
    let (window, files, _rec, root) = sidebar_window("mods", cx);

    // Jump to the root and expand it so `sub` is visible.
    expand_root(&window, cx, &files, &root);
    step_until(&window, cx, &files, "sub");
    let before = selected(&files, cx);

    // ⌃/⌥-bearing arrows are not Explorer navigation: selection stays, so
    // window-level pane-focus/pane-split shortcuts can handle them.
    press(&window, cx, "ctrl-down");
    press(&window, cx, "alt-down");
    press(&window, cx, "ctrl-up");
    assert_eq!(
        selected(&files, cx),
        before,
        "modifier-bearing arrows never move the selection"
    );
}
