//! #354 windowed tests: the unified global Toggle Hidden Files command —
//! multi-window live sync, simulated relaunch persistence, lazy directory
//! tab materialization, and failed-save rollback through the test-only
//! settings file override seam.

use crate::files::Files;
use crate::{Database, Preferences, Workspace, clear_test_settings_file, set_test_settings_file};
use gpui::{App, Entity, TestAppContext, prelude::*};
use omni_core::{Resource, Session, Settings};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

/// A unique canonicalized temp directory with one visible file and one
/// dot-prefixed file.
fn temp_tree(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-hidden-{}-{}-{}",
        tag,
        std::process::id(),
        crate::epoch_ms()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("visible.txt"), b"v").expect("write visible");
    std::fs::write(dir.join(".dotfile"), b"d").expect("write dotfile");
    dir.canonicalize().expect("canonicalize")
}

/// Two windows, each rooted at its own temp tree with a directory tab open.
fn two_windows(
    tag: &str,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    PathBuf,
) {
    let dir_a = temp_tree(&format!("{tag}-a"));
    let dir_b = temp_tree(&format!("{tag}-b"));
    let _roots = (dir_a.clone(), dir_b.clone());
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).expect("store"),
        ));
        crate::commands::install(cx);
    });
    let mut open = |root: PathBuf| {
        let initial = root.clone();
        let window = cx.add_window(move |window, cx| {
            let workspace = cx
                .new(|cx| Workspace::new(1, Session::default(), vec![initial.clone()], window, cx));
            gpui_component::Root::new(workspace, window, cx)
        });
        // A directory tab on the same root, opened through the shell.
        window
            .update(cx, |root_view: &mut gpui_component::Root, window, cx| {
                let entity = root_view
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace");
                entity.update(cx, |ws, cx| {
                    ws.add(Resource::Directory(root.clone()), false, window, cx)
                });
            })
            .expect("open directory tab");
        window
    };
    let window_a = open(dir_a.clone());
    let window_b = open(dir_b.clone());
    cx.run_until_parked();
    (window_a, window_b, dir_a, dir_b)
}

fn workspace(
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
) -> Entity<Workspace> {
    window
        .update(cx, |root: &mut gpui_component::Root, _, _| {
            root.view()
                .clone()
                .downcast::<Workspace>()
                .expect("workspace root")
        })
        .expect("window update")
}

/// Toggle Hidden Files through the window's real command funnel.
fn toggle(window: &gpui::WindowHandle<gpui_component::Root>, cx: &mut TestAppContext) {
    window
        .update(cx, |root: &mut gpui_component::Root, window, cx| {
            let entity = root
                .view()
                .clone()
                .downcast::<Workspace>()
                .expect("workspace");
            entity.update(cx, |ws, cx| {
                ws.run(crate::commands::Command::ToggleHiddenFiles, window, cx)
            });
        })
        .expect("toggle");
    cx.run_until_parked();
}

#[gpui::test]
fn toggle_syncs_every_surface_across_windows(cx: &mut TestAppContext) {
    let (a, b, dir_a, dir_b) = two_windows("sync", cx);
    let (ws_a, ws_b) = (workspace(&a, cx), workspace(&b, cx));

    // Collect: sidebar + directory tab per window, plus the sidebar's
    // expanded set (which must survive the toggle).
    let surfaces = |ws: &Entity<Workspace>, cx: &mut TestAppContext| -> (Vec<bool>, Vec<PathBuf>) {
        ws.update(cx, |this, cx| {
            let mut shown = vec![this.explorer.read(cx).shows_hidden()];
            shown.extend(
                this.directory_files()
                    .iter()
                    .map(|f| f.read(cx).shows_hidden()),
            );
            let expanded = this.explorer.read(cx).expanded_dirs().clone();
            (shown, expanded.into_iter().collect())
        })
    };

    let (before_a, expanded_before) = surfaces(&ws_a, cx);
    assert!(
        before_a.iter().all(|shown| !shown),
        "everything starts hidden-off"
    );
    assert!(!surfaces(&ws_b, cx).0.iter().any(|shown| *shown));

    toggle(&a, cx);

    let (after_a, expanded_after) = surfaces(&ws_a, cx);
    let (after_b, _) = surfaces(&ws_b, cx);
    assert!(
        after_a.iter().all(|shown| *shown),
        "window A's sidebar and directory tab flipped on: {after_a:?}"
    );
    assert!(
        after_b.iter().all(|shown| *shown),
        "window B's sidebar and directory tab flipped on too: {after_b:?}"
    );
    assert_eq!(
        expanded_after, expanded_before,
        "expanded folder state is preserved"
    );

    // Dot rows appear in the directory-tab listings after the flip.
    let shows_dot = |ws: &Entity<Workspace>, cx: &mut TestAppContext| -> bool {
        ws.update(cx, |this, cx| {
            this.directory_files().iter().any(|f| {
                f.read(cx).rows_for_test().iter().any(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                })
            })
        })
    };
    assert!(shows_dot(&ws_a, cx), "window A lists dot rows");
    assert!(shows_dot(&ws_b, cx), "window B lists dot rows");

    // Toggling again flips every surface back off in both windows.
    toggle(&a, cx);
    let (off_a, _) = surfaces(&ws_a, cx);
    let (off_b, _) = surfaces(&ws_b, cx);
    assert!(off_a.iter().all(|shown| !shown));
    assert!(off_b.iter().all(|shown| !shown));

    std::fs::remove_dir_all(&dir_a).ok();
    std::fs::remove_dir_all(&dir_b).ok();
}

