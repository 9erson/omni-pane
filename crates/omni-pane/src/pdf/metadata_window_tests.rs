//! Windowed tests for PDF metadata and outline writing (#585), over the real
//! `Workspace` window and pdfium worker. Tests skip without the engine.

use super::PdfView;
use super::form_window_tests::{Harness, build_form_test_pdf};
use crate::Workspace;
use crate::text_input::SetText as _;
use crate::viewer_commands::PdfCommand;
use gpui::{Entity, TestAppContext};
use omni_core::metadata_io::EditField;
use std::fs;

impl Harness {
    fn workspace(&mut self) -> Entity<Workspace> {
        self.cx.update(|window, cx| {
            let root = window.root::<gpui_component::Root>().flatten().unwrap();
            root.read(cx).view().clone().downcast().unwrap()
        })
    }

    fn apply(&mut self, command: PdfCommand) {
        self.update(|view: &mut PdfView, window, cx| view.apply_pdf_command(command, window, cx));
        self.cx.run_until_parked();
    }

    fn row(&mut self, label: &str) -> Option<String> {
        self.read(|view| {
            view.metadata()
                .into_iter()
                .find(|(name, _)| name == label)
                .map(|(_, value)| value)
        })
    }
}

#[gpui::test]
fn edit_saves_in_place_and_pdfium_reads_it_back_live(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "meta-edit", &build_form_test_pdf()) else {
        return;
    };
    h.apply(PdfCommand::EditMetadata);
    let workspace = h.workspace();
    h.settle(|_| true);
    let loaded = |h: &mut Harness| {
        h.cx.update(|_, cx| {
            workspace.update(cx, |ws, _| ws.metadata_sheet().is_some_and(|s| s.loaded()))
        })
    };
    for _ in 0..200 {
        h.cx.run_until_parked();
        if loaded(&mut h) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let typed = [
        (EditField::Title, "Quarterly plan"),
        (EditField::Author, "Ann"),
        (EditField::Subject, "Budget"),
        (EditField::Keywords, "a, b"),
        (EditField::Creator, "Writer"),
        (EditField::Producer, "Maker"),
    ];
    h.cx.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            let sheet = ws.metadata_sheet().expect("sheet");
            assert!(sheet.loaded(), "{:?}", sheet.status);
            for (field, text) in typed {
                let index = sheet.fields.iter().position(|f| f.field == field);
                let input = sheet.inputs[index.unwrap()].clone();
                input.update(cx, |input, cx| input.set_text(text, window, cx));
            }
            ws.save_metadata(false, window, cx);
        })
    });
    h.settle(|view| view.title.as_deref() == Some("Quarterly plan"));
    assert_eq!(h.row("Author").as_deref(), Some("Ann"));
    assert_eq!(h.row("Subject").as_deref(), Some("Budget"));
    assert_eq!(h.row("Creator").as_deref(), Some("Writer"));
    assert_eq!(h.row("Producer").as_deref(), Some("Maker"));
    let read = omni_core::pdf_metadata::read(&fs::read(&h.path).unwrap()).unwrap();
    for (field, text) in typed {
        assert_eq!(read[&field], text);
    }
}

#[gpui::test]
fn strip_publishes_a_sibling_and_warns_about_a_signature(cx: &mut TestAppContext) {
    let mut signed = build_form_test_pdf();
    signed.extend_from_slice(b"% /ByteRange\n");
    let Some(mut h) = Harness::open(cx, "meta-strip", &signed) else {
        return;
    };
    let wanted = h.path.with_file_name("form-stripped.pdf");
    fs::write(&wanted, "mine").unwrap();
    h.apply(PdfCommand::StripMetadata);
    h.settle(|_| true);
    for _ in 0..200 {
        h.cx.run_until_parked();
        if h.cx.has_pending_prompt() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(h.cx.has_pending_prompt(), "a signed PDF warns first");
    h.cx.simulate_prompt_answer("Strip Copy");
    h.settle(|view| {
        view.edit_status
            .as_deref()
            .is_some_and(|s| s.starts_with("Stripped copy"))
    });
    assert!(h.path.with_file_name("form-stripped-2.pdf").is_file());
    assert_eq!(fs::read(&wanted).unwrap(), b"mine");
    assert_eq!(fs::read(&h.path).unwrap(), signed);
}

#[gpui::test]
fn bookmarks_become_the_table_of_contents(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "meta-outline", &build_form_test_pdf()) else {
        return;
    };
    h.apply(PdfCommand::ExportBookmarksToOutlines);
    assert!(!h.cx.has_pending_prompt(), "nothing to write yet");
    h.apply(PdfCommand::ToggleBookmark);
    h.apply(PdfCommand::ExportBookmarksToOutlines);
    h.cx.simulate_prompt_answer("Save");
    // Read back by pdfium, through the live reload.
    h.settle(|view| view.info.bookmarks == [("Page 1".to_owned(), 0)]);
}

/// #582: the PDF command opens the conversion sheet, its job writes a sibling
/// that pdfium reopens, and the original is left alone.
#[gpui::test]
fn compress_opens_the_sheet_and_writes_a_sibling_pdfium_reopens(cx: &mut TestAppContext) {
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "compress", &original) else {
        return;
    };
    h.apply(PdfCommand::CompressPdf);
    let workspace = h.workspace();
    h.cx.update(|window, cx| {
        workspace.update(cx, |ws, cx| {
            let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                panic!("sheet did not open");
            };
            assert_eq!(sheet.operation, omni_core::convert::OperationKind::Optimize);
            assert!(sheet.values.contains_key("preset"));
            ws.convert_sheet_run(window, cx);
        })
    });
    let stem = h.path.file_stem().unwrap().to_string_lossy().into_owned();
    let output = h.path.with_file_name(format!("{stem}-compressed.pdf"));
    for _ in 0..500 {
        h.cx.run_until_parked();
        if output.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let written = fs::read(&output).expect("compressed sibling");
    assert!(written.len() <= original.len());
    assert_eq!(fs::read(&h.path).unwrap(), original);
    let pages = h.read(|view| view.session.page_count());
    let mut reopened = Harness::open(cx, "compress-reopen", &written).unwrap();
    reopened.settle(|view| view.session.doc().is_some());
    assert_eq!(reopened.read(|view| view.session.page_count()), pages);
}
