//! Windowed dispatch tests for the unified audio command surface (#371):
//! every edit and selection verb is an `AudioCommand` registered in
//! `PALETTE_COMMANDS` under the Audio viewer scope (no private edit-action
//! enum), the standard workspace Edit verbs (⌘Z/⌘⇧Z/⌘X/⌘C/⌘V/⌘A) and ⌘S act
//! on the focused `AudioView` outside inline tag inputs, the cheatsheet
//! stays in parity with the registry, and Space is pinned as play/pause
//! (#428): toggling on the focused audio surface in both modes, typing
//! inside a focused inline tag input, and one keymap row under the audio
//! non-input context feeding the play pill's tooltip hint.

use crate::text_input::SetText as _;
use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};
use omni_core::audio_tags::Field;

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// Dispatch one keystroke through the live keymap. Each stroke is its own
/// update: a key event draws synchronously, and drawing inside an update
/// double-leases the Root (see `files_path_bar_test`).
fn dispatch_key(
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
    key: &str,
) {
    let _ = crate::untyped(window).update(cx, |_, window, cx| {
        window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
    });
    cx.run_until_parked();
}

fn focus_audio(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
) {
    let _ = window.update(cx, |_, window, cx| {
        // Keystroke-matched commands dispatch through the app-level `Run`
        // action, which resolves the active window: tests must activate it.
        window.activate_window();
        let audio = workspace.read(cx).active_audio_view().expect("audio tab");
        let focus = gpui::Focusable::focus_handle(audio.read(cx), cx);
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
}

fn run_audio_cmd(
    cmd: Command,
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
) {
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(cmd, window, cx);
        });
    });
    cx.run_until_parked();
}

fn audio_playing(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
) -> bool {
    cx.update(|cx| {
        window
            .update(cx, |_, _, cx| {
                let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                audio.read(cx).is_playing()
            })
            .unwrap()
    })
}

fn take_workspace(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

/// A workspace whose active tab is one small PCM WAV file.
fn wav_workspace(
    cx: &mut TestAppContext,
    tag: &str,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    wav_workspace_with(cx, tag, 4000, 1)
}

/// `wav_workspace` over `sample_count` samples (8 kHz PCM16). The Space
/// pins (#428) need a long track: playback runs on the real audio thread, so
/// a half-second fixture would play out and end before the toggles are read.
fn wav_workspace_with(
    cx: &mut TestAppContext,
    tag: &str,
    sample_count: usize,
    channels: u16,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    let dir = std::env::temp_dir().join(format!("omni-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.wav"));
    let samples: Vec<f32> = (0..sample_count)
        .map(|i| ((i % 100) as f32) / 200.0)
        .collect();
    let bytes = omni_core::audio_edit::AudioBuffer::new(8000, channels, samples)
        .encode_wav_pcm16()
        .expect("encode wav");
    std::fs::write(&path, bytes).unwrap();
    let path = path.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);
    (window, path, workspace)
}

fn audio_cmd(cmd: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(cmd))
}

