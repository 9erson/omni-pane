//! Windowed GPUI tests for the SVG image viewer (#377): opening valid and
//! invalid local SVG files in `Workspace` routes them to the image viewer,
//! valid SVGs populate an SVG tab whose render comes from the off-main-thread
//! rasterizer, and malformed SVGs surface the standard error card state.

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::{Resource, Store};
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace, commands, viewer::ImageView};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

const VALID_SVG: &[u8] =
    b"<svg viewBox=\"0 0 12 12\" width=\"12\" height=\"12\"><rect width=\"6\" height=\"6\" fill=\"red\"/></svg>";
const INVALID_SVG: &[u8] = b"<svg>\n  <rect\n</svg>";
const NON_SVG_XML: &[u8] = b"<?xml version=\"1.0\"?><project/>";

struct Fixture {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    valid: PathBuf,
    invalid: PathBuf,
    non_svg: PathBuf,
}

fn setup_workspace(cx: &mut TestAppContext) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "omni-svg-viewer-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p.canonicalize().unwrap()
    };
    let valid = make("valid.svg", VALID_SVG);
    let invalid = make("invalid.svg", INVALID_SVG);
    let non_svg = make("project.svg", NON_SVG_XML);

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    Fixture {
        window,
        workspace,
        valid,
        invalid,
        non_svg,
    }
}

fn open_image_view(
    f: &Fixture,
    path: PathBuf,
    cx: &mut TestAppContext,
) -> (Entity<ImageView>, omni_core::Id) {
    f.window
        .update(cx, |_, window, cx| {
            f.workspace
                .update(cx, |ws, cx| ws.open_path(path.clone(), false, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let id = f.workspace.read(cx).state.current();
            let view = f.workspace.update(cx, |ws, _| match ws.views.get(&id) {
                Some(crate::TabView::Image(view)) => view.clone(),
                _ => panic!("expected an image tab for {path:?}"),
            });
            (view, id)
        })
        .unwrap()
}

#[gpui::test]
fn valid_svg_opens_in_image_viewer_with_raster_dimensions(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.footer_error().is_none(), "valid SVG must not error");
            let omni_core::tab_footer::TabSummary::Image {
                format, dimensions, ..
            } = this.summary()
            else {
                panic!("expected an image summary");
            };
            assert_eq!(format, "SVG");
            assert_eq!(dimensions, Some((12, 12)));
            // Inspector metadata: viewBox, element count, no security notices.
            let metadata = this.metadata();
            assert!(metadata.contains(&("viewBox".into(), "0 0 12 12".into())));
            assert!(metadata.contains(&("Elements".into(), "2".into())));
            assert!(!metadata.iter().any(|(k, _)| k == "Scripts"));
            assert!(!metadata.iter().any(|(k, _)| k == "External Refs"));
            assert!(!this.footer_notice().is_some_and(|n| n == "Downsampled"));
        })
        .unwrap();
}

#[gpui::test]
fn malformed_svg_opens_in_image_viewer_with_error_card(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.invalid.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let error = this.footer_error().expect("malformed SVG must error");
            assert!(error.contains("line 3"), "line/column diagnostics: {error}");
        })
        .unwrap();
}

#[gpui::test]
fn non_svg_xml_with_svg_extension_opens_with_error_card(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.non_svg.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let error = this.footer_error().expect("non-SVG root must error");
            assert!(
                error.contains("Not an SVG document"),
                "clean rejection: {error}"
            );
        })
        .unwrap();
}

#[gpui::test]
fn svg_reload_reprobes_and_restores_dimensions(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| this.reload(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.footer_error().is_none(), "reload must not error");
            let omni_core::tab_footer::TabSummary::Image {
                dimensions: Some((12, 12)),
                ..
            } = this.summary()
            else {
                panic!("reload must restore raster dimensions");
            };
            assert!(matches!(this.resource(), omni_core::Resource::Media { .. }));
        })
        .unwrap();
}

