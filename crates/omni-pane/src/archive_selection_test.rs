use crate::{Database, Preferences, Workspace, commands::Command};
use gpui::{AppContext, TestAppContext};
use gpui_component::Root;
use omni_core::{Session, Store};
use std::{fs, io::Write, path::Path};

// Programmatic fixture, as the listing tests do: entry order defines the
// ⇧-click range order in the listing.
fn zip_fixture(path: &Path, members: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (name, data) in members {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-sel-{tag}-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    dir
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
}

#[gpui::test]
fn archive_listing_selection_follows_explorer_semantics(cx: &mut TestAppContext) {
    let dir = temp_dir("semantics");
    let path = dir.join("bundle.zip");
    zip_fixture(
        &path,
        &[
            ("notes.txt", b"hello".as_slice()),
            ("docs/deep/file.md", b"md".as_slice()),
            ("docs/a.txt", b"a".as_slice()),
            ("b.txt", b"b".as_slice()),
        ],
    );
    init(cx);
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let owned = path.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![owned], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let view = ws.archive_listing_active(cx).unwrap();
                view.update(cx, |v, _cx| {
                    assert_eq!(v.archive_selected_names(), Vec::<String>::new());
                });
                // ⌘-click toggles without navigating: the listing stays.
                view.update(cx, |v, cx| {
                    v.archive_row_clicked("docs/a.txt", true, false, w, cx)
                });
                assert!(ws.archive_listing_active(cx).is_some());
                view.update(cx, |v, _cx| {
                    assert_eq!(v.archive_selected_names(), ["docs/a.txt"]);
                });
                view.update(cx, |v, cx| {
                    v.archive_row_clicked("b.txt", true, false, w, cx)
                });
                view.update(cx, |v, _cx| {
                    assert_eq!(v.archive_selected_names(), ["b.txt", "docs/a.txt"]);
                });
                // ⇧-click extends from the fixed anchor as a range over the
                // listing order, replacing the previous selection.
                view.update(cx, |v, cx| {
                    v.archive_row_clicked("docs/deep/file.md", false, true, w, cx)
                });
                view.update(cx, |v, _cx| {
                    assert_eq!(
                        v.archive_selected_names(),
                        ["docs/a.txt", "docs/deep/file.md"]
                    );
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                // ⌘A through the shared command funnel selects every
                // enabled entry in the listing.
                ws.run(Command::SelectAll, w, cx);
                let view = ws.archive_listing_active(cx).unwrap();
                view.update(cx, |v, _cx| {
                    assert_eq!(
                        v.archive_selected_names(),
                        ["b.txt", "docs/a.txt", "docs/deep/file.md", "notes.txt"]
                    );
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                // A plain click collapses to one row and opens the member:
                // the listing deactivates.
                let view = ws.archive_listing_active(cx).unwrap();
                view.update(cx, |v, cx| {
                    v.archive_row_clicked("notes.txt", false, false, w, cx)
                });
                assert!(ws.archive_listing_active(cx).is_none());
                view.update(cx, |v, _cx| {
                    assert_eq!(v.archive_selected_names(), ["notes.txt"]);
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn extract_selected_here_writes_only_the_selection(cx: &mut TestAppContext) {
    let dir = temp_dir("extract");
    let path = dir.join("bundle.zip");
    zip_fixture(
        &path,
        &[
            ("notes.txt", b"hello".as_slice()),
            ("docs/deep/file.md", b"md".as_slice()),
        ],
    );
    init(cx);
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let owned = path.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![owned], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                // With nothing selected the command refuses before picking
                // a destination or touching the guard.
                ws.run(Command::ExtractSelectedHere, w, cx);
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Select entries"))
                );
                // The command row and its Here sibling are live on the
                // listing's palette and context menu surface.
                let rows = ws.palette_matches(w, cx);
                assert!(rows.contains(&("Extract Selected…".into(), Command::ExtractSelected)));
                assert!(
                    rows.contains(&("Extract Selected Here".into(), Command::ExtractSelectedHere))
                );
                let view = ws.archive_listing_active(cx).unwrap();
                view.update(cx, |v, cx| {
                    v.archive_row_clicked("docs/deep/file.md", true, false, w, cx)
                });
                ws.run(Command::ExtractSelectedHere, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("docs/deep/file.md")).unwrap(), b"md");
    assert!(
        !dir.join("notes.txt").exists(),
        "unselected entries must not be extracted"
    );
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, _| {
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Extracted 1 file"))
                );
            })
        })
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
}
