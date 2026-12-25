//! Document and spreadsheet PDF export (#602): the shared commands and the
//! export panel up to the render request, then real WebKit renders reopened
//! in PDFium.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use objc2::MainThreadMarker;
use omni_core::Store;
use omni_core::table_pdf::{self, Orientation, Table};

use crate::commands::Command;
use crate::docx::DocExport;
use crate::tab_view::TabView;
use crate::viewer_commands::{DocCommand, ViewerCommand};
use crate::web_pdf::Document;
use crate::{Database, Preferences, Workspace};

type Window = gpui::WindowHandle<Root>;

#[derive(Clone, Copy)]
enum Scope {
    Sheet,
    Selection,
    Workbook,
}

fn setup(cx: &mut TestAppContext) -> (Window, Entity<Workspace>) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), Vec::new(), window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().unwrap();
    (window, workspace)
}

fn open(window: &Window, workspace: &Entity<Workspace>, path: &Path, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.open_path(path.to_path_buf(), false, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
}

fn wait_for(cx: &mut TestAppContext, path: &Path) {
    for _ in 0..500 {
        cx.run_until_parked();
        if path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{} was not written", path.display());
}

/// The HTML handed to the renderer for a document under no folder that holds
/// `marker`.
fn requested(marker: &str) -> String {
    let seen = crate::web_pdf::seen::DOCUMENTS.lock().unwrap();
    seen.iter()
        .map(|(_, html)| html)
        .find(|html| html.contains(marker))
        .unwrap_or_else(|| panic!("no render of {marker}"))
        .clone()
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn word_and_rtf_tabs_export_through_the_document_command(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let docx = root.join("memo.docx");
    let mut file = std::fs::File::create(&docx).unwrap();
    crate::docx_edit::simplified_copy(&mut file, "docxmarker <one>").unwrap();
    let rtf = root.join("note.rtf");
    std::fs::write(&rtf, r"{\rtf1\ansi {\b rtfmarker}\par}").unwrap();
    let odt = root.join("sheet.odt");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&odt).unwrap());
    for (name, data) in [
        ("mimetype", "application/vnd.oasis.opendocument.text"),
        (
            "content.xml",
            r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:h text:outline-level="1">odtmarker</text:h></office:text></office:body></office:document-content>"#,
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    std::fs::write(root.join("memo.pdf"), "keep me").unwrap();
    let original = std::fs::read(&docx).unwrap();
    let (window, workspace) = setup(cx);
    let command = Command::Viewer(ViewerCommand::Doc(DocCommand::Export(DocExport::Pdf)));

    for (path, output) in [
        (&docx, "memo-1.pdf"),
        (&rtf, "note.pdf"),
        (&odt, "sheet.pdf"),
    ] {
        open(&window, &workspace, path, cx);
        window
            .update(cx, |_, window, cx| {
                let palette = workspace.read(cx).palette_matches(window, cx);
                assert!(
                    palette
                        .iter()
                        .any(|(label, _)| label == "Export Document as PDF…")
                );
                workspace.update(cx, |ws, cx| ws.run(command.clone(), window, cx));
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_prompt_answer("Export PDF");
        wait_for(cx, &root.join(output));
    }
    assert!(requested("docxmarker").contains("docxmarker &lt;one&gt;"));
    assert!(requested("rtfmarker").contains("<strong>rtfmarker</strong>"));
    assert!(requested("odtmarker").contains("<h1>odtmarker</h1>"));
    assert_eq!(std::fs::read(root.join("memo.pdf")).unwrap(), b"keep me");
    assert_eq!(std::fs::read(&docx).unwrap(), original);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn the_spreadsheet_panel_writes_its_scope_to_pdf(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let csv = root.join("data.csv");
    std::fs::write(&csv, "csvhead,n\nfirstrow,1\nsecondrow,2\n").unwrap();
    let book = root.join("book.xlsx");
    let mut workbook = rust_xlsxwriter::Workbook::new();
    for name in ["Alpha", "Beta"] {
        let sheet = workbook.add_worksheet();
        sheet.set_name(name).unwrap();
        sheet.write_string(0, 0, format!("{name}head")).unwrap();
        sheet.write_string(1, 0, format!("{name}cell")).unwrap();
        // Hidden content must not reach the PDF.
        sheet.write_string(2, 0, "rowsecret").unwrap();
        sheet.set_row_hidden(2).unwrap();
        sheet.write_string(1, 1, "colsecret").unwrap();
        sheet.set_column_hidden(1).unwrap();
    }
    let salaries = workbook.add_worksheet();
    salaries.set_name("Salaries").unwrap();
    salaries.write_string(0, 0, "sheetsecret").unwrap();
    salaries.set_hidden(true);
    workbook.save(&book).unwrap();
    let (window, workspace) = setup(cx);
    let export = |cx: &mut TestAppContext, scope: Scope| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let Some(TabView::Sheet(view)) = ws.views.get(&ws.state.current()) else {
                panic!("not a sheet");
            };
            view.clone().update(cx, |view, cx| {
                match scope {
                    Scope::Sheet => view.set_pdf_scope_for_test(None),
                    Scope::Selection => view.set_pdf_scope_for_test(Some(false)),
                    Scope::Workbook => view.set_pdf_scope_for_test(Some(true)),
                }
                view.export_pdf(None, cx);
            });
        });
    };

    open(&window, &workspace, &csv, cx);
    export(cx, Scope::Sheet);
    wait_for(cx, &root.join("data-sheet-1.pdf"));
    let html = requested("secondrow");
    assert!(html.contains("<thead><tr><th>csvhead</th>"), "{html}");
    assert!(html.contains("<td>firstrow</td>"));

    export(cx, Scope::Selection);
    wait_for(cx, &root.join("data-sheet-1-1.pdf"));
    let seen = crate::web_pdf::seen::DOCUMENTS.lock().unwrap().clone();
    let selection = seen
        .iter()
        .map(|(_, html)| html)
        .find(|h| h.contains("secondrow") && !h.contains("firstrow"))
        .expect("the selected row only");
    assert!(selection.contains("<th>csvhead</th>"));

    open(&window, &workspace, &book, cx);
    export(cx, Scope::Workbook);
    wait_for(cx, &root.join("book.pdf"));
    let html = requested("Alphacell");
    assert!(html.contains("<h2>Beta</h2>") && html.contains("Betacell"));
    assert!(
        !html.contains("secret") && !html.contains("Salaries"),
        "{html}"
    );
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "csvhead,n\nfirstrow,1\nsecondrow,2\n"
    );
}

fn render(html: String, setup: omni_core::web_pdf::PageSetup, mtm: MainThreadMarker) -> Vec<u8> {
    let document = Document {
        html: html.into_bytes(),
        utf8: true,
        root: None,
        setup: None,
    };
    crate::web_pdf::tests::render(document, setup, mtm)
}

pub(crate) fn rendered(mtm: MainThreadMarker) {
    let table = Table {
        name: "S".into(),
        header: Some((0..24).map(|c| format!("head{c}")).collect()),
        rows: (0..400)
            .map(|r| (0..24).map(|c| format!("cell{r}x{c}")).collect())
            .collect(),
    };
    for fit in [true, false] {
        let (html, setup) =
            table_pdf::document("t", std::slice::from_ref(&table), Orientation::Auto, fit).unwrap();
        let Some(pages) = crate::web_pdf::tests::pages(&render(html, setup, mtm)) else {
            return;
        };
        assert!(pages.len() > 1);
        for page in &pages {
            assert!(page.width > page.height, "wide tables are landscape");
            assert!(page.text.contains("head"), "header repeats: {}", page.text);
        }
        let all: String = pages.iter().map(|p| p.text.as_str()).collect();
        for expected in ["head0", "head23", "cell0x23", "cell399x23"] {
            assert!(all.contains(expected), "fit {fit}: {expected} is missing");
        }
        if fit {
            assert!(
                pages[0].text.contains("head0") && pages[0].text.contains("head23"),
                "all columns share a page"
            );
        }
    }

    // A real RTF file through the document projection.
    let dir = tempfile::tempdir().unwrap();
    let path: PathBuf = dir.path().join("a.rtf");
    std::fs::write(
        &path,
        r#"{\rtf1\ansi {\b boldword} plain{\field{\*\fldinst HYPERLINK "https://example.com/"}{\fldrslt linkword}}\par}"#,
    )
    .unwrap();
    let html = crate::docx::print_document(&path).unwrap();
    let pdf = render(html, Default::default(), mtm);
    let Some(pages) = crate::web_pdf::tests::pages(&pdf) else {
        return;
    };
    assert_eq!(pages.len(), 1);
    assert!(
        pages[0].text.contains("boldword plain"),
        "{}",
        pages[0].text
    );
}

#[test]
fn export_pdf_renders_paginate_and_reopen_in_pdfium() {
    crate::main_thread_test::on_main_thread("export_pdf_render");
}
