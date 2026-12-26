//! What a screen reader is given for the document, spreadsheet, slide, image
//! and archive viewers (#683).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use gpui::{IntoElement, ParentElement as _, Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{
    DocCommand, ImageViewCommand, PdfCommand, SheetCommand, SlidesCommand, ViewerCommand,
};

pub(crate) fn write(name: &str, path: &Path) {
    match name.rsplit('.').next().unwrap() {
        "png" => image::RgbaImage::new(64, 48).save(path).unwrap(),
        "docx" => crate::tab_toolbar_test::write_minimal_docx(path),
        "odt" => crate::odt_dispatch_test::write_odt(path),
        "epub" => crate::epub_dispatch_test::write_epub(path),
        "csv" => std::fs::write(path, "name,size\nalpha,1\nbeta,2\n").unwrap(),
        "pptx" => std::fs::write(path, omni_core::slides::fixtures::pptx()).unwrap(),
        "zip" => {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
            for member in ["a.txt", "b.txt"] {
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"x").unwrap();
            }
            zip.finish().unwrap();
        }
        "pdf" => {
            std::fs::write(path, crate::pdf::form_window_tests::build_form_test_pdf()).unwrap()
        }
        other => panic!("no fixture for {other}"),
    }
}

type Workspace = gpui::Entity<crate::Workspace>;
type Window = gpui::WindowHandle<gpui_component::Root>;

/// Opens a fixture and waits for its background load.
fn open(name: &str, cx: &mut TestAppContext) -> (tempfile::TempDir, Window, Workspace) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path: PathBuf = dir.path().canonicalize().unwrap().join(name);
    write(name, &path);
    let (window, workspace) = open_workspace(vec![path], cx);
    settle(cx);
    (dir, window, workspace)
}

pub(crate) fn settle(cx: &mut TestAppContext) {
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    cx.run_until_parked();
}

fn run(window: Window, workspace: &Workspace, command: ViewerCommand, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Viewer(command), w, cx))
        })
        .unwrap();
    settle(cx);
}

fn pane(tree: &AccessibilityTree) -> AccessibilityTree {
    tree.within(Role::Region, "Pane")
}

#[gpui::test]
fn each_surface_is_named_with_its_file_and_kind(cx: &mut TestAppContext) {
    for (file, name) in [
        ("a.png", "a.png, image"),
        ("a.docx", "a.docx, Word document"),
        ("a.odt", "a.odt, ODT document"),
        ("a.epub", "a.epub, EPUB book"),
        ("a.csv", "a.csv, spreadsheet"),
        ("a.pptx", "a.pptx, presentation, read-only"),
        ("a.pdf", "a.pdf, PDF"),
    ] {
        if file == "a.pdf" && !pdfium() {
            continue;
        }
        let (_dir, window, _) = open(file, cx);
        let tree = AccessibilityTree::connect(window, cx);
        let surface = tree.node(Role::Group, name);
        assert!(surface.offers(gpui::AccessibleAction::Focus), "{name}");
        pane(&tree).assert_actionable_nodes_are_named();
    }
}

