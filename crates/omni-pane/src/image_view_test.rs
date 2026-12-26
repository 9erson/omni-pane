//! Windowed dispatch tests for the image viewer's folder, view and file verbs
//! (spec #470), driven through `Workspace::run`.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{MediaState, Resource, Store};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::slideshow::SlideshowCommand;
use crate::tab_view::TabView;
use crate::viewer::ImageView;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

/// A temp folder filled by `setup`, with `open` as the active image tab.
fn harness(cx: &mut TestAppContext, tag: &str, open: &str, setup: impl FnOnce(&Path)) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-470-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    setup(&dir);
    let dir = dir.canonicalize().unwrap();
    let path = dir.join(open);
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    Harness {
        window,
        workspace,
        dir,
    }
}

fn png(path: &Path, width: u32, height: u32) {
    image::RgbaImage::from_pixel(width, height, image::Rgba([200, 30, 30, 255]))
        .save(path)
        .unwrap();
}

impl Harness {
    fn run_window(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn run(&self, cx: &mut TestAppContext, command: ImageViewCommand) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.run(Command::Viewer(ViewerCommand::Image(command)), window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn view(&self, cx: &mut TestAppContext) -> Entity<ImageView> {
        cx.update(|cx| {
            let workspace = self.workspace.read(cx);
            let Some(TabView::Image(view)) = workspace.views.get(&workspace.state.current()) else {
                panic!("active tab is not an image");
            };
            view.clone()
        })
    }

    /// The active tab's persisted path and whether its zoom is fit.
    fn record(&self, cx: &mut TestAppContext) -> (PathBuf, bool) {
        cx.update(|cx| {
            let workspace = self.workspace.read(cx);
            let current = workspace.state.current();
            match &workspace.state.tabs()[&current].resource {
                Resource::Media {
                    path,
                    state: MediaState::Image { zoom, .. },
                } => (path.clone(), zoom.is_fit()),
                other => panic!("unexpected resource {other:?}"),
            }
        })
    }

    fn toasts(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            let toasts = self.workspace.read(cx).toasts.toasts();
            toasts.iter().map(|toast| toast.text.clone()).collect()
        })
    }

    /// Palette labels offered for the active tab.
    fn palette(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .into_iter()
                    .map(|(label, _)| label)
                    .collect()
            })
            .unwrap()
    }
}

fn folder(dir: &Path) {
    png(&dir.join("a.png"), 40, 30);
    std::fs::write(dir.join("b.txt"), "not an image").unwrap();
    png(&dir.join(".c.png"), 10, 10);
    png(&dir.join("d.png"), 20, 20);
}

#[gpui::test]
fn arrows_step_through_the_folder_in_place(cx: &mut TestAppContext) {
    let h = harness(cx, "step", "a.png", folder);
    let tabs = cx.update(|cx| h.workspace.read(cx).state.tabs().len());
    h.run(cx, ImageViewCommand::ZoomIn);

    h.run(cx, ImageViewCommand::NextImage);
    // The hidden file and the text file are skipped, and zoom is fit again.
    assert_eq!(h.record(cx), (h.dir.join("d.png"), true));
    assert_eq!(
        cx.update(|cx| h.workspace.read(cx).state.tabs().len()),
        tabs
    );

    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(h.record(cx).0, h.dir.join("a.png"), "wraps to the start");
    h.run(cx, ImageViewCommand::PreviousImage);
    assert_eq!(h.record(cx).0, h.dir.join("d.png"), "wraps to the end");
}

#[gpui::test]
fn stepping_never_discards_unsaved_image_edits(cx: &mut TestAppContext) {
    let h = harness(cx, "step-dirty", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCw);
    for step in [ImageViewCommand::NextImage, ImageViewCommand::PreviousImage] {
        h.run(cx, step);
        assert_eq!(
            h.record(cx).0,
            h.dir.join("a.png"),
            "the edited image stays"
        );
        assert!(
            cx.update(|cx| view.read(cx).is_dirty()),
            "the edit survives"
        );
    }
    assert!(
        h.toasts(cx)
            .iter()
            .any(|toast| toast.contains("Unsaved image edits")),
        "the refusal says why"
    );

    h.run(cx, ImageViewCommand::RevertToSaved);
    cx.simulate_prompt_answer("Revert");
    cx.run_until_parked();
    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(h.record(cx).0, h.dir.join("d.png"));
}

#[gpui::test]
fn navigation_rows_hide_without_another_image(cx: &mut TestAppContext) {
    let h = harness(cx, "single", "a.png", |dir| {
        png(&dir.join("a.png"), 4, 4);
        std::fs::write(dir.join("b.txt"), "text").unwrap();
    });
    let labels = h.palette(cx);
    assert!(labels.iter().any(|l| l == "Zoom In"));
    assert!(
        !labels
            .iter()
            .any(|l| l == "Next Image" || l == "Previous Image")
    );
    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(h.record(cx).0, h.dir.join("a.png"));

    png(&h.dir.join("z.png"), 4, 4);
    let labels = h.palette(cx);
    assert!(labels.iter().any(|l| l == "Next Image"));
    assert!(labels.iter().any(|l| l == "Previous Image"));
}

#[test]
fn arrows_navigate_and_option_arrows_pan() {
    use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_IMAGE};
    let bound = |key: &str| {
        CONTEXT_BINDINGS
            .iter()
            .find(|(k, _, context)| *k == key && *context == KEY_CTX_IMAGE)
            .map(|(_, command, _)| *command)
    };
    let image = |c| Some(Command::Viewer(ViewerCommand::Image(c)));
    assert_eq!(bound("left"), image(ImageViewCommand::PreviousImage));
    assert_eq!(bound("right"), image(ImageViewCommand::NextImage));
    assert_eq!(bound("alt-left"), image(ImageViewCommand::PanLeft));
    assert_eq!(bound("alt-right"), image(ImageViewCommand::PanRight));
    assert_eq!(bound("up"), image(ImageViewCommand::PanUp));
    assert_eq!(bound("down"), image(ImageViewCommand::PanDown));
}

#[gpui::test]
fn checkerboard_follows_the_alpha_signal(cx: &mut TestAppContext) {
    let h = harness(cx, "alpha", "a.png", |dir| {
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 80]))
            .save(dir.join("a.png"))
            .unwrap();
        image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
            .save(dir.join("b.jpg"))
            .unwrap();
    });
    let view = h.view(cx);
    assert!(cx.update(|cx| view.read(cx).shows_checkerboard()));

    h.run(cx, ImageViewCommand::ZoomIn);
    h.run(cx, ImageViewCommand::PanLeft);
    assert!(cx.update(|cx| view.read(cx).shows_checkerboard()));
    let zoom_is_fit = cx.update(|cx| {
        matches!(
            view.read(cx).resource(),
            Resource::Media {
                state: MediaState::Image { zoom, .. },
                ..
            } if zoom.is_fit()
        )
    });
    assert!(!zoom_is_fit, "zoom state is the user's own");

    h.run(cx, ImageViewCommand::NextImage);
    assert!(!cx.update(|cx| view.read(cx).shows_checkerboard()));
}

/// The decoded RGBA image of a PNG on the clipboard, if any.
fn clipboard_rgba(cx: &mut TestAppContext) -> Option<image::RgbaImage> {
    let item = cx.read_from_clipboard()?;
    item.entries().iter().find_map(|entry| match entry {
        gpui::ClipboardEntry::Image(image) => {
            assert_eq!(image.format, gpui::ImageFormat::Png);
            Some(image::load_from_memory(&image.bytes).unwrap().to_rgba8())
        }
        _ => None,
    })
}

/// The decoded dimensions of a PNG on the clipboard, if any.
fn clipboard_png(cx: &mut TestAppContext) -> Option<(u32, u32)> {
    clipboard_rgba(cx).map(|img| img.dimensions())
}

#[gpui::test]
fn copy_image_puts_native_pixels_on_the_clipboard(cx: &mut TestAppContext) {
    let h = harness(cx, "copy", "a.png", folder);
    h.run(cx, ImageViewCommand::CopyImage);
    assert_eq!(clipboard_png(cx), Some((40, 30)));
    assert!(h.palette(cx).iter().any(|l| l == "Copy Image"));
}

#[gpui::test]
fn copy_image_is_silent_while_loading_and_capped(cx: &mut TestAppContext) {
    let h = harness(cx, "copy-cap", "a.png", folder);
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.reload(window, cx));
            h.workspace.update(cx, |workspace, cx| {
                let copy = ViewerCommand::Image(ImageViewCommand::CopyImage);
                workspace.run(Command::Viewer(copy), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(clipboard_png(cx), None);
    assert!(h.toasts(cx).is_empty());

    cx.update(|cx| view.update(cx, |view, _| view.set_dimensions_for_test((10_000, 6_000))));
    h.run(cx, ImageViewCommand::CopyImage);
    assert_eq!(clipboard_png(cx), None);
    assert!(h.toasts(cx).iter().any(|t| t.contains("50-megapixel")));
}

#[test]
fn copy_image_is_bound_to_cmd_c() {
    use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_IMAGE};
    assert!(CONTEXT_BINDINGS.iter().any(|(key, command, context)| {
        *key == "cmd-c"
            && *context == KEY_CTX_IMAGE
            && *command == Command::Viewer(ViewerCommand::Image(ImageViewCommand::CopyImage))
    }));
}

/// A three-frame GIF (red, green, blue) with long delays.
fn animated_gif(path: &Path) {
    use image::{Delay, Frame, Rgba, RgbaImage};
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(file);
    let frames = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]].map(|color| {
        Frame::from_parts(
            RgbaImage::from_pixel(4, 4, Rgba(color)),
            0,
            0,
            Delay::from_numer_denom_ms(60_000, 1),
        )
    });
    encoder.encode_frames(frames).unwrap();
}

const TRANSPORT_ROWS: [&str; 6] = [
    "Play/Pause Animation",
    "Next Frame",
    "Previous Frame",
    "Toggle Frame Strip",
    "Export Current Frame as PNG",
    "Export All Frames as PNG…",
];

