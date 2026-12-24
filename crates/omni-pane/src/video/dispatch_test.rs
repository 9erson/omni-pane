//! Exercise the installed keymap and command runner in a real workspace.
use crate::command_registry::{CommandScope, PALETTE_COMMANDS};
use crate::shortcuts_sheet::{ShortcutCategory, build_cheatsheet};
use crate::viewer_commands::{VideoCommand, ViewerCommand};
use crate::{Command, Database, Overlay, Preferences, Workspace};
use gpui::{AppContext, Focusable, TestAppContext};
use omni_core::{Resource, Session, Store, ViewerKind};

#[gpui::test]
fn video_palette_shortcuts_and_space_follow_focus(cx: &mut TestAppContext) {
    let path = std::env::temp_dir().join(format!("omni-video-space-{}.mp4", std::process::id()));
    std::fs::write(&path, b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut workspace = None;
    let window = cx.add_window(|w, cx| {
        let ws = cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], w, cx));
        workspace = Some(ws.clone());
        gpui_component::Root::new(ws, w, cx)
    });
    let workspace = workspace.unwrap();
    cx.run_until_parked();
    let video = window
        .update(cx, |_, w, cx| {
            w.activate_window();
            let ws = workspace.read(cx);
            let view = ws.active_view().unwrap().as_video().unwrap().clone();
            let palette = ws.palette_matches(w, cx);
            let rows: Vec<_> = PALETTE_COMMANDS
                .iter()
                .filter(|row| matches!(row.command, Command::Viewer(ViewerCommand::Video(_))))
                .collect();
            assert_eq!(rows.len(), 10);
            for row in rows {
                assert_eq!(row.scope, CommandScope::Viewer(ViewerKind::Video));
                assert_eq!(
                    palette
                        .iter()
                        .filter(|(_, cmd)| *cmd == row.command)
                        .count(),
                    1
                );
            }
            w.focus(&view.read(cx).focus_handle(cx));
            view
        })
        .unwrap();
    cx.run_until_parked();
    let sheet = build_cheatsheet(&Default::default());
    let entries = &sheet
        .iter()
        .find(|s| s.category == ShortcutCategory::Viewers)
        .unwrap()
        .entries;
    let play = Command::Viewer(ViewerCommand::Video(VideoCommand::PlayPause));
    let label = crate::command_registry::palette_label(&play).unwrap();
    let hints: Vec<_> = entries
        .iter()
        .filter(|e| e.action == label)
        .map(|e| e.shortcut.as_str())
        .collect();
    assert_eq!(hints, ["Space"]);

    let key = |cx: &mut TestAppContext, key: &str| {
        window
            .update(cx, |_, w, cx| {
                w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    };
    let playing = |cx: &mut TestAppContext| cx.update(|cx| video.read(cx).is_playing());
    assert!(!playing(cx));
    key(cx, "space");
    assert!(playing(cx));
    key(cx, "space");
    assert!(!playing(cx));

    key(cx, "cmd-k");
    key(cx, "space");
    cx.update(|cx| {
        let Some(Overlay::Palette { input, .. }) = &workspace.read(cx).overlay else {
            panic!("palette input")
        };
        assert_eq!(input.read(cx).value().as_ref(), " ");
    });
    assert!(!playing(cx));
    key(cx, "escape");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::SplitRight, w, cx);
                ws.run(Command::NewTab, w, cx);
                assert!(
                    !ws.palette_matches(w, cx)
                        .iter()
                        .any(|(_, cmd)| matches!(cmd, Command::Viewer(ViewerCommand::Video(_))))
                );
            })
        })
        .unwrap();
    cx.run_until_parked();
    key(cx, "space");
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let Resource::Editor(doc) = ws.state.tab(ws.state.current()).unwrap().resource else {
            panic!("split editor")
        };
        assert_eq!(ws.buffers.text(doc), Some(" "));
    });
    assert!(!playing(cx));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn menu_matches_the_registry_then_offers_local_file_handoff() {
    use crate::viewer_shell::{ViewerMenuEntry, ViewerMenuRow};
    let mut expected: Vec<_> = PALETTE_COMMANDS
        .iter()
        .filter(|row| {
            row.scope == CommandScope::Viewer(ViewerKind::Video)
                || matches!(row.command, Command::Convert | Command::Optimize)
        })
        .map(|row| {
            ViewerMenuEntry::Row(ViewerMenuRow {
                label: row.label.into(),
                command: row.command,
            })
        })
        .collect();
    expected.push(ViewerMenuEntry::Separator);
    for (label, command) in [
        ("Show in Finder", Command::ShowInFinder),
        ("Open With…", Command::OpenWith),
        // #464: the Share Sheet rides the shared handoff tail.
        ("Share…", Command::Share),
    ] {
        expected.push(ViewerMenuEntry::Row(ViewerMenuRow {
            label: label.into(),
            command,
        }));
    }
    assert_eq!(super::menu_rows(), expected);
}

