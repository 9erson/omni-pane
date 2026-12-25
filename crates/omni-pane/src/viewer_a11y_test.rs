//! What a screen reader is given for the document, spreadsheet, slide, image
//! and archive viewers (#683).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use gpui::{Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;
use crate::viewer_commands::{
    DocCommand, ImageViewCommand, PdfCommand, SheetCommand, SlidesCommand, ViewerCommand,
};

fn write(name: &str, path: &Path) {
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

fn settle(cx: &mut TestAppContext) {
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
        ("a.pptx", "a.pptx, presentation"),
        ("a.pdf", "a.pdf, PDF"),
    ] {
        if file == "a.pdf" && std::env::var_os("OMNI_PDFIUM_PATH").is_none() {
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
    if std::env::var_os("OMNI_PDFIUM_PATH").is_none() {
        return;
    }
    let (_dir, window, workspace) = open("a.pdf", cx);
    let tree = AccessibilityTree::connect(window, cx);
    for label in [
        "‹",
        "›",
        "-",
        "+",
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
    let tab = tree.all(Role::Tab);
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
    if std::env::var_os("OMNI_PDFIUM_PATH").is_some() {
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
        eprintln!("{file} {command:?}\n{}", pane.outline());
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