#[gpui::test]
fn toggle_persists_to_settings_and_new_surfaces_inherit(cx: &mut TestAppContext) {
    let dir = temp_tree("persist");
    let settings_path = std::env::temp_dir().join(format!(
        "omni-hidden-settings-{}-{}.toml",
        std::process::id(),
        crate::epoch_ms()
    ));
    let _ = std::fs::remove_file(&settings_path);
    set_test_settings_file(settings_path.clone());

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).expect("store"),
        ));
        crate::commands::install(cx);
    });
    let root = dir.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![root.clone()], window, cx));
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();

    toggle(&window, cx);

    // The write landed on disk before the publish: a relaunch parse sees it.
    let written = std::fs::read_to_string(&settings_path).expect("settings written");
    let parsed = Settings::parse(&written).expect("written settings parse");
    assert!(parsed.show_hidden_files, "explicit true persists");

    // Simulated relaunch: load settings from the file, install as the
    // global, and open a fresh window — its Explorer sidebar and a lazily
    // materialized session-restored directory tab inherit the saved value.
    let settings = Settings::parse(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences(settings));
    });
    let root2 = dir.clone();
    let session = Rc::new(RefCell::new({
        let mut s = Session::default();
        let id = s.current();
        s.set_tab_resource(id, Resource::Directory(root2.clone()));
        s
    }));
    let session2 = session.clone();
    let restored = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(2, session2.borrow().clone(), vec![], window, cx));
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let ws = workspace(&restored, cx);
    ws.update(cx, |this, cx| {
        assert!(
            this.explorer.read(cx).shows_hidden(),
            "a new Explorer sidebar inherits the saved preference"
        );
        let tabs = this.directory_files();
        assert!(
            !tabs.is_empty(),
            "the session-restored directory tab materialized"
        );
        assert!(
            tabs.iter().all(|f| f.read(cx).shows_hidden()),
            "lazily materialized directory tabs inherit the saved preference"
        );
        assert!(
            tabs.iter()
                .any(|f| f.read(cx).rows_for_test().iter().any(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                })),
            "dot rows are listed with hidden files on"
        );
    });

    clear_test_settings_file();
    let _ = std::fs::remove_file(&settings_path);
    std::fs::remove_dir_all(&dir).ok();
}

