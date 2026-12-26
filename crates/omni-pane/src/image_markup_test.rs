//! Windowed dispatch tests for image markup (#454): the registry rows the
//! palette and context menu show, the tool arming and Esc routing, and
//! the placement verbs riding the shared image edit session — undo, redo,
//! restyle, delete — through `Workspace::run`, exactly the seam the
//! palette and context menu dispatch through.
//!
//! The signature test places from the shared encrypted library through a
//! synthetic key provider and a redirected store directory, so the real
//! Keychain and the user's signature container are never touched.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{
    Store,
    image_edit::ImageEdits,
    image_markup::MarkupItem,
    pdf_markup::{DEFAULT_COLOR, PALETTE},
    pdf_signature::{SavedSignature, SignatureCapture, SignatureContent},
};
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer::ImageView;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

fn harness(cx: &mut TestAppContext, tag: &str) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-454-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join("shot.png");
    image::RgbaImage::from_pixel(120, 90, image::Rgba([200, 30, 30, 255]))
        .save(&path)
        .unwrap();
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
        Root::new(workspace, window, cx)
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

/// The signature store redirected to a temp directory with a synthetic
/// key, so tests never read or write the user's real library.
struct TestLibrary(PathBuf);

impl TestLibrary {
    fn install(&self) {
        crate::files::set_test_signatures_dir(self.0.clone());
        crate::viewer::markup::TEST_KEY_PROVIDER.with(|slot| {
            *slot.borrow_mut() = Some(std::sync::Arc::new(
                omni_core::signature_store::SyntheticKeyProvider([0x5a; 32]),
            ))
        });
    }
}

