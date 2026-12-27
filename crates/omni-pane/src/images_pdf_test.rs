//! `Combine Selected Images to PDF…` (#591): gating, the sheet, the managed
//! job, and the written PDF reopened in PDFium.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
use omni_core::Store;
use omni_core::images_to_pdf::{self, Layout};
use pdfium_render::prelude::*;

use crate::commands::{Command, RunExplicit};
use crate::{Database, Preferences, Workspace};

const LABEL: &str = "Combine Selected Images to PDF…";

fn page_count(path: &Path) -> usize {
    lopdf::Document::load(path).unwrap().get_pages().len()
}

#[gpui::test]
fn a_selection_is_ordered_and_written_beside_the_images_without_clobbering(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (name, width) in [("a.png", 6), ("b.png", 8)] {
        image::RgbaImage::from_pixel(width, 4, image::Rgba([1, 2, 3, 255]))
            .save(root.join(name))
            .unwrap();
    }
    std::fs::write(root.join("notes.txt"), "n").unwrap();
    std::fs::write(root.join("b.pdf"), "keep me").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let start = root.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), vec![start], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().unwrap();
    let select = |cx: &mut TestAppContext, names: &[&str]| {
        let paths: Vec<PathBuf> = names.iter().map(|n| root.join(n)).collect();
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab")
                .clone();
            files.update(cx, |files, _| files.select_paths_for_test(&paths));
        });
        cx.run_until_parked();
    };
    let offered = |cx: &mut TestAppContext| {
        window
            .update(cx, |_, window, cx| {
                let palette = workspace.read(cx).palette_matches(window, cx);
                palette.iter().any(|(label, _)| label == LABEL)
            })
            .unwrap()
    };
    select(cx, &["a.png", "notes.txt"]);
    assert!(!offered(cx));
    select(cx, &["a.png", "b.png"]);
    assert!(offered(cx));
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let rows = crate::convert_sheet::batch_rows(&ws.multi_selection(cx));
        assert!(rows.contains(&(LABEL, Command::CombineImagesToPdf)));
    });

    for output in ["combined", "each"] {
        window
            .update(cx, |_, window, cx| {
                window.dispatch_action(
                    Box::new(RunExplicit {
                        command: Command::CombineImagesToPdf,
                        targets: vec![root.join("a.png"), root.join("b.png")],
                    }),
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| {
                    let sheet = ws.images_pdf_sheet().expect("sheet did not open");
                    sheet.move_to(1, 0);
                    sheet.set("output", output);
                    ws.run_images_pdf_sheet(window, cx);
                    assert!(ws.overlay().is_none());
                });
            })
            .unwrap();
        cx.run_until_parked();
    }
    // Reordered, so the combined file takes b's name, past the existing one.
    assert_eq!(std::fs::read(root.join("b.pdf")).unwrap(), b"keep me");
    assert_eq!(page_count(&root.join("b-1.pdf")), 2);
    assert_eq!(page_count(&root.join("a.pdf")), 1);
    assert_eq!(page_count(&root.join("b-2.pdf")), 1);
    assert_eq!(image::image_dimensions(root.join("a.png")).unwrap(), (6, 4));
}

#[cfg(target_os = "macos")]
/// A JPEG stored red-left, blue-right with EXIF orientation 6 shows red on top.
pub(crate) fn reopened(_: MainThreadMarker) {
    let dir = tempfile::tempdir().unwrap();
    let stored = image::RgbImage::from_fn(64, 32, |x, _| {
        image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let mut bytes = Vec::new();
    stored
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    let mut segment = b"\xff\xe1\0\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    segment.extend(b"\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
    bytes.splice(2..2, segment);
    let path = dir.path().join("turned.jpg");
    std::fs::write(&path, bytes).unwrap();
    let pdf = images_to_pdf::write(&[&path, &path], &Layout::default(), &|| false).unwrap();

    let Some(pdfium) = crate::web_pdf::tests::pdfium() else {
        return;
    };
    let document = pdfium.load_pdf_from_byte_slice(&pdf, None).unwrap();
    assert_eq!(document.pages().len(), 2);
    let page = document.pages().get(0).unwrap();
    assert_eq!((page.width().value, page.height().value), (32.0, 64.0));
    let shown = page
        .render_with_config(&PdfRenderConfig::new().set_target_width(32))
        .unwrap()
        .as_image()
        .into_rgb8();
    let (top, bottom) = (shown.get_pixel(16, 8), shown.get_pixel(16, 56));
    assert!(top[0] > 200 && top[2] < 60, "{top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn images_pdf_reopens_upright_in_pdfium() {
    crate::main_thread_test::on_main_thread("images_pdf_pdfium");
}
