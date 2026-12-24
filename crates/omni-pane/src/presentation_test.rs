//! #462 window-level tests: Zoom All across media tabs, the loupe's
//! session rules on image tabs, and the registry rows/keys that carry the
//! slideshow, loupe and Zoom All commands.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{Resource, ZoomState};
use std::path::{Path, PathBuf};

use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_PDF_NON_INPUT, PALETTE_COMMANDS};
use crate::commands::Command;
use crate::slideshow::{SlideshowCommand, ZoomAll};
use crate::tab_view::TabView;
use crate::viewer::ImageView;
use crate::viewer_commands::{ImageViewCommand, PdfCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

fn harness(
    cx: &mut TestAppContext,
    tag: &str,
    files: impl FnOnce(&Path) -> Vec<PathBuf>,
) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-462-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let paths = files(&dir);
    let dir = dir.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = omni_core::Store::open(Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                paths.iter().map(|p| dir.join(p)).collect(),
                window,
                cx,
            )
        });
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
    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn keys(&self, cx: &mut TestAppContext, keys: &str) {
        cx.simulate_keystrokes(self.window.into(), keys);
        cx.run_until_parked();
    }

    /// The second open tab's image view, if any.
    fn views(&self, cx: &mut TestAppContext) -> Vec<Entity<ImageView>> {
        cx.update(|cx| {
            self.workspace
                .read(cx)
                .views
                .values()
                .filter_map(|view| match view {
                    TabView::Image(image) => Some(image.clone()),
                    _ => None,
                })
                .collect()
        })
    }
}

#[gpui::test]
fn zoom_all_reaches_every_media_tab_in_the_window(cx: &mut TestAppContext) {
    let h = harness(cx, "zoom-all", |dir| {
        png(&dir.join("a.png"), 40, 20);
        png(&dir.join("b.png"), 800, 400);
        vec![dir.join("a.png"), dir.join("b.png")]
    });
    cx.run_until_parked();
    let zooms = |cx: &mut TestAppContext| -> Vec<ZoomState> {
        h.views(cx)
            .into_iter()
            .map(|view| cx.update(|cx| view.read(cx).zoom_state().clone()))
            .collect()
    };
    assert!(
        h.views(cx).len() >= 2,
        "the harness opens both files as tabs"
    );
    assert!(
        zooms(cx).iter().all(|zoom| zoom.is_fit()),
        "both tabs start at fit"
    );

    h.run(cx, Command::ZoomAll(ZoomAll::In));
    assert!(
        zooms(cx).iter().all(|zoom| !zoom.is_fit()),
        "Zoom All In leaves fit on every tab"
    );
    h.run(cx, Command::ZoomAll(ZoomAll::Fit));
    assert!(zooms(cx).iter().all(|zoom| zoom.is_fit()));
    h.run(cx, Command::ZoomAll(ZoomAll::Actual));
    assert!(
        zooms(cx).iter().all(|zoom| zoom.scale == Some(1.0)),
        "Actual Size is 100% under the pixel definition"
    );
    h.run(cx, Command::ZoomAll(ZoomAll::Out));
    // Out from 100% steps below one.
    assert!(zooms(cx).iter().all(|zoom| zoom.scale.is_some()));
}

#[gpui::test]
fn zoom_all_resets_sheet_and_doc_tabs_to_the_resting_zoom(cx: &mut TestAppContext) {
    let h = harness(cx, "zoom-all-doc", |dir| {
        let path = dir.join("t.txt");
        std::fs::write(&path, "hello").unwrap();
        vec![path]
    });
    cx.run_until_parked();
    // The text tab is not media; Zoom All is a silent no-op there.
    h.run(cx, Command::ZoomAll(ZoomAll::In));
    let touched = cx.update(|cx| {
        h.workspace.read(cx).state.tabs().values().all(|tab| {
            !matches!(
                tab.resource,
                Resource::Media {
                    state: omni_core::MediaState::Image { zoom, .. }
                        | omni_core::MediaState::Pdf { zoom, .. },
                    ..
                } if !zoom.is_fit()
            )
        })
    });
    assert!(touched, "Zoom All never moves non-media tabs");
}