#[gpui::test]
fn pdf_controls_need_no_pointer_and_page_changes_are_spoken(cx: &mut TestAppContext) {
    if !pdfium() {
        return;
    }
    let (_dir, window, workspace) = open("a.pdf", cx);
    let tree = AccessibilityTree::connect(window, cx);
    for label in [
        "Previous Page",
        "Next Page",
        "Zoom Out",
        "Zoom In",
        "Fit Width",
        "Fit Page",
        "Open in Preview",
    ] {
        assert!(
            tree.all(Role::Button)
                .iter()
                .any(|button| button.name().unwrap_or_default().contains(label)),
            "{label}:\n{}",
            tree.outline()
        );
    }
    assert!(
        tree.all(Role::Status)
            .iter()
            .any(|status| status.name().unwrap().starts_with("Page 1")),
        "{}",
        tree.outline()
    );
    run(
        window,
        &workspace,
        ViewerCommand::Pdf(PdfCommand::ToggleThumbnails),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    let rows = tree.all(Role::ListBoxOption);
    assert_eq!(rows[0].property("position_in_set"), 1, "{}", tree.outline());
    assert_eq!(rows[0].property("size_of_set"), rows.len());
    assert_eq!(rows[0].property("selected"), true);
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn spreadsheet_tabs_and_the_selected_cell_are_reported(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.csv", cx);
    let tree = AccessibilityTree::connect(window, cx);
    // The tab strip has tabs too.
    let sheet = tree.within(Role::Group, "a.csv, spreadsheet");
    let tab = sheet.all(Role::Tab);
    assert_eq!(tab.len(), 1, "{}", tree.outline());
    assert_eq!(tab[0].property("selected"), true);
    tree.node(Role::Button, "Column A");
    run(
        window,
        &workspace,
        ViewerCommand::Sheet(SheetCommand::MoveSelection(1, 0)),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    assert!(
        tree.all(Role::Status)
            .iter()
            .any(|status| status.name().unwrap().starts_with("Cell A")),
        "{}",
        tree.outline()
    );
    run(
        window,
        &workspace,
        ViewerCommand::Sheet(SheetCommand::ToggleEdit),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    assert!(
        tree.all(Role::Group)
            .iter()
            .any(|group| group.name().unwrap().starts_with("Cell A")),
        "{}",
        tree.outline()
    );
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn slide_rows_report_position_and_slide_changes_are_spoken(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.pptx", cx);
    let tree = AccessibilityTree::connect(window, cx);
    let rows = tree.all(Role::ListBoxOption);
    assert!(rows.len() > 1, "{}", tree.outline());
    assert_eq!(rows[0].property("selected"), true);
    assert_eq!(rows[1].property("position_in_set"), 2);
    let spoken = format!("Slide 1 of {}", rows[0].property("size_of_set"));
    tree.node(Role::Status, &spoken);
    run(
        window,
        &workspace,
        ViewerCommand::Slides(SlidesCommand::NextSlide),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    tree.node(Role::Status, &spoken.replace("Slide 1", "Slide 2"));
}

#[gpui::test]
fn archive_listings_report_rows(cx: &mut TestAppContext) {
    let (_dir, window, _) = open("a.zip", cx);
    let tree = AccessibilityTree::connect(window, cx);
    let rows = tree.all(Role::ListBoxOption);
    assert_eq!(rows.len(), 2, "{}", tree.outline());
    assert_eq!(rows[1].property("position_in_set"), 2);
    assert_eq!(rows[1].property("size_of_set"), 2);
    assert_eq!(rows[0].property("selected"), false);
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn a_load_failure_is_read_in_full(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("broken.pptx");
    std::fs::write(&path, b"not a package").unwrap();
    let (window, _) = open_workspace(vec![path], cx);
    settle(cx);
    let tree = AccessibilityTree::connect(window, cx);
    let text: Vec<_> = tree
        .all(Role::Label)
        .iter()
        .filter_map(|label| label.name())
        .collect();
    assert!(
        text.contains(&"broken.pptx".to_owned()) && text.len() >= 3,
        "{}",
        tree.outline()
    );
    pane(&tree).assert_actionable_nodes_are_named();
}

/// The panels, sidebars and cards each viewer opens keep every control named.
#[gpui::test]
fn viewer_panels_leave_no_control_unnamed(cx: &mut TestAppContext) {
    use ViewerCommand::{Doc, Image, Pdf, Sheet};
    let mut panels = vec![
        ("a.png", Image(ImageViewCommand::ToggleEdit)),
        ("a.png", Image(ImageViewCommand::OpenResize)),
        ("a.png", Image(ImageViewCommand::OpenAdjustColor)),
        ("a.png", Image(ImageViewCommand::Export)),
        ("a.png", Image(ImageViewCommand::Crop)),
        ("a.docx", Doc(DocCommand::ToggleEdit)),
        ("a.docx", Doc(DocCommand::OpenFind)),
        ("a.csv", Sheet(SheetCommand::FindNext)),
        ("a.csv", Sheet(SheetCommand::GoToCell)),
        ("a.csv", Sheet(SheetCommand::ExportCopy)),
    ];
    if pdfium() {
        panels.extend([
            ("a.pdf", Pdf(PdfCommand::OpenFind)),
            ("a.pdf", Pdf(PdfCommand::ToggleBookmarks)),
            ("a.pdf", Pdf(PdfCommand::ToggleNotes)),
            ("a.pdf", Pdf(PdfCommand::ToggleBookmarksRail)),
            ("a.pdf", Pdf(PdfCommand::Crop)),
        ]);
    }
    for (file, command) in panels {
        let (_dir, window, workspace) = open(file, cx);
        run(window, &workspace, command, cx);
        let tree = AccessibilityTree::connect(window, cx);
        let pane = pane(&tree);
        pane.assert_actionable_nodes_are_named();
        for field in pane
            .all(Role::TextInput)
            .into_iter()
            .chain(pane.all(Role::Slider))
        {
            assert!(
                field.name().is_some(),
                "{file} {command:?}:\n{}",
                pane.outline()
            );
        }
    }
}

/// PDF tests need the engine, found as the viewer finds it.
fn pdfium() -> bool {
    crate::pdf::ensure_engine_for_test().is_ok()
}

/// A window with a fixture written from `bytes`.
fn open_bytes(
    name: &str,
    bytes: &[u8],
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, Window, Workspace) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, bytes).unwrap();
    let (window, workspace) = open_workspace(vec![path], cx);
    settle(cx);
    (dir, window, workspace)
}

/// Every control is named and every field too, and `text` can be read.
#[track_caller]
fn assert_readable(tree: &AccessibilityTree, text: &[&str], what: &str) {
    let pane = pane(tree);
    pane.assert_actionable_nodes_are_named();
    for role in [Role::TextInput, Role::MultilineTextInput, Role::Slider] {
        for field in pane.all(role) {
            assert!(field.name().is_some(), "{what}:\n{}", pane.outline());
        }
    }
    let read = pane.text();
    for text in text {
        assert!(read.contains(text), "{what}: {text:?}\n{}", pane.outline());
    }
}

#[track_caller]
fn assert_pdf_panels_readable(panels: &[(PdfCommand, &[&str])], cx: &mut TestAppContext) {
    if !pdfium() {
        return;
    }
    for (command, text) in panels {
        let (_dir, window, workspace) = open("a.pdf", cx);
        run(window, &workspace, ViewerCommand::Pdf(*command), cx);
        let tree = AccessibilityTree::connect(window, cx);
        assert_readable(&tree, text, &format!("{command:?}"));
    }
}

#[gpui::test]
fn pdf_organize_panels_name_their_controls_and_read_their_text(cx: &mut TestAppContext) {
    let panels: &[(PdfCommand, &[&str])] = &[
        (PdfCommand::SplitPdf, &["Split PDF", "Bookmarks are kept."]),
        (
            PdfCommand::NormalizePageSizes,
            &["Normalize Page Sizes", "Pages are scaled"],
        ),
        (
            PdfCommand::AutoCropMargins,
            &["Auto-Crop Whitespace Margins", "Padding to keep"],
        ),
        (
            PdfCommand::InterleavePages,
            &["Interleave / Collate Pages", "This PDF holds the odd"],
        ),
        (
            PdfCommand::ExtractPages,
            &["Extract Selected Pages", "1 selected"],
        ),
    ];
    assert_pdf_panels_readable(panels, cx);
}

#[gpui::test]
fn pdf_protection_and_stamp_panels_name_their_controls_and_read_their_text(
    cx: &mut TestAppContext,
) {
    let panels: &[(PdfCommand, &[&str])] = &[
        (PdfCommand::AddWatermark, &["Watermark"]),
        (PdfCommand::AddPageNumbers, &["Tokens:"]),
        (PdfCommand::EditPageLabels, &["Each range numbers pages"]),
        (PdfCommand::SearchAndRedact, &["Search & Redact"]),
        (
            PdfCommand::SignWithCertificate,
            &["Sign PDF with Certificate", "Signing works offline."],
        ),
        (PdfCommand::ProtectPdf, &["Protect PDF", "Set a password"]),
        (PdfCommand::CaptureSignature, &["Saved signatures"]),
    ];
    assert_pdf_panels_readable(panels, cx);
}

#[gpui::test]
fn pdf_reading_and_export_panels_name_their_controls_and_read_their_text(cx: &mut TestAppContext) {
    let panels: &[(PdfCommand, &[&str])] = &[
        (PdfCommand::RecognizeText, &["Pages:", "Language:"]),
        (PdfCommand::ExportPdf, &["Enter pages in order"]),
        (PdfCommand::ToggleThumbnails, &["Pages"]),
        (PdfCommand::ToggleBookmarks, &["No table of contents"]),
        (PdfCommand::ToggleBookmarksRail, &["No bookmarks yet."]),
        (PdfCommand::ToggleNotes, &["No highlights, notes"]),
        (PdfCommand::DrawRectangle, &[]),
        (PdfCommand::Crop, &[]),
    ];
    assert_pdf_panels_readable(panels, cx);
}

#[gpui::test]
fn a_locked_pdf_says_so_and_names_its_password_field(cx: &mut TestAppContext) {
    if !pdfium() {
        return;
    }
    let plan =
        omni_core::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5]);
    let locked = plan
        .unwrap()
        .apply(&crate::pdf::form_window_tests::build_form_test_pdf(), None)
        .unwrap();
    let (_dir, window, _) = open_bytes("locked.pdf", &locked, cx);
    let tree = AccessibilityTree::connect(window, cx);
    assert_readable(&tree, &["locked.pdf", "Locked PDF."], "locked");
    tree.node(Role::PasswordInput, "Password");
    tree.node(Role::Button, "Unlock for Viewing");
}

#[gpui::test]
fn pdf_form_fields_report_their_name_kind_and_value(cx: &mut TestAppContext) {
    if !pdfium() {
        return;
    }
    let (_dir, window, workspace) = open("a.pdf", cx);
    let tree = AccessibilityTree::connect(window, cx);
    assert_eq!(
        tree.node(Role::CheckBox, "Agree").property("toggled"),
        "False"
    );
    assert_eq!(tree.node(Role::ComboBox, "Size").property("value"), "Small");
    let name = tree.node(Role::TextInput, "FullName");
    assert!(name.offers(gpui::AccessibleAction::Click));
    assert_eq!(tree.all(Role::RadioButton).len(), 2, "{}", tree.outline());
    run(
        window,
        &workspace,
        ViewerCommand::Pdf(PdfCommand::NextFormField),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    let focused = tree.focused().unwrap();
    assert!(focused.is(Role::TextInput), "{}", tree.outline());
    assert_eq!(focused.name().as_deref(), Some("FullName"));
    pane(&tree).assert_actionable_nodes_are_named();
}

#[gpui::test]
fn comparing_reads_each_state_and_names_its_controls(cx: &mut TestAppContext) {
    use crate::pdf::compare_tests::{open, text_pdf, wait};
    let a = text_pdf(&["The buyer agrees to purchase the property"]);
    let b = text_pdf(&["The buyer declines to purchase the property"]);
    if let Some((h, view)) = open(cx, &a, &b) {
        wait(cx, |cx| {
            view.read_with(cx, |v, _| v.result_for_test().is_some())
        });
        for command in [
            crate::viewer_commands::CompareCommand::ShowOverlay,
            crate::viewer_commands::CompareCommand::ShowSideBySide,
            crate::viewer_commands::CompareCommand::ShowTextDiff,
        ] {
            run(
                h.window(),
                &h.workspace,
                ViewerCommand::Compare(command),
                cx,
            );
            let tree = AccessibilityTree::connect(h.window(), cx);
            assert_readable(&tree, &["A: a.pdf", "Changes: 1"], "compare");
        }
        drop(h);
    }
    let locked =
        omni_core::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&a, None)
            .unwrap();
    if let Some((h, view)) = open(cx, &locked, b"not a pdf") {
        wait(cx, |cx| {
            !view.read_with(cx, |v, _| v.sides_for_test().contains(&"loading".into()))
        });
        let tree = AccessibilityTree::connect(h.window(), cx);
        assert_readable(
            &tree,
            &[
                "A · a.pdf",
                "Locked PDF. Enter its password",
                "B · b.pdf",
                "Invalid or corrupt PDF format",
            ],
            "locked compare",
        );
        tree.node(Role::PasswordInput, "Password for a.pdf");
    }
}

#[gpui::test]
fn fonts_rails_and_representations_are_readable(cx: &mut TestAppContext) {
    let font = omni_core::fonts::fixtures::minimal_ttf("Omni Test");
    let (_dir, window, _) = open_bytes("face.ttf", &font, cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Group, "face.ttf, font, read-only");
    assert_readable(&tree, &["Omni Test", "Character set"], "font");
    tree.node(Role::TextInput, "Preview text");

    let tiff = include_bytes!("../../omni-core/tests/fixtures/pages.tiff");
    let (_dir, window, _) = open_bytes("pages.tiff", tiff, cx);
    let tree = AccessibilityTree::connect(window, cx);
    let rows = tree.all(Role::ListBoxOption);
    assert!(rows.len() > 1, "{}", tree.outline());
    assert_eq!(rows[0].property("selected"), true);
    assert_eq!(rows[0].property("size_of_set"), rows.len());
    assert_readable(&tree, &[], "tiff");
    assert!(tree.text().contains("Page 1 of"), "{}", tree.outline());

    let mut gif = Vec::new();
    let frames = [[255, 0, 0, 255], [0, 255, 0, 255]].map(|color| {
        let image = image::RgbaImage::from_pixel(4, 4, image::Rgba(color));
        let delay = image::Delay::from_numer_denom_ms(60_000, 1);
        image::Frame::from_parts(image, 0, 0, delay)
    });
    image::codecs::gif::GifEncoder::new(&mut gif)
        .encode_frames(frames)
        .unwrap();
    let (_dir, window, _) = open_bytes("anim.gif", &gif, cx);
    let tree = AccessibilityTree::connect(window, cx);
    let rows = tree.all(Role::ListBoxOption);
    assert_eq!(rows.len(), 2, "{}", tree.outline());
    assert_eq!(rows[1].property("size_of_set"), 2);
    assert_readable(&tree, &[], "animation");
}

#[gpui::test]
fn image_markup_tools_are_named_with_the_armed_one_pressed(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.png", cx);
    for command in [
        ImageViewCommand::ToggleEdit,
        ImageViewCommand::MarkupRectangle,
    ] {
        run(window, &workspace, ViewerCommand::Image(command), cx);
    }
    let tree = AccessibilityTree::connect(window, cx);
    assert_readable(&tree, &[], "markup");
    // Markup tools now live in the docked toolbar's Markup menu (#720),
    // where the armed tool is checked.
    let markup_menu = window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            ws.tab_toolbar(ws.state.current(), window, cx)
                .and_then(|t| t.group("markup").cloned())
        })
        .unwrap()
        .expect("Markup group on image toolbar");
    let checked: Vec<_> = markup_menu
        .tools()
        .filter(|tool| tool.active == Some(true))
        .map(|tool| tool.label.as_str())
        .collect();
    assert_eq!(checked, ["Markup Rectangle"]);
    assert!(
        tree.within(Role::Toolbar, "Tools")
            .all(Role::Button)
            .iter()
            .any(|button| button.name().as_deref() == Some("Style")),
        "{}",
        tree.outline()
    );
    run(
        window,
        &workspace,
        ViewerCommand::Image(ImageViewCommand::AddSignature),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    assert_readable(&tree, &[], "signatures");
}

#[gpui::test]
fn spreadsheet_filters_name_what_they_remove(cx: &mut TestAppContext) {
    use omni_core::sheet_edit::FilterOp;
    let (_dir, window, workspace) = open("a.csv", cx);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let sheet = ws.active_view().unwrap().as_sheet().unwrap().clone();
                sheet.update(cx, |sheet, cx| {
                    sheet.add_filter_for_test(1, FilterOp::Gt, "1");
                    sheet.show_tools_for_test(cx);
                });
                ws.run(
                    Command::Viewer(ViewerCommand::Sheet(SheetCommand::ClearSelection)),
                    w,
                    cx,
                );
            })
        })
        .unwrap();
    settle(cx);
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::Button, "Edit filter B > 1");
    tree.node(Role::Button, "Remove filter B > 1");
    tree.node(Role::TextInput, "Filter");
    assert_readable(&tree, &[], "filters");
}

