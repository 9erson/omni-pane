//! Windowed dispatch tests for local Vision on image tabs (#452), driven
//! through `Workspace::run` with the Vision bridge stubbed by fixtures, plus
//! round-trips through the real Vision requests on synthesized images.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::image_vision::AlphaMask;
use omni_core::{Store, image_edit::ImageEditOp};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer::ImageView;
use crate::viewer::vision::{mask_fixture, text_fixture};
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

/// A temp folder holding one 4x2 opaque image named `file`, open and active.
fn harness(cx: &mut TestAppContext, tag: &str, file: &str) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-452-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        4,
        2,
        image::Rgba([200, 30, 30, 255]),
    ))
    .to_rgb8()
    .save(dir.join(file))
    .unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join(file);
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

    fn dirty(&self, cx: &mut TestAppContext) -> bool {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).is_dirty())
    }

    fn toasts(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            let toasts = self.workspace.read(cx).toasts.toasts();
            toasts.iter().map(|toast| toast.text.clone()).collect()
        })
    }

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

    fn clipboard(&self, cx: &mut TestAppContext) -> String {
        cx.update(|cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default()
        })
    }
}

/// Left half foreground over the 4x2 fixture image.
fn left_half() -> AlphaMask {
    AlphaMask::new(4, 2, vec![255, 255, 0, 0, 255, 255, 0, 0]).unwrap()
}

/// Two lines: "TOP" in the upper half, "BOTTOM" in the lower.
fn two_lines() {
    text_fixture(Ok(vec![
        ("TOP", 0.9, [0.0, 0.5, 1.0, 0.5]),
        ("BOTTOM", 0.9, [0.0, 0.0, 1.0, 0.5]),
    ]));
}

fn alpha_at(path: &Path, x: u32) -> u8 {
    image::open(path).unwrap().to_rgba8().get_pixel(x, 0).0[3]
}

#[gpui::test]
fn remove_background_is_one_undoable_edit_saved_only_on_request(cx: &mut TestAppContext) {
    let h = harness(cx, "cutout", "a.png");
    let source = h.dir.join("a.png");
    let original = std::fs::read(&source).unwrap();
    assert!(h.palette(cx).iter().any(|l| l == "Remove Background"));

    mask_fixture(Ok(Some(left_half())));
    h.run(cx, ImageViewCommand::RemoveBackground);
    assert!(h.dirty(cx));
    assert!(h.toasts(cx).is_empty());
    assert_eq!(
        std::fs::read(&source).unwrap(),
        original,
        "no write before an explicit save"
    );

    h.run(cx, ImageViewCommand::Undo);
    assert!(!h.dirty(cx));
    h.run(cx, ImageViewCommand::Redo);
    assert!(h.dirty(cx));

    h.run(cx, ImageViewCommand::SaveEdits);
    assert!(!h.dirty(cx));
    assert_eq!(alpha_at(&source, 0), 255, "subject stays opaque");
    assert_eq!(alpha_at(&source, 3), 0, "background is transparent");
}

#[gpui::test]
fn a_format_without_alpha_refuses_the_save_and_copies_as_png(cx: &mut TestAppContext) {
    let h = harness(cx, "jpeg", "photo.jpg");
    let source = h.dir.join("photo.jpg");
    let original = std::fs::read(&source).unwrap();
    mask_fixture(Ok(Some(left_half())));
    h.run(cx, ImageViewCommand::RemoveBackground);
    assert!(h.toasts(cx).iter().any(|t| t.contains("transparency")));

    h.run(cx, ImageViewCommand::SaveEdits);
    assert!(h.dirty(cx), "the refused save keeps the edit");
    assert_eq!(std::fs::read(&source).unwrap(), original);

    h.run(cx, ImageViewCommand::SaveCopy);
    let copy = h.dir.join("photo-edited.png");
    assert_eq!(alpha_at(&copy, 3), 0);
    assert_eq!(std::fs::read(&source).unwrap(), original);
}