#[gpui::test]
fn transport_pauses_and_steps_an_animation_without_persisting(cx: &mut TestAppContext) {
    let h = harness(cx, "gif", "a.gif", |dir| {
        animated_gif(&dir.join("a.gif"));
        png(&dir.join("b.png"), 4, 4);
    });
    let labels = h.palette(cx);
    for row in TRANSPORT_ROWS {
        assert!(labels.iter().any(|l| l == row), "{row}");
    }

    h.run(cx, ImageViewCommand::TogglePlayback);
    let view = h.view(cx);
    let pinned = cx.update(|cx| view.read(cx).shown_frame()).expect("frames");

    h.run(cx, ImageViewCommand::NextFrame);
    let next = cx.update(|cx| view.read(cx).shown_frame()).unwrap();
    assert_ne!(next, pinned);
    h.run(cx, ImageViewCommand::PreviousFrame);
    assert_eq!(cx.update(|cx| view.read(cx).shown_frame()).unwrap(), pinned);
    h.run(cx, ImageViewCommand::PreviousFrame);
    assert_eq!(cx.update(|cx| view.read(cx).transport().frame), 2);

    // Stepping away and back starts playing fresh, and nothing about the
    // transport is in the session record.
    h.run(cx, ImageViewCommand::NextImage);
    let still = h.palette(cx);
    for row in TRANSPORT_ROWS {
        assert!(!still.iter().any(|l| l == row), "{row} on a still image");
    }
    h.run(cx, ImageViewCommand::PreviousImage);
    let fresh = cx.update(|cx| view.read(cx).transport());
    assert_eq!(fresh, omni_core::image_view::Transport::default());
    let record = cx.update(|cx| serde_json::to_string(&view.read(cx).resource()).unwrap());
    assert!(
        !record.contains("playing") && !record.contains("frame"),
        "{record}"
    );
}

const APNG: &[u8] = include_bytes!("../../omni-core/testdata/rgb.apng");

impl Harness {
    fn paused_frame(&self, cx: &mut TestAppContext) -> Option<(usize, usize)> {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).paused_frame())
    }

    fn footer(&self, cx: &mut TestAppContext) -> String {
        use crate::tab_capabilities::TabCapabilities as _;
        let view = self.view(cx);
        cx.update(|cx| {
            let summary = view.read(cx).summary();
            let mut info = omni_core::tab_footer::TabFooterInfo::from_summary(&summary);
            view.footer_detail(&summary, &mut info, cx);
            info.left
        })
    }

    fn stored(&self, cx: &mut TestAppContext) -> MediaState {
        let view = self.view(cx);
        match cx.update(|cx| view.read(cx).resource()) {
            Resource::Media { state, .. } => state,
            other => panic!("unexpected resource {other:?}"),
        }
    }
}

#[gpui::test]
fn apng_animates_steps_jumps_and_exports_frames(cx: &mut TestAppContext) {
    use ImageViewCommand::*;
    let h = harness(cx, "apng", "a.png", |dir| {
        std::fs::write(dir.join("a.png"), APNG).unwrap();
    });
    let view = h.view(cx);
    let rows = cx.update(|cx| view.read(cx).metadata());
    for (key, value) in [("Frames", "3"), ("Duration", "600 ms"), ("Loop", "2 times")] {
        assert!(
            rows.contains(&(key.into(), value.into())),
            "{key}: {rows:?}"
        );
    }
    assert!(cx.update(|cx| view.read(cx).shows_frame_strip()));
    assert_eq!(h.paused_frame(cx), None, "plays on open");

    // Playback follows the wall clock, so a loaded machine may pause later.
    h.run(cx, TogglePlayback);
    assert!(h.paused_frame(cx).is_some());
    h.run(cx, SelectFrame(0));
    assert_eq!(h.paused_frame(cx), Some((0, 3)));
    assert!(h.footer(cx).starts_with("Paused 1/3"), "{}", h.footer(cx));
    h.run(cx, PreviousFrame);
    assert_eq!(h.paused_frame(cx), Some((2, 3)), "wraps backwards");
    h.run(cx, NextFrame);
    assert_eq!(h.paused_frame(cx), Some((0, 3)), "wraps forwards");
    h.run(cx, SelectFrame(1));
    assert!(h.footer(cx).starts_with("Paused 2/3"));
    h.run(cx, SelectFrame(9));
    assert_eq!(h.paused_frame(cx), Some((2, 3)), "jumps clamp");

    h.run(cx, ExportCurrentFrame);
    let exported = image::open(h.dir.join("a-frame-3.png")).unwrap().to_rgba8();
    assert_eq!(exported.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), APNG);

    h.run(cx, ToggleFrameStrip);
    assert!(!cx.update(|cx| view.read(cx).shows_frame_strip()));
    h.run(cx, ToggleFrameStrip);
    assert!(cx.update(|cx| view.read(cx).shows_frame_strip()));

    h.run(cx, TogglePlayback);
    assert_eq!(h.paused_frame(cx), None);
}

#[gpui::test]
fn frame_verbs_share_one_registry_across_menu_and_keys(cx: &mut TestAppContext) {
    use crate::command_registry::CONTEXT_BINDINGS;
    use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry};
    let h = harness(cx, "frame-keys", "a.png", |dir| {
        std::fs::write(dir.join("a.png"), APNG).unwrap();
    });
    let view = h.view(cx);
    cx.update(|cx| {
        let image = view.read(cx);
        let menu = ViewerMenuBuilder::registry(|command| {
            matches!(command, Command::Viewer(ViewerCommand::Image(c)) if image.offers(*c, cx))
        })
        .build();
        let inspector = image.rail_commands();
        assert_eq!(
            inspector.iter().map(|row| row.0).collect::<Vec<_>>(),
            TRANSPORT_ROWS
        );
        for (label, command) in inspector {
            assert!(
                menu.iter()
                    .any(|row| matches!(row, ViewerMenuEntry::Row(item)
                    if item.command == command && item.label == label)),
                "{label}"
            );
            assert!(
                CONTEXT_BINDINGS.iter().any(|row| row.1 == command),
                "{label}"
            );
        }
    });
    h.window
        .update(cx, |_, window, cx| {
            window.focus(&gpui::Focusable::focus_handle(view.read(cx), cx), cx);
        })
        .unwrap();
    cx.run_until_parked();
    h.keys(cx, "space");
    // Playback follows the wall clock, so the paused frame is not fixed.
    assert!(h.paused_frame(cx).is_some());
    h.run(cx, ImageViewCommand::SelectFrame(0));
    h.keys(cx, ".");
    assert_eq!(h.paused_frame(cx), Some((1, 3)));
    h.keys(cx, ",");
    assert_eq!(h.paused_frame(cx), Some((0, 3)));
    h.keys(cx, "cmd-alt-t");
    assert!(!cx.update(|cx| view.read(cx).shows_frame_strip()));
    h.keys(cx, "cmd-alt-f");
    assert!(h.dir.join("a-frame-1.png").exists());
}

#[gpui::test]
fn the_paused_frame_persists_and_clamps_on_reload(cx: &mut TestAppContext) {
    use ImageViewCommand::*;
    let h = harness(cx, "frame-persist", "a.gif", |dir| {
        animated_gif(&dir.join("a.gif"));
    });
    assert!(matches!(
        h.stored(cx),
        MediaState::Image { frame: None, .. }
    ));
    h.run(cx, SelectFrame(2));
    let stored = h.stored(cx);
    assert!(matches!(stored, MediaState::Image { frame: Some(2), .. }));
    cx.update(|cx| {
        h.workspace
            .update(cx, |workspace, cx| workspace.persist(cx));
        let tabs = h.workspace.read(cx).state.tabs();
        let current = h.workspace.read(cx).state.current();
        assert!(matches!(
            &tabs[&current].resource,
            Resource::Media { state, .. } if *state == stored
        ));
    });

    // A restored tab opens paused on the stored frame.
    h.window
        .update(cx, |_, w, cx| {
            h.workspace.update(cx, |workspace, cx| {
                workspace.run(Command::DuplicateTab, w, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(h.paused_frame(cx), Some((2, 3)));

    // The file loses a frame: the stored index clamps.
    {
        use image::{Delay, Frame, Rgba, RgbaImage};
        let file = std::fs::File::create(h.dir.join("a.gif")).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        encoder
            .encode_frames([1, 2].map(|red| {
                Frame::from_parts(
                    RgbaImage::from_pixel(4, 4, Rgba([red * 100, 0, 0, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(60_000, 1),
                )
            }))
            .unwrap();
    }
    let view = h.view(cx);
    h.window
        .update(cx, |_, w, cx| view.update(cx, |v, cx| v.reload(w, cx)))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(h.paused_frame(cx), Some((1, 2)));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn heif_sequences_play_step_and_export(cx: &mut TestAppContext) {
    use ImageViewCommand::*;
    let h = harness(cx, "heics", "a.heics", |dir| {
        std::fs::write(
            dir.join("a.heics"),
            include_bytes!("../../omni-core/testdata/rgb.heics"),
        )
        .unwrap();
    });
    let view = h.view(cx);
    assert!(cx.update(|cx| view.read(cx).shows_frame_strip()));
    assert!(cx.update(|cx| view.read(cx).representations().is_empty()));
    h.run(cx, TogglePlayback);
    h.run(cx, NextFrame);
    assert_eq!(h.paused_frame(cx), Some((1, 3)));
    h.run(cx, ExportCurrentFrame);
    let frame = image::open(h.dir.join("a-frame-2.png")).unwrap().to_rgba8();
    assert!(frame.get_pixel(8, 8).0[1] > 200);
}

#[gpui::test]
fn xbm_renders_pixels(cx: &mut TestAppContext) {
    let h = harness(cx, "xbm", "g.xbm", |dir| {
        std::fs::write(
            dir.join("g.xbm"),
            "#define g_width 8\n#define g_height 2\nchar g_bits[] = {0x0f, 0xf0};\n",
        )
        .unwrap();
    });
    let view = h.view(cx);
    cx.update(|cx| {
        let image = view.read(cx);
        assert_eq!(image.footer_error(), None);
        assert_eq!(image.shown_size(), Some((8, 2)));
    });
}

#[gpui::test]
fn adjust_size_sheet_prefills_and_applying_records_an_undoable_resize(cx: &mut TestAppContext) {
    let h = harness(cx, "resize", "a.png", folder);
    assert!(h.palette(cx).iter().any(|l| l == "Adjust Size…"));
    h.run(cx, ImageViewCommand::OpenResize);
    let view = h.view(cx);
    let fields = cx.update(|cx| view.read(cx).resize_fields(cx)).unwrap();
    // Prefilled with the current pixels, locked and resampling.
    assert_eq!(
        fields,
        (
            "40".into(),
            "30".into(),
            "px".into(),
            "72".into(),
            true,
            true
        )
    );

    let source = std::fs::read(h.dir.join("a.png")).unwrap();
    h.run(
        cx,
        ImageViewCommand::ResizeTo {
            width: 12,
            height: 9,
            resample: true,
            dpi: 72,
        },
    );
    // The session holds the resize: dirty canvas at the new size, the file
    // and its neighbors untouched — no sibling clutter.
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((12, 9)));
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
    assert!(!h.dir.join("a-resized-12x9.png").exists());

    // One Undo restores the original dimensions in a single step.
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((40, 30)));
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), source);
}

#[gpui::test]
fn adjust_size_converts_units_through_dpi_and_commits_resolution_only(cx: &mut TestAppContext) {
    let h = harness(cx, "resize-units", "a.png", folder);
    h.run(cx, ImageViewCommand::OpenResize);
    let view = h.view(cx);
    // Two unit cycles land on inches: 40 px at 72 dpi is 0.56 in shown.
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.resize_cycle_unit(window, cx);
                view.resize_cycle_unit(window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let fields = cx.update(|cx| view.read(cx).resize_fields(cx)).unwrap();
    assert_eq!(fields.2, "in");
    assert_eq!(fields.0, "0.56", "40 px at 72 dpi");
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.resize_type_width(2.0, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    // The locked height follows through pixels: 144 px wide is 108 px tall,
    // i.e. 1.5 in at 72 dpi.
    let fields = cx.update(|cx| view.read(cx).resize_fields(cx)).unwrap();
    assert_eq!(fields.0, "2");
    assert_eq!(fields.1, "1.50");

    // A resolution-only commit keeps the pixels and bakes 144 dpi into the
    // file on save.
    h.run(
        cx,
        ImageViewCommand::ResizeTo {
            width: 40,
            height: 30,
            resample: false,
            dpi: 144,
        },
    );
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((40, 30)));
    h.run(cx, ImageViewCommand::SaveEdits);
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    let bytes = std::fs::read(h.dir.join("a.png")).unwrap();
    let at = bytes
        .windows(4)
        .position(|w| w == b"pHYs")
        .expect("the saved PNG carries a pHYs chunk");
    let meters = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap());
    assert_eq!(meters, 5669, "144 dpi ≈ 5669 px/m");
}

#[gpui::test]
fn inspector_reports_strippable_metadata_without_writing(cx: &mut TestAppContext) {
    let h = harness(cx, "meta", "a.png", folder);
    let listing = || {
        let mut names: Vec<_> = std::fs::read_dir(&h.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing();
    let view = h.view(cx);
    let rows = cx.update(|cx| view.read(cx).metadata());
    assert!(
        rows.iter()
            .any(|(k, v)| k == "Strip removes" && v == "No metadata found")
    );
    assert_eq!(listing(), before);
}

#[gpui::test]
fn export_writes_a_chosen_copy_and_never_overwrites(cx: &mut TestAppContext) {
    let h = harness(cx, "export", "a.png", folder);
    assert!(h.palette(cx).iter().any(|l| l == "Export…"));
    let source = std::fs::read(h.dir.join("a.png")).unwrap();

    let target = h.dir.join("copy.jpg");
    h.run(cx, ImageViewCommand::Export);
    let view = h.view(cx);
    let confirm = |cx: &mut TestAppContext| {
        let view = view.clone();
        h.window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| view.confirm_export(window, cx))
            })
            .unwrap();
    };
    confirm(cx);
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(target.clone()));
    cx.run_until_parked();
    assert_eq!(image::image_dimensions(&target).unwrap(), (40, 30));

    let occupied = h.dir.join("d.png");
    let before = std::fs::read(&occupied).unwrap();
    h.run(cx, ImageViewCommand::Export);
    confirm(cx);
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(occupied.clone()));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&occupied).unwrap(), before);
    assert!(
        h.toasts(cx)
            .iter()
            .any(|t| t.contains("Refusing to overwrite"))
    );
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), source);
}