#[gpui::test]
fn the_word_outline_marks_the_heading_last_opened(cx: &mut TestAppContext) {
    let mut docx = Vec::new();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut docx));
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    let heading = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr>"#;
    let xml = crate::docx_edit::build_document_xml("Report").replacen("<w:p>", heading, 1);
    zip.write_all(xml.as_bytes()).unwrap();
    zip.finish().unwrap();
    let (_dir, window, workspace) = open_bytes("a.docx", &docx, cx);
    let outline = ViewerCommand::Doc(DocCommand::Review(crate::docx::DocPanel::Outline));
    run(window, &workspace, outline, cx);
    let tree = AccessibilityTree::connect(window, cx);
    let rows = tree.all(Role::TreeItem);
    assert!(!rows.is_empty(), "{}", tree.outline());
    assert_eq!(rows[0].property("selected"), false);
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                let doc = ws.active_view().unwrap().as_doc().unwrap().clone();
                doc.update(cx, |doc, cx| doc.open_heading(0, cx));
            })
        })
        .unwrap();
    run(window, &workspace, outline, cx);
    let tree = AccessibilityTree::read(window, cx);
    assert_eq!(tree.all(Role::TreeItem)[0].property("selected"), true);
}

/// The frame drawn before the background load has answered.
#[gpui::test]
fn a_viewer_says_that_it_is_loading(cx: &mut TestAppContext) {
    use crate::tab_view::TabView;
    let mut names = vec!["a.png", "a.docx", "a.csv", "a.pptx"];
    names.extend(pdfium().then_some("a.pdf"));
    for name in names {
        let (_dir, window, workspace) = open(name, cx);
        AccessibilityTree::connect(window, cx);
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| match ws.active_view().unwrap() {
                    TabView::Image(view) => view.update(cx, |view, cx| view.reload(w, cx)),
                    TabView::Doc(view) => view.update(cx, |view, cx| view.reload(w, cx)),
                    TabView::Sheet(view) => view.update(cx, |view, cx| view.reload(w, cx)),
                    TabView::Slides(view) => view.update(cx, |view, cx| view.reload(w, cx)),
                    TabView::Pdf(view) => view.update(cx, |view, cx| view.reload(w, cx)),
                    _ => unreachable!(),
                })
            })
            .unwrap();
        gpui::VisualTestContext::from_window(window.into(), cx)
            .update(|w, cx| w.draw(cx).clear(cx));
        let tree = AccessibilityTree::built(window, cx).unwrap();
        assert!(
            ["Loading…", "Reading"]
                .iter()
                .any(|text| tree.text().contains(text)),
            "{name}:\n{}",
            tree.outline()
        );
    }
}