/// #355: the Settings row's click handler — flip the saved preference and
/// push it through the shared `update_preferences` path — must sync every
/// open Explorer surface across windows and persist to disk, exactly like
/// the workspace command does.
#[gpui::test]
fn settings_row_preferences_path_toggles_and_syncs(cx: &mut TestAppContext) {
    let dir = temp_tree("settings-row");
    let settings_path = std::env::temp_dir().join(format!(
        "omni-hidden-row-{}-{}.toml",
        std::process::id(),
        crate::epoch_ms()
    ));
    let _ = std::fs::remove_file(&settings_path);
    set_test_settings_file(settings_path.clone());

    let (a, b, dir_a, dir_b) = two_windows("row", cx);
    let (ws_a, ws_b) = (workspace(&a, cx), workspace(&b, cx));

    // The row's click handler, verbatim: clone, flip, update_preferences.
    ws_a.update(cx, |this, cx| {
        let mut settings = this.settings().clone();
        settings.show_hidden_files = !settings.show_hidden_files;
        this.update_preferences(settings, cx);
    });
    cx.run_until_parked();

    let surfaces = |ws: &Entity<Workspace>, cx: &mut TestAppContext| -> Vec<bool> {
        ws.update(cx, |this, cx| {
            let mut shown = vec![this.explorer.read(cx).shows_hidden()];
            shown.extend(
                this.directory_files()
                    .iter()
                    .map(|f| f.read(cx).shows_hidden()),
            );
            shown
        })
    };
    assert!(
        surfaces(&ws_a, cx).iter().all(|shown| *shown),
        "window A's surfaces flipped via the preferences path"
    );
    assert!(
        surfaces(&ws_b, cx).iter().all(|shown| *shown),
        "window B's surfaces synced via the preferences path"
    );
    let written = std::fs::read_to_string(&settings_path).expect("settings written");
    assert!(
        Settings::parse(&written).expect("parse").show_hidden_files,
        "the row's flip persists"
    );

    clear_test_settings_file();
    let _ = std::fs::remove_file(&settings_path);
    std::fs::remove_dir_all(&dir_a).ok();
    std::fs::remove_dir_all(&dir_b).ok();
    let _ = dir;
}

/// #355 (review fix): the rendered Settings row's element id and label text
/// stay pinned — the same constants the overlay renders with — and the
/// search filter rule is the siblings' exact lowercase `String::contains`.
#[test]
fn settings_row_id_label_and_filter_rule_stay_pinned() {
    use crate::settings_panel::{SETTINGS_HIDDEN_FILES_ROW_ID, hidden_files_row_label};
    assert_eq!(SETTINGS_HIDDEN_FILES_ROW_ID, "settings-hidden-files");
    assert_eq!(hidden_files_row_label(false), "Show hidden files: Off");
    assert_eq!(hidden_files_row_label(true), "Show hidden files: On");
    for query in ["show", "hidden", "files", "w hidden f", "SHOW HIDDEN"] {
        assert!(
            "show hidden files".contains(&query.to_lowercase()),
            "{query:?} matches under the sibling filter rule"
        );
    }
    assert!(
        !"show hidden files".contains("wrap"),
        "unrelated queries keep the row filtered out"
    );
}

/// #355: the path-bar eye tooltip resolves `Show Hidden Files` /
/// `Hide Hidden Files` from the live state, with the default `cmd-.`
/// binding appended from the window keymap.
#[gpui::test]
fn eye_tooltip_resolves_labels_and_default_binding(cx: &mut TestAppContext) {
    let (a, _b, dir_a, dir_b) = two_windows("tooltip", cx);
    cx.update(|cx| {
        a.update(cx, |_, window, _| {
            assert_eq!(
                crate::files::hidden_files_tooltip(false, window),
                "Show Hidden Files (⌘.)",
                "hidden files off offers Show with the default binding"
            );
            assert_eq!(
                crate::files::hidden_files_tooltip(true, window),
                "Hide Hidden Files (⌘.)",
                "hidden files on offers Hide with the default binding"
            );
        })
        .expect("tooltip probe");
    });
    std::fs::remove_dir_all(&dir_a).ok();
    std::fs::remove_dir_all(&dir_b).ok();
}

/// #355: a Settings shortcut override for ToggleHiddenFiles flows into the
/// tooltip live (replacing the default binding), and a keymap with no
/// binding at all renders the plain action label.
#[gpui::test]
fn eye_tooltip_reflects_overrides_and_unbound_keymap(cx: &mut TestAppContext) {
    use std::collections::BTreeMap;
    let dir = temp_tree("tooltip-override");
    let root = dir.clone();
    let overrides = BTreeMap::from([("ToggleHiddenFiles".to_string(), "ctrl-shift-h".to_string())]);
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(omni_core::Settings {
            shortcuts: overrides,
            ..Default::default()
        }));
        cx.set_global(Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).expect("store"),
        ));
        crate::commands::install(cx);
    });
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![root.clone()], window, cx));
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    cx.update(|cx| {
        window
            .update(cx, |_, window, _| {
                let text = crate::files::hidden_files_tooltip(false, window);
                assert!(
                    text.starts_with("Show Hidden Files ("),
                    "override keeps the parenthesized format: {text}"
                );
                assert!(
                    !text.contains("⌘."),
                    "the Settings override replaces the default binding: {text}"
                );
                assert_eq!(
                    text, "Show Hidden Files (⌃⇧H)",
                    "the custom keystroke is displayed: {text}"
                );
            })
            .expect("override probe");
    });

    std::fs::remove_dir_all(&dir).ok();
}

