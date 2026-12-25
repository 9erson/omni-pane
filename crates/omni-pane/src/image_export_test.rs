//! Windowed dispatch tests for the Export sheet (#453): the sheet's
//! controls adapt and clamp, the commit rides the shared command behind the
//! save panel, and single-image PDF export keeps alpha without a prompt.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::image_export::{ExportFormat, ExportSettings, SourceFrames};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer::ImageView;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use omni_core::Store;

use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

fn frame(pixels: image::Rgba<u8>) -> image::Frame {
    image::Frame::new(image::RgbaImage::from_pixel(16, 16, pixels))
}

/// An opaque red PNG named `file`, open and active.
fn harness(cx: &mut TestAppContext, tag: &str, file: &str) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-453-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join(file);
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        4,
        2,
        image::Rgba([200, 30, 30, 255]),
    ))
    .save(&source)
    .unwrap();
    open(cx, dir, source)
}

fn open(cx: &mut TestAppContext, dir: PathBuf, source: PathBuf) -> Harness {
    let dir = dir.canonicalize().unwrap();
    let source = source.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![source], window, cx));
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

impl Harness {
    fn dispatch(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn run(&self, cx: &mut TestAppContext, command: ImageViewCommand) {
        self.dispatch(cx, Command::Viewer(ViewerCommand::Image(command)));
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

    fn with_view<R: Send + 'static>(
        &self,
        cx: &mut TestAppContext,
        read: impl FnOnce(&mut ImageView, &mut gpui::Window, &mut gpui::Context<ImageView>) -> R
        + Send
        + 'static,
    ) -> R {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                view.update(cx, |v, cx| read(v, window, cx))
            })
            .unwrap()
    }
}

fn state(
    cx: &mut TestAppContext,
    h: &Harness,
) -> Option<(ExportSettings, SourceFrames, Option<String>)> {
    h.with_view(cx, |view, _, _| view.export_state())
}

fn choose(
    cx: &mut TestAppContext,
    h: &Harness,
    change: impl FnOnce(&mut ExportSettings) + Send + 'static,
) {
    h.with_view(cx, |view, _, cx| {
        view.export_choose(change, cx);
    });
    cx.run_until_parked();
}

fn alpha_at(path: &Path, x: u32) -> u8 {
    image::ImageReader::open(path)
        .unwrap()
        .decode()
        .unwrap()
        .into_rgba8()
        .get_pixel(x, 1)
        .0[3]
}

