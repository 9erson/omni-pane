//! Audio and video toolbar behavior (#725).

use std::time::Duration;

use gpui::TestAppContext;
use omni_core::audio_edit::AudioBuffer;

use super::test_support::ToolbarExt as _;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, VideoCommand, ViewerCommand};

const fn audio(command: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(command))
}

const fn video(command: VideoCommand) -> Command {
    Command::Viewer(ViewerCommand::Video(command))
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn plain_wav() -> Vec<u8> {
    AudioBuffer::new(8000, 1, vec![0.25; 1600])
        .encode_wav_pcm16()
        .unwrap()
}

/// A minimal PCM16 WAV with a trailing `cue ` chunk, which pins its timeline.
fn cued_wav() -> Vec<u8> {
    let mut wav = plain_wav();
    // cue chunk: 4-byte id, 4-byte size (28 = 4 + 24), count=1, one 24-byte cue.
    let mut cue = Vec::with_capacity(36);
    cue.extend_from_slice(b"cue ");
    cue.extend_from_slice(&28u32.to_le_bytes());
    cue.extend_from_slice(&1u32.to_le_bytes());
    cue.extend_from_slice(&[0u8; 24]);
    wav.extend_from_slice(&cue);
    let riff_size = u32::try_from(wav.len() - 8).unwrap();
    wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
    wav
}

fn inspector_rows(h: &Harness, cx: &mut TestAppContext) -> Vec<Command> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .read(cx)
                .inspector_transform_rows(window, cx)
                .into_iter()
                .map(|(_, cmd)| cmd)
                .collect()
        })
        .unwrap()
}

#[gpui::test]
fn audio_play_and_edit_toolbars_match_the_spec_and_empty_the_inspector(cx: &mut TestAppContext) {
    let dir = folder("tb-audio", &[("tone.wav", &plain_wav())]);
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("tone.wav")]);
    settle(cx);
    let tab = h.current(cx);

    let play = h.toolbar(cx).unwrap();
    assert_eq!(play.view(), Some("Play"));
    assert!(play.group("effects").is_none());
    assert!(play.group("tags").is_some());
    assert!(play.group("convert").is_some());
    let tags: Vec<_> = play
        .group("tags")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    assert_eq!(
        tags,
        [Command::EditAudioMetadata, audio(AudioCommand::CopyDetails)]
    );
    let convert: Vec<_> = play
        .group("convert")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    assert!(convert.contains(&audio(AudioCommand::EditWavCopy)));
    assert!(convert.contains(&audio(AudioCommand::ConvertWithOptions)));
    assert!(play.save.is_none());
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    h.run(cx, audio(AudioCommand::ToggleEdit));
    settle(cx);
    let edit = h.toolbar(cx).unwrap();
    assert_eq!(edit.view(), Some("Edit"));
    let commands = edit.commands();
    for expected in [
        audio(AudioCommand::Undo),
        audio(AudioCommand::Redo),
        audio(AudioCommand::Cut),
        audio(AudioCommand::Copy),
        audio(AudioCommand::Paste),
        audio(AudioCommand::Trim),
    ] {
        assert!(commands.contains(&expected), "missing {expected:?}");
    }
    let effects: Vec<_> = edit
        .group("effects")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    assert_eq!(
        effects,
        [
            audio(AudioCommand::Normalize),
            audio(AudioCommand::FadeIn),
            audio(AudioCommand::FadeOut),
        ]
    );
    assert!(edit.reason(audio(AudioCommand::Undo)).is_some());
    assert!(edit.reason(audio(AudioCommand::Redo)).is_some());
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    h.press_tool(cx, tab, audio(AudioCommand::Normalize));
    cx.run_until_parked();
    let after = h.toolbar(cx).unwrap();
    assert_eq!(after.reason(audio(AudioCommand::Undo)), None);
    assert_eq!(after.reason(Command::Save), None);
    h.press_tool(cx, tab, audio(AudioCommand::Undo));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx).unwrap().reason(audio(AudioCommand::Redo)),
        None
    );
}

