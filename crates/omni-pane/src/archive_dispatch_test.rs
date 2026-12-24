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
