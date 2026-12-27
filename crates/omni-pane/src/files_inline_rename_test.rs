//! Windowed integration tests for the inline in-row rename field (#372).
//!
//! Seam: the real `Files` view driven by real GPUI command and keystroke
//! dispatch over temporary on-disk files, with `FileEvent`s recorded through
//! a real emitter subscription. Pins the rename lifecycle (in-row hosting,
//! pre-fill, full-selection replacement, scroll-into-view, Enter commit +
//! refocus, blur commit without focus theft, Escape cancel, pointer
//! isolation, section-aware band disambiguation) on top of the GPUI-free
//! `rename` validation and `inline_rename_slot` resolution.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, Render, Styled as _, TestAppContext,
    Window, div, prelude::*,
};
use gpui_component::Root;

use crate::files::{self, Command, EditKind, FileEvent};
use omni_core::favorites::RowSection;

fn temp_tree(tag: &str, extra_files: usize) -> PathBuf {
    let root = std::env::temp_dir().join(format!("omni-rename-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.txt"), b"hi").unwrap();
    for i in 0..extra_files {
        std::fs::write(root.join(format!("filler-{i:03}.txt")), b"x").unwrap();
    }
    omni_core::file_ops::canonical(&root).unwrap()
}

#[derive(Default)]
struct Recorder {
    opens: Vec<(PathBuf, bool)>,
    errors: Vec<String>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::Open(p, preview) => self.opens.push((p.clone(), *preview)),
            FileEvent::Error(e) => self.errors.push(e.clone()),
            _ => {}
        }
    }
}

struct Host {
    files: Entity<files::Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

fn files_window(
    recorder: Rc<RefCell<Recorder>>,
    roots: Vec<PathBuf>,
    directory: Option<PathBuf>,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Entity<files::Files>) {
    // Redirect the persisted stores (favorites + explorer state) to a
    // throwaway file so tests never read or write real user data.
    let state_file = std::env::temp_dir().join(format!(
        "omni-rename-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<files::Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| files::Files::new(roots, directory, window, cx));
        let rec = recorder.clone();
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
    (window, files)
}

fn draft(files: &Entity<files::Files>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        let input = files.read(cx).inline_input_for_test();
        input.read(cx).value().to_string()
    })
}

fn focused(
    files: &Entity<files::Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> (bool, bool) {
    window
        .update(cx, |_, window, cx| {
            (
                files.read(cx).inline_input_focused_for_test(window, cx),
                files.read(cx).explorer_focused_for_test(window, cx),
            )
        })
        .unwrap()
}

fn edit(
    files: &Entity<files::Files>,
    cx: &mut TestAppContext,
) -> Option<(files::EditKind, PathBuf)> {
    cx.update(|cx| files.read(cx).inline_edit_for_test())
}

fn scroll_offset(files: &Entity<files::Files>, cx: &mut TestAppContext) -> f32 {
    cx.update(|cx| files.read(cx).scroll_offset_for_test())
}

fn type_keys(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, keys: &[&str]) {
    for key in keys {
        crate::untyped(window)
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }
}

fn click_at(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    x: f32,
    y: f32,
    button: gpui::MouseButton,
) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(gpui::px(x), gpui::px(y));
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position,
        button,
        click_count: 1,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
}

/// Sidebar tree geometry (mirrors the #259 probe): rows are 24 px tall
/// starting under the toolbar; the X clears the disclosure slot.
fn tree_row_y(files: &Entity<files::Files>, cx: &mut TestAppContext, path: &Path) -> f32 {
    let index = cx
        .update(|cx| files.read(cx).row_position(path))
        .expect("tree row is visible");
    44.0 + 24.0 * index as f32 + 2.0
}

fn expand_root(files: &Entity<files::Files>, cx: &mut TestAppContext, root: &Path) {
    cx.update(|cx| {
        files.update(cx, |f, cx| f.expand_for_test(root.to_path_buf(), cx));
    });
    cx.run_until_parked();
}

fn draw_window(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext) {
    // Draw through the untyped handle: a typed `WindowHandle<Root>` update
    // would hold the Root entity open and re-enter it from focus listeners.
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
}

fn start_rename(
    files: &Entity<files::Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    target: &Path,
) {
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.run_verb(
                    crate::commands::Command::RenameFile,
                    target.to_path_buf(),
                    window,
                    cx,
                )
            });
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn tree_rename_renders_inline_prefills_selects_and_enter_commits(cx: &mut TestAppContext) {
    let root = temp_tree("tree-enter", 0);
    let file = root.join("note.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);

    start_rename(&files, &window, cx, &file);

    // In-row hosting: the edit targets the file itself, the strip's shared
    // input is pre-filled with the filename and focused.
    assert_eq!(edit(&files, cx), Some((EditKind::Rename, file.clone())));
    assert_eq!(draft(&files, cx), "note.txt");
    let (input_focused, explorer_focused) = focused(&files, &window, cx);
    assert!(input_focused, "the inline rename field takes focus");
    assert!(
        !explorer_focused,
        "the list must not hold focus while editing"
    );

    // #406 stem selection: only the stem `note` is selected, so one keystroke
    // replaces the stem while the extension survives in the draft.
    type_keys(&window, cx, &["x"]);
    assert_eq!(
        draft(&files, cx),
        "x.txt",
        "typing replaces the stem only; the extension survives in the draft"
    );

    // Enter commits and returns keyboard focus to the Explorer list.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                let value = f.inline_input_for_test().read(cx).value().to_string();
                f.submit_for_test(&value, true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        1,
        "the filler-less root holds exactly one entry"
    );
    assert_eq!(std::fs::read(root.join("x.txt")).unwrap(), b"hi");
    assert!(!file.exists());
    assert_eq!(edit(&files, cx), None);
    let (_, explorer_focused) = focused(&files, &window, cx);
    assert!(explorer_focused, "Enter refocuses the Explorer list");
}

#[gpui::test]
fn tree_rename_selects_entire_dotted_folder_name(cx: &mut TestAppContext) {
    let root = temp_tree("dotted-folder", 0);
    let folder = root.join("project.v2");
    std::fs::create_dir(&folder).unwrap();
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);

    start_rename(&files, &window, cx, &folder);
    assert_eq!(draft(&files, cx), "project.v2");
    type_keys(&window, cx, &["x"]);
    assert_eq!(draft(&files, cx), "x");
}

