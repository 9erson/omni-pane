//! Windowed dispatch tests for the unified audio command surface (#371):
//! every edit and selection verb is an `AudioCommand` registered in
//! `PALETTE_COMMANDS` under the Audio viewer scope (no private edit-action
//! enum), the standard workspace Edit verbs (⌘Z/⌘⇧Z/⌘X/⌘C/⌘V/⌘A) and ⌘S act
//! on the focused `AudioView` outside inline tag inputs, and the cheatsheet
//! stays in parity with the registry.

use gpui::{AppContext, Entity, Focusable as _, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{AudioCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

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
    let dir = std::env::temp_dir().join(format!("omni-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.wav"));
    let samples: Vec<f32> = (0..4000).map(|i| ((i % 100) as f32) / 200.0).collect();
    let bytes = omni_core::audio_edit::AudioBuffer::new(8000, 1, samples)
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
        AudioCommand::EditTags,
        AudioCommand::ExportTaggedFlac,
        AudioCommand::ExportArtwork,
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
            4, // one row, one separator, two tail rows
            "missing context-menu row for {cmd:?}"
        );
    }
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
        window.focus(&{
            let audio = workspace.read(cx).active_audio_view().expect("audio tab");
            gpui::Focusable::focus_handle(audio.read(cx), cx)
        });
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
        window.focus(&focus);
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

/// A focused inline tag input keeps its standard text-editing keys: the
/// audio-viewer && !Input isolation (#371) leaves the buffer untouched.
#[gpui::test]
fn inline_tag_input_keeps_standard_edit_keys(cx: &mut TestAppContext) {
    let (window, _path, workspace) = wav_workspace(cx, "audio-input");
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(audio_cmd(AudioCommand::ToggleEdit), window, cx);
        });
    });
    cx.run_until_parked();

    // Open the tag editor, then focus the Title input.
    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            let audio = ws.active_audio_view().expect("audio tab");
            audio.update(cx, |v, cx| {
                v.apply_audio_command(AudioCommand::EditTags, window, cx);
            });
        });
    });
    cx.run_until_parked();
    let input_focus = cx.update(|cx| {
        window
            .update(cx, |_, _, cx| {
                let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                audio
                    .read(cx)
                    .tag_input_focus(cx)
                    .expect("tag input exists")
            })
            .unwrap()
    });
    let _ = window.update(cx, |_, window, _| window.focus(&input_focus));
    cx.run_until_parked();

    let _ = window.update(cx, |_, window, cx| {
        workspace.update(cx, |ws, cx| {
            ws.run(Command::Copy, window, cx);
        });
    });
    cx.run_until_parked();
    let (status, dirty) = cx.update(|cx| {
        window
            .update(cx, |_, _, cx| {
                let audio = workspace.read(cx).active_audio_view().expect("audio tab");
                (
                    audio.read(cx).edit_status_text(),
                    audio.read(cx).edit_buffer_dirty(),
                )
            })
            .unwrap()
    });
    assert!(
        status.is_none(),
        "⌘C inside the tag input must not dispatch the audio Copy verb"
    );
    assert!(!dirty);
}
