//! Windowed GPUI tests for the multi-representation image viewer (#434):
//! opening multi-size ICNS/ICO containers lists every embedded representation
//! in the viewer's state and renders the selected size, single-representation
//! icons stay quiet, and switching representations through the shared command
//! runner updates the footer dimensions and representation label live. Real
//! ImageIO fixtures are built programmatically; no source file is modified.

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::Store;
use std::path::{Path, PathBuf};

use crate::{Database, Preferences, Workspace, commands, viewer::ImageView};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

struct Fixture {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    multi_icns: PathBuf,
    single_icns: PathBuf,
    multi_ico: PathBuf,
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::DynamicImage::new_rgba8(width, height)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Hand-built Apple ICNS with one PNG element per size (`ic07` 128, `ic08`
/// 256, `ic09` 512).
fn icns_fixture(dir: &Path, name: &str, sizes: &[u32]) -> PathBuf {
    let mut body = Vec::new();
    let codes = ["ic07", "ic08", "ic09"];
    for (index, size) in sizes.iter().enumerate() {
        let payload = png_bytes(*size, *size);
        body.extend_from_slice(codes[index].as_bytes());
        body.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        body.extend_from_slice(&payload);
    }
    let mut b = b"icns".to_vec();
    b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    b.extend_from_slice(&body);
    let path = dir.join(name);
    std::fs::write(&path, b).unwrap();
    path
}

/// Hand-built ICO with three PNG-compressed entries (16, 32, 256).
fn ico_fixture(dir: &Path) -> PathBuf {
    let sizes = [(16u32, 16u32), (32, 32), (256, 256)];
    let payloads: Vec<Vec<u8>> = sizes.iter().map(|(w, h)| png_bytes(*w, *h)).collect();
    let header_size = 6 + 16 * sizes.len();
    let mut b = vec![0u8, 0, 1, 0];
    b.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = header_size as u32;
    for ((w, h), payload) in sizes.iter().zip(&payloads) {
        b.push(*w as u8);
        b.push(*h as u8);
        b.push(0); // palette count
        b.push(0); // reserved
        b.extend_from_slice(&1u16.to_le_bytes()); // planes
        b.extend_from_slice(&32u16.to_le_bytes()); // bit count
        b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        b.extend_from_slice(&offset.to_le_bytes());
        offset += payload.len() as u32;
    }
    b.extend(payloads.concat());
    let path = dir.join("multi.ico");
    std::fs::write(&path, b).unwrap();
    path
}

fn setup_workspace(cx: &mut TestAppContext) -> Fixture {
    let dir = std::env::temp_dir().join(format!(
        "omni-image-reps-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let multi_icns = icns_fixture(&dir, "multi.icns", &[128, 256, 512])
        .canonicalize()
        .unwrap();
    let single_icns = icns_fixture(&dir, "single.icns", &[128])
        .canonicalize()
        .unwrap();
    let multi_ico = ico_fixture(&dir).canonicalize().unwrap();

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
        multi_icns,
        single_icns,
        multi_ico,
    }
}

fn open_image_view(f: &Fixture, path: PathBuf, cx: &mut TestAppContext) -> Entity<ImageView> {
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
            f.workspace.update(cx, |ws, _| match ws.views.get(&id) {
                Some(crate::TabView::Image(view)) => view.clone(),
                _ => panic!("expected an image tab for {path:?}"),
            })
        })
        .unwrap()
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn multi_size_icns_lists_every_size_and_switches_live(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let view = open_image_view(&f, f.multi_icns.clone(), cx);

    // The rail state lists every icon size; the initial render is the first
    // representation and the footer carries its dimensions and label.
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let reps = this.representations();
            assert_eq!(reps.len(), 3, "enumerated: {reps:?}");
            // ImageIO lists icon sizes largest-first; index 0 is the default
            // selection and renders crisply.
            assert_eq!(reps[0].width, 512);
            assert_eq!(reps[1].width, 256);
            assert_eq!(reps[2].width, 128);
            assert_eq!(this.selected_representation(), 0);
            let omni_core::tab_footer::TabSummary::Image {
                dimensions,
                representation,
                ..
            } = view.read(cx).summary()
            else {
                panic!("expected an image summary");
            };
            assert_eq!(dimensions, Some((512, 512)));
            assert_eq!(representation.as_deref(), Some("512 × 512 · 8-bit/ch"));
            // Inspector exposes the live representation row.
            assert!(this.metadata().iter().any(|(k, _)| k == "Representation"));
        })
        .unwrap();