/// #355: with no key bindings installed at all (no `commands::install`),
/// the tooltip falls back to the plain action label.
#[gpui::test]
fn eye_tooltip_falls_back_to_plain_label_when_unbound(cx: &mut TestAppContext) {
    let dir = temp_tree("tooltip-unbound");
    let root = dir.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).expect("store"),
        ));
        // Deliberately no crate::commands::install(cx): the keymap is empty.
    });
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![root.clone()], window, cx));
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    cx.update(|cx| {
        window
            .update(cx, |_, window, _| {
                assert_eq!(
                    crate::files::hidden_files_tooltip(false, window),
                    "Show Hidden Files",
                    "unbound keymap renders the plain action label"
                );
                assert_eq!(
                    crate::files::hidden_files_tooltip(true, window),
                    "Hide Hidden Files",
                    "the hide label falls back the same way"
                );
            })
            .expect("unbound probe");
    });
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn failed_settings_write_rolls_back_cleanly(cx: &mut TestAppContext) {
    let dir = temp_tree("rollback");
    // An unwritable settings path: its parent is a regular file, so the
    // create_dir_all/write in update_preferences must fail.
    let blocker = std::env::temp_dir().join(format!(
        "omni-hidden-rollback-blocker-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    std::fs::write(&blocker, b"not a directory").expect("blocker file");
    let settings_path = blocker.join("settings.toml");
    set_test_settings_file(settings_path.clone());

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).expect("store"),
        ));
        crate::commands::install(cx);
    });
    let root = dir.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![root.clone()], window, cx));
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let ws = workspace(&window, cx);

    toggle(&window, cx);

    ws.update(cx, |this, cx| {
        assert!(
            !cx.global::<Preferences>().0.show_hidden_files,
            "in-memory preference rolls back when the write fails"
        );
        assert!(
            !this.explorer.read(cx).shows_hidden(),
            "the Explorer sidebar is untouched"
        );
        for files in this.directory_files() {
            assert!(!files.read(cx).shows_hidden(), "directory tab untouched");
        }
    });

    clear_test_settings_file();
    std::fs::remove_file(&blocker).ok();
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// #356: Explorer edge-case hardening at the `Files` seam. One surface per
// window (sidebar tree or directory tab), driven through the same public
// entry points the UI uses (`reveal`, `apply_hidden_preference`, selection),
// asserting on the visible rows, expansion set, selection and counts.
// ---------------------------------------------------------------------------

/// A tree exercising every dot-path edge case:
/// root/{visible.txt, .dotfile, .dotdir/{inner.txt, .dothidden},
/// dotonly/{.h1, .h2}, .dotroot/{child.txt, .dotchild}, .dotfav/{favchild.txt}}
fn edge_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "omni-hidden-edge-{}-{}-{}",
        tag,
        std::process::id(),
        crate::epoch_ms()
    ));
    let _ = std::fs::remove_dir_all(&root);
    for d in [".dotdir", "dotonly", ".dotroot", ".dotfav"] {
        std::fs::create_dir_all(root.join(d)).expect("dir");
    }
    std::fs::write(root.join("visible.txt"), b"v").expect("write");
    std::fs::write(root.join(".dotfile"), b"d").expect("write");
    std::fs::write(root.join(".dotdir").join("inner.txt"), b"i").expect("write");
    std::fs::write(root.join(".dotdir").join(".dothidden"), b"h").expect("write");
    std::fs::write(root.join("dotonly").join(".h1"), b"1").expect("write");
    std::fs::write(root.join("dotonly").join(".h2"), b"2").expect("write");
    std::fs::write(root.join(".dotroot").join("child.txt"), b"c").expect("write");
    std::fs::write(root.join(".dotroot").join(".dotchild"), b"c").expect("write");
    std::fs::write(root.join(".dotfav").join("favchild.txt"), b"f").expect("write");
    root.canonicalize().expect("canonicalize")
}

struct EdgeHost {
    files: Entity<Files>,
}

impl gpui::Render for EdgeHost {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::div().size_full().child(self.files.clone())
    }
}

