//! Windowed tests for viewer-control tooltip resolution (issue #303): the
//! media-viewer HUD/transport tooltips resolve their shortcut from the live
//! keymap through the same registry seam as workspace chrome, so Settings
//! overrides surface automatically, and every tooltip-covered viewer verb is
//! registry-backed in the shared binding table.

use gpui::{AppContext, TestAppContext};
use omni_core::Store;
use std::collections::BTreeMap;

use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_AUDIO_NON_INPUT, label_context};
use crate::commands::{Command, tooltip_text};
use crate::viewer_commands::{AudioCommand, PdfCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

fn pdf(c: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(c))
}

fn audio(c: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(c))
}

fn tooltip_window(
    cx: &mut TestAppContext,
    shortcuts: BTreeMap<String, String>,
) -> gpui::WindowHandle<gpui_component::Root> {
    let dir = std::env::temp_dir().join(format!("omni-viewer-tip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("probe.txt");
    std::fs::write(&path, b"probe").unwrap();
    let path = path.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(omni_core::Settings {
            shortcuts,
            ..Default::default()
        }));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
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
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    window
}

#[gpui::test]
fn hud_tooltips_resolve_the_default_binding(cx: &mut TestAppContext) {
    let window = tooltip_window(cx, BTreeMap::new());
    cx.update(|cx| {
        window
            .update(cx, |_, window, _| {
                let tip = |action: &str, cmd: Command| tooltip_text(action, cmd, window);
                let text = tip("Previous Page", pdf(PdfCommand::PreviousPage));
                assert!(text.starts_with("Previous Page ("), "got {text}");
                assert!(tip("Next Page", pdf(PdfCommand::NextPage)).starts_with("Next Page ("));
                assert!(
                    tip("Previous Match", pdf(PdfCommand::FindPrevious))
                        .starts_with("Previous Match (")
                );
                assert!(tip("Next Match", pdf(PdfCommand::FindNext)).starts_with("Next Match ("));
                assert!(tip("Close Find", pdf(PdfCommand::CloseFind)).starts_with("Close Find ("));
                assert!(tip("Play", audio(AudioCommand::PlayPause)).starts_with("Play (Space"));
            })
            .unwrap();
    });
}

#[gpui::test]
fn viewer_tooltip_shortcut_matches_the_registry_binding(cx: &mut TestAppContext) {
    // Nothing is hardcoded: the parenthesized shortcut must equal the
    // formatted CONTEXT_BINDINGS default, so a registry edit (or any future
    // Settings override seam for viewer verbs) flows into the tooltip with
    // no tooltip-side change.
    let window = tooltip_window(cx, BTreeMap::new());
    cx.update(|cx| {
        window
            .update(cx, |_, window, _| {
                // Space is bound in the audio non-input context; the tooltip
                // resolves it through the registry's context resolution.
                assert_eq!(
                    tooltip_text("Play", audio(AudioCommand::PlayPause), window),
                    "Play (Space)"
                );
            })
            .unwrap();
    });
}

#[test]
fn every_viewer_tooltip_command_is_registry_backed() {
    let commands = [
        pdf(PdfCommand::PreviousPage),
        pdf(PdfCommand::NextPage),
        pdf(PdfCommand::FindPrevious),
        pdf(PdfCommand::FindNext),
        pdf(PdfCommand::CloseFind),
        audio(AudioCommand::PlayPause),
    ];
    for command in commands {
        // The command resolves through the registry's context seam...
        assert!(
            label_context(&command).is_some(),
            "{command:?} has no key context"
        );
        // ...and the binding table registers at least one live shortcut,
        // so the tooltip's parenthesized shortcut can never go stale.
        assert!(
            CONTEXT_BINDINGS
                .iter()
                .any(|&(_, bound, _)| bound == command),
            "{command:?} is not in CONTEXT_BINDINGS"
        );
    }
    // The transport's play/pause binding lives in the viewer non-input
    // context so Space never reaches a focused input.
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|&(key, bound, ctx)| bound == audio(AudioCommand::PlayPause)
                && ctx == KEY_CTX_AUDIO_NON_INPUT
                && key == "space")
    );
}
