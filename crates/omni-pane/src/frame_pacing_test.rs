//! Playback must cost renders only when something on screen changes: a GIF at
//! its own frame delays, the tab's playing bars at their capped rate.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use gpui_component::Root;
use omni_core::Store;

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{AudioCommand, ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

fn open(cx: &mut TestAppContext, path: PathBuf) -> (WindowHandle<Root>, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace)
}

/// A file in a fresh temporary directory.
fn fixture(tag: &str, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omni-pacing-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap().join(name)
}

fn run(
    window: &WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
    command: Command,
) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

/// Runs `refreshes` of a 120 Hz display, returning how many of them had a
/// frame callback waiting, as `request_animation_frame` leaves one.
fn vsync(window: &WindowHandle<Root>, cx: &mut TestAppContext, refreshes: usize) -> usize {
    (0..refreshes)
        .filter(|_| {
            cx.executor().advance_clock(Duration::from_nanos(8_333_333));
            let callbacks = window
                .update(cx, |_, w, cx| w.simulate_next_frame(cx))
                .unwrap();
            cx.run_until_parked();
            callbacks > 0
        })
        .count()
}

/// How often `entity` is notified from here on.
fn notifications<T: 'static>(cx: &mut TestAppContext, entity: &Entity<T>) -> Rc<Cell<usize>> {
    let count: Rc<Cell<usize>> = Default::default();
    let counter = count.clone();
    cx.update(|cx| {
        cx.observe(entity, move |_, _| counter.set(counter.get() + 1))
            .detach()
    });
    count
}

#[gpui::test]
fn a_gif_repaints_at_its_frame_delays_without_marking_the_session_changed(cx: &mut TestAppContext) {
    use image::{Delay, Frame, Rgba, RgbaImage};
    let path = fixture("gif", "a.gif");
    image::codecs::gif::GifEncoder::new(std::fs::File::create(&path).unwrap())
        .encode_frames((0..10u8).map(|i| {
            Frame::from_parts(
                RgbaImage::from_pixel(4, 4, Rgba([i * 25, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(100, 1),
            )
        }))
        .unwrap();
    let (window, workspace) = open(cx, path);
    let view = cx.update(|cx| {
        let ws = workspace.read(cx);
        let Some(TabView::Image(view)) = ws.views.get(&ws.state.current()) else {
            panic!("active tab is not an image");
        };
        view.clone()
    });
    vsync(&window, cx, 120);

    let changes = notifications(cx, &view);
    let mut last = cx.update(|cx| view.read(cx).transport().frame);
    let (mut advances, mut callbacks) = (0, 0);
    for _ in 0..600 {
        callbacks += vsync(&window, cx, 1);
        let frame = cx.update(|cx| view.read(cx).transport().frame);
        advances += usize::from(frame != last);
        last = frame;
    }
    assert!(
        (49..=51).contains(&advances),
        "5 s of 100 ms frames: {advances}"
    );
    assert_eq!(callbacks, 0, "no per-refresh animation frames");
    assert_eq!(changes.get(), 0, "frames must not notify the view");

    let toggle = || Command::Viewer(ViewerCommand::Image(ImageViewCommand::TogglePlayback));
    run(&window, &workspace, cx, toggle());
    vsync(&window, cx, 1);
    assert!(
        !cx.update(|cx| view.read(cx).frame_timer_pending()),
        "paused"
    );

    run(&window, &workspace, cx, toggle());
    vsync(&window, cx, 1);
    assert!(
        cx.update(|cx| view.read(cx).frame_timer_pending()),
        "resumed"
    );

    // A hidden tab lets its pending timer fire and arms no other.
    run(&window, &workspace, cx, Command::NewTab);
    vsync(&window, cx, 24);
    assert!(
        !cx.update(|cx| view.read(cx).frame_timer_pending()),
        "hidden"
    );
}

#[gpui::test]
fn the_playing_bars_redraw_at_their_capped_rate(cx: &mut TestAppContext) {
    let path = fixture("wav", "a.wav");
    // Silence, long enough that it is still playing at the end.
    let bytes = omni_core::audio_edit::AudioBuffer::new(8000, 1, vec![0.0; 8000 * 60])
        .encode_wav_pcm16()
        .unwrap();
    std::fs::write(&path, bytes).unwrap();
    let (window, workspace) = open(cx, path);
    let play = ViewerCommand::Audio(AudioCommand::PlayPause);
    run(&window, &workspace, cx, Command::Viewer(play));
    let audio = cx.update(|cx| workspace.read(cx).active_audio_view().expect("audio tab"));
    assert!(cx.update(|cx| audio.read(cx).is_playing()));
    vsync(&window, cx, 120);

    // The bars redraw by notifying the workspace; so does the position ticker,
    // five times a second.
    let redraws = notifications(cx, &workspace);
    let callbacks = vsync(&window, cx, 120);
    assert_eq!(callbacks, 0, "no per-refresh animation frames");
    assert!((5..=20).contains(&redraws.get()), "{}", redraws.get());
}