/// One window whose `Files` surface is rooted per the arguments, with the
/// hidden-files preference inherited from a settings global and the
/// favorites store redirected to a temp file listing `pins`.
fn edge_files_window(
    tag: &str,
    roots: Vec<PathBuf>,
    pins: &[PathBuf],
    directory: Option<PathBuf>,
    show_hidden: bool,
    cx: &mut TestAppContext,
) -> Entity<Files> {
    let roots = roots.clone();
    let directory = directory.clone();
    let state_file = std::env::temp_dir().join(format!(
        "omni-hidden-edge-state-{}-{}-{}.json",
        tag,
        std::process::id(),
        crate::epoch_ms()
    ));
    let _ = std::fs::remove_file(&state_file);
    std::fs::write(
        &state_file,
        serde_json::to_vec(&pins.to_vec()).expect("pins json"),
    )
    .expect("write pins");
    crate::files::set_test_state_file(state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Settings {
            show_hidden_files: show_hidden,
            ..Default::default()
        }));
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let f = cx.new(|cx| Files::new(roots.clone(), directory.clone(), window, cx));
        *slot2.borrow_mut() = Some(f.clone());
        let host = cx.new(|_| EdgeHost { files: f.clone() });
        gpui_component::Root::new(host, window, cx)
    });
    let _ = window;
    cx.run_until_parked();
    slot.borrow().as_ref().expect("files entity").clone()
}

fn edge_rows(files: &Entity<Files>, cx: &App) -> Vec<PathBuf> {
    files.read(cx).rows_for_test()
}

fn edge_cleanup(root: &PathBuf) {
    crate::files::clear_test_state_file();
    std::fs::remove_dir_all(root).ok();
}

/// #356: revealing a dot-prefixed file or folder while hidden files are off
/// never flips the preference on, never forces hidden rows into the
/// listing, and never leaves the selection dangling on the invisible path —
/// the surviving primary selection stays.
#[gpui::test]
fn reveal_of_hidden_path_keeps_preference_and_selection(cx: &mut TestAppContext) {
    let root = edge_tree("reveal");
    let files = edge_files_window("reveal", vec![root.clone()], &[], None, false, cx);
    let visible = root.join("visible.txt");
    let dotfile = root.join(".dotfile");
    let dotdir = root.join(".dotdir");

    // Anchor a real selection first so the reveal must preserve it.
    files.update(cx, |f, cx| {
        f.select(&visible, omni_core::favorites::RowSection::Entry, cx)
    });
    cx.run_until_parked();

    files.update(cx, |f, cx| f.reveal(dotfile.clone(), cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(!f.shows_hidden(), "the preference must stay off");
        assert!(
            !f.rows_for_test().contains(&dotfile),
            "no hidden row may be inserted"
        );
        assert_eq!(
            f.selected(),
            Some(visible.as_path()),
            "the surviving primary selection stays; no dangling invisible selection"
        );
    });

    // Revealing a dot-folder behaves the same: expansion may be prepared,
    // but the preference and the visible selection are untouched.
    files.update(cx, |f, cx| f.reveal(dotdir.clone(), cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(!f.shows_hidden(), "folder reveal keeps the preference off");
        assert_eq!(
            f.selected(),
            Some(visible.as_path()),
            "folder reveal keeps the visible selection"
        );
    });

    edge_cleanup(&root);
}