#[gpui::test]
fn view_rotation_persists_per_tab_and_navigation_resets_it(cx: &mut TestAppContext) {
    let h = harness(cx, "turn", "a.png", folder);
    let labels = h.palette(cx);
    for row in [
        "Rotate View CW",
        "Rotate View CCW",
        "Flip View Horizontal",
        "Flip View Vertical",
    ] {
        assert!(labels.iter().any(|l| l == row), "{row}");
    }
    let source = std::fs::read(h.dir.join("a.png")).unwrap();
    let upright = omni_core::image_view::ViewOrientation::default();

    h.run(cx, ImageViewCommand::RotateViewCw);
    let view = h.view(cx);
    // The 40x30 image is displayed 30x40, from a turned copy of its pixels.
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((30, 40)));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    let persisted = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let workspace = h.workspace.read(cx);
            match &workspace.state.tabs()[&workspace.state.current()].resource {
                Resource::Media {
                    state: MediaState::Image { view, .. },
                    ..
                } => *view,
                other => panic!("unexpected resource {other:?}"),
            }
        })
    };
    let live = cx.update(|cx| match view.read(cx).resource() {
        Resource::Media {
            state: MediaState::Image { view, .. },
            ..
        } => view,
        other => panic!("unexpected resource {other:?}"),
    });
    assert_eq!(live, upright.rotated_cw());
    h.workspace
        .update(cx, |workspace, cx| workspace.persist(cx));
    assert_eq!(persisted(cx), upright.rotated_cw());

    h.run(cx, ImageViewCommand::RevertToSaved);
    cx.simulate_prompt_answer("Revert");
    cx.run_until_parked();
    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(persisted(cx), upright);
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), source);
}

impl Harness {
    /// Drag across the canvas between two displayed image pixels.
    fn drag(&self, cx: &mut TestAppContext, from: (f64, f64), to: (f64, f64)) {
        let view = self.view(cx);
        let (from, to) = cx.update(|cx| {
            let view = view.read(cx);
            (view.window_point(from), view.window_point(to))
        });
        let window = gpui::VisualTestContext::from_window(self.window.into(), cx);
        let mut window = window;
        window.simulate_mouse_down(from, gpui::MouseButton::Left, Default::default());
        window.simulate_mouse_move(to, gpui::MouseButton::Left, Default::default());
        window.simulate_mouse_up(to, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
    }

    fn keys(&self, cx: &mut TestAppContext, keys: &str) {
        cx.simulate_keystrokes(self.window.into(), keys);
        cx.run_until_parked();
    }
}

#[gpui::test]
fn crop_drag_maps_through_zoom_and_view_and_applies(cx: &mut TestAppContext) {
    let h = harness(cx, "crop", "a.png", folder);
    let labels = h.palette(cx);
    assert!(labels.iter().any(|l| l == "Crop"));
    assert!(labels.iter().any(|l| l == "Cropped Copy (Center Square)"));

    h.run(cx, ImageViewCommand::RotateViewCw);
    h.run(cx, ImageViewCommand::ZoomActual);
    h.run(cx, ImageViewCommand::Crop);
    let view = h.view(cx);
    // Entering crop selects the whole turned image: 30x40 on a 40x30 file.
    let full = cx.update(|cx| view.read(cx).crop_selection()).unwrap();
    assert_eq!((full.x, full.y, full.width, full.height), (0, 0, 30, 40));

    // Dragging the bottom-right handle in to (10, 20) keeps the opposite
    // corner anchored: the displayed top-left 10x20 rectangle.
    h.drag(cx, (30.0, 40.0), (10.0, 20.0));
    let rect = cx.update(|cx| view.read(cx).crop_selection()).unwrap();
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 10, 20));

    h.keys(cx, "enter");
    assert!(!cx.update(|cx| view.read(cx).cropping()));
    // The crop is an undoable session step: the canvas is 10x20 while the
    // file keeps its pixels and no sibling is written.
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((10, 20)));
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
    assert!(!h.dir.join("a-cropped.png").exists());

    // Undo drops the crop in one step, back to the turned view. The test's
    // setup rotation is still an unsaved edit, so the session stays dirty.
    h.run(cx, ImageViewCommand::Undo);
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((30, 40)));
    h.run(cx, ImageViewCommand::Redo);
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((10, 20)));
}

#[gpui::test]
fn crop_aspect_lock_holds_the_original_ratio(cx: &mut TestAppContext) {
    let h = harness(cx, "crop-aspect", "a.png", |dir| {
        png(&dir.join("a.png"), 80, 60);
    });
    h.run(cx, ImageViewCommand::Crop);
    let view = h.view(cx);
    assert_eq!(cx.update(|cx| view.read(cx).crop_aspect_label()), "Free");

    h.run(cx, ImageViewCommand::CycleCropAspect);
    assert_eq!(
        cx.update(|cx| view.read(cx).crop_aspect_label()),
        "Original"
    );

    // Pulling the bottom-right handle straight up snaps to the 80:60 ratio:
    // the pointer at (80, 40) is 40 px tall from the anchored corner, so the
    // width clamps to 53.
    h.drag(cx, (80.0, 60.0), (80.0, 40.0));
    let rect = cx.update(|cx| view.read(cx).crop_selection()).unwrap();
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 53, 40));

    // Back to freeform in the same crop session: the handle goes where the
    // pointer went.
    h.run(cx, ImageViewCommand::CycleCropAspect);
    assert_eq!(cx.update(|cx| view.read(cx).crop_aspect_label()), "Free");
    h.drag(cx, (53.0, 40.0), (60.0, 40.0));
    let rect = cx.update(|cx| view.read(cx).crop_selection()).unwrap();
    assert_eq!((rect.x, rect.y, rect.width, rect.height), (0, 0, 60, 40));
}