#[gpui::test]
fn fixed_timeline_audio_grays_out_blocked_tools_with_a_reason(cx: &mut TestAppContext) {
    let dir = folder("tb-audio-locked", &[("cued.wav", &cued_wav())]);
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("cued.wav")]);
    settle(cx);
    let tab = h.current(cx);

    h.run(cx, audio(AudioCommand::ToggleEdit));
    settle(cx);
    let toolbar = h.toolbar(cx).unwrap();
    let offered = h.offered(cx, tab);
    for blocked in [
        AudioCommand::Cut,
        AudioCommand::Paste,
        AudioCommand::Trim,
        AudioCommand::FadeIn,
        AudioCommand::FadeOut,
    ] {
        let cmd = audio(blocked);
        assert_eq!(
            toolbar.reason(cmd).as_deref(),
            Some("Length locked (extra chunks or cues)"),
            "{blocked:?}"
        );
        assert!(!offered.contains(&cmd), "⌘K omits {blocked:?}");
    }
    for allowed in [AudioCommand::Copy, AudioCommand::Normalize] {
        assert_eq!(toolbar.reason(audio(allowed)), None, "{allowed:?}");
    }
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn video_toolbar_groups_commands_and_gates_clear_trim(cx: &mut TestAppContext) {
    let dir = folder(
        "tb-video",
        &[(
            "clip.mp4",
            include_bytes!("../../../omni-core/src/video_convert/testdata/clip.mp4"),
        )],
    );
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("clip.mp4")]);
    settle(cx);
    let tab = h.current(cx);

    let toolbar = h.toolbar(cx).unwrap();
    let direct: Vec<_> = toolbar
        .controls
        .iter()
        .filter_map(|c| match &c.kind {
            omni_core::tab_toolbar::ControlKind::Tool(t) => Some(t.command),
            _ => None,
        })
        .collect();
    assert_eq!(
        direct,
        [
            video(VideoCommand::Trim),
            video(VideoCommand::SetTrimStart),
            video(VideoCommand::SetTrimEnd),
            video(VideoCommand::ClearTrim),
        ]
    );
    let group_cmds = |id| -> Vec<_> {
        toolbar
            .group(id)
            .unwrap()
            .tools()
            .map(|t| t.command)
            .collect()
    };
    assert_eq!(
        group_cmds("audio-subtitles"),
        [
            video(VideoCommand::ExtractAudio),
            video(VideoCommand::AddSubtitles),
        ]
    );
    assert_eq!(
        group_cmds("capture"),
        [
            video(VideoCommand::CaptureFrame),
            video(VideoCommand::ExportGif),
        ]
    );
    let convert = group_cmds("convert");
    for expected in [
        Command::Convert,
        Command::Optimize,
        Command::GenerateThumbnail,
        Command::CreateContactSheet,
        video(VideoCommand::ConvertToMp4),
        video(VideoCommand::Watermark),
    ] {
        assert!(convert.contains(&expected), "missing {expected:?}");
    }
    assert_eq!(
        toolbar.reason(video(VideoCommand::ClearTrim)).as_deref(),
        Some("No trim range set")
    );
    assert!(!h.offered(cx, tab).contains(&video(VideoCommand::ClearTrim)));
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    h.press_tool(cx, tab, video(VideoCommand::SetTrimStart));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx)
            .unwrap()
            .reason(video(VideoCommand::ClearTrim)),
        None
    );
    assert!(h.offered(cx, tab).contains(&video(VideoCommand::ClearTrim)));
    h.press_tool(cx, tab, video(VideoCommand::ClearTrim));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx)
            .unwrap()
            .reason(video(VideoCommand::ClearTrim))
            .as_deref(),
        Some("No trim range set")
    );
}