#[gpui::test]
fn no_subject_or_a_failed_request_reports_a_pill_and_records_nothing(cx: &mut TestAppContext) {
    let h = harness(cx, "nosubject", "a.png");
    mask_fixture(Ok(None));
    h.run(cx, ImageViewCommand::RemoveBackground);
    mask_fixture(Err("Remove Background requires macOS 14 or newer".into()));
    h.run(cx, ImageViewCommand::RemoveBackground);
    assert!(!h.dirty(cx));
    let toasts = h.toasts(cx);
    assert!(toasts.iter().any(|t| t.starts_with("No subject found")));
    assert!(toasts.iter().any(|t| t.contains("macOS 14")));
}

#[gpui::test]
fn live_text_selects_and_copies_through_the_shared_verbs(cx: &mut TestAppContext) {
    let h = harness(cx, "livetext", "a.png");
    two_lines();
    assert!(!h.palette(cx).iter().any(|l| l == "Copy Image Text"));
    h.run(cx, ImageViewCommand::ToggleLiveText);
    assert!(!h.dirty(cx), "reading text is not an edit");
    let labels = h.palette(cx);
    assert!(labels.iter().any(|l| l == "Select All Image Text"));
    assert!(!labels.iter().any(|l| l == "Copy Image Text"));

    // ⌘A then ⌘C, the global verbs.
    h.dispatch(cx, Command::SelectAll);
    h.dispatch(cx, Command::Copy);
    assert_eq!(h.clipboard(cx), "TOP\nBOTTOM");

    // A click on the lower line selects just that line.
    let view = h.view(cx);
    let at = cx.update(|cx| view.read(cx).window_point_for_test((1.0, 1.5)));
    {
        let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
        visual.simulate_mouse_down(at, gpui::MouseButton::Left, Default::default());
        visual.simulate_mouse_up(at, gpui::MouseButton::Left, Default::default());
        visual.run_until_parked();
    }
    h.dispatch(cx, Command::Copy);
    assert_eq!(h.clipboard(cx), "BOTTOM");

    // Esc drops the selection, then the overlay.
    cx.simulate_keystrokes(h.window.into(), "escape");
    assert!(cx.update(|cx| view.read(cx).live_text_selection().is_none()));
    assert!(cx.update(|cx| view.read(cx).live_text_active()));
    cx.simulate_keystrokes(h.window.into(), "escape");
    assert!(!cx.update(|cx| view.read(cx).live_text_active()));
}

#[gpui::test]
fn an_edit_drops_the_stale_overlay(cx: &mut TestAppContext) {
    let h = harness(cx, "stale", "a.png");
    two_lines();
    h.run(cx, ImageViewCommand::ToggleLiveText);
    h.run(cx, ImageViewCommand::RotateViewCw);
    let view = h.view(cx);
    assert!(!cx.update(|cx| view.read(cx).live_text_active()));
    assert!(!h.palette(cx).iter().any(|l| l == "Select All Image Text"));
}

#[gpui::test]
fn no_text_means_no_overlay_and_low_confidence_says_so(cx: &mut TestAppContext) {
    let h = harness(cx, "notext", "a.png");
    text_fixture(Ok(Vec::new()));
    h.run(cx, ImageViewCommand::ToggleLiveText);
    let view = h.view(cx);
    assert!(!cx.update(|cx| view.read(cx).live_text_active()));
    assert!(h.toasts(cx).iter().any(|t| t.starts_with("No text found")));
    assert!(!h.palette(cx).iter().any(|l| l == "Select All Image Text"));

    text_fixture(Ok(vec![("mumble", 0.1, [0.0, 0.0, 1.0, 1.0])]));
    h.run(cx, ImageViewCommand::ToggleLiveText);
    assert!(h.toasts(cx).iter().any(|t| t.contains("confidence is low")));
    // The row is a toggle.
    h.run(cx, ImageViewCommand::ToggleLiveText);
    assert!(!cx.update(|cx| view.read(cx).live_text_active()));
}