#[gpui::test]
fn export_opens_a_sheet_and_confirms_through_the_save_panel(cx: &mut TestAppContext) {
    // A cutout-style source: fully transparent red, so the JPEG matte shows.
    let dir = std::env::temp_dir().join(format!("omni-453-sheet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("a.png");
    image::RgbaImage::from_pixel(4, 2, image::Rgba([200, 30, 30, 0]))
        .save(&source)
        .unwrap();
    let h = open(cx, dir, source);
    h.run(cx, ImageViewCommand::Export);
    let (settings, source, _) = state(cx, &h).expect("the sheet is open");
    assert_eq!(
        (settings.format, source),
        (ExportFormat::Png, SourceFrames::Single)
    );
    h.run(
        cx,
        ImageViewCommand::ExportWith(ExportSettings {
            format: ExportFormat::Jpeg,
            matte: [20, 60, 200],
            ..ExportSettings::for_format(ExportFormat::Jpeg)
        }),
    );
    let out = h.dir.join("a-export.jpg");
    let chosen = out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    let pixels = image::ImageReader::open(&out).unwrap().decode().unwrap();
    assert_eq!(pixels.color(), image::ColorType::Rgb8);
    let shown = pixels.into_rgba8().get_pixel(0, 0).0;
    assert!(
        shown
            .iter()
            .zip([20, 60, 200, 255])
            .all(|(a, e)| a.abs_diff(e) <= 2),
        "{shown:?}"
    );
    // The source stays untouched; the sheet is still up for a next export.
    assert_eq!(alpha_at(&h.dir.join("a.png"), 0), 0);
    assert!(state(cx, &h).is_some());
}

#[gpui::test]
fn the_sheet_adapts_its_controls_to_the_target(cx: &mut TestAppContext) {
    let h = harness(cx, "adapt", "a.png");
    h.run(cx, ImageViewCommand::Export);
    choose(cx, &h, |s| *s = s.with_format(ExportFormat::Jpeg));
    let (settings, _, _) = state(cx, &h).unwrap();
    assert!(!settings.keep_alpha, "JPEG has no alpha channel");
    assert_eq!(settings.depth, 8);
    choose(cx, &h, |s| {
        *s = s.with_format(ExportFormat::OpenExr);
        s.depth = 32;
        s.quality = 0;
    });
    let (settings, _, _) = state(cx, &h).unwrap();
    assert_eq!((settings.depth, settings.quality), (32, 1));
    // One still has no frames to choose between.
    choose(cx, &h, |s| {
        *s = s.with_format(ExportFormat::Gif);
        s.all_frames = true;
    });
    let (settings, _, _) = state(cx, &h).unwrap();
    assert!(!settings.all_frames);
    assert_eq!(settings.format, ExportFormat::Gif);
}

#[gpui::test]
fn the_sheet_estimates_the_output_size(cx: &mut TestAppContext) {
    let h = harness(cx, "estimate", "a.png");
    h.run(cx, ImageViewCommand::Export);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    let (_, _, estimate) = state(cx, &h).unwrap();
    let estimate = estimate.expect("the estimate landed");
    assert!(estimate.contains("Estimated size"), "{estimate}");
    // A valid PNG of the 4x2 source is at least its raw pixels.
    assert!(!estimate.ends_with("0 B"), "{estimate}");
}

#[gpui::test]
fn pdf_export_for_one_image_skips_the_sheet(cx: &mut TestAppContext) {
    let h = harness(cx, "pdf", "a.png");
    h.run(cx, ImageViewCommand::ExportAsPdf);
    assert!(state(cx, &h).is_none(), "no sheet for one still");
    let out = h.dir.join("a-export.pdf");
    let chosen = out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    let bytes = std::fs::read(&out).unwrap();
    assert!(
        bytes.starts_with(b"%PDF"),
        "not a PDF: {:?}",
        String::from_utf8_lossy(&bytes[..12.min(bytes.len())])
    );
    assert_eq!(alpha_at(&h.dir.join("a.png"), 0), 255);
}

#[gpui::test]
fn animated_sources_choose_between_the_current_and_all_frames(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-453-frames-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("walk.gif");
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(file);
    encoder
        .encode_frame(frame(image::Rgba([255, 0, 0, 255])))
        .unwrap();
    encoder
        .encode_frame(frame(image::Rgba([0, 255, 0, 255])))
        .unwrap();
    drop(encoder);
    let h = open(cx, dir, path);
    h.run(cx, ImageViewCommand::Export);
    let (settings, source, _) = state(cx, &h).unwrap();
    assert_eq!(source, SourceFrames::Animation(2));
    assert_eq!(settings.format, ExportFormat::Png);
    // All frames ride a multi-page container instead.
    choose(cx, &h, |s| {
        *s = s.with_format(ExportFormat::Tiff);
        s.all_frames = true;
    });
    let (settings, _, _) = state(cx, &h).unwrap();
    assert!(settings.all_frames);
    let out = h.dir.join("walk-export.tiff");
    let chosen = out.clone();
    h.with_view(cx, |view, window, cx| view.confirm_export(window, cx));
    cx.run_until_parked();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    let slots: Vec<_> = omni_core::media_transforms::frame_representations(&out, "TIFF")
        .iter()
        .map(|rep| rep.slot.clone())
        .collect();
    let colors: Vec<[u8; 4]> = slots
        .iter()
        .map(|slot| {
            let index = match slot {
                omni_core::image_reps::ImageRepSlot::Frame(index)
                | omni_core::image_reps::ImageRepSlot::TiffPage { index, .. } => *index,
                _ => 0,
            };
            omni_core::media_transforms::decode_native_image_frame(&out, index, None)
                .unwrap()
                .into_rgba8()
                .get_pixel(8, 8)
                .0
        })
        .collect();
    assert_eq!(colors, [[255, 0, 0, 255], [0, 255, 0, 255]], "order kept");
    // The source is untouched.
    let still = omni_core::viewer::inspect_image_animation(&h.dir.join("walk.gif"))
        .unwrap()
        .frame_count;
    assert_eq!(still, 2);
}

#[gpui::test]
fn the_current_frame_exports_alone(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-453-current-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("walk.gif");
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(file);
    encoder
        .encode_frame(frame(image::Rgba([255, 0, 0, 255])))
        .unwrap();
    encoder
        .encode_frame(frame(image::Rgba([0, 255, 0, 255])))
        .unwrap();
    let h = open(cx, dir, path);
    h.run(cx, ImageViewCommand::Export);
    // The default stays the current frame.
    let (settings, _, _) = state(cx, &h).unwrap();
    assert!(!settings.all_frames);
    h.with_view(cx, |view, window, cx| view.confirm_export(window, cx));
    cx.run_until_parked();
    let out = h.dir.join("walk-export.png");
    let chosen = out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    let pixels = image::ImageReader::open(&out)
        .unwrap()
        .decode()
        .unwrap()
        .into_rgba8();
    assert_eq!(*pixels.get_pixel(8, 8), image::Rgba([255, 0, 0, 255]));
    assert_eq!(pixels.dimensions(), (16, 16));
}
