//! #733: how a wrapped editor behaves near the editable size limit
//! ([`omni_core::buffers::MAX_EDITABLE_BYTES`]). The measured thing is the
//! real windowed editor: open with wrapping on (the new default), wait for
//! the wrapped layout to settle, then jump to the bottom. Baselines only —
//! nothing here optimizes or changes behavior. Run with
//! `cargo test -p omni-pane perf_editor_wrap -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use gpui::{AppContext as _, TestAppContext, px, size};
use omni_core::Store;

use crate::{Database, Preferences, Workspace};

/// Lines long enough to wrap several times, repeated to just under `target`.
fn build_wrapped_text(target: usize) -> String {
    let line = format!("{}{}\n", "word ".repeat(40), "end of a wrapping line");
    let mut text = String::with_capacity(target + line.len());
    while text.len() < target {
        text.push_str(&line);
    }
    text
}

/// Let background work, draws and their redraws land.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
#[ignore]
fn perf_editor_wrap_open_scroll_near_limit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.txt");
    std::fs::write(&path, build_wrapped_text(15 * 1024 * 1024)).unwrap();
    let path = path.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut slot = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        slot = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.expect("workspace captured");

    let wrapped_rows = |cx: &mut TestAppContext| {
        window
            .update(cx, |_, _, cx| {
                let ws = workspace.read(cx);
                let tab = ws.state.current();
                ws.views
                    .get(&tab)
                    .and_then(|view| view.as_editor())
                    .map(|input| {
                        let input = input.read(cx);
                        input
                            .display_map()
                            .offset_to_display_row(input.value().len(), false)
                    })
            })
            .unwrap()
    };
    // A pane at a realistic width, so the draws actually wrap.
    let visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.simulate_resize(size(px(1200.), px(800.)));

    let lines = build_wrapped_text(15 * 1024 * 1024).lines().count();
    // Opening: file read, buffer creation, and full wrapped layout — the
    // row count only settles once every line has been measured.
    let open_start = Instant::now();
    let mut rows = 0;
    loop {
        rows = wrapped_rows(cx).unwrap_or(0);
        // Wrapping splits the fixture's lines into several rows each.
        if rows > lines {
            break;
        }
        assert!(
            open_start.elapsed() < Duration::from_secs(120),
            "the wrapped open never settled (rows={rows}, lines={lines})"
        );
        settle(cx);
    }
    let settled_ms = open_start.elapsed().as_millis();

    // Scrolling: one jump to the end of the document, then wait until the
    // scroll offset stops moving as the newly measured rows land.
    let scroll_start = Instant::now();
    window
        .update(cx, |_, _, cx| {
            let ws = workspace.read(cx);
            let tab = ws.state.current();
            let input = ws
                .views
                .get(&tab)
                .and_then(|view| view.as_editor())
                .cloned()
                .expect("editor view");
            input.update(cx, |input, cx| {
                input.set_scroll_offset(gpui::point(px(0.), px(-1e6)), cx);
            });
        })
        .unwrap();
    let offset = |cx: &mut TestAppContext| {
        window
            .update(cx, |_, _, cx| {
                let ws = workspace.read(cx);
                let tab = ws.state.current();
                ws.views
                    .get(&tab)
                    .and_then(|view| view.as_editor())
                    .map(|input| input.read(cx).scroll_offset())
            })
            .unwrap()
    };
    let mut last = offset(cx);
    loop {
        if scroll_start.elapsed() > Duration::from_secs(60) {
            panic!("the scroll never settled");
        }
        settle(cx);
        let next = offset(cx);
        let stopped = next == last;
        last = next;
        if stopped {
            break;
        }
    }
    let scroll_ms = scroll_start.elapsed().as_millis();

    println!(
        "perf editor_wrap_open_scroll_15mib settle_ms={settled_ms} rows={rows} lines={lines} scroll_bottom_ms={scroll_ms}"
    );
}