#[gpui::test]
fn escape_cancels_crop_without_writing(cx: &mut TestAppContext) {
    let h = harness(cx, "crop-esc", "a.png", folder);
    let entries = || std::fs::read_dir(&h.dir).unwrap().count();
    let before = entries();
    h.run(cx, ImageViewCommand::Crop);
    h.drag(cx, (0.0, 0.0), (10.0, 10.0));
    let view = h.view(cx);
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "a drag alone never dirties"
    );
    h.keys(cx, "escape");
    assert!(!cx.update(|cx| view.read(cx).cropping()));
    h.keys(cx, "enter");
    assert_eq!(entries(), before);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn resize_past_the_pixel_cap_is_refused(cx: &mut TestAppContext) {
    let h = harness(cx, "resize-cap", "big.png", |dir| {
        image::GrayImage::new(10_000, 5_001)
            .save(dir.join("big.png"))
            .unwrap();
    });
    let view = h.view(cx);
    h.run(
        cx,
        ImageViewCommand::ResizeTo {
            width: 20_000,
            height: 20_000,
            resample: true,
            dpi: 72,
        },
    );
    assert!(
        cx.update(|cx| view.read(cx).edit_notice_text())
            .is_some_and(|notice| notice.contains("50-megapixel"))
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(
        cx.update(|cx| view.read(cx).shown_size()),
        Some((10_000, 5_001))
    );
}

fn seconds(cx: &mut TestAppContext, seconds: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    cx.run_until_parked();
}

#[gpui::test]
fn slideshow_is_a_window_mode_that_never_touches_the_tab(cx: &mut TestAppContext) {
    let h = harness(cx, "show", "a.png", folder);
    let shown = |cx: &mut TestAppContext| {
        let view = h.view(cx);
        cx.update(|cx| match view.read(cx).resource() {
            Resource::Media { path, .. } => path,
            other => panic!("unexpected resource {other:?}"),
        })
    };
    let has = |cx: &mut TestAppContext, label: &str| h.palette(cx).iter().any(|l| l == label);
    assert!(has(cx, "Start Slideshow"));
    assert!(!has(cx, "Stop Slideshow"));

    h.run_window(cx, Command::Slideshow(SlideshowCommand::Start));
    assert!(has(cx, "Stop Slideshow"));
    assert!(cx.update(|cx| h.workspace.read(cx).slideshow.active()));
    let fullscreen = |cx: &mut TestAppContext| {
        h.window
            .update(cx, |_, window, _| window.is_fullscreen())
            .unwrap()
    };
    assert!(
        fullscreen(cx),
        "entering the show takes the window full-screen"
    );

    // The tab does not move while the show advances.
    seconds(cx, 3);
    assert_eq!(shown(cx), h.dir.join("a.png"));
    assert_eq!(h.record(cx).0, h.dir.join("a.png"));

    // Fit/Actual and interval cycle inside the show.
    h.run_window(cx, Command::Slideshow(SlideshowCommand::ToggleFitActual));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::CycleInterval));
    assert!(h.toasts(cx).iter().any(|t| t.contains("5 s")));
    seconds(cx, 5);
    assert_eq!(shown(cx), h.dir.join("a.png"));

    // Escape leaves, restores the window and never dirties the tab.
    h.keys(cx, "escape");
    assert!(!cx.update(|cx| h.workspace.read(cx).slideshow.active()));
    assert!(!fullscreen(cx), "leaving the show restores the window");
    seconds(cx, 10);
    assert_eq!(shown(cx), h.dir.join("a.png"));
    let view = h.view(cx);
    let record = cx.update(|cx| serde_json::to_string(&view.read(cx).resource()).unwrap());
    assert!(
        !record.contains("slideshow") && !record.contains("seconds"),
        "{record}"
    );
}

#[gpui::test]
fn slideshow_presents_the_folder_of_a_lone_image_tab(cx: &mut TestAppContext) {
    let h = harness(cx, "show-folder", "a.png", folder);
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Start));
    seconds(cx, 3);
    // The deck steps the folder; the active tab stays untouched.
    assert_eq!(h.record(cx).0, h.dir.join("a.png"));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Next));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Next));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Next));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Next));
    // Wrap-around: four images in the folder.
    let active = cx.update(|cx| h.workspace.read(cx).slideshow.active());
    assert!(active);
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Stop));
    assert!(!cx.update(|cx| h.workspace.read(cx).slideshow.active()));
}

#[gpui::test]
fn slideshow_needs_media_to_present(cx: &mut TestAppContext) {
    let h = harness(cx, "show-one", "a.png", |dir| png(&dir.join("a.png"), 4, 4));
    // One static image still presents: its folder. With nothing else in the
    // folder the show runs over the single slide.
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Start));
    assert!(cx.update(|cx| h.workspace.read(cx).slideshow.active()));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Stop));
    assert!(!cx.update(|cx| h.workspace.read(cx).slideshow.active()));
}

#[gpui::test]
fn closing_a_tab_in_the_deck_ends_the_show(cx: &mut TestAppContext) {
    let h = harness(cx, "show-close", "a.png", folder);
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Start));
    assert!(cx.update(|cx| h.workspace.read(cx).slideshow.active()));
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                let id = workspace.state.current();
                workspace.finish_close(id, window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.update(|cx| h.workspace.read(cx).slideshow.active()));
}

#[gpui::test]
fn resize_dialog_and_crop_never_share_the_keyboard(cx: &mut TestAppContext) {
    let h = harness(cx, "resize-crop", "a.jpg", |dir| {
        image::RgbImage::new(16, 8).save(dir.join("a.jpg")).unwrap();
    });
    let view = h.view(cx);
    let open = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let view = view.read(cx);
            (view.resize_fields(cx).is_some(), view.cropping())
        })
    };
    h.run(cx, ImageViewCommand::Crop);
    h.run(cx, ImageViewCommand::OpenResize);
    assert_eq!(open(cx), (true, false));
    h.run(cx, ImageViewCommand::Crop);
    assert_eq!(open(cx), (false, true));
    h.keys(cx, "escape");

    // A reload drops the dialog but not the keyboard: Esc still reaches crop.
    h.run(cx, ImageViewCommand::OpenResize);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.reload(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(open(cx), (false, false));
    assert!(
        h.window
            .update(cx, |_, window, cx| gpui::Focusable::focus_handle(
                view.read(cx),
                cx
            )
            .is_focused(window))
            .unwrap()
    );
}

#[gpui::test]
fn svg_source_never_opens_with_the_previous_files_text(cx: &mut TestAppContext) {
    let h = harness(cx, "svg-load", "a.svg", |dir| {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#;
        std::fs::write(dir.join("a.svg"), svg).unwrap();
        png(&dir.join("b.png"), 4, 4);
    });
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                for command in [
                    ImageViewCommand::NextImage,
                    ImageViewCommand::ToggleSvgSource,
                ] {
                    let command = Command::Viewer(ViewerCommand::Image(command));
                    workspace.run(command, window, cx);
                }
            });
            assert!(!view.read(cx).svg_split_open());
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(h.record(cx).0, h.dir.join("b.png"));
}

#[gpui::test]
fn stepping_keeps_unsaved_svg_edits(cx: &mut TestAppContext) {
    let h = harness(cx, "svg-draft", "a.svg", |dir| {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#;
        std::fs::write(dir.join("a.svg"), svg).unwrap();
        png(&dir.join("b.png"), 4, 4);
    });
    h.run(cx, ImageViewCommand::ToggleSvgSource);
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_svg_draft_for_test("<svg/>", window, cx)
            })
        })
        .unwrap();
    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(h.record(cx).0, h.dir.join("a.svg"));
    assert!(h.toasts(cx).iter().any(|t| t.contains("Unsaved SVG")));

    // A slideshow (a window mode now) leaves unsaved drafts untouched.
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Start));
    seconds(cx, 4);
    assert!(cx.update(|cx| h.workspace.read(cx).slideshow.active()));
    assert_eq!(h.record(cx).0, h.dir.join("a.svg"));
    h.run_window(cx, Command::Slideshow(SlideshowCommand::Stop));
    assert_eq!(h.record(cx).0, h.dir.join("a.svg"));
}

#[gpui::test]
fn resize_dialog_opened_from_the_palette_takes_typing(cx: &mut TestAppContext) {
    let h = harness(cx, "resize-keys", "a.png", folder);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                let resize = ViewerCommand::Image(ImageViewCommand::OpenResize);
                workspace.run_palette_command(Command::Viewer(resize), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    h.keys(cx, "cmd-a 2 0");
    let view = h.view(cx);
    let fields = cx.update(|cx| view.read(cx).resize_fields(cx)).unwrap();
    // The aspect lock follows the typed width.
    assert_eq!((fields.0.as_str(), fields.1.as_str()), ("20", "15"));
    h.keys(cx, "enter");
    // Apply is an undoable session step now: the canvas resizes, the file
    // and its neighbors stay untouched.
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((20, 15)));
    assert!(!h.dir.join("a-resized-20x15.png").exists());
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn tiff_pages_follow_commands_reopen_and_reload(cx: &mut TestAppContext) {
    use ImageViewCommand::*;
    let h = harness(cx, "pages", "scan.tiff", |dir| {
        std::fs::write(
            dir.join("scan.tiff"),
            include_bytes!("../../omni-core/tests/fixtures/pages.tiff"),
        )
        .unwrap();
    });
    let labels = [
        "Next Page",
        "Previous Page",
        "Toggle TIFF Thumbnails",
        "Export Current Page",
        "Export All Pages",
    ];
    let palette = h.palette(cx);
    for label in labels {
        assert!(palette.iter().any(|row| row == label), "{label}");
    }
    let view = h.view(cx);
    cx.update(|cx| {
        use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_IMAGE};
        use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry};
        let image = view.read(cx);
        assert!(image.shows_tiff_rail());
        assert!(
            image
                .metadata()
                .contains(&("Compression".into(), "PackBits".into()))
        );
        let inspector = image.rail_commands();
        assert_eq!(
            inspector.iter().map(|row| row.0).collect::<Vec<_>>(),
            labels
        );
        let menu = ViewerMenuBuilder::registry(|cmd| {
            matches!(cmd,
                Command::Viewer(ViewerCommand::Image(c)) if image.offers(*c, cx)
            )
        })
        .build();
        for (label, command) in inspector {
            assert!(
                menu.iter()
                    .any(|row| matches!(row, ViewerMenuEntry::Row(item)
                if item.command == command && item.label == label))
            );
            assert!(
                CONTEXT_BINDINGS
                    .iter()
                    .any(|&(_, bound, context)| context == KEY_CTX_IMAGE && bound == command)
            );
        }
    });
    h.run(cx, ToggleTiffThumbnails);
    assert!(!cx.update(|cx| view.read(cx).shows_tiff_rail()));
    h.run(cx, ToggleTiffThumbnails);
    h.run(cx, SelectRepresentation(1));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((12, 30)));
    h.run(cx, PreviousPage);
    h.run(cx, PreviousPage);
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((36, 24)));
    h.run(cx, NextPage);
    h.run(cx, NextPage);
    cx.update(|cx| {
        let v = view.read(cx);
        let footer = omni_core::tab_footer::TabFooterInfo::from_summary(&v.summary());
        assert!(
            footer.left.contains("12 × 30 px · Page 2/2 · LZW"),
            "{}",
            footer.left
        );
        let metadata = v.metadata();
        assert!(metadata.contains(&("Page".into(), "2/2".into())));
        assert!(metadata.contains(&("Compression".into(), "LZW".into())));
    });
    h.window
        .update(cx, |_, w, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.run(Command::Close, w, cx);
                ws.run(Command::ReopenClosedTab, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let reopened = h.view(cx);
    assert_eq!(
        cx.update(|cx| reopened.read(cx).shown_size()),
        Some((12, 30))
    );
    h.run(cx, ExportCurrentPage);
    assert!(h.dir.join("scan-page-2.png").exists());
    assert!(!h.dir.join("scan-page-1.png").exists());
    h.run(cx, ExportAllPages);
    assert!(h.dir.join("scan-page-1.png").exists());
    assert!(h.dir.join("scan-page-2-1.png").exists());
    png(&h.dir.join("scan.tiff"), 9, 8);
    h.window
        .update(cx, |_, w, cx| reopened.update(cx, |v, cx| v.reload(w, cx)))
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let v = reopened.read(cx);
        assert!(!v.shows_tiff_rail());
        assert!(matches!(
            v.resource(),
            Resource::Media {
                state: MediaState::Image { page: 0, .. },
                ..
            }
        ));
    });
    let palette = h.palette(cx);
    assert!(!palette.iter().any(|row| labels.contains(&row.as_str())));
}

