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
