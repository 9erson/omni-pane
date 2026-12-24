//! Per-book reading-position restore tests (#397): reopening a book lands
//! on the stored chapter with the staged scroll offset applied best-effort
//! once the chapter's content arrives, an out-of-range stored chapter
//! clamps to the first chapter, navigation marks the position dirty and
//! the debounced save persists it — focused mode stays runtime-only, and
//! every book keeps its own position.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::epub_prefs::{SAVE_DEBOUNCE_MS, load_reader_prefs, save_reader_prefs, sidecar_path};
use omni_core::{Session, Store};
use std::path::PathBuf;
use std::time::Duration;

use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// Temp reader-prefs store redirected in via the thread-local test seam,
/// so the tests never read or write the real user's sidecars.
struct PrefsDirGuard(PathBuf);

impl PrefsDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omni-epub-position-store-{}-{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        crate::files::set_test_reader_prefs_dir(dir.clone());
        Self(dir)
    }

    fn sidecar(&self, book: &std::path::Path) -> PathBuf {
        sidecar_path(&self.0, book)
    }
}

impl Drop for PrefsDirGuard {
    fn drop(&mut self) {
        crate::files::clear_test_reader_prefs_dir();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), paths.clone(), window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace)
}

fn run_in_window(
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
    let guard = PrefsDirGuard::new("restore");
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
    let guard = PrefsDirGuard::new("clamp");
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
    let guard = PrefsDirGuard::new("fresh");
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
    let guard = PrefsDirGuard::new("nav");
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