// --- Image edit session (#447) ---

/// A valid static PNG with the APNG `acTL` animation chunk spliced in after
/// IHDR: decodes fine everywhere, but must never be overwritten in place.
fn png_with_actl(path: &Path) {
    let mut plain = Vec::new();
    image::RgbaImage::from_pixel(6, 4, image::Rgba([10, 20, 30, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut plain),
            image::ImageFormat::Png,
        )
        .unwrap();
    let ihdr_end = 8 + 4 + 4 + 13 + 4; // signature + IHDR chunk
    let mut chunk = 8u32.to_be_bytes().to_vec();
    chunk.extend_from_slice(b"acTL");
    chunk.extend_from_slice(&[0u8; 8]); // frame count + loop count
    chunk.extend_from_slice(&[0, 0, 0, 0]); // CRC
    let mut bytes = plain[..ihdr_end].to_vec();
    bytes.extend_from_slice(&chunk);
    bytes.extend_from_slice(&plain[ihdr_end..]);
    std::fs::write(path, bytes).unwrap();
}

#[gpui::test]
fn rotate_flip_record_undoable_edits_and_dirty_the_tab(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-session", "a.png", folder);
    let view = h.view(cx);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    // A clean tab offers no edit-session rows.
    let labels = h.palette(cx);
    assert!(!labels.iter().any(|l| l == "Save Image"));
    assert!(!labels.iter().any(|l| l == "Undo Image Edit"));

    h.run(cx, ImageViewCommand::RotateViewCw);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((30, 40)));
    let labels = h.palette(cx);
    for row in [
        "Save Image",
        "Save Image Copy",
        "Undo Image Edit",
        "Revert Image to Saved",
    ] {
        assert!(labels.iter().any(|l| l == row), "{row}");
    }

    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((40, 30)));

    // A fresh edit after undo branches: redo replays the *last* undoable op.
    h.run(cx, ImageViewCommand::FlipViewVertical);
    h.run(cx, ImageViewCommand::Redo);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    h.run(cx, ImageViewCommand::RotateView180);
    assert!(cx.update(|cx| view.read(cx).shown_size()) == Some((40, 30)));
}

/// The global ⌘Z funnel maps onto the image session while the image surface
/// owns focus and history exists in the mapped direction.
#[gpui::test]
fn global_undo_routes_to_the_image_session(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-undo", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCcw);
    h.window
        .update(cx, |_, window, cx| {
            let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
            window.focus(&focus, cx);
            h.workspace
                .update(cx, |workspace, cx| workspace.run(Command::Undo, window, cx))
        })
        .unwrap();
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    // A clean session lets ⌘Z fall through to the ordinary editor verbs.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .update(cx, |workspace, cx| workspace.run(Command::Undo, window, cx))
        })
        .unwrap();
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((40, 30)));
}

#[gpui::test]
fn save_edits_writes_the_oriented_pixels_in_place(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-save", "a.png", |dir| {
        png(&dir.join("a.png"), 40, 30)
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCw);
    h.run(cx, ImageViewCommand::SaveEdits);
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (30, 40),
        "the file now carries the rotated pixels"
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    // The saved baseline is identity: the persisted view composes away.
    cx.update(|cx| {
        assert!(matches!(
            view.read(cx).resource(),
            Resource::Media {
                state: MediaState::Image { view, .. },
                ..
            } if view.is_identity()
        ));
    });
    // Saving again after a fresh edit composes over the baked pixels.
    h.run(cx, ImageViewCommand::FlipViewHorizontal);
    h.run(cx, ImageViewCommand::SaveEdits);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (30, 40)
    );
}

/// A 40 × 20 JPEG, left half red and right half blue, that EXIF turns upright
/// to 20 × 40, with a camera name and 300 dpi.
fn sideways_jpeg(path: &Path) {
    use exif::{Field, In, Rational, Tag, Value, experimental::Writer};
    use image::ImageEncoder as _;
    let whole = |n| Value::Rational(vec![Rational::from((n, 1))]);
    let fields = [
        (Tag::Make, Value::Ascii(vec![b"Omni Camera".to_vec()])),
        (Tag::Orientation, Value::Short(vec![6])),
        (Tag::XResolution, whole(300)),
        (Tag::YResolution, whole(300)),
        (Tag::ResolutionUnit, Value::Short(vec![2])),
    ]
    .map(|(tag, value)| Field {
        tag,
        ifd_num: In::PRIMARY,
        value,
    });
    let mut writer = Writer::new();
    fields.iter().for_each(|field| writer.push_field(field));
    let mut exif = std::io::Cursor::new(Vec::new());
    writer.write(&mut exif, false).unwrap();
    let pixels = image::RgbImage::from_fn(40, 20, |x, _| {
        image::Rgb(if x < 20 { [220, 20, 20] } else { [20, 20, 220] })
    });
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95);
    encoder.set_exif_metadata(exif.into_inner()).unwrap();
    encoder.encode_image(&pixels).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[gpui::test]
fn saving_a_turned_photo_shows_the_file_as_it_now_is(cx: &mut TestAppContext) {
    let h = harness(cx, "exif-save", "a.jpg", |dir| {
        sideways_jpeg(&dir.join("a.jpg"))
    });
    let view = h.view(cx);
    assert_eq!(view.read_with(cx, |v, _| v.dimensions_for_test()), (20, 40));
    h.run(cx, ImageViewCommand::RotateViewCw);
    h.run(cx, ImageViewCommand::SaveEdits);
    let saved = std::fs::read(h.dir.join("a.jpg")).unwrap();
    let file = image::load_from_memory(&saved).unwrap().into_rgb8();
    assert_eq!(file.dimensions(), (40, 20));
    assert_eq!(
        omni_core::media_transforms::exif_orientation(&h.dir.join("a.jpg")),
        1
    );
    // The canvas shows those same pixels, not turned a second time.
    assert_eq!(view.read_with(cx, |v, _| v.dimensions_for_test()), (40, 20));
    let (size, first) = view
        .update(cx, |v, cx| v.canvas_for_test(cx))
        .expect("the saved picture is decoded");
    assert_eq!(size, (40, 20));
    let corner = file.get_pixel(0, 0).0;
    assert!(
        first.iter().zip(corner).all(|(a, b)| a.abs_diff(b) < 12),
        "{first:?} vs {corner:?}"
    );
    // The camera data and resolution are still there.
    let camera = memchr(&saved, b"Omni Camera");
    assert!(camera, "EXIF is kept");
    assert_eq!(omni_core::presentation::dpi_from_bytes(&saved), Some(300.));
}

fn memchr(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

#[gpui::test]
fn a_loaded_picture_fits_its_pane_on_first_show_without_input(cx: &mut TestAppContext) {
    let h = harness(cx, "first-show", "a.ico", |dir| {
        png(&dir.join("a.ico"), 64, 64)
    });
    let view = h.view(cx);
    // As when it finished loading in a background tab: no pane measured yet.
    view.update(cx, |v, cx| v.forget_pane_for_test(cx));
    cx.run_until_parked();
    let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
    let painted = visual.debug_bounds("viewer-large-img").expect("painted");
    let centre = view.read_with(&visual, |v, _| v.markup_test_screen_point((0.5, 0.5)));
    assert_eq!(painted.center(), centre);
    assert!(painted.size.width > gpui::px(1.));
}

#[gpui::test]
fn animated_and_apng_sources_refuse_in_place_saves(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-refuse", "clip.gif", |dir| {
        animated_gif(&dir.join("clip.gif"));
    });
    let original = std::fs::read(h.dir.join("clip.gif")).unwrap();
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCw);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    h.run(cx, ImageViewCommand::SaveEdits);
    assert_eq!(std::fs::read(h.dir.join("clip.gif")).unwrap(), original);
    assert!(
        cx.update(|cx| view.read(cx).is_dirty()),
        "the session stays dirty"
    );

    // An animated PNG decodes fine but is refused the same way: the GIF/WebP
    // probe never sees it, so the save gate sniffs the `acTL` chunk itself.
    png_with_actl(&h.dir.join("marked.png"));
    h.run(cx, ImageViewCommand::RevertToSaved);
    cx.simulate_prompt_answer("Revert");
    cx.run_until_parked();
    h.run(cx, ImageViewCommand::NextImage);
    assert_eq!(h.record(cx).0, h.dir.join("marked.png"));
    let marked = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCw);
    h.run(cx, ImageViewCommand::SaveEdits);
    assert!(
        std::fs::read(h.dir.join("marked.png"))
            .unwrap()
            .windows(4)
            .any(|w| w == b"acTL")
    );
    assert!(cx.update(|cx| marked.read(cx).is_dirty()));
}

#[gpui::test]
fn save_copy_writes_a_sibling_and_keeps_the_session_dirty(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-copy", "a.png", |dir| {
        png(&dir.join("a.png"), 40, 30)
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::RotateViewCcw);
    h.run(cx, ImageViewCommand::SaveCopy);
    assert_eq!(
        image::image_dimensions(h.dir.join("a-edited.png")).unwrap(),
        (30, 40),
        "the sibling carries the oriented pixels"
    );
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    // A second copy never overwrites the first.
    h.run(cx, ImageViewCommand::SaveCopy);
    assert!(h.dir.join("a-edited-1.png").exists());
}