    // Switch to the 128 px size (index 2) through the shared command
    // runner — the exact dispatch a rail click performs
    // (activation-before-dispatch).
    f.window
        .update(cx, |_, window, cx| {
            let command =
                crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::SelectRepresentation(2),
                ));
            f.workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                ws.activate(id, window, cx);
                ws.run(command, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    // Dimensions and representation label update live (AC 3); the zoom
    // surface follows the new pixels.
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(this.selected_representation(), 2);
            let omni_core::tab_footer::TabSummary::Image {
                dimensions,
                representation,
                ..
            } = view.read(cx).summary()
            else {
                panic!("expected an image summary");
            };
            assert_eq!(dimensions, Some((128, 128)));
            assert_eq!(representation.as_deref(), Some("128 × 128 · 8-bit/ch"));
            assert!(this.footer_error().is_none());
        })
        .unwrap();

    // Switching back to the primary restores the original pixels.
    f.window
        .update(cx, |_, window, cx| {
            let command =
                crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::SelectRepresentation(0),
                ));
            f.workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                ws.activate(id, window, cx);
                ws.run(command, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(this.selected_representation(), 0);
            let omni_core::tab_footer::TabSummary::Image {
                dimensions: Some((512, 512)),
                ..
            } = view.read(cx).summary()
            else {
                panic!("expected an image summary");
            };
        })
        .unwrap();
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn single_size_icns_stays_quiet(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let view = open_image_view(&f, f.single_icns.clone(), cx);
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(
                this.representations().is_empty(),
                "single-representation icons stay quiet"
            );
            let omni_core::tab_footer::TabSummary::Image {
                dimensions,
                representation,
                ..
            } = view.read(cx).summary()
            else {
                panic!("expected an image summary");
            };
            assert_eq!(dimensions, Some((128, 128)));
            assert_eq!(representation, None, "no switcher chrome for one size");
            assert!(!this.metadata().iter().any(|(k, _)| k == "Representation"));
            assert!(this.footer_error().is_none());
        })
        .unwrap();
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn multi_entry_ico_enumerates_and_renders_each_entry(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let view = open_image_view(&f, f.multi_ico.clone(), cx);

    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let reps = this.representations();
            assert!(reps.len() >= 2, "ICO entries enumerated: {reps:?}");
            // ImageIO lists the entries largest-first.
            assert_eq!(
                reps.iter().map(|r| r.width).collect::<Vec<_>>(),
                vec![256, 32, 16]
            );
        })
        .unwrap();

    // The 16 px entry (index 2) renders crisply at its own dimensions.
    f.window
        .update(cx, |_, window, cx| {
            let command =
                crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::SelectRepresentation(2),
                ));
            f.workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                ws.activate(id, window, cx);
                ws.run(command, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    f.window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let omni_core::tab_footer::TabSummary::Image {
                dimensions: Some((16, 16)),
                ..
            } = view.read(cx).summary()
            else {
                panic!("expected an image summary");
            };
            assert!(this.footer_error().is_none());
        })
        .unwrap();
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn the_selected_representation_restores_and_clamps(cx: &mut TestAppContext) {
    let f = setup_workspace(cx);
    let view = open_image_view(&f, f.multi_icns.clone(), cx);
    let run = |command, cx: &mut TestAppContext| {
        f.window
            .update(cx, |_, window, cx| {
                f.workspace.update(cx, |ws, cx| ws.run(command, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    };
    run(
        commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
            crate::viewer_commands::ImageViewCommand::SelectRepresentation(2),
        )),
        cx,
    );
    assert!(matches!(
        cx.update(|cx| view.read(cx).resource()),
        omni_core::Resource::Media {
            state: omni_core::MediaState::Image { page: 2, .. },
            ..
        }
    ));
    let selected = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = f.workspace.read(cx);
            match ws.views.get(&ws.state.current()) {
                Some(crate::TabView::Image(view)) => view.read(cx).selected_representation(),
                _ => panic!("expected an image tab"),
            }
        })
    };
    // A tab built from the stored state opens on the same representation.
    run(commands::Command::DuplicateTab, cx);
    assert_eq!(selected(cx), 2);
    // The file now holds two sizes: the stored index clamps.
    icns_fixture(f.multi_icns.parent().unwrap(), "multi.icns", &[128, 256]);
    f.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.reload(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).selected_representation()), 1);
}