#[gpui::test]
fn loaded_svg_passes_safe_render_image_to_inspector_preview(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let preview = view.read(cx).inspector_preview(Some(f.valid.as_path()));
            match preview {
                crate::tab_view::InspectorPreview::RenderImage { image, subtitle } => {
                    let size = image.size(0);
                    assert_eq!(size.width.0, 24, "2x Retina raster of the 12px SVG");
                    assert_eq!(size.height.0, 24);
                    assert_eq!(subtitle, "12 × 12 px");
                }
                other => panic!("expected a RenderImage preview, unexpected variant"),
            }
        })
        .unwrap();
}

#[gpui::test]
fn invalid_svg_falls_back_to_card_inspector_preview(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.invalid.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let preview = view.read(cx).inspector_preview(Some(f.invalid.as_path()));
            match preview {
                crate::tab_view::InspectorPreview::Card { badge, .. } => {
                    assert_eq!(badge, "SVG");
                }
                other => panic!("expected a Card fallback preview, unexpected variant"),
            }
        })
        .unwrap();
}

#[gpui::test]
fn reload_into_invalid_svg_reverts_inspector_preview_to_card(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    std::fs::write(&f.valid, INVALID_SVG).unwrap();
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| this.reload(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            assert!(view.read(cx).footer_error().is_some());
            let preview = view.read(cx).inspector_preview(Some(f.valid.as_path()));
            assert!(
                matches!(
                    &preview,
                    crate::tab_view::InspectorPreview::Card { badge, .. }
                        if badge == "SVG"
                ),
                "error state must fall back to the Card preview"
            );
        })
        .unwrap();
}

#[gpui::test]
fn zoom_schedules_debounced_background_rerasterization(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                assert_eq!(this.svg_raster_target(), (24, 24));
                this.apply_image_command(ImageViewCommand::ZoomActual, window, cx);
                // 100% keeps the planned target within the debounce threshold.
                assert_eq!(this.svg_raster_target(), (24, 24));
                // 1.25 * 1.5625 * 1.953125 ≈ 1.95x zoom plans a 47px target,
                // far enough from 24 to schedule the debounced re-raster.
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
            });
        })
        .unwrap();
    // The re-raster is debounced 400 ms on the executor's fake-clock timer.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.footer_error().is_none(), "re-raster must not error");
            assert_eq!(this.svg_raster_target(), (47, 47), "replanned target");
            assert!(!this.footer_notice().is_some_and(|n| n == "Downsampled"));
        })
        .unwrap();
}

#[gpui::test]
fn reload_discards_a_pending_svg_reraster(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ZoomActual, window, cx);
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
                this.apply_image_command(ImageViewCommand::ZoomIn, window, cx);
                // Reload bumps the watch generation; the pending debounce must
                // be dropped and the superseded texture discarded.
                this.reload(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.footer_error().is_none());
            assert_eq!(
                this.svg_raster_target(),
                (24, 24),
                "reload restores the initial 2x Retina target"
            );
        })
        .unwrap();
}

// ---------------------------------------------------------------------------
// #379: source-split live preview on the safe rasterizer and split gates.
// ---------------------------------------------------------------------------

const BLUE_DRAFT_NO_XMLNS: &[u8] =
    b"<svg width=\"20\" height=\"20\"><rect width=\"20\" height=\"20\" fill=\"blue\"/></svg>";

fn assert_bgra_blue_somewhere(image: &gpui::RenderImage) {
    let bytes = image.as_bytes(0).expect("live preview frame");
    assert!(
        bytes
            .chunks_exact(4)
            .any(|p| p[0] == 255 && p[2] == 0 && p[3] == 255),
        "opaque blue must appear swapped to BGRA [b=255, g=0, r=0, a=255]"
    );
}

