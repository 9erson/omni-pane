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
            assert_eq!(rows.len(), 14);
            for row in rows {
                assert_eq!(row.scope, CommandScope::Viewer(ViewerKind::Video));
                let expected = if row.command
                    == Command::Viewer(ViewerCommand::Video(VideoCommand::ClearTrim))
                {
                    0
                } else {
                    1
                };
                assert_eq!(
                    palette
                        .iter()
                        .filter(|(_, cmd)| *cmd == row.command)
                        .count(),
                    expected,
                    "{:?}",
                    row.command
                );
            }
            w.focus(&view.read(cx).focus_handle(cx), cx);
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
        crate::untyped(window)
            .update(cx, |_, w, cx| {
                w.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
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
                || matches!(
                    row.command,
                    Command::Convert
                        | Command::Optimize
                        | Command::GenerateThumbnail
                        | Command::CreateContactSheet
                )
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
        ("Export Metadata as JSON…", Command::ExportMetadata),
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
    assert_eq!(
        super::menu_for(std::path::Path::new("clip.mp4"), &Default::default()),
        expected
    );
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
        VideoCommand::ConvertToMp4,
        VideoCommand::ExportGif,
        VideoCommand::AddSubtitles,
        VideoCommand::Watermark,
    ]
    .map(|verb| Command::Viewer(ViewerCommand::Video(verb)));
    let menu = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.views[&ws.state.current()]
            .as_video()
            .expect("video tab")
            .read(cx)
            .menu_entries()
    });
    let sheet = build_cheatsheet(&Default::default());
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let palette = ws.palette_matches(w, cx);
            let toolbar = ws.tab_toolbar(ws.state.current(), w, cx).unwrap();
            for command in edits {
                let label = crate::command_registry::palette_label(&command).unwrap();
                let is_clear =
                    command == Command::Viewer(ViewerCommand::Video(VideoCommand::ClearTrim));
                assert_eq!(
                    palette.iter().any(|(_, c)| *c == command),
                    !is_clear,
                    "{label}"
                );
                assert!(
                    toolbar.tools().iter().any(|t| t.command == command),
                    "{label}"
                );
                assert_eq!(
                    menu.iter().any(|entry| matches!(entry,
                        crate::viewer_shell::ViewerMenuEntry::Row(row) if row.command == command)),
                    !is_clear,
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

    // #648: each verb opens its own sheet, on this file.
    for (verb, operation, target) in [
        (
            VideoCommand::ExportGif,
            OperationKind::Convert,
            FormatId::Gif,
        ),
        (
            VideoCommand::AddSubtitles,
            OperationKind::Subtitles,
            FormatId::Mp4,
        ),
        (
            VideoCommand::Watermark,
            OperationKind::Watermark,
            FormatId::Mp4,
        ),
    ] {
        run(cx, verb);
        let (opened, selected, ..) = overlay(cx).unwrap();
        assert_eq!((opened, selected), (operation, Some(target)), "{verb:?}");
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.convert_sheet_cancel(w, cx))
            })
            .unwrap();
    }

    // The animation runs as a job when this machine has FFmpeg.
    let engines = omni_core::tools::registry();
    cx.update(|cx| cx.set_global(crate::engines::LocalEngines::new(engines)));
    run(cx, VideoCommand::ExportGif);
    if engines.tool(omni_core::tools::ToolId::Ffmpeg).is_some() {
        for _ in 0..200 {
            if overlay(cx).is_some_and(|sheet| sheet.3) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            cx.run_until_parked();
        }
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.convert_sheet_run(w, cx))
            })
            .unwrap();
        let gif = dir.path().join("clip.gif");
        for _ in 0..400 {
            cx.run_until_parked();
            if gif.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(std::fs::read(&gif).unwrap().starts_with(b"GIF89a"));
    } else {
        eprintln!("skipped: no FFmpeg");
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.convert_sheet_cancel(w, cx))
            })
            .unwrap();
    }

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