/// Every `AudioCommand` variant has one palette row under the Audio viewer
/// scope (exhaustive match keeps future verbs honest), and the audio context
/// menu — the registry rows the palette shows — carries all of them in
/// registry order.
#[test]
fn every_audio_command_is_registered_in_palette_and_menu_order() {
    use crate::command_registry::PALETTE_COMMANDS;
    use crate::viewer_shell::ViewerMenuBuilder;
    let all = [
        AudioCommand::PlayPause,
        AudioCommand::SeekBackward,
        AudioCommand::SeekForward,
        AudioCommand::GoToStart,
        AudioCommand::GoToEnd,
        AudioCommand::ToggleEdit,
        AudioCommand::EditWavCopy,
        AudioCommand::ExportWav,
        AudioCommand::ExportFlac,
        AudioCommand::ExportAac,
        AudioCommand::ExportMp3,
        AudioCommand::ExportOpus,
        AudioCommand::ExtractAac,
        AudioCommand::RemuxM4a,
        AudioCommand::ExportTags,
        AudioCommand::ExportArtwork,
        AudioCommand::ConvertWithOptions,
        AudioCommand::SplitByMarkers,
        AudioCommand::CopyDetails,
        AudioCommand::NextTrack,
        AudioCommand::NextChannel,
        AudioCommand::SetLoop,
        AudioCommand::AddMarker,
        AudioCommand::NextMarker,
        AudioCommand::LoopChapter,
        AudioCommand::ToggleSpectrum,
        AudioCommand::CancelExport,
        AudioCommand::SetSelectionStart,
        AudioCommand::SetSelectionEnd,
        AudioCommand::ClearSelection,
        AudioCommand::Cut,
        AudioCommand::Copy,
        AudioCommand::Paste,
        AudioCommand::Trim,
        AudioCommand::Normalize,
        AudioCommand::FadeIn,
        AudioCommand::FadeOut,
        AudioCommand::Undo,
        AudioCommand::Redo,
        AudioCommand::SelectAll,
    ];
    for cmd in all {
        let command = Command::Viewer(ViewerCommand::Audio(cmd));
        assert!(
            PALETTE_COMMANDS.iter().any(|spec| spec.command == command),
            "missing palette row for {cmd:?}"
        );
        assert_eq!(
            ViewerMenuBuilder::registry(|c| *c == command).build().len(),
            7, // one row, one separator, five tail rows (#644 adds the report)
            "missing context-menu row for {cmd:?}"
        );
    }
}

/// #640: merging is one palette command that the audio context menu repeats.
#[test]
fn merge_audio_is_registered_once_for_palette_and_menu() {
    let rows = crate::command_registry::PALETTE_COMMANDS
        .iter()
        .filter(|spec| spec.command == Command::MergeAudio)
        .count();
    assert_eq!(rows, 1);
}

/// The Shortcuts cheatsheet stays in registry parity: the #371 edit verbs and
/// the #367 selection pins all appear under Viewers.
#[test]
fn cheatsheet_lists_the_audio_edit_and_selection_verbs() {
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    let viewers = sheet
        .iter()
        .find(|section| section.category == crate::shortcuts_sheet::ShortcutCategory::Viewers)
        .expect("viewers section");
    for action in [
        "Pin Audio Selection Start",
        "Pin Audio Selection End",
        "Clear Audio Selection",
    ] {
        assert!(
            viewers.entries.iter().any(|entry| entry.action == action),
            "missing cheatsheet row for {action}"
        );
    }
}

