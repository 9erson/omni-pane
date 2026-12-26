use crate::text_input::SetText as _;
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
            workspace.update(cx, |ws, _cx| {
                assert!(matches!(
                    ws.overlay,
                    Some(crate::commands::Overlay::Conflict(_))
                ));
            });
            let _ = w;
        })
        .unwrap();
    assert_eq!(fs::read(dir.join("docs/note.txt")).unwrap(), b"old");
    {
        use crate::accessibility_tree::AccessibilityTree;
        use gpui::Role;
        let tree = AccessibilityTree::connect(window, cx);
        let dialog = tree.within(Role::Dialog, "Extraction Collisions");
        assert!(
            tree.node(Role::Dialog, "Extraction Collisions")
                .contains_focus()
        );
        dialog.assert_actionable_nodes_are_named();
        assert!(dialog.all(Role::Label).iter().any(|text| {
            text.name()
                .is_some_and(|name| name.contains("in the archive already exist"))
        }));
        let replace_all = dialog.node(Role::Button, "Replace All");
        assert_eq!(
            replace_all.property("description"),
            "Destructive: overwrites every existing file"
        );
        assert_eq!(
            dialog.node(Role::Button, "Extract").property("description"),
            "Default action"
        );
    }

    // Cancel: the sheet closes, nothing was written, the toast says so.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.conflict_cancelled(w, cx));
        })
        .unwrap();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, _cx| {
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
            workspace.update(cx, |ws, _cx| {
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
            workspace.update(cx, |ws, _cx| {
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
                    .update(cx, |input, cx| input.set_text("secret", w, cx));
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
            workspace.update(cx, |ws, _cx| {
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
            workspace.update(cx, |ws, _cx| {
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

#[gpui::test]
fn extraction_runs_on_job_manager_with_no_password_leak(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-job-extract-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("vault.7z");
    let source = include_bytes!("../../omni-core/src/pager/testdata/encrypted.7z");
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
                ws.run(Command::UnlockArchive, w, cx);
                let crate::commands::Overlay::Password(sheet) = ws.overlay().unwrap() else {
                    panic!("password card open");
                };
                sheet
                    .input
                    .update(cx, |input, cx| input.set_text("secret", w, cx));
                ws.password_verify_clicked(w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::ExtractHere, w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("vault.txt")).unwrap(), b"hush hush");
    cx.update(|cx| {
        let jobs = crate::jobs::JobManager::global(cx);
        let queue = jobs.read(cx).queue();
        assert!(!jobs.read(cx).has_active());
        let record = queue
            .recent()
            .find(|r| r.kind() == omni_core::jobs::JobKind::ArchiveExtract)
            .expect("finished archive job in history");
        assert_eq!(record.state(), omni_core::jobs::JobState::Succeeded);
        assert!(!record.title().contains("secret"));
        assert!(!record.progress().label.contains("secret"));
        assert!(
            jobs.read(cx)
                .pills()
                .iter()
                .any(|p| p.label.contains("Extracted 1 file") && !p.label.contains("secret"))
        );
    });
    fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn bzip2_xz_and_zstd_archives_open_and_extract_via_job_manager(cx: &mut TestAppContext) {
    // Tiny fixtures produced with `bzip2 -1`, `xz -1`, and `zstd -1`.
    const BZ2: &[u8] = &[
        0x42, 0x5a, 0x68, 0x31, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0xdf, 0xe2, 0xbe, 0x28, 0x00,
        0x00, 0x01, 0x19, 0x80, 0x40, 0x00, 0x10, 0x00, 0x10, 0x08, 0x80, 0x10, 0x20, 0x00, 0x22,
        0x18, 0x68, 0x30, 0x04, 0x52, 0x98, 0x5d, 0xc9, 0x14, 0xe1, 0x42, 0x43, 0x7f, 0x8a, 0xf8,
        0xa0,
    ];
    const XZ: &[u8] = &[
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4, 0x46, 0x04, 0xc0, 0x09,
        0x05, 0x21, 0x01, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf8, 0x09,
        0x3b, 0x6a, 0x01, 0x00, 0x04, 0x78, 0x7a, 0x20, 0x6f, 0x6b, 0x00, 0x00, 0x00, 0x00, 0xc9,
        0x2c, 0x44, 0x70, 0x74, 0xbd, 0x18, 0xa4, 0x00, 0x01, 0x25, 0x05, 0x43, 0x91, 0x1f, 0xb8,
        0x1f, 0xb6, 0xf3, 0x7d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
    ];
    const ZST: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x48, 0x31, 0x00, 0x00, 0x7a, 0x73, 0x74, 0x20, 0x6f, 0x6b,
        0x7b, 0x41, 0xc2, 0xe6,
    ];
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    for (filename, bytes, out_name, expected) in [
        ("note.txt.bz2", BZ2, "note.txt", b"bz2 ok".as_slice()),
        ("note.txt.xz", XZ, "note.txt", b"xz ok".as_slice()),
        ("note.txt.zst", ZST, "note.txt", b"zst ok".as_slice()),
    ] {
        let dir = std::env::temp_dir().join(format!(
            "omni-stream-{filename}-{}-{}",
            std::process::id(),
            crate::epoch_ms()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(filename);
        fs::write(&path, bytes).unwrap();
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
                    assert!(
                        ws.archive_listing_active(cx).is_some(),
                        "{filename} should open as archive listing"
                    );
                    ws.run(Command::ExtractHere, w, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            fs::read(dir.join(out_name)).unwrap(),
            expected,
            "{filename}"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