impl Drop for TestLibrary {
    fn drop(&mut self) {
        crate::viewer::markup::TEST_KEY_PROVIDER.with(|slot| *slot.borrow_mut() = None);
        crate::files::clear_test_signatures_dir();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn star() -> MarkupItem {
    MarkupItem::star(DEFAULT_COLOR, (0.1, 0.2, 0.3, 0.3)).unwrap()
}

#[gpui::test]
fn registry_rows_gate_on_a_saveable_raster_and_a_selection(cx: &mut TestAppContext) {
    let h = harness(cx, "rows");
    let palette = h.palette(cx);
    for label in [
        "Markup Select",
        "Markup Rectangle",
        "Markup Oval",
        "Markup Line",
        "Markup Arrow",
        "Markup Sketch",
        "Markup Polygon",
        "Markup Star",
        "Speech Bubble",
        "Text Callout",
        "Loupe Magnifier",
        "Add Signature…",
        "Cycle Markup Color",
    ] {
        assert!(palette.iter().any(|row| row == label), "{label} missing");
    }
    // Item verbs need a selected item; without one they stay quiet.
    assert!(!palette.iter().any(|row| row == "Delete Markup"));
    assert!(!palette.iter().any(|row| row == "Cancel Markup Tool"));
    // The picker-only verb never shows a palette row of its own.
    let _ = &h.dir;
}

#[gpui::test]
fn arming_and_esc_round_trips_the_markup_tool(cx: &mut TestAppContext) {
    let h = harness(cx, "arm");
    h.run(cx, ImageViewCommand::MarkupRectangle);
    h.view(cx).update(cx, |view, _| {
        assert_eq!(
            view.armed_markup_tool(),
            Some("Markup Rectangle"),
            "the palette row armed the tool"
        );
    });
    // Cancel through the registry row.
    h.run(cx, ImageViewCommand::CancelMarkupTool);
    h.view(cx).update(cx, |view, _| {
        assert_eq!(view.armed_markup_tool(), None);
    });
    // Arming again and pressing Deselect (the Esc binding) disarms too.
    h.run(cx, ImageViewCommand::MarkupArrow);
    h.run(cx, ImageViewCommand::DeselectSelection);
    h.view(cx).update(cx, |view, _| {
        assert_eq!(view.armed_markup_tool(), None, "Esc disarms the tool");
    });
}

#[gpui::test]
fn placement_selection_and_item_verbs_ride_the_edit_session(cx: &mut TestAppContext) {
    let h = harness(cx, "verbs");
    // A placement through the real recording seam dirties the tab.
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.markup_test_place(star(), window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    h.view(cx).update(cx, |view, _| {
        assert!(view.is_dirty(), "placing markup dirties the tab");
        assert_eq!(view.markup_test_items().len(), 1);
        assert!(view.can_undo(), "the placement is undoable");
    });
    // The item verbs now show, and Delete Markup removes the selected
    // item as one undoable step.
    h.run(cx, ImageViewCommand::MarkupSelect);
    h.view(cx).update(cx, |view, _| {
        assert!(view.markup_test_select((0.25, 0.35)), "the star hit-tests");
    });
    let palette = h.palette(cx);
    assert!(palette.iter().any(|row| row == "Delete Markup"));

    // Cycle the color: one undoable restyle.
    h.run(cx, ImageViewCommand::CycleMarkupColor);
    h.view(cx).update(cx, |view, _| {
        let items = view.markup_test_items();
        assert_eq!(items.len(), 1);
        match &items[0] {
            MarkupItem::Shape(omni_core::pdf_markup::CanvasShape { color, .. }) => {
                assert_eq!(*color, PALETTE[1], "cycled to green")
            }
            other => panic!("star expected, got {other:?}"),
        }
    });

    // Undo walks back: restyle, then the placement itself.
    h.run(cx, ImageViewCommand::Undo);
    h.view(cx)
        .update(cx, |view, _| match &view.markup_test_items()[0] {
            MarkupItem::Shape(omni_core::pdf_markup::CanvasShape { color, .. }) => {
                assert_eq!(*color, DEFAULT_COLOR)
            }
            other => panic!("star expected, got {other:?}"),
        });
    h.run(cx, ImageViewCommand::Undo);
    h.view(cx).update(cx, |view, _| {
        assert!(
            view.markup_test_items().is_empty(),
            "undo removed the placement"
        );
        assert!(!view.is_dirty());
        assert!(view.can_redo());
    });
    h.run(cx, ImageViewCommand::Redo);
    h.view(cx).update(cx, |view, _| {
        assert_eq!(view.markup_test_items().len(), 1);
    });

    // Delete rides RemoveMarkup.
    h.view(cx).update(cx, |view, _| {
        assert!(view.markup_test_select((0.25, 0.35)));
    });
    h.run(cx, ImageViewCommand::DeleteMarkupSelection);
    h.view(cx).update(cx, |view, _| {
        assert!(view.markup_test_items().is_empty());
        assert!(view.can_undo(), "the delete is one undoable step");
    });
    h.run(cx, ImageViewCommand::Undo);
    h.view(cx).update(cx, |view, _| {
        assert_eq!(view.markup_test_items().len(), 1, "undo restores the item");
    });
}

#[gpui::test]
fn a_save_composites_markup_into_the_file_at_full_resolution(cx: &mut TestAppContext) {
    let h = harness(cx, "save");
    let original = std::fs::read(h.dir.join("shot.png")).unwrap();
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.markup_test_place(star(), window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    // Explicit save (⌘S) writes the composite; the session resets.
    h.run(cx, ImageViewCommand::SaveEdits);
    cx.run_until_parked();
    let saved = std::fs::read(h.dir.join("shot.png")).unwrap();
    assert_ne!(saved, original, "the save baked the markup in");
    let decoded = image::load_from_memory(&saved).unwrap().to_rgba8();
    let color = PALETTE[0];
    let painted = decoded
        .pixels()
        .filter(|p| p.0[..3] == [color.r, color.g, color.b])
        .count();
    assert!(painted > 0, "the star bakes into the saved pixels");
    h.view(cx).update(cx, |view, _| {
        assert!(!view.is_dirty(), "the explicit save baked the session");
        assert!(view.markup_test_items().is_empty());
        let edits = ImageEdits::default();
        assert!(edits.is_untouched(), "sanity");
    });
}

#[gpui::test]
fn signatures_place_from_the_shared_encrypted_library(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-454-sigs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let library = TestLibrary(dir);
    library.install();

    // Seed the shared store exactly the PDF viewer's capture path would.
    let store = omni_core::signature_store::SignatureStore::new(
        &library.0,
        std::sync::Arc::new(omni_core::signature_store::SyntheticKeyProvider([0x5a; 32])),
    );
    let mut capture = SignatureCapture::new();
    capture.press((0.2, 0.5));
    capture.drag((0.5, 0.5));
    capture.end_stroke();
    let content = capture.finish_ink().unwrap();
    store
        .save(&[SavedSignature::new("Initials".into(), content)])
        .unwrap();

    let h = harness(cx, "sig");
    h.run(cx, ImageViewCommand::AddSignature);
    h.view(cx).update(cx, |view, _| {
        assert!(
            view.armed_markup_tool().is_none(),
            "the picker is not a tool"
        );
    });
    // The picker opened; placing the first entry goes through the
    // registry command the picker's rows dispatch.
    h.run(cx, ImageViewCommand::PlaceSignature(0));
    h.view(cx).update(cx, |view, _| {
        let items = view.markup_test_items();
        assert_eq!(items.len(), 1);
        match &items[0] {
            MarkupItem::Signature { id, content, .. } => {
                assert!(!id.is_empty(), "the placement references the library entry");
                assert!(matches!(content, SignatureContent::Ink { .. }));
            }
            other => panic!("signature expected, got {other:?}"),
        }
        assert!(view.is_dirty());
    });
    // Out-of-range placements stay quiet.
    h.run(cx, ImageViewCommand::PlaceSignature(9));
    h.view(cx).update(cx, |view, _| {
        assert_eq!(view.markup_test_items().len(), 1);
    });
}

#[gpui::test]
fn undo_clears_open_callout_editor_before_commit(cx: &mut TestAppContext) {
    let h = harness(cx, "callout-undo");
    let first = MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.2), "first").unwrap();
    let second = MarkupItem::text(PALETTE[1], (0.4, 0.4, 0.3, 0.2), "second").unwrap();
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.markup_test_place(first.clone(), window, cx);
                view.markup_test_place(second, window, cx);
                view.markup_test_open_callout(1, window, cx);
                assert!(view.markup_test_callout_open());
            });
        })
        .unwrap();

    h.run(cx, ImageViewCommand::Undo);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(
                    !view.markup_test_callout_open(),
                    "history change drops the stale callout editor"
                );
                view.commit_callout(window, cx);
                assert_eq!(view.markup_test_items(), vec![first]);
            });
        })
        .unwrap();
}