#[gpui::test]
fn an_image_offers_to_select_only_while_a_tool_is_armed(cx: &mut TestAppContext) {
    let (_dir, window, workspace) = open("a.png", cx);
    let says = |cx: &mut TestAppContext| {
        AccessibilityTree::read(window, cx)
            .text()
            .contains("Drag to select")
    };
    AccessibilityTree::connect(window, cx);
    assert!(!says(cx));
    let arm = ViewerCommand::Image(ImageViewCommand::SelectRectangle);
    run(window, &workspace, arm, cx);
    assert!(says(cx));
}

/// Spec #776: the loading state is exactly one text node, hidden until the
/// delay passes and centred afterwards — never two nodes for a reader.
#[gpui::test]
fn loading_is_one_text_node_before_and_after_the_delay(cx: &mut TestAppContext) {
    struct Gate(bool);
    impl gpui::Render for Gate {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            gpui::div().child(crate::surface_a11y::loading_element(self.0, cx))
        }
    }
    cx.update(gpui_component::init);
    for due in [false, true] {
        let window = cx.add_window(|_, _| Gate(due));
        let tree = AccessibilityTree::connect(window, cx);
        let said = tree
            .nodes()
            .iter()
            .filter(|node| node.name().as_deref() == Some("Loading…"))
            .count();
        assert_eq!(said, 1, "one Loading… node when due={due}");
    }
}

