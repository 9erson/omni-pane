//! Docked image toolbar tests (#720, #721).

use gpui::{Role, TestAppContext};

use super::test_support::ToolbarExt as _;
use crate::accessibility_tree::AccessibilityTree;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};

const fn img(command: ImageViewCommand) -> Command {
    Command::Viewer(ViewerCommand::Image(command))
}

fn image_harness(cx: &mut TestAppContext, name: &str) -> (Harness, std::path::PathBuf) {
    let dir = folder(name, &[]);
    let mut pixels = image::RgbaImage::from_pixel(40, 30, image::Rgba([40, 80, 120, 255]));
    pixels.put_pixel(0, 0, image::Rgba([40, 80, 120, 128]));
    let path = dir.join("sample.png");
    pixels.save(&path).unwrap();
    let h = open(cx, vec![path.clone()]);
    cx.run_until_parked();
    (h, path)
}

#[gpui::test]
fn image_switches_between_view_and_edit_and_keeps_edit_image_command(cx: &mut TestAppContext) {
    let (h, _) = image_harness(cx, "tb-img-switch");
    let tab = h.current(cx);

    let view_bar = h.toolbar(cx).unwrap();
    assert_eq!(view_bar.view(), Some("View"));
    assert!(view_bar.group("select").is_none());
    assert!(view_bar.group("markup").is_none());
    assert!(view_bar.style("style").is_none());
    assert!(!view_bar.commands().contains(&img(ImageViewCommand::Crop)));
    h.assert_toolbar_agrees(cx);

    // Edit Image command still switches to Edit.
    assert!(
        h.offered(cx, tab)
            .contains(&img(ImageViewCommand::ToggleEdit))
    );
    h.run(cx, img(ImageViewCommand::ToggleEdit));
    let edit_bar = h.toolbar(cx).unwrap();
    assert_eq!(edit_bar.view(), Some("Edit"));
    assert!(edit_bar.commands().contains(&img(ImageViewCommand::Crop)));
    assert!(edit_bar.group("select").is_some());
    assert!(edit_bar.group("markup").is_some());
    assert!(edit_bar.style("style").is_some());
    assert!(
        !edit_bar
            .commands()
            .contains(&img(ImageViewCommand::ToggleEdit))
    );
    h.assert_toolbar_agrees(cx);

    // Switching back to View hides editing tools again.
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.press_tool(tab, img(ImageViewCommand::ToggleEdit), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let back = h.toolbar(cx).unwrap();
    assert_eq!(back.view(), Some("View"));
    assert!(back.group("markup").is_none());
}

#[gpui::test]
fn recording_an_edit_switches_the_image_to_edit(cx: &mut TestAppContext) {
    let (h, _) = image_harness(cx, "tb-img-auto-edit");
    assert_eq!(h.toolbar(cx).unwrap().view(), Some("View"));
    h.run(cx, img(ImageViewCommand::RotateViewCw));
    let bar = h.toolbar(cx).unwrap();
    assert_eq!(bar.view(), Some("Edit"));
    assert_eq!(bar.reason(img(ImageViewCommand::Undo)), None);
    assert_eq!(bar.reason(img(ImageViewCommand::SaveEdits)), None);
}

#[gpui::test]
fn image_toolbar_has_floating_bar_and_palette_tools_with_active_state(cx: &mut TestAppContext) {
    let (h, _) = image_harness(cx, "tb-img-tools");
    let tab = h.current(cx);
    h.run(cx, img(ImageViewCommand::ToggleEdit));
    let bar = h.toolbar(cx).unwrap();
    let commands = bar.commands();
    for expected in [
        ImageViewCommand::Undo,
        ImageViewCommand::Redo,
        ImageViewCommand::RotateViewCcw,
        ImageViewCommand::RotateViewCw,
        ImageViewCommand::RotateView180,
        ImageViewCommand::FlipViewHorizontal,
        ImageViewCommand::FlipViewVertical,
        ImageViewCommand::Crop,
        ImageViewCommand::CycleImageBackground,
        ImageViewCommand::SelectRectangle,
        ImageViewCommand::SelectEllipse,
        ImageViewCommand::SelectLasso,
        ImageViewCommand::SelectSmartLasso,
        ImageViewCommand::SelectInstantAlpha,
        ImageViewCommand::InvertSelection,
        ImageViewCommand::CopySelection,
        ImageViewCommand::CutSelection,
        ImageViewCommand::DeleteSelection,
        ImageViewCommand::CropToSelection,
        ImageViewCommand::ZoomToSelection,
        ImageViewCommand::DeselectSelection,
        ImageViewCommand::RemoveBackground,
        ImageViewCommand::ToggleLiveText,
        ImageViewCommand::MarkupSelect,
        ImageViewCommand::MarkupRectangle,
        ImageViewCommand::MarkupOval,
        ImageViewCommand::MarkupLine,
        ImageViewCommand::MarkupArrow,
        ImageViewCommand::MarkupInk,
        ImageViewCommand::MarkupPolygon,
        ImageViewCommand::MarkupStar,
        ImageViewCommand::MarkupBubble,
        ImageViewCommand::MarkupText,
        ImageViewCommand::MarkupLoupe,
        ImageViewCommand::AddSignature,
        ImageViewCommand::EditMarkupText,
        ImageViewCommand::DeleteMarkupSelection,
        ImageViewCommand::CancelMarkupTool,
        ImageViewCommand::SaveEdits,
        ImageViewCommand::SaveCopy,
        ImageViewCommand::RevertToSaved,
    ] {
        assert!(commands.contains(&img(expected)), "missing {expected:?}");
    }

    // Cycle commands remain in ⌘K when they apply (color always; fill,
    // width and text size on a selected item/callout).
    let offered = h.offered(cx, tab);
    assert!(offered.contains(&img(ImageViewCommand::CycleMarkupColor)));
    let view = h
        .window
        .update(cx, |_, _, cx| {
            h.workspace.read(cx).views.get(&tab).and_then(|v| match v {
                crate::tab_view::TabView::Image(view) => Some(view.clone()),
                _ => None,
            })
        })
        .unwrap()
        .unwrap();
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |v, cx| {
                let item = omni_core::image_markup::MarkupItem::text(
                    omni_core::pdf_markup::DEFAULT_COLOR,
                    (0.1, 0.1, 0.4, 0.2),
                    "hi",
                )
                .unwrap();
                v.markup_test_place(item, window, cx);
                assert!(v.markup_test_select((0.2, 0.15)));
                cx.notify();
            });
        })
        .unwrap();
    cx.run_until_parked();
    let offered = h.offered(cx, tab);
    for cycle in [
        ImageViewCommand::CycleMarkupColor,
        ImageViewCommand::CycleMarkupFill,
        ImageViewCommand::CycleMarkupWidth,
        ImageViewCommand::CycleMarkupTextSize,
    ] {
        assert!(offered.contains(&img(cycle)), "⌘K missing {cycle:?}");
    }

    // Active selection and markup tools show as active.
    h.press_tool(cx, tab, img(ImageViewCommand::SelectRectangle));
    assert!(
        h.toolbar(cx)
            .unwrap()
            .is_on(img(ImageViewCommand::SelectRectangle))
    );
    h.press_tool(cx, tab, img(ImageViewCommand::MarkupArrow));
    let bar = h.toolbar(cx).unwrap();
    assert!(bar.is_on(img(ImageViewCommand::MarkupArrow)));
    assert!(!bar.is_on(img(ImageViewCommand::SelectRectangle)));
}

