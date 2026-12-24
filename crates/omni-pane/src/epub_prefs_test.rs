//! Per-book reader preference tests (#396): the preference commands are
//! registry rows under the EPUB-reader scope with no default keybinding,
//! dispatch through the shared runner to the reading surface's validated
//! preference model, persist debounced per book in the sidecar store, and
//! restore from the sidecar on open — with invalid stored values falling
//! back to defaults and each book keeping its own values.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::epub_prefs::{
    ReaderAppearance, ReaderPreferences, SAVE_DEBOUNCE_MS, load_reader_prefs, sidecar_path,
};
use omni_core::{Resource, Session, Store};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::command_registry::{CONTEXT_BINDINGS, GLOBAL_SHORTCUTS, palette_label};
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// Temp reader-prefs store redirected in via the thread-local test seam, so
/// the tests never read or write the real user's sidecars.
struct PrefsDirGuard(PathBuf);

impl PrefsDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omni-epub-prefs-store-{}-{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        crate::files::set_test_reader_prefs_dir(dir.clone());
        Self(dir)
    }

    fn sidecar(&self, book: &Path) -> PathBuf {
        sidecar_path(&self.0, book)
    }

    fn write(&self, book: &Path, prefs: &ReaderPreferences) {
        omni_core::epub_prefs::save_reader_prefs(&self.sidecar(book), prefs).unwrap();
    }
}

impl Drop for PrefsDirGuard {
    fn drop(&mut self) {
        crate::files::clear_test_reader_prefs_dir();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn prefs(family: &str, size: u8, appearance: ReaderAppearance) -> ReaderPreferences {
    ReaderPreferences {
        font_family: family.to_owned(),
        font_size: size,
        appearance,
        last_chapter: 0,
        last_scroll_offset: 0.0,
    }
}

/// Write `count` two-chapter EPUB books under uniquely-named temp dirs.
fn make_books(tag: &str, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|i| {
            let dir = std::env::temp_dir().join(format!(
                "omni-epub-prefs-book-{}-{}-{}",
                tag,
                i,
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("book{}.epub", i + 1));
            write_epub(&path);
            path.canonicalize().unwrap()
        })
        .collect()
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

/// The active tab's reader preferences.
fn active_prefs(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<ReaderPreferences> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).views.get(&tab).and_then(|view| {
            view.as_epub()
                .and_then(|large| large.read(cx).reader_prefs().cloned())
        })
    })
}

/// The active tab's book path.
fn active_path(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).path(tab).cloned()
    })
}

fn flush_debounce(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext) {
    // The debounced save rides the test executor's simulated timers.
    cx.executor()
        .advance_clock(Duration::from_millis(SAVE_DEBOUNCE_MS * 4));
    window.update(cx, |_, _, _| {}).unwrap();
    cx.run_until_parked();
}

#[test]
fn preference_commands_are_registry_rows_with_epub_scope() {
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::IncreaseFontSize
        ))),
        Some("Increase Reader Font Size")
    );
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::DecreaseFontSize
        ))),
        Some("Decrease Reader Font Size")
    );
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::CycleFontFamily
        ))),
        Some("Next Reader Font")
    );
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::CycleAppearance
        ))),
        Some("Cycle Reader Appearance")
    );
    // No default keybinding anywhere: not in the global table, not in any
    // reader-context table.
    for command in [
        Command::Viewer(ViewerCommand::Epub(EpubCommand::IncreaseFontSize)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::DecreaseFontSize)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleFontFamily)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleAppearance)),
    ] {
        assert!(!GLOBAL_SHORTCUTS.iter().any(|(_, c, _)| *c == command));
        assert!(!CONTEXT_BINDINGS.iter().any(|(_, c, _)| *c == command));
    }
}

#[test]
fn preference_commands_apply_only_to_epub_viewer_tabs() {
    let epub =
        std::env::temp_dir().join(format!("omni-epub-prefs-scope-{}.epub", std::process::id()));
    write_epub(&epub);
    let text =
        std::env::temp_dir().join(format!("omni-epub-prefs-scope-{}.txt", std::process::id()));
    std::fs::write(&text, b"plain notes").unwrap();
    let epub = epub.canonicalize().unwrap();
    let text = text.canonicalize().unwrap();
    let epub_tab = Some(&omni_core::Tab {
        resource: Resource::Media {
            path: epub,
            state: omni_core::MediaState::Epub {},
        },
        pinned: false,
        preview: false,
    });
    let text_tab = Some(&omni_core::Tab {
        resource: Resource::File(text),
        pinned: false,
        preview: false,
    });
    for command in [
        Command::Viewer(ViewerCommand::Epub(EpubCommand::IncreaseFontSize)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::DecreaseFontSize)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleFontFamily)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleAppearance)),
    ] {
        assert!(crate::command_registry::command_applies(
            epub_tab,
            None,
            None,
            None,
            false,
            &[],
            &command,
            true
        ));
        assert!(!crate::command_registry::command_applies(
            text_tab,
            None,
            None,
            None,
            false,
            &[],
            &command,
            false
        ));
    }
}