/// Spec #776: a text file that cannot be opened shows the shared error
/// card — file name, reason and the Retry / Show in Finder / Open With…
/// actions — instead of a bare sentence.
#[gpui::test]
fn a_failed_text_file_shows_the_shared_error_card(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("missing.txt");
    let (window, workspace) = open_workspace(vec![path.clone()], cx);
    cx.run_until_parked();
    let tree = AccessibilityTree::connect(window, cx);
    for button in ["Retry", "Show in Finder", "Open With…"] {
        assert!(
            tree.node(Role::Button, button)
                .offers(gpui::AccessibleAction::Click),
            "{button}:\n{}",
            tree.outline()
        );
    }
    let text = tree.text();
    assert!(text.contains("missing.txt"), "file name:\n{text}");
    assert!(
        text.contains(&format!("Cannot open {}", path.display())),
        "reason:\n{text}"
    );
    // The workspace still owns the tab; no second window or view appeared.
    workspace.read_with(cx, |ws, _| assert_eq!(ws.state.tabs().len(), 1));
}

/// Spec #776: Retry re-opens the file in the same tab once it is readable.
#[gpui::test]
fn retry_opens_the_file_in_the_same_tab(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("late.txt");
    let (window, workspace) = open_workspace(vec![path.clone()], cx);
    cx.run_until_parked();
    std::fs::write(&path, "hello retry\n").unwrap();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let bounds = visual.debug_bounds("viewer-retry").expect("retry button");
    visual.simulate_click(bounds.center(), Default::default());
    for _ in 0..10 {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    cx.run_until_parked();
    // Materialization runs in the render loop, which tests drive by hand.
    visual.update(|w, cx| w.draw(cx).clear(cx));
    cx.run_until_parked();
    let said = AccessibilityTree::connect(window, cx).text();
    assert!(
        !said.contains("Cannot open") && !said.contains("Retry"),
        "error card gone:\n{}",
        said
    );
    let text = workspace.read_with(cx, |ws, cx| {
        let tab = ws.state.current();
        let view = ws
            .views
            .get(&tab)
            .map(|view| match view {
                TabView::Editor(_) => "editor",
                TabView::Error(_) => "error",
                TabView::Image(_) => "image",
                TabView::Large(_) => "large",
                _ => "other",
            })
            .unwrap_or("none")
            .to_owned();
        let (input, doc) = ws
            .editor_tab(tab)
            .unwrap_or_else(|| panic!("tab is {view}"));
        (
            input.read(cx).value().to_string(),
            ws.buffers.text(doc).unwrap().to_owned(),
        )
    });
    assert_eq!(
        text,
        ("hello retry\n".to_owned(), "hello retry\n".to_owned())
    );
}