#[gpui::test]
fn tree_rename_cmd_a_selects_entire_filename(cx: &mut TestAppContext) {
    let root = temp_tree("select-all", 0);
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);

    start_rename(&files, &window, cx, &root.join("note.txt"));
    // ⌘A still selects the whole name — the extension stays ordinary text.
    type_keys(&window, cx, &["cmd-a", "z"]);
    assert_eq!(draft(&files, cx), "z", "⌘A selects the whole name");
}

#[gpui::test]
fn directory_tab_rename_renders_inline_and_commits(cx: &mut TestAppContext) {
    let root = temp_tree("dirtab", 0);
    let file = root.join("note.txt");
    let rec2: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec2.clone(), vec![root.clone()], Some(root.clone()), cx);

    start_rename(&files, &window, cx, &file);

    assert_eq!(edit(&files, cx), Some((EditKind::Rename, file.clone())));
    assert_eq!(draft(&files, cx), "note.txt");
    let (input_focused, _) = focused(&files, &window, cx);
    assert!(input_focused);

    type_keys(&window, cx, &["r", "e", "n", "a", "m", "e", "d"]);
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                let value = f.inline_input_for_test().read(cx).value().to_string();
                f.submit_for_test(&value, true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        root.join("renamed.txt").exists(),
        "Enter commits the directory-tab rename on disk, keeping the extension"
    );
    assert!(!file.exists());
    let (_, explorer_focused) = focused(&files, &window, cx);
    assert!(explorer_focused);
}

#[gpui::test]
fn rename_scrolls_target_row_into_view(cx: &mut TestAppContext) {
    let root = temp_tree("scroll", 200);
    let last = root.join("filler-199.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);

    assert_eq!(scroll_offset(&files, cx), 0.0, "starts at the top");
    start_rename(&files, &window, cx, &last);
    draw_window(&window, cx);
    cx.run_until_parked();
    assert!(
        scroll_offset(&files, cx) > 0.0,
        "starting a rename on an off-screen row scrolls it into view"
    );
}

#[gpui::test]
fn blur_commits_rename_without_focus_theft(cx: &mut TestAppContext) {
    let root = temp_tree("blur", 0);
    let file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);

    expand_root(&files, cx, &root);
    start_rename(&files, &window, cx, &file);
    draw_window(&window, cx);
    type_keys(&window, cx, &["m", "o", "v", "e", "d"]);

    // The inline rename input blurs (another surface took keyboard focus).
    // The blur commits without stealing focus back to the Explorer list.
    cx.update(|cx| {
        let input = files.read(cx).inline_input_for_test();
        input.update(cx, |_, cx| cx.emit(gpui_component::input::InputEvent::Blur));
    });
    cx.run_until_parked();

    assert!(
        root.join("moved.txt").exists(),
        "blur commits the rename on disk, keeping the extension"
    );
    assert!(!file.exists());
    assert_eq!(edit(&files, cx), None);
    window
        .update(cx, |_, window, cx| {
            assert!(
                !files.read(cx).explorer_focused_for_test(window, cx),
                "the blur commit must not steal keyboard focus for the list"
            );
        })
        .unwrap();
}