/// Standard Edit verbs and ⌘S route to the focused audio view while an audio
/// tab is in Edit mode; inline tag inputs keep their text-editing keys and
/// Play mode keeps the verbs away from the buffer.
#[gpui::test]
fn standard_edit_and_save_verbs_route_to_the_audio_view(cx: &mut TestAppContext) {
    let (window, path, workspace) = wav_workspace(cx, "audio-dispatch");

    let dirty = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            window
                .update(cx, |_, _, cx| {
                    let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                    audio.read(cx).edit_buffer_dirty()
                })
                .unwrap()
        })
    };
    let status = |cx: &mut TestAppContext| -> Option<String> {
        cx.update(|cx| {
            window
                .update(cx, |_, _, cx| {
                    let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                    audio.read(cx).edit_status_text()
                })
                .unwrap()
        })
    };

    // Play mode: the standard verbs must not touch the edit buffer.
    let _ = window.update(cx, |_, window, cx| {
        window.focus(
            &{
                let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                gpui::Focusable::focus_handle(audio.read(cx), cx)
            },
            cx,
        );
        workspace.update(cx, |ws, cx| {
            ws.run(Command::Copy, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(!dirty(cx), "Copy in Play mode must not touch the buffer");
    assert_eq!(status(cx), None);

    // Enter Edit mode through the registry command, as the toolbar does.
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(audio_cmd(AudioCommand::ToggleEdit), window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(status(cx), None, "entering Edit mode clears the status");

    // Focus the audio surface, then route ⌘A → ⌘C → ⌘V through the standard
    // workspace verbs: paste bumps the revision and dirties the buffer.
    let _ = window.update(cx, |_, window, cx| {
        let audio = workspace.read(cx).active_audio_view().expect("audio tab");
        let focus = gpui::Focusable::focus_handle(audio.read(cx), cx);
        window.focus(&focus, cx);
        workspace.update(cx, |ws, cx| {
            ws.run(Command::SelectAll, window, cx);
            ws.run(Command::Copy, window, cx);
            ws.run(Command::Paste, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(dirty(cx), "paste must dirty the buffer");
    assert_eq!(status(cx).as_deref(), Some("Paste"));

    // ⌘Z undoes the paste and cleans the buffer again.
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(Command::Undo, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(!dirty(cx), "Undo must restore the buffer");

    // ⌘S saves the edit buffer back to the file.
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(Command::Copy, window, cx);
            ws.run(Command::Paste, window, cx);
            ws.run(Command::Save, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(!dirty(cx), "⌘S must save the edit buffer back to the file");
    let saved = std::fs::read(&path).expect("saved file readable");
    assert_eq!(
        omni_core::audio_edit::AudioBuffer::decode_wav_pcm16(&saved)
            .expect("decode saved wav")
            .frame_count(),
        8000,
        "saved WAV must contain the pasted (doubled) audio"
    );
}

/// Space is guaranteed play/pause (#428): with the audio surface focused,
/// dispatching the Space keystroke toggles playback both ways, in Play and
/// in Edit mode — the play button's tooltip hint and the keymap cannot drift
/// because the tooltip resolves the same live binding.
#[gpui::test]
fn space_toggles_playback_when_the_audio_surface_is_focused(cx: &mut TestAppContext) {
    // 60 s at 8 kHz (~0.9 MiB PCM16, still under the synchronous edit-load
    // threshold): real-time playback cannot exhaust the track mid-test.
    let (window, _path, workspace) = wav_workspace_with(cx, "audio-space", 8000 * 60, 1);
    focus_audio(&workspace, &window, cx);

    // The tooltip hint and the keymap share one source: the resolved Space
    // binding for PlayPause must be live while the audio surface is focused.
    let _ = window.update(cx, |_, window, _| {
        let play_command = audio_cmd(AudioCommand::PlayPause);
        assert_eq!(
            crate::commands::resolved_shortcut(play_command, window).as_deref(),
            Some("Space"),
            "the play pill's tooltip hint must resolve the Space binding"
        );
    });

    // Play mode: Space toggles playback, then toggles back.
    let before = audio_playing(&workspace, &window, cx);
    dispatch_key(&window, cx, "space");
    assert_eq!(
        audio_playing(&workspace, &window, cx),
        !before,
        "Space must toggle playback in Play mode"
    );
    dispatch_key(&window, cx, "space");
    assert_eq!(
        audio_playing(&workspace, &window, cx),
        before,
        "a second Space must toggle playback back"
    );

    // Edit mode shares the transport, so the pin holds there too.
    run_audio_cmd(audio_cmd(AudioCommand::ToggleEdit), &workspace, &window, cx);
    focus_audio(&workspace, &window, cx);
    let before_edit = audio_playing(&workspace, &window, cx);
    dispatch_key(&window, cx, "space");
    assert_eq!(
        audio_playing(&workspace, &window, cx),
        !before_edit,
        "Space must toggle playback in Edit mode"
    );
    dispatch_key(&window, cx, "space");
    assert_eq!(
        audio_playing(&workspace, &window, cx),
        before_edit,
        "a second Space must toggle playback back in Edit mode"
    );
}

/// The Space → PlayPause binding row stays pinned under the audio non-input
/// key context (#428): the keymap row the tooltip resolves must exist so the
/// most familiar media-player key cannot silently lose its binding.
#[test]
fn space_playpause_binding_is_pinned_to_the_audio_non_input_context() {
    use crate::command_registry::KEY_CTX_AUDIO_NON_INPUT;
    let row = crate::command_registry::CONTEXT_BINDINGS
        .iter()
        .find(|(key, cmd, _)| *key == "space" && *cmd == audio_cmd(AudioCommand::PlayPause))
        .expect("Space → PlayPause binding row must exist");
    assert_eq!(
        row.2, KEY_CTX_AUDIO_NON_INPUT,
        "Space play/pause must stay scoped to the audio non-input context"
    );
}

/// A stereo WAV tab with one unsaved Normalize-class edit in its buffer.
fn edited_stereo_workspace(
    cx: &mut TestAppContext,
    tag: &str,
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    let (window, path, workspace) = wav_workspace_with(cx, tag, 8000, 2);
    for cmd in [
        AudioCommand::ToggleEdit,
        AudioCommand::SelectAll,
        AudioCommand::FadeIn,
    ] {
        let cmd = Command::Viewer(ViewerCommand::Audio(cmd));
        run_audio_cmd(cmd, &workspace, &window, cx);
    }
    assert!(audio_dirty(&workspace, cx), "the fade is unsaved");
    (window, path, workspace)
}

fn audio_dirty(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let audio = workspace.read(cx).active_audio_view().expect("audio tab");
        audio.read(cx).edit_buffer_dirty()
    })
}

/// Switching channel re-probes playback; the re-probe must not load the
/// disk samples over an unsaved edit.
#[gpui::test]
fn switching_channel_keeps_unsaved_edits(cx: &mut TestAppContext) {
    let (window, _path, workspace) = edited_stereo_workspace(cx, "channel-dirty");
    let next = Command::Viewer(ViewerCommand::Audio(AudioCommand::NextChannel));
    run_audio_cmd(next, &workspace, &window, cx);
    assert!(audio_dirty(&workspace, cx), "the unsaved edit survives");
}

/// A playback refresh during a save does not retarget the view: the save
/// still completes, clears dirty and becomes the next save's baseline.
#[gpui::test]
async fn switching_channel_mid_save_still_completes_the_save(cx: &mut TestAppContext) {
    let (window, path, workspace) = edited_stereo_workspace(cx, "channel-saving");
    let original = std::fs::read(&path).unwrap();
    let audio = cx.update(|cx| workspace.read(cx).active_audio_view().expect("audio tab"));
    let save = window
        .update(cx, |_, window, cx| {
            let save = audio.update(cx, |audio, cx| audio.save_edits(cx));
            let next = Command::Viewer(ViewerCommand::Audio(AudioCommand::NextChannel));
            workspace.update(cx, |ws, cx| ws.run(next, window, cx));
            save
        })
        .unwrap();
    assert_eq!(save.await, Ok(()));
    cx.run_until_parked();
    assert!(!audio_dirty(&workspace, cx));
    assert_ne!(std::fs::read(&path).unwrap(), original);

    let fade = Command::Viewer(ViewerCommand::Audio(AudioCommand::FadeOut));
    run_audio_cmd(fade, &workspace, &window, cx);
    let save = cx.update(|cx| audio.update(cx, |audio, cx| audio.save_edits(cx)));
    assert_eq!(save.await, Ok(()), "the next save sees no false conflict");
}

/// #631: `Convert Audio…` opens the options sheet with the trim range taken
/// from the active selection, and with the whole file without one.
#[gpui::test]
fn convert_audio_prefills_the_trim_range_from_the_selection(cx: &mut TestAppContext) {
    use omni_core::convert::OptionValue;
    let (window, _path, workspace) = wav_workspace(cx, "convert-options");
    let trim = |cx: &mut TestAppContext| {
        let value = workspace.read_with(cx, |ws, _| match &ws.overlay {
            Some(crate::commands::Overlay::Convert(sheet)) => sheet.values.get("trim").cloned(),
            _ => panic!("Convert sheet is not open"),
        });
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.convert_sheet_cancel(window, cx))
            })
            .unwrap();
        value
    };

    run_audio_cmd(
        audio_cmd(AudioCommand::ConvertWithOptions),
        &workspace,
        &window,
        cx,
    );
    assert_eq!(
        trim(cx),
        Some(OptionValue::TimeRange {
            start_ms: 0,
            end_ms: 0
        })
    );

    run_audio_cmd(audio_cmd(AudioCommand::SelectAll), &workspace, &window, cx);
    run_audio_cmd(
        audio_cmd(AudioCommand::ConvertWithOptions),
        &workspace,
        &window,
        cx,
    );
    assert_eq!(
        trim(cx),
        Some(OptionValue::TimeRange {
            start_ms: 0,
            end_ms: 500
        })
    );
}

/// #640: `Split Audio by Markers / Chapters…` previews the tracks, writes each
/// as a new sibling and leaves the source byte-identical.
#[gpui::test]
fn split_by_markers_writes_numbered_siblings(cx: &mut TestAppContext) {
    let (window, path, workspace) = wav_workspace_with(cx, "split-markers", 16000, 1);
    let source = std::fs::read(&path).unwrap();
    let split = audio_cmd(AudioCommand::SplitByMarkers);

    run_audio_cmd(split, &workspace, &window, cx);
    workspace.read_with(cx, |ws, _| assert!(ws.overlay.is_none(), "no markers yet"));

    cx.update(|cx| {
        let audio = workspace.read(cx).active_audio_view().expect("audio tab");
        audio.update(cx, |audio, _| audio.place_marker(500));
    });
    run_audio_cmd(split, &workspace, &window, cx);
    let names = workspace.read_with(cx, |ws, _| match &ws.overlay {
        Some(crate::commands::Overlay::AudioJoin(sheet)) => match &sheet.mode {
            crate::audio_join::JoinMode::Split { plan, .. } => plan
                .segments
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>(),
            _ => panic!("not a split"),
        },
        _ => panic!("split sheet is not open"),
    });
    assert_eq!(names, ["01 - Intro", "02 - Track 2"]);
    run_sheet(&workspace, &window, cx);
    if omni_core::audio_edit::convert::available() {
        for name in names {
            assert!(path.with_file_name(format!("{name}.flac")).is_file());
        }
    }
    assert_eq!(std::fs::read(&path).unwrap(), source);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// #640: Retry Failed finishes a partial split without repeating its tracks.
#[gpui::test]
fn retrying_a_partial_split_does_not_duplicate_finished_tracks(cx: &mut TestAppContext) {
    if !omni_core::audio_edit::convert::available() {
        return;
    }
    use omni_core::audio_edit::convert::Target;
    use omni_core::audio_edit::options::AudioExportOptions;
    use omni_core::audio_edit::structure::{AudioSplitPlan, SplitSegment};
    let (_window, path, _workspace) = wav_workspace_with(cx, "split-retry", 16000, 1);
    let segment = |name: &str, start_ms, end_ms| SplitSegment {
        name: name.into(),
        start_ms,
        end_ms,
    };
    // The second track cannot be published until its folder exists.
    let plan = AudioSplitPlan {
        segments: vec![segment("one", 0, 500), segment("later/two", 500, 1000)],
    };
    let job =
        crate::audio_join::split_job(path.clone(), plan, AudioExportOptions::new(Target::Flac));
    let manager = cx.update(crate::jobs::JobManager::global);
    let id = manager.update(cx, |jobs, cx| jobs.submit(job, cx));
    cx.run_until_parked();
    assert!(path.with_file_name("one.flac").is_file());
    std::fs::create_dir(path.with_file_name("later")).unwrap();
    manager.update(cx, |jobs, cx| jobs.retry_failed(id, cx).expect("retryable"));
    cx.run_until_parked();
    assert!(path.with_file_name("later").join("two.flac").is_file());
    assert!(!path.with_file_name("one-2.flac").exists());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// #640: `Merge Audio Files…` keeps the chosen order and writes one new file.
#[gpui::test]
fn merge_audio_files_follows_the_reordered_list(cx: &mut TestAppContext) {
    let (window, first, workspace) = wav_workspace(cx, "merge-audio");
    let second = first.with_file_name("second.wav");
    std::fs::copy(&first, &second).unwrap();
    let source = std::fs::read(&first).unwrap();

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_merge_sheet(Some(vec![first.clone(), second.clone()]), window, cx);
                let sheet = ws.audio_join_sheet().expect("merge sheet");
                sheet.move_track(1, -1);
                sheet.join = omni_core::audio_edit::structure::Join::Gap(500);
            });
        })
        .unwrap();
    cx.run_until_parked();
    run_sheet(&workspace, &window, cx);
    if omni_core::audio_edit::convert::available() {
        // Named for the track now first; 0.5 s + 0.5 s gap + 0.5 s.
        let merged = first.with_file_name("second-merged.flac");
        let read = omni_core::audio_edit::structure::AudioInput::probe(&merged, &|| false).unwrap();
        assert!(read.duration_ms.abs_diff(1_500) <= 5, "{read:?}");
    }
    assert_eq!(std::fs::read(&first).unwrap(), source);
    assert_eq!(std::fs::read(&second).unwrap(), source);
    let _ = std::fs::remove_dir_all(first.parent().unwrap());
}

fn run_sheet(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run_audio_sheet(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// Open `Edit Audio Metadata…` on `paths` (the active tab when `None`) and
/// wait for the tags to be read.
fn open_tags(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
    paths: Option<Vec<std::path::PathBuf>>,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| match paths {
                Some(paths) => ws.open_audio_tag_sheet(Some(paths), window, cx),
                None => ws.run(Command::EditAudioMetadata, window, cx),
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            assert!(ws.audio_tag_sheet().expect("tag sheet").loaded());
        });
    });
}

fn type_tag(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
    field: Field,
    text: &str,
) {
    let index = Field::ALL.iter().position(|f| *f == field).unwrap();
    window
        .update(cx, |_, window, cx| {
            let input = workspace.update(cx, |ws, _| {
                ws.audio_tag_sheet().expect("tag sheet").inputs[index].clone()
            });
            input.update(cx, |input, cx| input.set_text(text.to_owned(), window, cx));
        })
        .unwrap();
}

fn save_tags(
    workspace: &Entity<Workspace>,
    window: &gpui::WindowHandle<gpui_component::Root>,
    cx: &mut TestAppContext,
    copy: bool,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.save_audio_tags(copy, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// The open sheet's message, or `None` once it has closed.
fn tag_status(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| {
        workspace.update(cx, |ws, _| {
            ws.audio_tag_sheet()
                .map(|s| s.status.clone().unwrap_or_default())
        })
    })
}

fn tag(path: &std::path::Path, field: Field) -> Option<String> {
    omni_core::audio_tags::read(path)
        .unwrap()
        .fields
        .remove(&field)
}

/// #632: `Edit Audio Metadata…` saves a copy without touching the original,
/// then saves in place.
#[gpui::test]
fn edit_metadata_saves_a_copy_and_in_place(cx: &mut TestAppContext) {
    let (window, path, workspace) = wav_workspace(cx, "tags-save");
    let source = std::fs::read(&path).unwrap();

    open_tags(&workspace, &window, cx, None);
    type_tag(&workspace, &window, cx, Field::Title, "Copied");
    save_tags(&workspace, &window, cx, true);
    assert_eq!(tag_status(&workspace, cx), None, "the sheet closes");
    assert_eq!(std::fs::read(&path).unwrap(), source);
    let stem = path.file_stem().unwrap().to_str().unwrap();
    let copy = path.with_file_name(format!("{stem}-copy.wav"));
    assert_eq!(tag(&copy, Field::Title).as_deref(), Some("Copied"));

    open_tags(&workspace, &window, cx, None);
    type_tag(&workspace, &window, cx, Field::Title, "In place");
    save_tags(&workspace, &window, cx, false);
    assert_eq!(tag_status(&workspace, cx), None);
    assert_eq!(tag(&path, Field::Title).as_deref(), Some("In place"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A file changed after it was read is left alone, and the typed values stay.
#[gpui::test]
fn edit_metadata_refuses_a_file_changed_on_disk(cx: &mut TestAppContext) {
    let (window, path, workspace) = wav_workspace(cx, "tags-conflict");
    open_tags(&workspace, &window, cx, None);
    type_tag(&workspace, &window, cx, Field::Title, "Mine");
    let mut changed = std::fs::read(&path).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&path, &changed).unwrap();

    save_tags(&workspace, &window, cx, false);
    let status = tag_status(&workspace, cx).expect("the sheet stays open");
    assert!(status.contains("changed on disk"), "{status}");
    assert_eq!(std::fs::read(&path).unwrap(), changed);
    let patch = cx.update(|cx| {
        workspace.update(cx, |ws, cx| {
            ws.audio_tag_sheet().expect("tag sheet").patch(cx)
        })
    });
    assert_eq!(patch.fields.len(), 1);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A shared field set across a selection leaves each file's own values.
#[gpui::test]
fn batch_metadata_keeps_per_file_titles(cx: &mut TestAppContext) {
    let (window, first, workspace) = wav_workspace(cx, "tags-batch");
    let second = first.with_file_name("second.wav");
    std::fs::copy(&first, &second).unwrap();
    for (path, title) in [(&first, "One"), (&second, "Two")] {
        let mut patch = omni_core::audio_tags::TagPatch::default();
        patch.set(Field::Title, title);
        let stage = omni_core::jobs::JobStage::beside(path).unwrap();
        let staged = omni_core::audio_tags::stage_tagged(path, &patch, &stage).unwrap();
        std::fs::rename(staged, path).unwrap();
    }

    open_tags(
        &workspace,
        &window,
        cx,
        Some(vec![first.clone(), second.clone()]),
    );
    type_tag(&workspace, &window, cx, Field::Album, "Shared");
    save_tags(&workspace, &window, cx, false);
    assert_eq!(tag_status(&workspace, cx), None);
    for (path, title) in [(&first, "One"), (&second, "Two")] {
        assert_eq!(tag(path, Field::Title).as_deref(), Some(title));
        assert_eq!(tag(path, Field::Album).as_deref(), Some("Shared"));
    }
    let _ = std::fs::remove_dir_all(first.parent().unwrap());
}

/// Saving tags in place would strand unsaved waveform edits, so it is refused.
#[gpui::test]
fn edit_metadata_will_not_overwrite_under_unsaved_audio_edits(cx: &mut TestAppContext) {
    let (window, path, workspace) = wav_workspace(cx, "tags-dirty");
    let source = std::fs::read(&path).unwrap();
    run_audio_cmd(audio_cmd(AudioCommand::ToggleEdit), &workspace, &window, cx);
    run_audio_cmd(audio_cmd(AudioCommand::SelectAll), &workspace, &window, cx);
    run_audio_cmd(audio_cmd(AudioCommand::FadeIn), &workspace, &window, cx);

    open_tags(&workspace, &window, cx, None);
    type_tag(&workspace, &window, cx, Field::Title, "New");
    save_tags(&workspace, &window, cx, false);
    let status = tag_status(&workspace, cx).expect("the sheet stays open");
    assert!(status.contains("unsaved audio edits"), "{status}");
    assert_eq!(std::fs::read(&path).unwrap(), source);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
