//! #354 windowed tests: the unified global Toggle Hidden Files command —
//! multi-window live sync, simulated relaunch persistence, lazy directory
//! tab materialization, and failed-save rollback through the test-only
//! settings file override seam.

use crate::files::Files;
use crate::{Database, Preferences, Workspace, clear_test_settings_file, set_test_settings_file};
use gpui::{Entity, TestAppContext, prelude::*};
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
    let roots = (dir_a.clone(), dir_b.clone());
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