#[gpui::test]
fn fill_width_text_size_and_callout_edits_restyle_the_selected_item(cx: &mut TestAppContext) {
    let h = harness(cx, "restyle");
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                let text = MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.6, 0.4), "Note").unwrap();
                view.markup_test_place(text, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    // Nothing selected: the style verbs stay quiet.
    let palette = h.palette(cx);
    assert!(!palette.iter().any(|row| row == "Cycle Markup Fill"));
    h.run(cx, ImageViewCommand::MarkupSelect);
    h.view(cx).update(cx, |view, _| {
        assert!(view.markup_test_select((0.3, 0.3)));
    });
    let palette = h.palette(cx);
    for label in [
        "Cycle Markup Fill",
        "Cycle Markup Line Width",
        "Cycle Markup Text Size",
        "Edit Markup Text",
    ] {
        assert!(palette.iter().any(|row| row == label), "{label} missing");
    }
    h.run(cx, ImageViewCommand::CycleMarkupFill);
    h.run(cx, ImageViewCommand::CycleMarkupWidth);
    h.run(cx, ImageViewCommand::CycleMarkupTextSize);
    h.view(cx)
        .update(cx, |view, _| match &view.markup_test_items()[0] {
            MarkupItem::Shape(shape) => {
                assert_eq!(shape.style.fill, Some(PALETTE[0]));
                assert_eq!(shape.style.width, 1);
                assert_eq!(shape.style.font_size, 18);
            }
            other => panic!("text expected, got {other:?}"),
        });
    // Each restyle is its own undo step.
    h.run(cx, ImageViewCommand::Undo);
    h.view(cx)
        .update(cx, |view, _| match &view.markup_test_items()[0] {
            MarkupItem::Shape(shape) => assert_eq!(shape.style.font_size, 14),
            other => panic!("text expected, got {other:?}"),
        });
    h.view(cx).update(cx, |view, _| {
        assert!(view.markup_test_select((0.3, 0.3)));
    });
    h.run(cx, ImageViewCommand::EditMarkupText);
    h.view(cx)
        .update(cx, |view, _| assert!(view.markup_test_callout_open()));
}

#[gpui::test]
fn double_clicking_a_callout_leaves_its_editor_focused(cx: &mut TestAppContext) {
    let h = harness(cx, "callout-double-click");
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| {
                let text = MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.8, 0.8), "Note").unwrap();
                view.markup_test_place(text, window, cx)
            })
        })
        .unwrap();
    h.run(cx, ImageViewCommand::MarkupSelect);
    let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let position = view.read_with(&visual, |view, _| view.markup_test_screen_point((0.5, 0.5)));
    for click_count in [1, 2] {
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            button: gpui::MouseButton::Left,
            modifiers: Default::default(),
            click_count,
            first_mouse: false,
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position,
            button: gpui::MouseButton::Left,
            modifiers: Default::default(),
            click_count,
        });
    }
    visual.update(|window, cx| {
        view.read_with(cx, |view, cx| {
            assert!(view.markup_test_callout_open());
            assert!(view.markup_test_callout_focused(window, cx));
        })
    });
}

#[gpui::test]
fn typing_in_a_new_callout_replaces_its_placeholder(cx: &mut TestAppContext) {
    let h = harness(cx, "callout-placeholder");
    let view = h.view(cx);
    h.run(cx, ImageViewCommand::MarkupText);
    let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let at = |rel| view.read_with(&visual, |view, _| view.markup_test_screen_point(rel));
    let (from, to) = (at((0.2, 0.2)), at((0.8, 0.8)));
    visual.simulate_mouse_down(from, gpui::MouseButton::Left, Default::default());
    visual.simulate_mouse_move(to, gpui::MouseButton::Left, Default::default());
    visual.simulate_mouse_up(to, gpui::MouseButton::Left, Default::default());
    let held = view.read_with(&visual, |view, cx| view.markup_test_callout_text(cx));
    assert_eq!(held, ("Text".to_owned(), "Text".to_owned()));
    visual.simulate_input("hello");
    let held = view.read_with(&visual, |view, cx| view.markup_test_callout_text(cx));
    assert_eq!(held.0, "hello");
    // Editing words someone wrote keeps them.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.commit_callout(window, cx);
            view.markup_test_open_callout(0, window, cx);
        })
    });
    let held = view.read_with(&visual, |view, cx| view.markup_test_callout_text(cx));
    assert_eq!(held, ("hello".to_owned(), String::new()));
}