#[gpui::test]
fn escape_cancels_rename_unselects_and_refocuses(cx: &mut TestAppContext) {
    let root = temp_tree("escape", 0);
    let file = root.join("note.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);

    start_rename(&files, &window, cx, &file);
    type_keys(&window, cx, &["e", "s", "c", "a", "p", "e"]);
    type_keys(&window, cx, &["escape"]);

    assert_eq!(edit(&files, cx), None, "Escape closes the editor");
    assert!(
        file.exists() && !root.join("escape.txt").exists(),
        "Escape leaves the file unchanged on disk"
    );
    let (_, explorer_focused) = focused(&files, &window, cx);
    assert!(explorer_focused, "Escape refocuses the Explorer list");
}

#[gpui::test]
fn clicks_inside_the_inline_field_stay_isolated_from_the_row(cx: &mut TestAppContext) {
    let root = temp_tree("pointer", 0);
    let file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);

    expand_root(&files, cx, &root);
    start_rename(&files, &window, cx, &file);
    let y = tree_row_y(&files, cx, &file);

    // Left click, double click and right click inside the field edit text —
    // they never select, preview, open, drag or open a row context menu.
    click_at(&window, cx, 60.0, y, gpui::MouseButton::Left);
    click_at(&window, cx, 60.0, y, gpui::MouseButton::Left);
    click_at(&window, cx, 60.0, y, gpui::MouseButton::Right);

    let r = rec.borrow();
    assert!(r.opens.is_empty(), "no preview/open from field clicks");
    assert!(r.errors.is_empty());
    assert_eq!(
        edit(&files, cx),
        Some((EditKind::Rename, file.clone())),
        "the editor stays open"
    );
    assert_eq!(
        draft(&files, cx),
        "note.txt",
        "the draft is untouched by clicks"
    );
}

#[gpui::test]
fn only_the_selected_band_edits_when_a_favorite_shows_in_both(cx: &mut TestAppContext) {
    let root = temp_tree("bands", 0);
    let file = root.join("note.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);

    // Favorite the file so it renders in both the Favorites and Workspace
    // bands, then confirm both rows are present.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Pin, file.clone(), window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    expand_root(&files, cx, &root);

    let (fav_idx, entry_idx) = cx.update(|cx| {
        let rows = files.read(cx).rows_sections_for_test();
        (
            rows.iter()
                .position(|r| r.0 == file && r.1 == RowSection::Favorite),
            rows.iter()
                .position(|r| r.0 == file && r.1 == RowSection::Entry),
        )
    });
    let fav_idx = fav_idx.expect("favorite band row exists");
    let entry_idx = entry_idx.expect("workspace band row exists");

    // Select the Workspace-band row, then start a rename. The selected
    // section wins: the workspace band hosts the field, not the favorite
    // band.
    window
        .update(cx, |_, _window, cx| {
            files.update(cx, |f, cx| f.select(&file, RowSection::Entry, cx));
        })
        .unwrap();
    cx.run_until_parked();
    start_rename(&files, &window, cx, &file);
    assert_eq!(
        cx.update(|cx| files.read(cx).inline_rename_slot_for_test()),
        Some(entry_idx),
        "the selected band hosts the inline field"
    );
    assert_ne!(
        cx.update(|cx| files.read(cx).inline_rename_slot_for_test()),
        Some(fav_idx)
    );
    let _ = window;
}

fn error(files: &Entity<files::Files>, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| files.read(cx).nav_state_for_test().3)
}