#[gpui::test]
fn image_style_control_marks_current_values_and_applies_to_new_markup(cx: &mut TestAppContext) {
    let (h, _) = image_harness(cx, "tb-img-style");
    h.run(cx, img(ImageViewCommand::ToggleEdit));

    let style = h.toolbar(cx).unwrap().style("style").unwrap().clone();
    assert_eq!(style.colors.len(), omni_core::pdf_markup::PALETTE.len());
    assert_eq!(style.fills.len(), omni_core::pdf_markup::PALETTE.len() + 1);
    assert_eq!(style.widths.len(), omni_core::pdf_markup::LINE_WIDTHS.len());
    assert_eq!(
        style.font_sizes.len(),
        omni_core::pdf_markup::FONT_SIZES.len()
    );
    assert!(style.colors[0].active);
    assert!(style.fills[0].active);

    // Choose color index 2 (Blue), fill index 1 (Green), width 4, size 24.
    h.run(cx, img(ImageViewCommand::SetMarkupColor(2)));
    h.run(cx, img(ImageViewCommand::SetMarkupFill(Some(1))));
    h.run(cx, img(ImageViewCommand::SetMarkupWidth(4)));
    h.run(cx, img(ImageViewCommand::SetMarkupTextSize(24)));

    let updated = h.toolbar(cx).unwrap().style("style").unwrap().clone();
    assert!(updated.colors[2].active);
    assert!(updated.fills[2].active); // index 0 is None
    assert!(updated.widths.iter().find(|w| w.value == 4).unwrap().active);
    assert!(
        updated
            .font_sizes
            .iter()
            .find(|s| s.value == 24)
            .unwrap()
            .active
    );

    // Check Style button is exposed in accessibility tree.
    AccessibilityTree::connect(h.window, cx);
    let tree = AccessibilityTree::read(h.window, cx);
    let bar = tree.within(Role::Toolbar, "Tools");
    assert!(
        bar.all(Role::Button)
            .iter()
            .any(|b| b.name().as_deref() == Some("Style"))
    );
}