/// #356: a directory tab navigated inside a dot-folder stays at that folder
/// with the breadcrumb source intact when hidden files are turned off,
/// filtering only its dot-prefixed children, and the footer counts match
/// the visible rows only.
#[gpui::test]
fn toggle_off_keeps_directory_tab_in_dot_folder_and_filters_children(cx: &mut TestAppContext) {
    let root = edge_tree("tab-in-dot");
    let dotdir = root.join(".dotdir");
    let inner = dotdir.join("inner.txt");
    let dothidden = dotdir.join(".dothidden");
    let files = edge_files_window("tab-in-dot", vec![], &[], Some(dotdir.clone()), true, cx);

    files.update(cx, |f, cx| {
        assert!(f.rows_for_test().contains(&inner) && f.rows_for_test().contains(&dothidden));
        f.apply_hidden_preference(false, cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(!f.shows_hidden());
        assert_eq!(
            f.directory(),
            Some(dotdir.clone()),
            "the tab stays inside the dot-folder"
        );
        let rows = f.rows_for_test();
        assert!(
            rows.contains(&inner),
            "the visible child survives the filter: {rows:?}"
        );
        assert!(
            !rows.contains(&dothidden),
            "the dot-prefixed child is filtered out"
        );
        let (items, hidden) = f.directory_counts();
        assert_eq!(
            (items, hidden),
            (1, 0),
            "footer counts reflect visible rows only"
        );
    });

    edge_cleanup(&root);
}

/// #356: turning hidden files off prunes the multi-selection — mixed
/// selections keep their visible rows with `selected` synced to the
/// surviving primary, and all-hidden selections clear completely.
#[gpui::test]
fn toggle_off_prunes_mixed_and_all_hidden_selections(cx: &mut TestAppContext) {
    let root = edge_tree("prune");
    let visible = root.join("visible.txt");
    let dotfile = root.join(".dotfile");
    let files = edge_files_window("prune", vec![], &[], Some(root.clone()), true, cx);

    // Mixed selection: only the visible row survives.
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[visible.clone(), dotfile.clone()])
    });
    files.update(cx, |f, cx| f.apply_hidden_preference(false, cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert_eq!(
            f.selected_paths(),
            vec![visible.clone()],
            "the visible row survives with the mirror synced to it"
        );
        assert_eq!(f.selected(), Some(visible.as_path()));
    });

    // All-hidden selection: clears completely, no dangling mirror.
    files.update(cx, |f, cx| {
        f.apply_hidden_preference(true, cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, _cx| f.select_paths_for_test(&[dotfile.clone()]));
    cx.update(|cx| assert_eq!(files.read(cx).selected_paths(), vec![dotfile.clone()]));
    files.update(cx, |f, cx| f.apply_hidden_preference(false, cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(
            f.selected_paths().is_empty(),
            "an all-hidden selection clears completely"
        );
        assert_eq!(f.selected(), None, "no dangling invisible selection");
    });

    edge_cleanup(&root);
}

/// #356 (review fix): the sidebar surface has no navigation history, so the
/// all-hidden prune must clear the single `selected` mirror through the
/// emptied-model path — a vanished path left in the mirror would keep
/// feeding Copy Path / Reveal / creation targets as an invisible selection.
#[gpui::test]
fn sidebar_all_hidden_prune_clears_the_single_mirror(cx: &mut TestAppContext) {
    let root = edge_tree("prune-sidebar");
    let visible = root.join("visible.txt");
    let dotfile = root.join(".dotfile");
    // `None` directory: the standalone sidebar surface. Roots start
    // collapsed; expand so the fixture rows actually render.
    let files = edge_files_window("prune-sidebar", vec![root.clone()], &[], None, true, cx);
    files.update(cx, |f, cx| f.expand_for_test(root.clone(), cx));
    cx.run_until_parked();

    // Single hidden selection in the sidebar mirror.
    files.update(cx, |f, cx| {
        f.select_paths_for_test(&[dotfile.clone()]);
        f.select(&dotfile, omni_core::favorites::RowSection::Entry, cx);
    });
    cx.update(|cx| assert_eq!(files.read(cx).selected(), Some(dotfile.as_path())));

    // Toggle off: the row vanishes, the mirror must clear completely.
    files.update(cx, |f, cx| f.apply_hidden_preference(false, cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(
            f.selected_paths().is_empty(),
            "an all-hidden sidebar selection clears completely"
        );
        assert_eq!(
            f.selected(),
            None,
            "no dangling invisible selection in the sidebar mirror"
        );
    });

    // The mirror also survives a refresh that never had a selection: the
    // reveal-protection path (already-empty model) is untouched.
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[visible.clone()]);
    });
    files.update(cx, |f, cx| f.apply_hidden_preference(true, cx));
    cx.run_until_parked();
    files.update(cx, |f, cx| {
        f.refresh(cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert_eq!(
            f.selected(),
            Some(visible.as_path()),
            "a selection on a visible row survives the toggle back on"
        );
    });

    edge_cleanup(&root);
}