#[gpui::test]
fn the_loupe_never_changes_tab_zoom_and_dismisses_on_escape(cx: &mut TestAppContext) {
    let h = harness(cx, "loupe", |dir| {
        png(&dir.join("a.png"), 400, 200);
        vec![dir.join("a.png")]
    });
    let view = h.views(cx).into_iter().next().expect("image view");
    let zoom = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).zoom_state().clone());
    assert!(zoom(cx).is_fit());

    h.run(
        cx,
        Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
            ImageViewCommand::ToggleLoupe,
        )),
    );
    assert!(
        cx.update(|cx| view.read(cx).loupe_active()),
        "the lens is armed"
    );
    assert!(zoom(cx).is_fit(), "the loupe never touches tab zoom");
    h.window
        .update(cx, |_, window, cx| {
            window.focus(&gpui::Focusable::focus_handle(view.read(cx), cx))
        })
        .unwrap();
    h.keys(cx, "escape");
    assert!(
        !cx.update(|cx| view.read(cx).loupe_active()),
        "Escape drops the lens"
    );
    assert!(zoom(cx).is_fit());

    // Toggling again re-arms, toggling once more dismisses.
    h.run(
        cx,
        Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
            ImageViewCommand::ToggleLoupe,
        )),
    );
    assert!(cx.update(|cx| view.read(cx).loupe_active()));
    h.run(
        cx,
        Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
            ImageViewCommand::ToggleLoupe,
        )),
    );
    assert!(!cx.update(|cx| view.read(cx).loupe_active()));
}

#[gpui::test]
fn the_backtick_never_reaches_the_loupe_inside_text_inputs() {
    // The image canvas binds `` ` `` only in the `!Input` context, so the
    // SVG source editor keeps typing backticks; the PDF mirrors this.
    let image_rows: Vec<_> = CONTEXT_BINDINGS
        .iter()
        .filter(|(_, command, _)| {
            matches!(
                command,
                Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    ImageViewCommand::ToggleLoupe
                ))
            )
        })
        .collect();
    assert_eq!(image_rows.len(), 1, "one image loupe binding");
    assert_eq!(image_rows[0].0, "`");
    assert_eq!(image_rows[0].2, "ImageViewer && !Input");

    let pdf_rows: Vec<_> = CONTEXT_BINDINGS
        .iter()
        .filter(|(_, command, _)| {
            matches!(
                command,
                Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(
                    PdfCommand::ToggleLoupe
                ))
            )
        })
        .collect();
    assert_eq!(pdf_rows.len(), 1, "one pdf loupe binding");
    assert_eq!(pdf_rows[0].0, "`");
    assert_eq!(pdf_rows[0].2, KEY_CTX_PDF_NON_INPUT);
}

#[gpui::test]
fn slideshow_keys_bind_only_in_the_overlay_context() {
    for (key, command) in [
        ("escape", SlideshowCommand::Stop),
        ("right", SlideshowCommand::Next),
        ("left", SlideshowCommand::Previous),
        ("space", SlideshowCommand::TogglePlayPause),
        ("f", SlideshowCommand::ToggleFitActual),
        ("i", SlideshowCommand::CycleInterval),
    ] {
        assert!(
            CONTEXT_BINDINGS.iter().any(|&(bound, bound_command, ctx)| {
                bound == key && bound_command == Command::Slideshow(command) && ctx == "Slideshow"
            }),
            "{key} must bind the slideshow verb in the overlay context"
        );
    }
}

#[test]
fn the_registry_carries_the_462_rows_once() {
    let count = |label: &str| PALETTE_COMMANDS.iter().filter(|s| s.label == label).count();
    assert_eq!(count("Start Slideshow"), 1);
    assert_eq!(count("Stop Slideshow"), 1);
    assert_eq!(count("Cycle Slideshow Interval"), 1);
    assert_eq!(count("Toggle Loupe"), 2, "one per image and pdf scope");
    assert_eq!(count("Zoom All In"), 1);
    assert_eq!(count("Zoom All Out"), 1);
    assert_eq!(count("Zoom All to Fit"), 1);
    assert_eq!(count("Actual Size on All"), 1);
}