#[test]
fn preference_commands_list_on_the_cheatsheet_unbound() {
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    let viewers = sheet
        .iter()
        .find(|section| section.category == crate::shortcuts_sheet::ShortcutCategory::Viewers)
        .expect("viewers section");
    for action in [
        "Increase Reader Font Size",
        "Decrease Reader Font Size",
        "Next Reader Font",
        "Cycle Reader Appearance",
    ] {
        let row = viewers
            .entries
            .iter()
            .find(|entry| entry.action == action)
            .unwrap_or_else(|| panic!("missing cheatsheet row for {action}"));
        assert!(row.shortcut.is_empty(), "{action} stays unbound");
    }
}

#[gpui::test]
fn preference_changes_dispatch_and_persist_debounced(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("change");
    let books = make_books("change", 1);
    let book = books[0].clone();
    let (window, workspace) = open_workspace(cx, books);
    cx.run_until_parked();

    // A fresh book opens at the defaults with no sidecar on disk.
    assert_eq!(
        active_prefs(&workspace, cx),
        Some(ReaderPreferences::default())
    );
    assert!(!guard.sidecar(&book).exists());

    // Bounded size stepping through the shared runner.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::IncreaseFontSize)),
    );
    assert_eq!(
        active_prefs(&workspace, cx).unwrap().font_size,
        omni_core::epub_prefs::DEFAULT_FONT_SIZE + omni_core::epub_prefs::FONT_SIZE_STEP
    );
    // Clamp at the floor: decreasing far past the bound stops there.
    for _ in 0..8 {
        run_in_window(
            &window,
            &workspace,
            cx,
            Command::Viewer(ViewerCommand::Epub(EpubCommand::DecreaseFontSize)),
        );
    }
    assert_eq!(
        active_prefs(&workspace, cx).unwrap().font_size,
        omni_core::epub_prefs::MIN_FONT_SIZE,
        "clamped at the floor"
    );
    // Family cycles within the bounded list; appearance cycles the trio.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleFontFamily)),
    );
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleAppearance)),
    );
    let changed = active_prefs(&workspace, cx).unwrap();
    assert!(omni_core::epub_prefs::READER_FONT_FAMILIES.contains(&changed.font_family.as_str()));
    assert_eq!(changed.font_family, "Palatino");
    assert_eq!(changed.appearance, ReaderAppearance::Dark);

    // Debounced atomic save lands after the quiet window.
    flush_debounce(&window, cx);
    let stored = load_reader_prefs(&guard.sidecar(&book));
    assert_eq!(stored, changed, "sidecar matches the live preferences");
}

#[gpui::test]
fn stored_preferences_restore_on_open_per_book(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("restore");
    let books = make_books("restore", 2);
    let (book1, book2) = (books[0].clone(), books[1].clone());
    // Distinct stored values per book.
    guard.write(&book1, &prefs("Palatino", 22, ReaderAppearance::Sepia));
    guard.write(&book2, &prefs("Avenir Next", 12, ReaderAppearance::Dark));

    let (window, workspace) = open_workspace(cx, books);

    // Whichever book opens active restores exactly how it was being read.
    let book_prefs = |path: &Path| {
        if path == book1 {
            prefs("Palatino", 22, ReaderAppearance::Sepia)
        } else {
            prefs("Avenir Next", 12, ReaderAppearance::Dark)
        }
    };
    let first = active_path(&workspace, cx).expect("active book");
    assert_eq!(
        active_prefs(&workspace, cx),
        Some(book_prefs(&first)),
        "the active book restores its stored preferences"
    );

    // The other book keeps its own values on its own tab.
    run_in_window(&window, &workspace, cx, Command::NextTab);
    let second = active_path(&workspace, cx).expect("second book");
    assert_ne!(second, first);
    assert_eq!(
        active_prefs(&workspace, cx),
        Some(book_prefs(&second)),
        "the other book restores its own stored preferences"
    );

    // Tuning the second book must not reshape the first — live state and
    // sidecar alike.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::IncreaseFontSize)),
    );
    assert_ne!(
        active_prefs(&workspace, cx),
        Some(book_prefs(&second)),
        "size stepped on the second book"
    );
    let first_sidecar_before = std::fs::read(guard.sidecar(&first)).unwrap();
    flush_debounce(&window, cx);
    run_in_window(&window, &workspace, cx, Command::NextTab);
    assert_eq!(active_path(&workspace, cx), Some(first.clone()));
    assert_eq!(
        active_prefs(&workspace, cx),
        Some(book_prefs(&first)),
        "the first book untouched by the second's changes"
    );
    assert_eq!(
        std::fs::read(guard.sidecar(&first)).unwrap(),
        first_sidecar_before,
        "the first book's sidecar untouched by the second's changes"
    );
}

#[gpui::test]
fn invalid_stored_values_fall_back_to_defaults_on_open(cx: &mut TestAppContext) {
    let guard = PrefsDirGuard::new("invalid");
    let books = make_books("invalid", 1);
    let book = books[0].clone();
    // A hand-edited sidecar: unknown family, out-of-range size.
    guard.write(&book, &prefs("Comic Sans", 250, ReaderAppearance::Light));

    let (_window, workspace) = open_workspace(cx, books);
    assert_eq!(
        active_prefs(&workspace, cx),
        Some(ReaderPreferences::default()),
        "unknown family and out-of-range size fall back to defaults"
    );
}