#[gpui::test]
fn save_copy_preserves_dpi_override_and_icc_profile(cx: &mut TestAppContext) {
    let h = harness(cx, "edit-copy-meta", "a.png", |dir| {
        png(&dir.join("a.png"), 40, 30);
    });
    let p3 = omni_core::image_colorsync::named_space_icc_data("kCGColorSpaceDisplayP3")
        .expect("host Display P3 profile");
    let profiles = h.dir.join("p3-profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("Display P3.icc"), &p3).unwrap();
    h.run(
        cx,
        ImageViewCommand::ResizeTo {
            width: 40,
            height: 30,
            resample: false,
            dpi: 144,
        },
    );
    let view = h.view(cx);
    cx.update(|cx| {
        view.update(cx, |image, cx| {
            image.open_profile_picker_from(
                crate::viewer_commands::ProfileMode::Assign,
                &[profiles],
                cx,
            );
        });
    });
    h.run(
        cx,
        ImageViewCommand::CommitProfile {
            mode: crate::viewer_commands::ProfileMode::Assign,
            index: 0,
        },
    );
    h.run(cx, ImageViewCommand::SaveCopy);
    let bytes = std::fs::read(h.dir.join("a-edited.png")).unwrap();
    let at = bytes
        .windows(4)
        .position(|w| w == b"pHYs")
        .expect("the saved copy carries a pHYs chunk");
    let meters = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap());
    assert_eq!(meters, 5669, "144 dpi ≈ 5669 px/m");
    let (name, extracted) =
        omni_core::image_color::png_extract_icc(&bytes).expect("the saved copy carries an ICC tag");
    assert!(
        name.contains("Display P3"),
        "unexpected profile name: {name}"
    );
    assert_eq!(extracted, p3);
}

#[gpui::test]
fn adjust_size_opens_with_displayed_dimensions_and_session_dpi(cx: &mut TestAppContext) {
    let h = harness(cx, "resize-displayed", "a.png", |dir| {
        png(&dir.join("a.png"), 40, 30)
    });
    h.run(cx, ImageViewCommand::RotateViewCw);
    h.run(
        cx,
        ImageViewCommand::ResizeTo {
            width: 30,
            height: 40,
            resample: false,
            dpi: 144,
        },
    );
    h.run(cx, ImageViewCommand::OpenResize);
    let view = h.view(cx);
    let fields = cx.update(|cx| view.read(cx).resize_fields(cx)).unwrap();
    assert_eq!(
        fields,
        (
            "30".into(),
            "40".into(),
            "px".into(),
            "144".into(),
            true,
            true
        )
    );
}

// --- #449: selection tools ---

impl Harness {
    /// Drag across the canvas between two displayed image pixels, adding
    /// intermediate waypoints so a lasso accumulates a real path.
    fn multi_drag(&self, cx: &mut TestAppContext, points: &[(f64, f64)]) {
        let view = self.view(cx);
        let mapped: Vec<_> = cx.update(|cx| {
            let view = view.read(cx);
            points.iter().map(|p| view.window_point(*p)).collect()
        });
        let window = gpui::VisualTestContext::from_window(self.window.into(), cx);
        let mut window = window;
        window.simulate_mouse_down(mapped[0], gpui::MouseButton::Left, Default::default());
        for point in &mapped[1..] {
            window.simulate_mouse_move(*point, gpui::MouseButton::Left, Default::default());
        }
        window.simulate_mouse_up(
            *mapped.last().unwrap(),
            gpui::MouseButton::Left,
            Default::default(),
        );
        cx.run_until_parked();
    }
}

#[gpui::test]
fn selection_tools_arm_deselect_and_offer_in_the_palette(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-palette", "a.png", folder);
    let labels = h.palette(cx);
    for row in [
        "Rectangular Selection",
        "Elliptical Selection",
        "Lasso Selection",
        "Smart Lasso Selection",
        "Instant Alpha",
    ] {
        assert!(labels.iter().any(|l| l == row), "{row}");
    }
    for row in ["Invert Selection", "Delete Selection", "Deselect"] {
        assert!(
            !labels.iter().any(|l| l == row),
            "{row} needs an active selection"
        );
    }

    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    assert_eq!(
        cx.update(|cx| view.read(cx).armed_selection_tool()),
        Some("Rect Select")
    );
    h.run(cx, ImageViewCommand::SelectEllipse);
    assert_eq!(
        cx.update(|cx| view.read(cx).armed_selection_tool()),
        Some("Oval Select")
    );

    // Draw a rectangle: the tool stays armed for the next selection.
    h.drag(cx, (2.0, 2.0), (10.0, 8.0));
    assert_eq!(
        cx.update(|cx| view.read(cx).selection_bounds()),
        Some(omni_core::media_transforms::CropRect {
            x: 2,
            y: 2,
            width: 8,
            height: 6
        })
    );
    let labels = h.palette(cx);
    for row in [
        "Invert Selection",
        "Copy Selection",
        "Delete Selection",
        "Deselect",
    ] {
        assert!(
            labels.iter().any(|l| l == row),
            "{row} appears with a selection"
        );
    }

    // First Esc clears the selection, the second disarms the tool.
    h.keys(cx, "escape");
    assert_eq!(cx.update(|cx| view.read(cx).selection_bounds()), None);
    h.keys(cx, "escape");
    assert_eq!(cx.update(|cx| view.read(cx).armed_selection_tool()), None);
}

#[gpui::test]
fn ellipse_and_lasso_selections_commit_their_geometry(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-shapes", "a.png", |dir| {
        png(&dir.join("a.png"), 40, 30);
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectEllipse);
    h.drag(cx, (0.0, 0.0), (10.0, 6.0));
    assert_eq!(
        cx.update(|cx| view.read(cx).selection_bounds()),
        Some(omni_core::media_transforms::CropRect {
            x: 0,
            y: 0,
            width: 10,
            height: 6
        }),
        "the ellipse's bounding box"
    );

    h.run(cx, ImageViewCommand::SelectLasso);
    h.multi_drag(
        cx,
        &[
            (2.0, 2.0),
            (20.0, 2.0),
            (20.0, 20.0),
            (2.0, 20.0),
            (2.0, 2.5),
        ],
    );
    let bounds = cx.update(|cx| view.read(cx).selection_bounds()).unwrap();
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (2, 2, 18, 18),
        "the lasso's bounding box"
    );
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "drawing a selection never dirties the tab"
    );
}

#[gpui::test]
fn delete_selection_is_one_undoable_step(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-delete", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (0.0, 0.0), (10.0, 10.0));
    let source = std::fs::read(h.dir.join("a.png")).unwrap();

    h.run(cx, ImageViewCommand::DeleteSelection);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(
        cx.update(|cx| view.read(cx).shown_size()),
        Some((40, 30)),
        "clearing keeps the canvas dimensions"
    );
    assert_eq!(cx.update(|cx| view.read(cx).selection_bounds()), None);
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), source);

    // Undo drops the whole clear in one step.
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn invert_selection_flips_transient_state_without_editing(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-invert", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (5.0, 5.0), (15.0, 15.0));
    h.run(cx, ImageViewCommand::InvertSelection);
    assert!(cx.update(|cx| view.read(cx).selection_is_inverted()));
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "inverting is transient state, not an edit"
    );
    // Inverted bounds are the whole image; delete now clears the outside.
    h.run(cx, ImageViewCommand::DeleteSelection);
    let edits_dirty = cx.update(|cx| view.read(cx).is_dirty());
    assert!(edits_dirty);
}

#[gpui::test]
fn crop_to_selection_records_a_crop_step(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-crop", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (5.0, 5.0), (15.0, 15.0));
    h.run(cx, ImageViewCommand::CropToSelection);
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((10, 10)));
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).selection_bounds()), None);
    h.run(cx, ImageViewCommand::Undo);
    assert_eq!(cx.update(|cx| view.read(cx).shown_size()), Some((40, 30)));
}

#[gpui::test]
fn zoom_to_selection_zooms_in_on_the_bounds(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-zoom", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (0.0, 0.0), (10.0, 10.0));
    h.run(cx, ImageViewCommand::ZoomToSelection);
    // The live zoom (the session record persists on a debounce).
    let fit = cx.update(|cx| match view.read(cx).resource() {
        Resource::Media {
            state: MediaState::Image { zoom, .. },
            ..
        } => zoom.is_fit(),
        other => panic!("unexpected resource {other:?}"),
    });
    assert!(!fit, "zoom to selection leaves fit mode");
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "zooming never edits"
    );
}

#[gpui::test]
fn instant_alpha_floods_contiguous_similar_pixels(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-alpha", "a.png", |dir| {
        let mut image = image::RgbaImage::from_pixel(20, 20, image::Rgba([10, 20, 30, 255]));
        for y in 10..18 {
            for x in 10..18 {
                image.put_pixel(x, y, image::Rgba([200, 30, 30, 255]));
            }
        }
        image.save(dir.join("a.png")).unwrap();
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectInstantAlpha);

    // A click on the red block selects just the block.
    h.multi_drag(cx, &[(12.0, 12.0)]);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert_eq!(
        cx.update(|cx| view.read(cx).selection_bounds()),
        Some(omni_core::media_transforms::CropRect {
            x: 10,
            y: 10,
            width: 8,
            height: 8
        })
    );

    // A fresh click on the blue background selects the whole background,
    // never jumping the color gap into the block.
    h.multi_drag(cx, &[(1.0, 1.0)]);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let bounds = cx.update(|cx| view.read(cx).selection_bounds()).unwrap();
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (0, 0, 20, 20)
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn copy_selection_puts_the_selected_pixels_on_the_clipboard(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-copy", "a.png", folder);
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (5.0, 5.0), (15.0, 15.0));
    h.run(cx, ImageViewCommand::CopySelection);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert_eq!(clipboard_png(cx), Some((10, 10)));
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "copy never edits"
    );
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30)
    );

    // Cut copies too, and then clears as one undoable edit.
    h.run(cx, ImageViewCommand::CutSelection);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert_eq!(clipboard_png(cx), Some((10, 10)));
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).selection_bounds()), None);
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn cut_selection_copies_original_opaque_pixels_and_clears_canvas(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-cut-pixels", "a.png", |dir| {
        image::RgbaImage::from_pixel(40, 30, image::Rgba([200, 30, 40, 255]))
            .save(dir.join("a.png"))
            .unwrap();
    });
    h.run(cx, ImageViewCommand::SelectRectangle);
    h.drag(cx, (5.0, 5.0), (15.0, 15.0));
    h.run(cx, ImageViewCommand::CutSelection);
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let copied = clipboard_rgba(cx).expect("cut populates clipboard PNG");
    assert_eq!(copied.dimensions(), (10, 10));
    assert!(
        copied.pixels().all(|p| p.0 == [200, 30, 40, 255]),
        "cut must extract the original opaque pixels, not cleared alpha-0 pixels"
    );
    h.run(cx, ImageViewCommand::SaveEdits);
    let saved = image::open(h.dir.join("a.png")).unwrap().to_rgba8();
    assert_eq!(saved.get_pixel(8, 8).0[3], 0, "selection area is cleared");
    assert_eq!(
        saved.get_pixel(0, 0).0,
        [200, 30, 40, 255],
        "pixels outside selection stay opaque"
    );
}

