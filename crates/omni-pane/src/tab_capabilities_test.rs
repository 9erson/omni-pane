//! Values every tab kind answers through the one capability interface
//! (#474). Exhaustion is the compiler's job (the trait has no defaults for
//! capabilities), so these tests pin the answers themselves.
//!
//! The browser kind is absent: its view hosts a native WebView that the test
//! window cannot provide.

use gpui::{AppContext, Context, Entity, TestAppContext, Window};
use gpui_component::{Root, input::EditorState};
use omni_core::{MediaState, Store, ViewerKind};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::tab_capabilities::ZoomGesture;
use crate::tab_view::{ErrorTab, TabView};
use crate::terminal::Terminal;
use crate::viewer_commands::{
    AudioCommand, DocCommand, ImageViewCommand, PdfCommand, ScoreCommand, SheetCommand,
    ViewerCommand,
};
use crate::{Database, Preferences, Workspace};

fn workspace_window(
    cx: &mut TestAppContext,
    paths: Vec<PathBuf>,
) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let mut workspace = None;
    let window = cx.add_window(|window, cx| {
        let entity =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        workspace = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    cx.run_until_parked();
    (window, workspace.expect("workspace captured"))
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omni-capabilities-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// An 8 kHz mono PCM16 WAV.
fn write_tone(path: &Path, sample_count: usize) {
    let samples = (0..sample_count)
        .map(|i| ((i % 100) as f32) / 200.0)
        .collect();
    let bytes = omni_core::audio_edit::AudioBuffer::new(8000, 1, samples)
        .encode_wav_pcm16()
        .unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// One live view per tab kind, labelled for assertion messages.
fn every_kind(
    dir: &Path,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) -> Vec<(&'static str, TabView)> {
    let mut views = Vec::new();
    for (ix, (name, file, kind)) in [
        ("image", "a.png", ViewerKind::Image),
        ("pdf", "a.pdf", ViewerKind::Pdf),
        ("sheet", "a.csv", ViewerKind::Sheet),
        ("audio", "a.wav", ViewerKind::Audio),
        ("doc", "a.docx", ViewerKind::Doc),
        ("markdown", "a.md", ViewerKind::Markdown),
        ("json", "a.json", ViewerKind::Json),
        ("video", "a.mp4", ViewerKind::Video),
        ("epub", "a.epub", ViewerKind::Epub),
        ("slides", "a.pptx", ViewerKind::Slides),
        ("score", "a.musicxml", ViewerKind::Score),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.join(file);
        match name {
            "image" => image::RgbaImage::new(4, 3).save(&path).unwrap(),
            "sheet" => std::fs::write(&path, "a,b\n1,2\n").unwrap(),
            "audio" => write_tone(&path, 4000),
            // Everything else exercises its load-failure or text path.
            _ => std::fs::write(&path, "{}").unwrap(),
        }
        let tab = 900 + ix as omni_core::Id;
        let view = TabView::media(path, MediaState::for_kind(kind), tab, w, cx);
        views.push((name, view));
    }
    let blob = dir.join("a.bin");
    std::fs::write(&blob, [0u8, 1, 2]).unwrap();
    views.push(("large", TabView::paged(blob, 950, w, cx)));
    views.push((
        "editor",
        TabView::Editor(cx.new(|cx| EditorState::new(w, cx))),
    ));
    views.push((
        "directory",
        TabView::Directory(Workspace::files(vec![], Some(dir.to_owned()), w, cx)),
    ));
    views.push((
        "terminal",
        TabView::Terminal(cx.new(|cx| Terminal::new(dir.to_owned(), w, cx))),
    ));
    views.push((
        "error",
        TabView::Error(ErrorTab("Cannot open\nmore".into())),
    ));
    views
}

/// Names of the kinds for which `ask` answers true.
fn kinds_where(
    views: &[(&'static str, TabView)],
    ask: impl Fn(&TabView) -> bool,
) -> Vec<&'static str> {
    views
        .iter()
        .filter(|(_, view)| ask(view))
        .map(|(name, _)| *name)
        .collect()
}

#[gpui::test]
fn every_kind_answers_the_capability_queries(cx: &mut TestAppContext) {
    let dir = scratch_dir("kinds");
    let (window, workspace) = workspace_window(cx, vec![]);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |_, cx| {
                let views = every_kind(&dir, w, cx);
                assert_eq!(
                    kinds_where(&views, |v| v.capabilities().edits().is_some()),
                    ["image", "pdf", "sheet", "audio", "doc"],
                    "kinds that own savable edits"
                );
                assert!(
                    kinds_where(&views, |v| v.is_dirty(cx)).is_empty(),
                    "a freshly opened view is clean"
                );
                // The shell may run startup jobs, so only it may be busy here;
                // see `a_running_command_makes_the_terminal_tab_busy`.
                assert!(
                    kinds_where(&views, |v| v.is_busy(cx))
                        .iter()
                        .all(|kind| *kind == "terminal")
                );
                assert!(kinds_where(&views, |v| v.is_playing(cx)).is_empty());
                assert_eq!(kinds_where(&views, TabView::is_large), ["large"]);
            });
        })
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// An unsaved edit reaches the workspace guards through the interface, and
/// saving through the same capability clears it.
async fn edit_reaches_the_guards(
    cx: &mut TestAppContext,
    path: PathBuf,
    setup: &[ViewerCommand],
    edit: ViewerCommand,
) {
    let before = std::fs::read(&path).unwrap();
    let (window, workspace) = workspace_window(cx, vec![path.clone()]);
    let tab = cx.update(|cx| workspace.read(cx).state.current());
    for &command in setup.iter().chain([&edit]) {
        assert!(
            !cx.update(|cx| workspace.read(cx).dirty(tab, cx)),
            "clean until the edit"
        );
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.run(Command::Viewer(command), w, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }
    cx.update(|cx| {
        let ws = workspace.read(cx);
        assert!(ws.views[&tab].is_dirty(cx));
        assert!(ws.dirty(tab, cx));
        assert_eq!(
            ws.active_pane_dirty_tabs(cx),
            [tab],
            "preview replacement refuses to drop the tab"
        );
    });
    let save = window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                let view = ws.views.remove(&tab).unwrap();
                let save = view.save_edits(cx).expect("the view can save");
                ws.views.insert(tab, view);
                save
            })
        })
        .unwrap();
    assert_eq!(save.await, Ok(()));
    cx.run_until_parked();
    assert!(!cx.update(|cx| workspace.read(cx).dirty(tab, cx)));
    assert_ne!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
