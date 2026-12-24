//! Values every tab kind answers through the one capability interface
//! (#474). Exhaustion is the compiler's job (the trait has no defaults for
//! capabilities), so these tests pin the answers themselves.
//!
//! The browser kind is absent: its view hosts a native WebView that the test
//! window cannot provide.

use gpui::{AppContext, Context, Entity, TestAppContext, Window};
use gpui_component::{Root, input::InputState};
use omni_core::{MediaState, Store, ViewerKind};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::tab_view::{ErrorTab, TabView};
use crate::terminal::Terminal;
use crate::viewer_commands::{AudioCommand, SheetCommand, ViewerCommand};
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
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.join(file);
        std::fs::write(&path, "{}").unwrap();
        let tab = 900 + ix as omni_core::Id;
        let view = TabView::media(path, MediaState::for_kind(kind), tab, w, cx);
        views.push((name, view));
    }
    let blob = dir.join("a.bin");
    std::fs::write(&blob, [0u8, 1, 2]).unwrap();
    views.push(("large", TabView::paged(blob, 950, w, cx)));
    views.push((
        "editor",
        TabView::Editor(cx.new(|cx| InputState::new(w, cx))),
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
                    ["pdf", "sheet", "audio", "doc"],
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
