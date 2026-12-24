use crate::{Database, Preferences, Workspace, commands::Command};
use gpui::{AppContext, TestAppContext};
use gpui_component::Root;
use omni_core::{Session, Store};
use std::{fs, path::Path};

#[gpui::test]
fn archive_commands_follow_the_live_listing_and_report_completion(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-unpack-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("sample.rar");
    let source = include_bytes!("../../omni-core/src/pager/fixtures/basic.rar");
    fs::write(&path, source).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let rows = ws.palette_matches(w, cx);
                for (label, cmd) in [
                    ("Extract Archive…", Command::ExtractArchive),
                    ("Extract Here", Command::ExtractHere),
                ] {
                    assert!(rows.contains(&(label.into(), cmd)));
                }
                let file_op = crate::files::OperationGuard::acquire(cx, false).unwrap();
                ws.run(Command::ExtractHere, w, cx);
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Another file operation"))
                );
                drop(file_op);
                ws.run_palette_command(Command::ExtractHere, w, cx);
                assert!(crate::files::OperationGuard::acquire(cx, false).is_none());
                ws.run(Command::ExtractHere, w, cx);
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Another file operation"))
                );
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"hello rar\n");
    assert_eq!(fs::read(dir.join("sample.rar")).unwrap(), source);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Extracted 2 files"))
                );
                let view = ws.archive_listing_active(cx).unwrap();
                view.update(cx, |view, cx| view.show_hex(w, cx));
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(
                    !ws.palette_matches(w, cx).iter().any(|(_, cmd)| matches!(
                        cmd,
                        Command::ExtractHere | Command::ExtractArchive
                    ))
                );
                ws.run(Command::ExtractHere, w, cx);
                ws.run(Command::NewTab, w, cx);
                assert!(
                    !ws.palette_matches(w, cx).iter().any(|(_, cmd)| matches!(
                        cmd,
                        Command::ExtractHere | Command::ExtractArchive
                    ))
                );
                ws.run(Command::ExtractHere, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!dir.join("docs/note-1.txt").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn collision_sheet_gates_the_run_and_answers_drive_it(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-conflict-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("sample.rar");
    let source = include_bytes!("../../omni-core/src/pager/fixtures/basic.rar");
    fs::write(&path, source).unwrap();
    // A colliding destination file: the sheet must gate every write.
    fs::create_dir(dir.join("docs")).unwrap();
    fs::write(dir.join("docs/note.txt"), b"old").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();

    // Extract Here → collisions → the sheet opens, nothing written yet.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::ExtractHere, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(matches!(
                    ws.overlay,
                    Some(crate::commands::Overlay::Conflict(_))
                ));
            });
            let _ = w;
        })
        .unwrap();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"old");

    // Cancel: the sheet closes, nothing was written, the toast says so.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.conflict_cancelled(w, cx));
        })
        .unwrap();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay.is_none());
                assert!(ws.toasts.toasts().iter().any(|t| {
                    t.text
                        .contains("Extraction cancelled · nothing was written")
                }));
            });
            let _ = w;
        })
        .unwrap();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"old");

    // Again: per-entry Replace, then Extract — the chosen answer lands.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::ExtractHere, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(matches!(
                    ws.overlay,
                    Some(crate::commands::Overlay::Conflict(_))
                ));
                ws.conflict_row_clicked("docs/note.txt", true, w, cx);
                ws.conflict_extract_clicked(w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"hello rar\n");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay.is_none());
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Extracted 2 files"))
                );
            });
            let _ = w;
        })
        .unwrap();

    // Skip All keeps the existing file and still writes the rest.
    fs::write(dir.join("docs/note.txt"), b"old").unwrap();
    fs::remove_file(dir.join("readme.md")).unwrap();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::ExtractHere, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.conflict_replace_all_clicked(false, w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"old");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let texts: Vec<String> =
                    ws.toasts.toasts().iter().map(|t| t.text.clone()).collect();
                assert!(
                    ws.toasts.toasts().iter().any(|t| {
                        t.text.contains("1 name already existed") && t.text.contains("1 skipped")
                    }),
                    "toasts: {texts:?} · overlay: {:?}",
                    ws.overlay.is_some()
                );
            });
            let _ = w;
        })
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
}

/// #416 meets #415: a tab unlocked with a session password must keep that
/// password when the collision sheet gates the run. Replace writes the
/// encrypted member; Skip keeps the existing file and says so honestly —
/// neither path degrades into a passwordless "Encrypted" skip.
#[gpui::test]
fn collision_sheet_run_keeps_the_session_password(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-conflict-password-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("vault.7z");
    let source = include_bytes!("../../omni-core/src/pager/testdata/encrypted.7z");
    fs::write(&path, source).unwrap();
    // The collision: an existing vault.txt in the destination.
    fs::write(dir.join("vault.txt"), b"old").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();

    // Unlock the tab's session the way the password card does.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::UnlockArchive, w, cx);
                let crate::commands::Overlay::Password(sheet) = ws.overlay().unwrap() else {
                    panic!("the password card is open");
                };
                sheet
                    .input
                    .update(cx, |input, cx| input.set_value("secret", w, cx));
                ws.password_verify_clicked(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay().is_none());
                let view = ws.archive_listing_active(cx).unwrap();
                assert_eq!(view.read(cx).password.as_deref(), Some("secret"));
            })
        })
        .unwrap();

    // Extract Here into the colliding destination: the sheet opens, and
    // its run must carry the session password.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::ExtractHere, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(matches!(
                    ws.overlay,
                    Some(crate::commands::Overlay::Conflict(_))
                ));
                ws.conflict_replace_all_clicked(true, w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    // Replace: the encrypted member is really written, not skipped as
    // "Encrypted", and the tab stays unlocked — no card re-offer.
    assert_eq!(fs::read(dir.join("vault.txt")).unwrap(), b"hush hush");
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay.is_none());
                let texts: Vec<String> =
                    ws.toasts.toasts().iter().map(|t| t.text.clone()).collect();
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Extracted 1 file")
                            && !t.text.contains("Encrypted")),
                    "toasts: {texts:?}"
                );
                assert!(!matches!(
                    ws.overlay(),
                    Some(crate::commands::Overlay::Password(_))
                ));
            })
        })
        .unwrap();

    // Skip All: the existing file stays and the toast accounts for the
    // collision honestly instead of reporting an encrypted skip.
    fs::write(dir.join("vault.txt"), b"old").unwrap();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::ExtractHere, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(matches!(
                    ws.overlay,
                    Some(crate::commands::Overlay::Conflict(_))
                ));
                ws.conflict_replace_all_clicked(false, w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("vault.txt")).unwrap(), b"old");
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                let texts: Vec<String> =
                    ws.toasts.toasts().iter().map(|t| t.text.clone()).collect();
                assert!(
                    ws.toasts.toasts().iter().any(|t| {
                        t.text.contains("1 name already existed")
                            && t.text.contains("1 skipped")
                            && !t.text.contains("Encrypted")
                    }),
                    "toasts: {texts:?}"
                );
                assert!(!matches!(
                    ws.overlay(),
                    Some(crate::commands::Overlay::Password(_))
                ));
            })
        })
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
}
