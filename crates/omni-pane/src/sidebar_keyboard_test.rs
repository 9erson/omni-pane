//! Windowed GPUI tests for Explorer sidebar keyboard tree navigation (#229):
//! - Plain arrow steps across mixed text and media files emit a
//!   `SidebarPreview` per newly selected file through #228's
//!   non-focus-stealing seam while keyboard focus stays in the Explorer.
//! - Stepping onto a folder selects it without previewing, navigating or
//!   altering expansion.
//! - Enter on a file starts the in-row rename (`EditKind::Rename`, #373);
//!   Enter on a folder toggles expansion without navigation.
//! - Enter on a multi-selection batch-opens it instead of renaming (#335).
//! - ⌘Down on a folder still opens it in a directory tab (`Navigate`);
//!   ⌘Down on a file still opens it permanently (`SidebarOpen`).
//!   modifier-bearing arrows (⌃/⌥) pass through without moving selection.
//! - Pure selection moves perform zero refreshes (`Changed` never fires
//!   during stepping).

use crate::files::EditKind;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::commands::Command as Verb;
use crate::files::{self, Command, FileEvent, Files};
use omni_core::favorites::RowSection;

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
            window.focus(&focus, cx);
        })
        .unwrap();
    (window, files, recorder, root)
}

fn press(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, key: &str) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: crate::commands::parse_keystroke(key).unwrap(),
        is_held: false,
        prefer_character_input: false,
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

/// Step Down until `name` is selected (row counts vary, so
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

/// Select the fixture root and expand it with Enter so its rows are
/// visible; selection stays on the root.
fn expand_root(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    files: &Entity<Files>,
    root: &Path,
) {
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |f, _| f.select_paths_for_test(&[root.to_path_buf()]));
        })
        .unwrap();
    press(window, cx, "enter");
}

#[gpui::test]
fn arrow_steps_preview_files_and_keep_focus(cx: &mut TestAppContext) {
    let (window, files, rec, root) = sidebar_window("step-preview", cx);

    // Down from empty selection lands on the first visible row, the
    // fixture root: select-only, no preview.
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

    // Step onto a.txt and Enter: the in-row rename edit starts (#373);
    // nothing opens through the seam.
    step_until(&window, cx, &files, "a.txt");
    let a = at(&selectable(&files, cx), "a.txt");
    press(&window, cx, "enter");
    assert!(rec.borrow().opens.is_empty(), "Enter on a file never opens");
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_edit_for_test()),
        Some((EditKind::Rename, a.clone())),
        "Enter on a single selected file starts the in-row rename"
    );
}

#[gpui::test]
fn enter_on_multi_selection_batch_opens_instead_of_renaming(cx: &mut TestAppContext) {
    let (window, files, rec, root) = sidebar_window("enter-multi", cx);

    // Multi-select two files via the selection-model seam.
    expand_root(&window, cx, &files, &root);
    let rows = selectable(&files, cx);
    let a = at(&rows, "a.txt");
    let clip = at(&rows, "clip.mp4");
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |f, _| {
                f.select_paths_for_test(&[a.clone(), clip.clone()])
            });
        })
        .unwrap();
    cx.run_until_parked();

    // Enter on a member file batch-opens the whole selection; no rename.
    press(&window, cx, "enter");
    assert_eq!(
        rec.borrow().opens.clone(),
        vec![a.clone(), clip.clone()],
        "Enter on a multi-selection batch-opens it"
    );
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_edit_for_test()),
        None,
        "a multi-selection Enter never starts a rename"
    );
}

#[gpui::test]
fn command_down_on_file_still_opens(cx: &mut TestAppContext) {
    let (window, files, rec, root) = sidebar_window("cmd-down-file", cx);

    expand_root(&window, cx, &files, &root);
    step_until(&window, cx, &files, "a.txt");
    let a = at(&selectable(&files, cx), "a.txt");
    press(&window, cx, "cmd-down");
    assert_eq!(
        rec.borrow().opens.clone(),
        vec![a],
        "⌘Down on a file still opens it permanently"
    );
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_edit_for_test()),
        None,
        "⌘Down never starts a rename"
    );
}

