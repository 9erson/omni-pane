//! Per-book reading-position restore tests (#397): reopening a book lands
//! on the stored chapter with the staged scroll offset applied best-effort
//! once the chapter's content arrives, an out-of-range stored chapter
//! clamps to the first chapter, navigation marks the position dirty and
//! the debounced save persists it — focused mode stays runtime-only, and
//! every book keeps its own position.

use crate::accessibility_tree::run_in_window;
use crate::epub_prefs_test::PrefsDirGuard;
use gpui::{Entity, TestAppContext};
use gpui_component::Root;
use omni_core::epub_prefs::{SAVE_DEBOUNCE_MS, load_reader_prefs, save_reader_prefs};
use std::path::PathBuf;
use std::time::Duration;

use crate::Workspace;
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};

/// Write a two-chapter EPUB under a uniquely-named temp dir.
fn make_book(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-epub-position-book-{}-{}",
        tag,
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.epub");
    write_epub(&path);
    path.canonicalize().unwrap()
}

fn open_workspace(
    cx: &mut TestAppContext,
    paths: Vec<PathBuf>,
) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    let (window, workspace) = crate::accessibility_tree::open_workspace(paths.clone(), cx);
    (window, workspace)
}

/// The active tab's live reader state, cloned out so assertions don't hold
/// a borrow into the workspace.
fn active_reader(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<crate::epub_reader::ReaderState> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace
            .read(cx)
            .views
            .get(&tab)
            .and_then(|view| view.as_epub())
            .and_then(|large| large.read(cx).reader().cloned())
    })
}

fn flush_debounce(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext) {
    // The debounced save rides the test executor's simulated timers.
    cx.executor()
        .advance_clock(Duration::from_millis(SAVE_DEBOUNCE_MS * 4));
    window.update(cx, |_, _, _| {}).unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn stored_position_restores_chapter_and_scroll_on_open(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("position-restore");
    let book = make_book("restore");
    let mut stored = omni_core::epub_prefs::ReaderPreferences::default();
    stored.last_chapter = 1;
    stored.last_scroll_offset = 500.0;
    save_reader_prefs(&guard.sidecar(&book), &stored).unwrap();

    let (_window, workspace) = open_workspace(cx, vec![book.clone()]);
    let reader = active_reader(&workspace, cx).expect("live reader");
    assert_eq!(reader.current, 1, "lands on the stored chapter");
    assert!(!reader.focused, "focused mode stays runtime-only");
    // The staged offset was consumed once the chapter's content arrived —
    // applied best-effort (GPUI clamps it into the available content,
    // which this short fixture chapter doesn't overflow).
    assert_eq!(
        reader.pending_scroll, None,
        "staged offset consumed on content arrival"
    );
    // Restore never writes on its own: the sidecar still holds the stored
    // position untouched.
    assert_eq!(load_reader_prefs(&guard.sidecar(&book)), stored);
}

#[gpui::test]
fn out_of_range_stored_chapter_clamps_to_the_first_on_open(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("position-clamp");
    let book = make_book("clamp");
    let mut stored = omni_core::epub_prefs::ReaderPreferences::default();
    stored.last_chapter = 99;
    stored.last_scroll_offset = 1e6;
    save_reader_prefs(&guard.sidecar(&book), &stored).unwrap();

    let (_window, workspace) = open_workspace(cx, vec![book.clone()]);
    let reader = active_reader(&workspace, cx).expect("live reader");
    assert_eq!(
        reader.current, 0,
        "past the list clamps to the first chapter"
    );
    assert_eq!(reader.prefs.last_chapter, 0, "clamped value persisted live");
    assert_eq!(
        reader.pending_scroll, None,
        "an absurd offset never breaks the restore"
    );
}

#[gpui::test]
fn fresh_book_starts_at_the_first_chapter(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("position-fresh");
    let book = make_book("fresh");
    let (_window, workspace) = open_workspace(cx, vec![book.clone()]);
    let reader = active_reader(&workspace, cx).expect("live reader");
    assert_eq!(reader.current, 0);
    assert!(
        !guard.sidecar(&book).exists(),
        "a fresh book writes nothing"
    );
}

#[gpui::test]
fn chapter_navigation_persists_position_debounced(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("position-nav");
    let book = make_book("nav");
    let (window, workspace) = open_workspace(cx, vec![book.clone()]);

    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    assert_eq!(
        active_reader(&workspace, cx).expect("live reader").current,
        1
    );
    flush_debounce(&window, cx);
    let stored = load_reader_prefs(&guard.sidecar(&book));
    assert_eq!(stored.last_chapter, 1, "navigation saves the chapter");
    assert_eq!(
        stored.last_scroll_offset, 0.0,
        "a fresh chapter saves the reset offset"
    );
    // The appearance preferences ride the same sidecar untouched.
    assert_eq!(stored.font_size, omni_core::epub_prefs::DEFAULT_FONT_SIZE);
    assert_eq!(
        stored.appearance,
        omni_core::epub_prefs::ReaderAppearance::Light
    );
}