// --- #450: Adjust Color panel ---

#[gpui::test]
fn adjust_color_panel_opens_previews_and_commits_one_undoable_edit(cx: &mut TestAppContext) {
    let h = harness(cx, "adjust", "a.png", folder);
    assert!(h.palette(cx).iter().any(|l| l == "Adjust Color…"));
    // The panel verbs stay hidden until the panel is open.
    assert!(!h.palette(cx).iter().any(|l| l == "Auto Levels"));
    assert!(!h.palette(cx).iter().any(|l| l == "Reset Color Adjustments"));

    h.run(cx, ImageViewCommand::OpenAdjustColor);
    let view = h.view(cx);
    assert!(cx.update(|cx| view.read(cx).adjust_panel_open()));
    assert!(h.palette(cx).iter().any(|l| l == "Auto Levels"));
    assert!(h.palette(cx).iter().any(|l| l == "Reset Color Adjustments"));

    // Moving a slider updates the draft the preview folds in.
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.adjust_set_param(
                    crate::viewer::adjust::AdjustParam::Exposure,
                    1.0,
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();
    let draft = cx.update(|cx| view.read(cx).adjust_draft()).unwrap();
    let exposure = draft.iter().find(|(label, _)| label == "Exposure").unwrap();
    assert_eq!(exposure.1, "+1.00 EV");

    // The histogram arrives from the displayed raster, off the main thread.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).adjust_histogram_pixels()),
        Some(40 * 30),
        "one histogram bin per pixel of the displayed raster"
    );

    // Apply records one undoable edit; the file stays untouched until save.
    let source = std::fs::read(h.dir.join("a.png")).unwrap();
    h.run(
        cx,
        ImageViewCommand::CommitAdjustColor(
            omni_core::image_adjust::ColorAdjustments::default().with_exposure(1.0),
        ),
    );
    assert!(!cx.update(|cx| view.read(cx).adjust_panel_open()));
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(std::fs::read(h.dir.join("a.png")).unwrap(), source);

    // Undo restores the file's own pixels in one step; redo re-applies.
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    h.run(cx, ImageViewCommand::Redo);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    h.run(cx, ImageViewCommand::SaveEdits);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    let brightened = image::open(h.dir.join("a.png")).unwrap();
    let mean_of = |img: &image::DynamicImage| {
        img.to_rgb8().pixels().map(|p| u32::from(p[0])).sum::<u32>() as f32
            / (img.width() * img.height()) as f32
    };
    assert!(
        mean_of(&brightened) > 200.0,
        "a red 200 image brightened by +1 EV saturates"
    );
    assert_eq!(
        image::image_dimensions(h.dir.join("a.png")).unwrap(),
        (40, 30),
        "color never resizes"
    );
}

#[gpui::test]
fn auto_levels_and_reset_drive_the_panel_draft(cx: &mut TestAppContext) {
    let h = harness(cx, "adjust-auto", "a.png", |dir| {
        folder(dir);
        // Replace the fixture with a grayscale gradient clipped to 60..177:
        // the dark and bright tails of the histogram are empty, so Auto
        // Levels has real endpoints to balance.
        let gradient = image::GrayImage::from_fn(40, 30, |x, _| {
            image::Luma([(60 + (x as u8).min(39) * 3) as u8])
        });
        gradient.save(dir.join("a.png")).unwrap();
    });
    h.run(cx, ImageViewCommand::OpenAdjustColor);
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.adjust_set_param(
                    crate::viewer::adjust::AdjustParam::Exposure,
                    1.0,
                    window,
                    cx,
                );
                view.adjust_set_param(
                    crate::viewer::adjust::AdjustParam::Saturation,
                    0.0,
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();

    // Reset All returns every slider to neutral.
    h.run(cx, ImageViewCommand::ResetAdjustColor);
    let draft = cx.update(|cx| view.read(cx).adjust_draft()).unwrap();
    let exposure = draft.iter().find(|(label, _)| label == "Exposure").unwrap();
    assert_eq!(exposure.1, "+0.00 EV");
    let saturation = draft
        .iter()
        .find(|(label, _)| label == "Saturation")
        .unwrap();
    assert_eq!(saturation.1, "1.00×");

    // Auto Levels balances the endpoints from the live histogram once it
    // has landed: the black point rises to the gradient's floor (60/255 ≈
    // 24 on the 0–100 scale) and the white point pulls in to its ceiling
    // (177/255 ≈ 0.69×).
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).adjust_histogram_pixels()),
        Some(40 * 30)
    );
    h.run(cx, ImageViewCommand::AutoLevels);
    let draft = cx.update(|cx| view.read(cx).adjust_draft()).unwrap();
    let value = |label: &str| -> f32 {
        let text = &draft.iter().find(|(l, _)| l == label).unwrap().1;
        text.trim_end_matches(['×', ' ', 'E', 'V'])
            .trim()
            .parse()
            .unwrap()
    };
    let black = value("Black Point");
    assert!(
        (22.0..=26.0).contains(&black),
        "black point {black} off the gradient floor"
    );
    let white = value("White Point");
    assert!(
        (0.67..=0.72).contains(&white),
        "white point {white} off the gradient ceiling"
    );
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty()),
        "panel verbs never touch the session until Apply"
    );
}

#[gpui::test]
fn adjust_color_refuses_on_unwritable_sources(cx: &mut TestAppContext) {
    // An animated GIF can be decoded but not honestly rewritten in place,
    // so the panel never opens — its commit would have no save path.
    let h = harness(cx, "adjust-gif", "loop.gif", |dir| {
        animated_gif(&dir.join("loop.gif"));
    });
    assert!(!h.palette(cx).iter().any(|l| l == "Adjust Color…"));
    h.run(cx, ImageViewCommand::OpenAdjustColor);
    let view = h.view(cx);
    assert!(
        !cx.update(|cx| view.read(cx).adjust_panel_open()),
        "an animated source has no honest in-place save"
    );
}

// --- #451: ColorSync profiles, assignment and soft proofing ---

/// One real ICC profile (the host's sRGB), written into a fixture folder
/// the picker seam can list.
fn profile_dir(dir: &Path) -> PathBuf {
    let profiles = dir.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    let icc = omni_core::image_colorsync::srgb_icc_data().expect("host sRGB profile");
    std::fs::write(profiles.join("sRGB.icc"), &icc).unwrap();
    profiles
}

#[gpui::test]
fn assign_profile_records_an_undoable_tag_and_reports_it(cx: &mut TestAppContext) {
    let h = harness(cx, "assign-icc", "photo.png", |dir| {
        png(&dir.join("photo.png"), 20, 16);
        profile_dir(dir);
    });
    assert!(
        h.palette(cx)
            .iter()
            .any(|l| l == "Assign ColorSync Profile…")
    );

    let view = h.view(cx);
    cx.update(|cx| {
        let profiles = h.dir.join("profiles");
        view.update(cx, |image, cx| {
            image.open_profile_picker_from(
                crate::viewer_commands::ProfileMode::Assign,
                &[profiles],
                cx,
            );
        })
    });
    assert!(cx.update(|cx| view.read(cx).profile_picker_open()));
    assert_eq!(
        cx.update(|cx| view.read(cx).profile_picker_mode()),
        Some(crate::viewer_commands::ProfileMode::Assign)
    );
    assert_eq!(cx.update(|cx| view.read(cx).profile_picker_count()), 1);

    h.run(
        cx,
        ImageViewCommand::CommitProfile {
            mode: crate::viewer_commands::ProfileMode::Assign,
            index: 0,
        },
    );
    let view = h.view(cx);
    assert!(!cx.update(|cx| view.read(cx).profile_picker_open()));
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    let name = cx
        .update(|cx| view.read(cx).effective_profile_name())
        .unwrap();
    assert!(
        name.contains("sRGB"),
        "the assigned tag names the profile: {name}"
    );
    assert!(
        cx.update(|cx| view.read(cx).metadata())
            .iter()
            .any(|(key, value)| key == "Color Profile" && *value == name),
        "the Inspector reports the assigned profile"
    );

    // Undo drops both the tag and the dirty state.
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(
        cx.update(|cx| view.read(cx).effective_profile_name()),
        None,
        "an untagged fixture reports no profile"
    );
}

#[gpui::test]
fn assign_profile_is_refused_where_the_tag_cannot_be_embedded(cx: &mut TestAppContext) {
    // TIFF can be saved in place but this build writes no ICC chunks into
    // TIFF bytes, so the verb is honestly absent rather than silently
    // dropped on save.
    let h = harness(cx, "assign-tiff", "page.tiff", |dir| {
        image::DynamicImage::new_rgba8(8, 8)
            .save_with_format(&dir.join("page.tiff"), image::ImageFormat::Tiff)
            .unwrap();
        profile_dir(dir);
    });
    let palette = h.palette(cx);
    assert!(!palette.iter().any(|l| l == "Assign ColorSync Profile…"));
    assert!(
        palette.iter().any(|l| l == "Soft Proof with Profile…"),
        "proving is a preview, so decode-only-adjacent formats stay eligible"
    );
}