#[gpui::test]
fn directory_tab_enter_renames_files_and_drills_folders(cx: &mut TestAppContext) {
    let root = temp_tree("dirtab-enter");
    let state_file = std::env::temp_dir().join("omni-sbkbd-state-dirtab.json");
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let root2 = root.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root2.clone()], Some(root2.clone()), window, cx));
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
            window.focus(&focus, cx);
        })
        .unwrap();

    // Enter on the directory-tab root folder drills into it (Navigate):
    // Down selects the first row (sub), Enter opens it as the directory.
    press(&window, cx, "down");
    press(&window, cx, "enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| files.read(cx).history_current_for_test()),
        Some(root.join("sub")),
        "Enter on a directory-tab folder navigates into it"
    );

    // Refocus, then Down onto deep.txt; Enter starts the in-row rename,
    // never opening.
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    press(&window, cx, "down");
    let deep = at(&selectable(&files, cx), "deep.txt");
    press(&window, cx, "enter");
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_edit_for_test()),
        Some((EditKind::Rename, deep)),
        "Enter on a directory-tab file starts the in-row rename"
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

#[gpui::test]
fn location_rows_refuse_destructive_keyboard_actions(cx: &mut TestAppContext) {
    let home = temp_tree("locations-home");
    std::fs::create_dir_all(home.join("Desktop")).unwrap();
    files::set_test_locations_home(home.clone());
    let (window, files, _rec, root) = sidebar_window("locations", cx);
    let desktop = home.join("Desktop");

    // Arrows, Home and End never land on a header.
    press(&window, cx, "home");
    for _ in 0..12 {
        press(&window, cx, "down");
        assert!(selected(&files, cx).is_some_and(|p| !p.as_os_str().is_empty()));
    }
    press(&window, cx, "end");
    assert!(selected(&files, cx).is_some_and(|p| !p.as_os_str().is_empty()));
    for _ in 0..12 {
        press(&window, cx, "up");
        assert!(selected(&files, cx).is_some_and(|p| !p.as_os_str().is_empty()));
    }

    let attempt = |paths: Vec<PathBuf>, cx: &mut TestAppContext| {
        window
            .update(cx, |_, window, cx| {
                files.update(cx, |f, cx| {
                    f.select_paths_for_test(&paths);
                    let target = paths.last().unwrap().clone();
                    for verb in [Verb::RenameFile, Verb::MoveToFolder, Verb::CutFiles] {
                        f.run_verb(verb, target.clone(), window, cx);
                    }
                    f.trash(target.clone(), cx);
                    f.duplicate(target.clone(), cx);
                    f.trash_many(paths.clone(), cx);
                    f.duplicate_many(paths.clone(), cx);
                    assert!(!f.selection_allows(&Verb::DeleteFile));
                    assert!(!f.selection_allows(&Verb::RenameFile));
                })
            })
            .unwrap();
        cx.run_until_parked();
    };
    let untouched = |cx: &TestAppContext| {
        assert!(desktop.is_dir());
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 5, "no copies");
        assert_eq!(cx.update(|cx| files.read(cx).inline_edit_for_test()), None);
        assert_eq!(files::clipboard_for_test(), None);
        assert!(
            cx.update(|cx| files.read(cx).undo_ids_for_test())
                .is_empty()
        );
    };

    attempt(vec![desktop.clone()], cx);
    untouched(cx);

    // A multi-selection only knows paths, so one fixed member refuses all.
    expand_root(&window, cx, &files, &root);
    let a = at(&selectable(&files, cx), "a.txt");
    attempt(vec![desktop.clone(), a.clone()], cx);
    untouched(cx);
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.drag_drop_for_test(
                    vec![desktop.clone(), a.clone()],
                    root.join("sub"),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(desktop.is_dir() && a.exists(), "no move");

    // A favorite of the same folder is an ordinary row.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.toggle_favorite(&desktop, cx);
            });
            let _ = window;
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.select(&desktop, RowSection::Favorite, cx);
                f.run_verb(Verb::RenameFile, desktop.clone(), window, cx);
            })
        })
        .unwrap();
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_edit_for_test()),
        Some((EditKind::Rename, desktop.clone()))
    );
}