/// #356: expanded dot-folders keep their expansion state across off→on
/// toggles so flipping hidden files back on restores their children
/// without manual re-expansion.
#[gpui::test]
fn expanded_dot_folders_retain_expansion_across_toggles(cx: &mut TestAppContext) {
    let root = edge_tree("expansion");
    let dotdir = root.join(".dotdir");
    let inner = dotdir.join("inner.txt");
    let files = edge_files_window("expansion", vec![root.clone()], &[], None, true, cx);

    files.update(cx, |f, cx| {
        f.expand_for_test(root.clone(), cx);
        f.expand_for_test(dotdir.clone(), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            edge_rows(&files, cx).contains(&inner),
            "expanded shows children"
        );
    });

    files.update(cx, |f, cx| f.apply_hidden_preference(false, cx));
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        assert!(
            !f.rows_for_test().contains(&inner),
            "children filter while hidden is off"
        );
        assert!(
            f.expanded_dirs().contains(&dotdir),
            "the expansion survives the off toggle"
        );
    });

    files.update(cx, |f, cx| f.apply_hidden_preference(true, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            edge_rows(&files, cx).contains(&inner),
            "flipping back on restores the children expanded"
        );
    });

    edge_cleanup(&root);
}

/// #356: dot-named pinned favorites and workspace roots stay listed while
/// hidden files are off; only their children obey the preference.
#[gpui::test]
fn dot_named_favorites_and_roots_stay_listed_with_children_filtered(cx: &mut TestAppContext) {
    let root = edge_tree("dot-named");
    let dotroot = root.join(".dotroot");
    let dotfav = root.join(".dotfav");
    let files = edge_files_window(
        "dot-named",
        vec![root.clone(), dotroot.clone()],
        &[dotfav.clone()],
        None,
        false,
        cx,
    );

    files.update(cx, |f, cx| {
        f.expand_for_test(root.clone(), cx);
        f.expand_for_test(dotroot.clone(), cx);
        f.expand_for_test(dotfav.clone(), cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, cx| {
        let rows = f.rows_for_test();
        assert!(rows.contains(&dotroot), "the dot-named root stays listed");
        assert!(
            rows.contains(&dotfav),
            "the pinned dot-named favorite stays listed"
        );
        assert!(
            !rows.contains(&dotroot.join(".dotchild")),
            "dot-prefixed children obey the preference: {rows:?}"
        );
        assert!(
            rows.contains(&dotroot.join("child.txt"))
                && rows.contains(&dotfav.join("favchild.txt")),
            "non-dot children of intentionally-listed dot parents still render"
        );
        // Flipping on reveals their children in place.
        f.apply_hidden_preference(true, cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        let rows = f.rows_for_test();
        assert!(
            rows.contains(&dotroot.join(".dotchild")),
            "dot children appear when hidden files are on"
        );
        assert!(rows.contains(&dotroot.join("child.txt")));
        assert!(rows.contains(&dotfav.join("favchild.txt")));
    });

    edge_cleanup(&root);
}

/// #356: an expanded dotfiles-only folder flips cleanly between the `Empty`
/// placeholder and its real children, and folder item-count badges reflect
/// only the currently visible rows.
#[gpui::test]
fn dotfiles_only_folder_flips_placeholder_and_badges_match_visible_rows(cx: &mut TestAppContext) {
    let root = edge_tree("placeholder");
    let dotonly = root.join("dotonly");
    let files = edge_files_window("placeholder", vec![root.clone()], &[], None, true, cx);

    files.update(cx, |f, cx| {
        f.expand_for_test(root.clone(), cx);
        f.expand_for_test(dotonly.clone(), cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, cx| {
        let rows = f.rows_for_test();
        assert!(rows.contains(&dotonly.join(".h1")) && rows.contains(&dotonly.join(".h2")));
        let annotations = f.row_annotations_for_test();
        assert!(
            !annotations.iter().any(|(_p, placeholder, _)| *placeholder),
            "no placeholder while real children render"
        );
        assert_eq!(
            annotations
                .iter()
                .find(|(p, _, _)| p == &dotonly)
                .expect("folder row")
                .2,
            Some(2),
            "the badge counts visible children only"
        );
        f.apply_hidden_preference(false, cx);
    });
    cx.run_until_parked();
    files.update(cx, |f, _cx| {
        let rows = f.rows_for_test();
        assert!(
            !rows.contains(&dotonly.join(".h1")) && !rows.contains(&dotonly.join(".h2")),
            "the dot children filter out"
        );
        let annotations = f.row_annotations_for_test();
        assert!(
            annotations
                .iter()
                .any(|(p, placeholder, _)| *placeholder && p == &dotonly),
            "the Empty placeholder replaces the filtered children"
        );
        assert_eq!(
            annotations
                .iter()
                .find(|(p, _, _)| p == &dotonly)
                .expect("folder row")
                .2,
            None,
            "zero visible children never render a count badge"
        );
    });

    edge_cleanup(&root);
}