#[gpui::test]
fn soft_proof_toggles_without_dirtying_the_file(cx: &mut TestAppContext) {
    let h = harness(cx, "soft-proof", "photo.png", |dir| {
        png(&dir.join("photo.png"), 16, 16);
        profile_dir(dir);
    });
    assert!(!h.palette(cx).iter().any(|l| l == "Toggle Soft Proof"));

    let view = h.view(cx);
    cx.update(|cx| {
        let profiles = h.dir.join("profiles");
        view.update(cx, |image, cx| {
            image.open_profile_picker_from(
                crate::viewer_commands::ProfileMode::SoftProof,
                &[profiles],
                cx,
            );
        })
    });
    h.run(
        cx,
        ImageViewCommand::CommitProfile {
            mode: crate::viewer_commands::ProfileMode::SoftProof,
            index: 0,
        },
    );
    let view = h.view(cx);
    let (proof_name, enabled) = cx
        .update(|cx| view.read(cx).soft_proof_state())
        .expect("choosing a proof turns the preview on");
    assert!(enabled);
    assert!(
        proof_name.contains("sRGB"),
        "the proof is the host sRGB: {proof_name}"
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert!(h.palette(cx).iter().any(|l| l == "Toggle Soft Proof"));

    h.run(cx, ImageViewCommand::ToggleSoftProof);
    assert_eq!(
        cx.update(|cx| view.read(cx).soft_proof_state())
            .map(|(_, enabled)| enabled),
        Some(false)
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn convert_profile_color_matches_as_one_undoable_op(cx: &mut TestAppContext) {
    let h = harness(cx, "convert-icc", "photo.png", |dir| {
        png(&dir.join("photo.png"), 16, 16);
        profile_dir(dir);
    });
    let view = h.view(cx);
    cx.update(|cx| {
        let profiles = h.dir.join("profiles");
        view.update(cx, |image, cx| {
            image.open_profile_picker_from(
                crate::viewer_commands::ProfileMode::Convert,
                &[profiles],
                cx,
            );
        })
    });
    h.run(
        cx,
        ImageViewCommand::CommitProfile {
            mode: crate::viewer_commands::ProfileMode::Convert,
            index: 0,
        },
    );
    let view = h.view(cx);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));
    assert!(
        cx.update(|cx| view.read(cx).effective_profile_name())
            .is_some_and(|name| name.contains("sRGB"))
    );
    h.run(cx, ImageViewCommand::Undo);
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    assert_eq!(cx.update(|cx| view.read(cx).effective_profile_name()), None);
}

#[gpui::test]
fn a_save_of_an_assigned_fixture_embeds_the_profile(_cx: &mut TestAppContext) {
    // The byte-level seam the explicit save uses: encode a fixture PNG,
    // record an AssignProfile op, and the injected bytes carry exactly the
    // assigned profile (acceptance: assignment embeds on save).
    let icc = omni_core::image_colorsync::srgb_icc_data().unwrap();
    let mut edits = omni_core::image_edit::ImageEdits::default();
    edits.apply(omni_core::image_edit::ImageEditOp::AssignProfile {
        name: "Display P3".into(),
        data: icc.clone(),
    });
    let png = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(4, 4))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let tagged = crate::viewer::inject_color_profile_for_test(png.clone(), "PNG", &edits, None);
    let (name, extracted) = omni_core::image_color::png_extract_icc(&tagged).unwrap();
    assert_eq!(name, "Display P3");
    assert_eq!(extracted, icc);

    // The preservation rule: a formerly tagged file's pixels were
    // normalized to the sRGB working space, so a save without an
    // assignment re-tags sRGB rather than re-embedding a stale tag.
    let edits = omni_core::image_edit::ImageEdits::default();
    let p3 = omni_core::image_colorsync::named_space_icc_data("kCGColorSpaceDisplayP3").unwrap();
    let retagged = crate::viewer::inject_color_profile_for_test(
        png.clone(),
        "PNG",
        &edits,
        Some(&("P3".to_owned(), p3)),
    );
    let (name, _) = omni_core::image_color::png_extract_icc(&retagged).unwrap();
    assert_eq!(name, "sRGB");
}

// --- #422 review defects: orientation bookkeeping and multi-page TIFF saves ---

/// A JPEG carrying EXIF Orientation 6 (pixels must rotate 90° CW to show
/// upright), built by splicing a minimal APP1 EXIF segment after the SOI.
/// Named `.jpe` so the file routes through the ImageIO decode seam, whose
/// probe reports stored dimensions while its decode bakes orientation in.
fn oriented_jpe(path: &Path, width: u32, height: u32) {
    let mut jpeg = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([10, 60, 130, 255]),
    ))
    .to_rgb8()
    .write_to(
        &mut std::io::Cursor::new(&mut jpeg),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM\x00\x2a"); // big-endian TIFF header
    tiff.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset
    tiff.extend_from_slice(&1u16.to_be_bytes()); // one entry
    tiff.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation tag
    tiff.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_be_bytes()); // count
    tiff.extend_from_slice(&[0, 6, 0, 0]); // value 6
    tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD
    let mut app1 = b"Exif\x00\x00".to_vec();
    app1.extend_from_slice(&tiff);
    let mut spliced = jpeg[..2].to_vec(); // SOI
    spliced.extend_from_slice(&[0xFF, 0xE1]);
    spliced.extend_from_slice(&((app1.len() as u16 + 2).to_be_bytes()));
    spliced.extend_from_slice(&app1);
    spliced.extend_from_slice(&jpeg[2..]);
    std::fs::write(path, spliced).unwrap();
}

#[gpui::test]
fn large_oriented_image_reports_upright_dimensions(cx: &mut TestAppContext) {
    let h = harness(cx, "oriented-large", "photo.jpe", |dir| {
        // One side exceeds the 8192-px large-file threshold.
        oriented_jpe(&dir.join("photo.jpe"), 8200, 40);
    });
    let view = h.view(cx);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).shown_size()),
        Some((40, 8200)),
        "an orientation-6 source reports upright dimensions at any size"
    );
}

#[gpui::test]
fn multipage_tiff_save_copy_exports_the_view_and_save_still_refuses(cx: &mut TestAppContext) {
    use ImageViewCommand::*;
    let h = harness(cx, "tiff-copy", "scan.tiff", |dir| {
        std::fs::write(
            dir.join("scan.tiff"),
            include_bytes!("../../omni-core/tests/fixtures/pages.tiff"),
        )
        .unwrap();
    });
    let original = std::fs::read(h.dir.join("scan.tiff")).unwrap();
    assert!(
        h.palette(cx).iter().any(|row| row == "Save Image Copy"),
        "Save Image Copy is offered on a multi-page TIFF"
    );

    // Rotate page 2 of 2 and write the edited current view as a sibling.
    h.run(cx, SelectRepresentation(1));
    h.run(cx, RotateViewCw);
    h.run(cx, SaveCopy);
    assert_eq!(
        image::image_dimensions(h.dir.join("scan-edited.tiff")).unwrap(),
        (30, 12),
        "the sibling carries the rotated current page"
    );
    assert_eq!(
        std::fs::read(h.dir.join("scan.tiff")).unwrap(),
        original,
        "the source stays byte-identical"
    );
    let view = h.view(cx);
    assert!(cx.update(|cx| view.read(cx).is_dirty()));

    // Page export folds the view's edits in, matching frame export.
    h.run(cx, ExportCurrentPage);
    assert_eq!(
        image::image_dimensions(h.dir.join("scan-page-2.png")).unwrap(),
        (30, 12),
        "the exported page reflects the rotation"
    );

    // In-place Save still refuses, and the pointer is now honest.
    h.run(cx, SaveEdits);
    assert_eq!(std::fs::read(h.dir.join("scan.tiff")).unwrap(), original);
    let notice = cx.update(|cx| view.read(cx).edit_notice_text().unwrap());
    assert!(notice.contains("Save Image Copy"), "{}", notice);
}

#[gpui::test]
fn smart_lasso_snaps_a_rough_outline_to_the_object(cx: &mut TestAppContext) {
    let h = harness(cx, "sel-smart", "a.png", |dir| {
        image::RgbaImage::from_fn(200, 160, |x, y| {
            if (50..150).contains(&x) && (40..120).contains(&y) {
                image::Rgba([0, 0, 255, 255])
            } else {
                image::Rgba([255, 0, 0, 255])
            }
        })
        .save(dir.join("a.png"))
        .unwrap();
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectSmartLasso);
    assert_eq!(
        cx.update(|cx| view.read(cx).armed_selection_tool()),
        Some("Smart Lasso")
    );
    h.multi_drag(
        cx,
        &[
            (47.0, 37.0),
            (153.0, 37.0),
            (153.0, 123.0),
            (47.0, 123.0),
            (47.0, 40.0),
        ],
    );
    assert_eq!(
        cx.update(|cx| view.read(cx).selection_bounds()),
        Some(omni_core::media_transforms::CropRect {
            x: 50,
            y: 40,
            width: 100,
            height: 80
        })
    );
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
}

#[gpui::test]
fn dragging_instant_alpha_adjusts_the_tolerance(cx: &mut TestAppContext) {
    // Three bands: the middle one is 20 from the seed, the last 40.
    let h = harness(cx, "sel-alpha-drag", "a.png", |dir| {
        image::RgbaImage::from_fn(30, 20, |x, _| {
            image::Rgba([[200, 220, 240][(x / 10) as usize], 30, 30, 255])
        })
        .save(dir.join("a.png"))
        .unwrap();
    });
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::SelectInstantAlpha);
    let start = cx.update(|cx| view.read(cx).window_point((4.0, 4.0)));
    let drag = |cx: &mut TestAppContext, dx: f32| {
        let end = start + gpui::point(gpui::px(dx), gpui::px(0.0));
        let mut window = gpui::VisualTestContext::from_window(h.window.into(), cx);
        window.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
        window.simulate_mouse_move(end, gpui::MouseButton::Left, Default::default());
        window.simulate_mouse_up(end, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            (
                view.instant_alpha_tolerance(),
                view.selection_bounds().map(|b| b.width),
            )
        })
    };
    assert_eq!(drag(cx, 0.0), (Some(32), Some(20)));
    assert_eq!(drag(cx, 40.0), (Some(52), Some(30)), "right widens");
    assert_eq!(drag(cx, -40.0), (Some(12), Some(10)), "left narrows");

    // Escape abandons a drag in progress.
    let mut window = gpui::VisualTestContext::from_window(h.window.into(), cx);
    window.simulate_mouse_down(start, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    h.keys(cx, "escape");
    window.simulate_mouse_up(start, gpui::MouseButton::Left, Default::default());
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).selection_bounds()), None);
}

/// GPUI's global image cache is keyed by path alone, so a preview drawn
/// through it would keep showing the picture from before a save.
#[gpui::test]
fn the_inspector_preview_never_uses_the_global_image_cache(cx: &mut TestAppContext) {
    let h = harness(cx, "inspector", "a.png", |dir| {
        png(&dir.join("a.png"), 8, 4)
    });
    if !h.workspace.read_with(cx, |ws, _| ws.state.inspector()) {
        h.run_window(cx, Command::Inspector);
    }
    for _ in 0..3 {
        let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
        visual.update(|w, cx| w.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    let source = gpui::ImageSource::from(h.dir.join("a.png"));
    cx.update(|cx| assert!(!source.is_asset_cached(cx)));
}