#[gpui::test]
fn a_result_for_replaced_pixels_is_dropped(cx: &mut TestAppContext) {
    let h = harness(cx, "race", "a.png");
    mask_fixture(Ok(Some(left_half())));
    let view = h.view(cx);
    // The edit lands while the request is still in flight.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                let image = |c| Command::Viewer(ViewerCommand::Image(c));
                workspace.run(image(ImageViewCommand::RemoveBackground), window, cx);
                workspace.run(image(ImageViewCommand::FlipViewHorizontal), window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(h.toasts(cx).iter().any(|t| t.contains("image changed")));
    let edits = cx.update(|cx| view.read(cx).session_edits());
    assert!(!edits.removes_background());
    let mut only_flip = omni_core::image_edit::ImageEdits::default();
    only_flip.apply(ImageEditOp::FlipHorizontal);
    assert!(edits == only_flip);
}

// --- the real Vision requests ---

/// 5x7 block glyphs, enough to spell the fixture word.
#[cfg(target_os = "macos")]
const GLYPHS: [[&str; 7]; 4] = [
    // H
    [
        "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
    ],
    // E
    [
        "#####", "#....", "#....", "####.", "#....", "#....", "#####",
    ],
    // L
    [
        "#....", "#....", "#....", "#....", "#....", "#....", "#####",
    ],
    // O
    [
        ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
    ],
];

#[cfg(target_os = "macos")]
#[test]
fn real_vision_reads_a_synthesized_word_where_it_was_drawn() {
    const SCALE: u32 = 16;
    let mut pixels = image::RgbaImage::from_pixel(640, 320, image::Rgba([255, 255, 255, 255]));
    // "HELLO" in the upper half.
    for (letter, glyph) in [0usize, 1, 2, 2, 3].into_iter().enumerate() {
        for (row, line) in GLYPHS[glyph].iter().enumerate() {
            for (column, cell) in line.bytes().enumerate() {
                if cell != b'#' {
                    continue;
                }
                for dy in 0..SCALE {
                    for dx in 0..SCALE {
                        pixels.put_pixel(
                            60 + letter as u32 * 6 * SCALE + column as u32 * SCALE + dx,
                            40 + row as u32 * SCALE + dy,
                            image::Rgba([0, 0, 0, 255]),
                        );
                    }
                }
            }
        }
    }
    let regions = crate::viewer::vision::native::recognize_text(&pixels).unwrap();
    let found = regions
        .iter()
        .find(|region| region.text.to_uppercase().contains("HELLO"))
        .unwrap_or_else(|| panic!("HELLO not recognized: {regions:?}"));
    assert!(
        found.rect.y + found.rect.height <= 200,
        "the box lands in the upper half, not flipped: {:?}",
        found.rect
    );
}

#[cfg(target_os = "macos")]
#[test]
fn real_vision_cuts_a_synthesized_subject_from_its_backdrop() {
    // A shaded ball on a flat backdrop.
    let pixels = image::RgbaImage::from_fn(640, 640, |x, y| {
        let (dx, dy) = (f64::from(x) - 320.0, f64::from(y) - 320.0);
        if dx.hypot(dy) <= 180.0 {
            let light = 1.0 - (dx + 60.0).hypot(dy + 60.0) / 320.0;
            image::Rgba([(230.0 * light) as u8, (90.0 * light) as u8, 20, 255])
        } else {
            image::Rgba([225, 228, 232, 255])
        }
    });
    let mask = crate::viewer::vision::native::foreground_mask(&pixels)
        .unwrap()
        .expect("Vision finds the ball");
    assert_eq!(mask.dimensions(), (640, 640));
    let cut = mask.apply_to(&pixels);
    assert!(cut.get_pixel(320, 320).0[3] > 200, "subject stays");
    assert!(cut.get_pixel(5, 5).0[3] < 50, "backdrop leaves");
}

#[gpui::test]
fn export_carries_the_unsaved_cutout(cx: &mut TestAppContext) {
    let h = harness(cx, "export", "a.png");
    mask_fixture(Ok(Some(left_half())));
    h.run(cx, ImageViewCommand::RemoveBackground);
    h.run(cx, ImageViewCommand::Export);
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.confirm_export(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let out = h.dir.join("out.png");
    let chosen = out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert_eq!(alpha_at(&out, 3), 0);
    assert_eq!(alpha_at(&h.dir.join("a.png"), 3), 255);
}