#[gpui::test]
fn cmd_down_on_unavailable_location_or_volume_emits_nothing(cx: &mut TestAppContext) {
    struct StaticVolumes(Vec<omni_core::sidebar::Volume>);
    impl files::volumes::VolumeSource for StaticVolumes {
        fn volumes(&self) -> Vec<omni_core::sidebar::Volume> {
            self.0.clone()
        }
    }

    let home = temp_tree("missing-loc-home");
    // Ensure Desktop does NOT exist so the Location row is unavailable.
    let missing_desktop = home.join("Desktop");
    let _ = std::fs::remove_dir_all(&missing_desktop);
    let missing_vol = home.join("MissingVol");
    let _ = std::fs::remove_dir_all(&missing_vol);
    files::set_test_locations_home(home.clone());

    let (window, files, rec, _root) = sidebar_window("cmd-down-unavail", cx);
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.set_volume_source_for_test(
                std::sync::Arc::new(StaticVolumes(vec![omni_core::sidebar::Volume {
                    path: missing_vol.clone(),
                    name: "MissingVol".into(),
                    hidden: false,
                }])),
                cx,
            );
        })
    });
    cx.run_until_parked();

    // ⌘↓ on an unavailable Location row emits nothing.
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.select(&missing_desktop, RowSection::Location, cx);
        })
    });
    press(&window, cx, "cmd-down");
    assert!(rec.borrow().opens.is_empty());
    assert!(rec.borrow().navigated.is_empty());

    // ⌘↓ on an unavailable Volume row emits nothing.
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.select(&missing_vol, RowSection::Volume, cx);
        })
    });
    press(&window, cx, "cmd-down");
    assert!(rec.borrow().opens.is_empty());
    assert!(rec.borrow().navigated.is_empty());
}

#[gpui::test]
fn volume_row_refuses_delete_and_duplicate_actions(cx: &mut TestAppContext) {
    struct StaticVolumes(Vec<omni_core::sidebar::Volume>);
    impl files::volumes::VolumeSource for StaticVolumes {
        fn volumes(&self) -> Vec<omni_core::sidebar::Volume> {
            self.0.clone()
        }
    }

    let vol_dir = temp_tree("vol-refuse");
    let (window, files, _rec, _root) = sidebar_window("vol-refuse-sb", cx);
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.set_volume_source_for_test(
                std::sync::Arc::new(StaticVolumes(vec![omni_core::sidebar::Volume {
                    path: vol_dir.clone(),
                    name: "ScratchVol".into(),
                    hidden: false,
                }])),
                cx,
            );
        })
    });
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.select(&vol_dir, RowSection::Volume, cx);
                assert!(!f.selection_allows(&Verb::DeleteFile));
                assert!(!f.selection_allows(&Verb::Duplicate));
                assert!(!f.selection_allows(&Verb::RenameFile));
                f.trash(vol_dir.clone(), cx);
                f.duplicate(vol_dir.clone(), cx);
                f.run_verb(Verb::RenameFile, vol_dir.clone(), window, cx);
                f.run_verb(Verb::MoveToFolder, vol_dir.clone(), window, cx);
                f.run_verb(Verb::CutFiles, vol_dir.clone(), window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(vol_dir.is_dir(), "volume mount must not be trashed");
    assert_eq!(cx.update(|cx| files.read(cx).inline_edit_for_test()), None);
    assert_eq!(files::clipboard_for_test(), None);
    assert!(
        cx.update(|cx| files.read(cx).undo_ids_for_test())
            .is_empty()
    );
}