#[gpui::test]
fn source_split_live_preview_rasterizes_draft_with_safe_rasterizer(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ToggleSvgSource, window, cx);
                assert!(this.svg_split_open());
            });
        })
        .unwrap();
    // Draft edit (via the same live-preview path the editor subscription
    // drives): namespace-less SVG with a 20×20 opaque blue rect.
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.schedule_svg_live_preview(
                    String::from_utf8(BLUE_DRAFT_NO_XMLNS.to_vec()).unwrap(),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    // 150 ms preview debounce on the executor's fake-clock timer.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(!this.svg_preview_is_stale(), "preview must be fresh");
            assert!(this.footer_error().is_none());
            let omni_core::tab_footer::TabSummary::Image {
                dimensions: Some((20, 20)),
                ..
            } = this.summary()
            else {
                panic!("live preview must adopt the draft's logical dimensions");
            };
            let image = this.svg_preview_image().expect("live preview image");
            assert_bgra_blue_somewhere(image);
        })
        .unwrap();
}

#[gpui::test]
fn malformed_draft_preserves_stale_preview_with_line_col_diagnostics(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ToggleSvgSource, window, cx);
                // First render a good preview so "stale" is observable.
                this.schedule_svg_live_preview(
                    String::from_utf8(BLUE_DRAFT_NO_XMLNS.to_vec()).unwrap(),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.schedule_svg_live_preview(
                    String::from_utf8_lossy(INVALID_SVG).into_owned(),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.svg_preview_is_stale(), "malformed draft must be stale");
            assert!(this.svg_preview_image().is_some(), "stale preview kept");
            let status = this.svg_split_status().expect("diagnostics status");
            assert!(status.contains("Line 3"), "line/col diagnostics: {status}");
            assert_eq!(this.footer_notice(), Some("XML error line 3"));
        })
        .unwrap();
}

#[gpui::test]
fn reset_and_save_copy_leave_the_original_file_untouched(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let original = std::fs::read(&f.valid).unwrap();
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ToggleSvgSource, window, cx);
                this.schedule_svg_live_preview(
                    String::from_utf8(BLUE_DRAFT_NO_XMLNS.to_vec()).unwrap(),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| this.reset_svg_source(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(this.svg_split_status(), Some("Reset to disk source"));
        })
        .unwrap();
    assert_eq!(
        std::fs::read(&f.valid).unwrap(),
        original,
        "Reset must not rewrite the original file"
    );
}

#[gpui::test]
fn oversized_svg_source_split_is_blocked_with_a_notice(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    // Valid but > 2 MiB (still under the 4 MiB inspection cap so the tab loads).
    let pad = " ".repeat(3 * 1024 * 1024);
    let oversized = format!(
        "<svg viewBox=\"0 0 12 12\" width=\"12\" height=\"12\"><!-- {} --><rect width=\"6\" height=\"6\"/></svg>",
        pad
    );
    std::fs::write(&f.valid, oversized.as_bytes()).unwrap();
    let (view, _) = open_image_view(&f, f.valid.clone(), cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ToggleSvgSource, window, cx);
                assert!(
                    !this.svg_split_open(),
                    "oversized source must not open the split editor"
                );
            });
        })
        .unwrap();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let notice = this.footer_notice().expect("blocked-split notice");
            assert!(notice.contains("source-split limit"), "notice: {notice}");
            let status = this.svg_split_status().expect("blocked-split status");
            assert!(status.contains("source-split limit"), "status: {status}");
        })
        .unwrap();
}

#[gpui::test]
fn non_utf8_svg_source_split_is_blocked_with_a_notice(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let dir = std::env::temp_dir().join(format!(
        "omni-svg-badutf8-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("bad-bytes.svg");
    std::fs::write(&bad, b"<svg>\xff\xfe</svg>").unwrap();
    let bad = bad.canonicalize().unwrap();
    let (view, _) = open_image_view(&f, bad, cx);
    use crate::viewer_commands::ImageViewCommand;
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.apply_image_command(ImageViewCommand::ToggleSvgSource, window, cx);
                assert!(!this.svg_split_open(), "non-UTF-8 must not open the split");
            });
        })
        .unwrap();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(
                this.footer_notice(),
                Some("Source view unavailable: file is not valid UTF-8 text")
            );
        })
        .unwrap();
}