/// #638: an MKV's card offers MP4, the sheet explains a missing FFmpeg, and
/// the Inspector gains FFprobe's streams once a (fake) probe answers.
#[gpui::test]
fn mkv_card_converts_and_streams_reach_the_inspector(cx: &mut TestAppContext) {
    use omni_core::convert::{FormatId, OperationKind};
    use omni_core::tools::{ToolId, ToolProbe, ToolRegistry};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    struct FakeFfprobe(PathBuf);
    impl ToolProbe for FakeFfprobe {
        fn locate(&self, binary: &str) -> Option<PathBuf> {
            (binary == "ffprobe").then(|| self.0.clone())
        }
        fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
            Some("ffprobe version 9.1".into())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("clip.mkv");
    std::fs::write(&path, b"\x1A\x45\xDF\xA3matroska").unwrap();
    let script = root.join("ffprobe");
    std::fs::write(
        &script,
        "#!/bin/sh\necho '{\"streams\":[{\"index\":0,\"codec_type\":\"video\",\
         \"codec_name\":\"h264\",\"width\":640,\"height\":360}]}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        cx.set_global(crate::engines::LocalEngines::new(Box::leak(Box::new(
            ToolRegistry::new(FakeFfprobe(script)),
        ))));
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

    let view = cx.update(|cx| {
        workspace
            .read(cx)
            .active_view()
            .unwrap()
            .as_video()
            .unwrap()
            .clone()
    });
    let rows = cx.update(|cx| view.read(cx).metadata());
    assert!(
        rows.contains(&("Video 1".into(), "h264 · 640×360".into())),
        "{rows:?}"
    );

    let mut visual = gpui::VisualTestContext::from_window(*window, cx);
    let button = visual.debug_bounds("video-convert-to-mp4").unwrap();
    visual.simulate_click(button.center(), Default::default());
    visual.run_until_parked();
    cx.update(|cx| {
        let Some(Overlay::Convert(sheet)) = &workspace.read(cx).overlay else {
            panic!("convert sheet")
        };
        assert_eq!(sheet.operation, OperationKind::Convert);
        assert_eq!(sheet.selected_target, Some(FormatId::Mp4));
        // Only FFprobe is "installed", so the run is explained, not offered.
        assert!(!sheet.can_run());
        assert_eq!(
            sheet.selected_option().unwrap().availability.reason(),
            Some("Requires FFmpeg (not installed)")
        );
    });
}

/// A playable clip in the active window, with its workspace.
fn open_clip(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    gpui::WindowHandle<gpui_component::Root>,
    gpui::Entity<Workspace>,
    gpui::Entity<super::VideoView>,
) {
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
        let ws = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        workspace = Some(ws.clone());
        gpui_component::Root::new(ws, w, cx)
    });
    let workspace = workspace.unwrap();
    window.update(cx, |_, w, _| w.activate_window()).unwrap();
    cx.run_until_parked();
    let video = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.active_view().unwrap().as_video().unwrap().clone()
    });
    (dir, window, workspace, video)
}

#[gpui::test]
fn a_player_attached_again_is_put_back_in_its_pane(cx: &mut TestAppContext) {
    let (_dir, window, workspace, video) = open_clip(cx);
    let placed = |cx: &mut TestAppContext| video.read_with(cx, |v, _| v.host.placed());
    let pane = placed(cx).expect("the first frame places the player");
    let run = |cx: &mut TestAppContext, command: Command| {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.run(command, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
    };
    run(cx, Command::NewTab);
    assert_eq!(placed(cx), None, "leaving the tab takes the player down");
    run(cx, Command::PreviousTab);
    assert_eq!(placed(cx), Some(pane));
}

#[gpui::test]
fn the_player_ends_above_a_job_pill_while_it_shows(cx: &mut TestAppContext) {
    use omni_core::jobs::{ConcurrencyClass, Job, JobKind};
    let (_dir, window, _, video) = open_clip(cx);
    let placed = |cx: &mut TestAppContext| video.read_with(cx, |v, _| v.host.placed().unwrap());
    let pane = placed(cx);
    let id = cx.update(|cx| {
        let work = |_: &omni_core::jobs::JobContext, _: &std::path::Path| Ok(());
        let items = vec!["item".into()];
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::CpuBounded,
            "Test",
            items,
            work,
        );
        crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.submit(job, cx))
    });
    cx.run_until_parked();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    let pill = visual.debug_bounds("job-finished").expect("pill");
    assert!(pill.top() < pane.bottom(), "the pill lies over the video");
    let shorter = placed(cx);
    assert_eq!(
        (shorter.origin, shorter.size.width),
        (pane.origin, pane.size.width)
    );
    assert!(shorter.bottom() < pill.top());
    // The room comes back with the pill gone.
    cx.update(|cx| crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.dismiss(id, cx)));
    cx.run_until_parked();
    assert_eq!(placed(cx), pane);
}