async fn sheet_edits_reach_the_close_and_replacement_guards(cx: &mut TestAppContext) {
    let dir = scratch_dir("sheet");
    let path = dir.join("rows.csv");
    std::fs::write(&path, "a,b\n1,2\n").unwrap();
    edit_reaches_the_guards(
        cx,
        path,
        &[ViewerCommand::Sheet(SheetCommand::MoveSelection(1, 0))],
        ViewerCommand::Sheet(SheetCommand::InsertRow),
    )
    .await;
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
async fn audio_edits_reach_the_close_and_replacement_guards(cx: &mut TestAppContext) {
    let dir = scratch_dir("audio");
    let path = dir.join("tone.wav");
    write_tone(&path, 4000);
    edit_reaches_the_guards(
        cx,
        path,
        &[
            ViewerCommand::Audio(AudioCommand::ToggleEdit),
            ViewerCommand::Audio(AudioCommand::SelectAll),
        ],
        ViewerCommand::Audio(AudioCommand::FadeIn),
    )
    .await;
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_running_command_makes_the_terminal_tab_busy(cx: &mut TestAppContext) {
    let dir = scratch_dir("busy");
    let (window, workspace) = workspace_window(cx, vec![]);
    let view = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |_, cx| {
                TabView::Terminal(cx.new(|cx| Terminal::new(dir.clone(), w, cx)))
            })
        })
        .unwrap();
    // `cat` holds the PTY foreground until the terminal drops.
    cx.update(|cx| view.as_terminal().unwrap().read(cx).write_for_test("cat\n"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !cx.update(|cx| view.is_busy(cx)) {
        assert!(std::time::Instant::now() < deadline, "never became busy");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!cx.update(|cx| view.is_playing(cx)), "busy is not playing");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn playback_makes_the_audio_tab_playing_but_not_busy(cx: &mut TestAppContext) {
    let dir = scratch_dir("playing");
    let path = dir.join("tone.wav");
    // 60 s, so real-time playback cannot run out mid-test.
    write_tone(&path, 8000 * 60);
    let (window, workspace) = workspace_window(cx, vec![path]);
    let tab = cx.update(|cx| workspace.read(cx).state.current());
    for playing in [true, false] {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| {
                    let toggle = ViewerCommand::Audio(AudioCommand::PlayPause);
                    ws.run(Command::Viewer(toggle), w, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let view = &workspace.read(cx).views[&tab];
            assert_eq!(view.is_playing(cx), playing);
            assert!(!view.is_busy(cx), "playback never prompts on close");
        });
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Footers and Inspector rows come from each view's own summary, metadata
/// and live detail.
#[gpui::test]
fn every_kind_describes_itself_in_the_footer_and_inspector(cx: &mut TestAppContext) {
    let dir = scratch_dir("describe");
    let (window, workspace) = workspace_window(cx, vec![]);
    let views = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |_, cx| every_kind(&dir, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let shown = dir.display().to_string();
    window
        .update(cx, |_, w, cx| {
            // The PDF's left side depends on whether the engine is bundled.
            for (name, left, right) in [
                ("image", "4 × 3 px · 25% (Fit)", "PNG · 119 B"),
                ("sheet", "Comma · a · 2 rows · 2 cols", "CSV · 8 B"),
                ("audio", "0:00 / 0:00 · 1×", "WAV · 8.0 kHz"),
                ("doc", "Not a valid DOCX archive", "DOCX"),
                ("markdown", "1 blocks", "Markdown · 2 B"),
                ("json", "Root", "JSON Tree · 2 B"),
                ("video", "MP4", "Video · 2 B"),
                (
                    "epub",
                    "0–2 · 100% · UTF-8 page · Paused",
                    "Read-only · 2 B",
                ),
                (
                    "large",
                    "0x0 · 3 bytes · Hex · 100% · Paused",
                    "Read-only · 3 B",
                ),
                ("editor", "1 line · 0 words", "text · 0 B"),
                ("directory", "12 items", shown.as_str()),
                ("score", "No music", "MusicXML · 2 B"),
                ("terminal", shown.as_str(), "Terminal"),
                ("error", "Cannot open", "Unavailable"),
            ] {
                let view = &views.iter().find(|(kind, _)| *kind == name).unwrap().1;
                let info = view.footer_info(None, None, w, cx);
                assert_eq!((info.left.as_str(), info.right.as_str()), (left, right));
            }
            assert_eq!(
                kinds_where(&views, |v| v.inspector_metadata(cx).is_empty()),
                ["editor", "directory", "error"],
                "kinds whose Inspector rows come only from the shell"
            );
        })
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn gestures_map_to_the_owning_viewers_zoom_verbs(cx: &mut TestAppContext) {
    let dir = scratch_dir("gestures");
    let (window, workspace) = workspace_window(cx, vec![]);
    let views = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |_, cx| every_kind(&dir, w, cx))
        })
        .unwrap();
    let mapped = |gesture| -> Vec<(&str, ViewerCommand)> {
        views
            .iter()
            .filter_map(|(name, view)| Some((*name, view.zoom_command(gesture)?)))
            .collect()
    };
    // Every kind missing from these lists ignores the gesture.
    assert_eq!(
        mapped(ZoomGesture::Magnify(1.25)),
        [
            (
                "image",
                ViewerCommand::Image(ImageViewCommand::ZoomBy(1.25))
            ),
            ("pdf", ViewerCommand::Pdf(PdfCommand::ZoomBy(1.25))),
            ("sheet", ViewerCommand::Sheet(SheetCommand::ZoomBy(1.25))),
            ("doc", ViewerCommand::Doc(DocCommand::ZoomBy(1.25))),
            ("score", ViewerCommand::Score(ScoreCommand::ZoomBy(1.25))),
        ]
    );
    assert_eq!(
        mapped(ZoomGesture::SmartMagnify),
        [
            ("image", ViewerCommand::Image(ImageViewCommand::ZoomFit)),
            ("pdf", ViewerCommand::Pdf(PdfCommand::ZoomFit)),
            ("sheet", ViewerCommand::Sheet(SheetCommand::ZoomActual)),
            ("doc", ViewerCommand::Doc(DocCommand::ZoomActual)),
            ("score", ViewerCommand::Score(ScoreCommand::ZoomFit)),
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The registry's applicability and the live view's own answers agree: a tab
/// the registry offers viewer rows for has a view that owns viewer verbs,
/// and every zoom verb a view maps a gesture to applies on its own tab only.
#[gpui::test]
fn registry_applicability_agrees_with_the_live_view(cx: &mut TestAppContext) {
    use crate::command_registry::{PALETTE_COMMANDS, command_applies};
    let dir = scratch_dir("applies");
    let (window, workspace) = workspace_window(cx, vec![]);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |_, cx| {
                let tabs: Vec<_> = every_kind(&dir, w, cx)
                    .into_iter()
                    .filter_map(|(name, view)| {
                        let resource = view.live_resource(cx)?;
                        let tab = omni_core::Tab {
                            resource,
                            pinned: false,
                            preview: false,
                        };
                        Some((name, view, tab))
                    })
                    .collect();
                let applies = |tab, command: ViewerCommand| {
                    let command = Command::Viewer(command);
                    command_applies(&crate::command_registry::TabQuery::tab(Some(tab)), &command)
                };
                for (name, view, tab) in &tabs {
                    for spec in PALETTE_COMMANDS {
                        if let Command::Viewer(command) = spec.command
                            && applies(tab, command)
                        {
                            assert!(
                                view.capabilities().viewer().is_some(),
                                "{name}: {command:?}"
                            );
                        }
                    }
                    for gesture in [ZoomGesture::Magnify(1.25), ZoomGesture::SmartMagnify] {
                        let Some(command) = view.zoom_command(gesture) else {
                            continue;
                        };
                        for (other, _, tab) in &tabs {
                            assert_eq!(applies(tab, command), name == other, "{command:?}");
                        }
                    }
                }
            });
        })
        .unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn model3d_viewer_shares_metadata_with_footer_and_inspector(cx: &mut TestAppContext) {
    let dir = scratch_dir("model3d");
    let path = dir.join("triangle.obj");
    std::fs::write(&path, "v 0 0 0\nv 3 0 0\nv 0 4 0\nf 1 2 3\n").unwrap();
    let (window, workspace) = workspace_window(cx, vec![path.clone()]);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |workspace, cx| {
                let view = &workspace.views[&workspace.state.current()];
                assert!(
                    view.inspector_metadata(cx)
                        .contains(&("Triangles".into(), "1".into()))
                );
                let info = view.footer_info(None, None, w, cx);
                assert!(info.left.contains("3 × 4 × 0"), "{info:?}");
                assert!(info.right.contains("OBJ"), "{info:?}");
                assert!(!view.is_dirty(cx));
            });
        })
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