/// Start creating in `folder` as the menus do.
fn start_creating(
    files: &Entity<files::Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    command: crate::commands::Command,
    folder: &Path,
) {
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| f.run_verb(command, folder.to_path_buf(), w, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// A name row scrolled out of view was not drawn, so nothing typed reached it
/// and Escape did not end it.
#[gpui::test]
fn new_folder_scrolls_its_name_row_into_view(cx: &mut TestAppContext) {
    let root = temp_tree("new-folder-scroll", 200);
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);
    // Leave the list at its end.
    start_rename(&files, &window, cx, &root.join("filler-199.txt"));
    draw_window(&window, cx);
    type_keys(&window, cx, &["escape"]);
    draw_window(&window, cx);
    assert!(scroll_offset(&files, cx) > 1000.0);

    start_creating(
        &files,
        &window,
        cx,
        crate::commands::Command::NewFolder,
        &root,
    );
    draw_window(&window, cx);
    draw_window(&window, cx);
    assert!(scroll_offset(&files, cx) < 100.0);
    cx.simulate_input(window.into(), "made");
    assert_eq!(draft(&files, cx), "made");
    type_keys(&window, cx, &["escape"]);
    assert_eq!(edit(&files, cx), None);
}

#[gpui::test]
fn a_rename_that_only_changes_case_succeeds(cx: &mut TestAppContext) {
    let root = temp_tree("case", 0);
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);
    start_rename(&files, &window, cx, &root.join("note.txt"));
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| f.submit_for_test("Note.txt", true, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(error(&files, cx), None);
    let names: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["Note.txt"]);
}

/// A refused name stays in the field, and its error ends with the next
/// operation that works.
#[gpui::test]
fn a_refused_rename_keeps_the_name_until_it_is_corrected(cx: &mut TestAppContext) {
    let root = temp_tree("refused", 1);
    let file = root.join("note.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);
    start_rename(&files, &window, cx, &file);
    draw_window(&window, cx);
    cx.simulate_input(window.into(), "filler-000");
    type_keys(&window, cx, &["enter"]);
    assert!(error(&files, cx).unwrap().contains("already exists"));
    assert_eq!(edit(&files, cx), Some((EditKind::Rename, file.clone())));
    assert_eq!(draft(&files, cx), "filler-000.txt");
    assert_eq!(focused(&files, &window, cx), (true, false));

    // Escape, then an operation that works: no error is left behind.
    type_keys(&window, cx, &["escape"]);
    assert!(error(&files, cx).is_some());
    cx.update(|cx| files.update(cx, |f, cx| f.duplicate(file.clone(), cx)));
    cx.run_until_parked();
    assert!(root.join("note copy.txt").exists());
    assert_eq!(error(&files, cx), None);
}

/// The file system's own refusal arrives after the field has closed.
#[cfg(unix)]
#[gpui::test]
fn a_rename_the_disk_refuses_opens_the_field_again(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let root = temp_tree("denied", 0);
    let file = root.join("note.txt");
    let (window, files) = files_window(Rc::default(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);
    start_rename(&files, &window, cx, &file);
    draw_window(&window, cx);
    cx.simulate_input(window.into(), "typed");
    let mode = |mode| {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o555);
    type_keys(&window, cx, &["enter"]);
    mode(0o755);
    assert!(error(&files, cx).is_some());
    assert_eq!(edit(&files, cx), Some((EditKind::Rename, file)));
    assert_eq!(draft(&files, cx), "typed.txt");
    assert_eq!(focused(&files, &window, cx), (true, false));
}

#[gpui::test]
fn a_new_file_is_selected_and_opened(cx: &mut TestAppContext) {
    let root = temp_tree("new-file", 1);
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    expand_root(&files, cx, &root);
    // Another row is selected first.
    let y = tree_row_y(&files, cx, &root.join("note.txt"));
    draw_window(&window, cx);
    click_at(&window, cx, 100., y, gpui::MouseButton::Left);
    start_creating(
        &files,
        &window,
        cx,
        crate::commands::Command::NewFile,
        &root,
    );
    draw_window(&window, cx);
    cx.simulate_input(window.into(), "made.txt");
    type_keys(&window, cx, &["enter"]);
    let made = root.join("made.txt");
    assert!(made.exists());
    assert_eq!(
        cx.update(|cx| files.read(cx).selected_paths()),
        vec![made.clone()]
    );
    assert!(rec.borrow().opens.contains(&(made, false)));
}