/// #627: every file verb reaches the menu, cheatsheet and Inspector, markers
/// pre-fill the sheet without being persisted, and Run writes a sibling copy.
#[gpui::test]
fn video_edit_verbs_prefill_the_sheet_and_run_as_jobs(cx: &mut TestAppContext) {
    use omni_core::convert::{FormatId, OperationKind, OptionValue};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("clip.mp4");
    let bytes = include_bytes!("../../../omni-core/src/video_convert/testdata/clip.mp4");
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    cx.executor().allow_parking();
    let mut workspace = None;
    let window = cx.add_window(|w, cx| {
        let ws = cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], w, cx));
        workspace = Some(ws.clone());
        gpui_component::Root::new(ws, w, cx)
    });
    let workspace = workspace.unwrap();
    cx.run_until_parked();

    let edits = [
        VideoCommand::SetTrimStart,
        VideoCommand::SetTrimEnd,
        VideoCommand::ClearTrim,
        VideoCommand::Trim,
        VideoCommand::ExtractAudio,
        VideoCommand::CaptureFrame,
    ]
    .map(|verb| Command::Viewer(ViewerCommand::Video(verb)));
    let menu = super::menu_rows();
    let sheet = build_cheatsheet(&Default::default());
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let palette = ws.palette_matches(w, cx);
            let inspector = crate::inspector::inspector_rows(
                ws.state.tab(ws.state.current()),
                None,
                None,
                Some(&path),
                None,
            );
            for command in edits {
                let label = crate::command_registry::palette_label(&command).unwrap();
                assert!(palette.iter().any(|(_, c)| *c == command), "{label}");
                assert!(inspector.iter().any(|(_, c)| *c == command), "{label}");
                assert!(
                    menu.iter().any(|entry| matches!(entry,
                        crate::viewer_shell::ViewerMenuEntry::Row(row) if row.command == command)),
                    "{label}"
                );
                assert!(
                    sheet
                        .iter()
                        .any(|s| s.entries.iter().any(|e| e.action == label)),
                    "{label}"
                );
            }
        })
        .unwrap();

    let run = |cx: &mut TestAppContext, verb: VideoCommand| {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.run(Command::Viewer(ViewerCommand::Video(verb)), w, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
    };
    let overlay = |cx: &mut TestAppContext| {
        cx.update(|cx| match &workspace.read(cx).overlay {
            Some(Overlay::Convert(sheet)) => Some((
                sheet.operation,
                sheet.selected_target,
                sheet.values.get("trim").cloned(),
                sheet.can_run(),
            )),
            _ => None,
        })
    };
    let range = |start_ms, end_ms| Some(OptionValue::TimeRange { start_ms, end_ms });

    run(cx, VideoCommand::ExtractAudio);
    assert_eq!(
        overlay(cx),
        Some((
            OperationKind::Convert,
            Some(FormatId::M4a),
            range(0, 3000),
            true
        ))
    );
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.convert_sheet_cancel(w, cx))
        })
        .unwrap();

    run(cx, VideoCommand::SetTrimStart);
    let view = cx.update(|cx| {
        workspace
            .read(cx)
            .active_view()
            .unwrap()
            .as_video()
            .unwrap()
            .clone()
    });
    assert_eq!(
        cx.update(|cx| view.read(cx).trim_markers()),
        (Some(0), None)
    );
    run(cx, VideoCommand::Trim);
    assert_eq!(
        overlay(cx),
        Some((
            OperationKind::Trim,
            Some(FormatId::Mp4),
            range(0, 3000),
            true
        ))
    );
    let resource = cx.update(|cx| view.read(cx).resource());
    assert_eq!(
        resource,
        Resource::Media {
            path: path.clone(),
            state: omni_core::MediaState::Video {}
        }
    );

    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.convert_sheet_run(w, cx))
        })
        .unwrap();
    let out = dir.path().join("clip-trim.mp4");
    for _ in 0..200 {
        cx.run_until_parked();
        if out.exists() {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(out.exists());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}