#[gpui::test]
fn adjust_is_edit_only_while_save_as_new_file_and_convert_show_in_view(cx: &mut TestAppContext) {
    let (h, _) = image_harness(cx, "tb-img-groups");
    let view_bar = h.toolbar(cx).unwrap();
    assert!(view_bar.group("adjust").is_none());
    assert!(view_bar.group("save-new-file").is_some());
    let convert = view_bar.group("convert").expect("Convert menu");
    let group_ids: Vec<_> = view_bar
        .controls
        .iter()
        .filter_map(|c| match &c.kind {
            omni_core::tab_toolbar::ControlKind::Group(g) => Some(g.id),
            _ => None,
        })
        .collect();
    assert_eq!(group_ids.last().copied(), Some("convert"));
    assert!(convert.tools().count() > 0);

    let copies: Vec<_> = view_bar
        .group("save-new-file")
        .unwrap()
        .tools()
        .map(|t| (t.command, t.label.as_str()))
        .collect();
    assert_eq!(
        copies,
        [
            (img(ImageViewCommand::Resize50), "Resized Copy 50%"),
            (img(ImageViewCommand::Resize25), "Resized Copy 25%"),
            (img(ImageViewCommand::Rotate90Cw), "Rotated Copy 90° CW"),
            (img(ImageViewCommand::Rotate90Ccw), "Rotated Copy 90° CCW"),
            (img(ImageViewCommand::Rotate180), "Rotated Copy 180°"),
            (
                img(ImageViewCommand::CropSquare),
                "Cropped Copy (Center Square)"
            ),
            (img(ImageViewCommand::Compress), "Compressed Copy"),
            (img(ImageViewCommand::StripMetadata), "Strip Metadata Copy"),
        ]
    );

    // Inspector has no image transform rows.
    let inspector_rows = h
        .window
        .update(cx, |_, window, cx| {
            h.workspace.read(cx).inspector_transform_rows(window, cx)
        })
        .unwrap();
    assert!(inspector_rows.is_empty(), "{inspector_rows:?}");

    // Switching to Edit shows Adjust with size, color, levels and profile tools.
    h.run(cx, img(ImageViewCommand::ToggleEdit));
    let edit_bar = h.toolbar(cx).unwrap();
    let adjust_cmds: Vec<_> = edit_bar
        .group("adjust")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    for expected in [
        ImageViewCommand::OpenResize,
        ImageViewCommand::OpenAdjustColor,
        ImageViewCommand::AssignProfile,
        ImageViewCommand::ConvertProfile,
        ImageViewCommand::SoftProofProfile,
    ] {
        assert!(adjust_cmds.contains(&img(expected)), "missing {expected:?}");
    }
    let group_ids: Vec<_> = edit_bar
        .controls
        .iter()
        .filter_map(|c| match &c.kind {
            omni_core::tab_toolbar::ControlKind::Group(g) => Some(g.id),
            _ => None,
        })
        .collect();
    assert_eq!(group_ids.last().copied(), Some("convert"));
}

#[gpui::test]
fn svg_and_multipage_tiff_only_show_applicable_toolbar_groups(cx: &mut TestAppContext) {
    let dir = folder(
        "tb-img-special",
        &[
            (
                "logo.svg",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>",
            ),
            (
                "pages.tiff",
                include_bytes!("../../../omni-core/tests/fixtures/pages.tiff"),
            ),
        ],
    );
    let h = open(cx, vec![dir.join("logo.svg")]);
    cx.run_until_parked();
    let svg_bar = h.toolbar(cx).unwrap();
    assert!(svg_bar.group("save-new-file").is_none());
    assert!(
        svg_bar
            .group("convert")
            .unwrap()
            .tools()
            .any(|t| t.command == Command::OptimizeSvg)
    );
    h.assert_toolbar_agrees(cx);

    let h = open(cx, vec![dir.join("pages.tiff")]);
    cx.run_until_parked();
    let tiff_bar = h.toolbar(cx).unwrap();
    assert!(tiff_bar.group("save-new-file").is_none());
    assert!(
        tiff_bar
            .commands()
            .contains(&img(ImageViewCommand::NextPage))
    );
    assert!(
        tiff_bar
            .commands()
            .contains(&img(ImageViewCommand::PreviousPage))
    );
    h.assert_toolbar_agrees(cx);
}
