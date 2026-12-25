//! Windowed tests for PDF pipelines (#605).

use crate::text_input::SetText as _;
use std::fs;

use gpui::TestAppContext;
use omni_core::pipeline::PipelineStep;

use crate::commands::{Command, Overlay};
use crate::convert_sheet::chain::NewStep;
use crate::pdf::compare_tests::{text_pdf, wait};
use crate::presets_test::{Harness, harness};

/// Open the builder over `names`, as the Explorer menu does.
fn builder(h: &Harness, cx: &mut TestAppContext, names: &[&str]) {
    let paths: Vec<_> = names.iter().map(|n| h.file(n)).collect();
    h.with(cx, |ws, w, cx| {
        ws.run_with_targets(Command::RunPdfPipeline, Some(paths), w, cx)
    });
}

fn steps(h: &Harness, cx: &mut TestAppContext) -> Vec<PipelineStep> {
    h.with(cx, |ws, _, _| match ws.overlay() {
        Some(Overlay::Convert(sheet)) => sheet.chain.as_ref().unwrap().recipe.steps.clone(),
        _ => panic!("no sheet"),
    })
}

fn locked(bytes: &[u8]) -> Vec<u8> {
    omni_core::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
        .unwrap()
        .apply(bytes, None)
        .unwrap()
}

#[gpui::test]
fn a_batch_runs_every_good_file_and_reports_the_rest(cx: &mut TestAppContext) {
    let h = harness(cx, &["start.png"], None);
    let good = text_pdf(&["One", "Two"]);
    fs::write(h.file("a.pdf"), &good).unwrap();
    fs::write(h.file("b.pdf"), locked(&good)).unwrap();
    fs::write(h.file("c.pdf"), b"not a pdf").unwrap();
    fs::write(h.file("d.pdf"), &good).unwrap();
    builder(&h, cx, &["a.pdf", "b.pdf", "c.pdf", "d.pdf"]);
    h.with(cx, |ws, _, cx| {
        ws.chain_add(NewStep::PageNumbers, cx);
        ws.chain_add(NewStep::Compress, cx);
        ws.chain_add(NewStep::StripMetadata, cx);
    });
    assert_eq!(steps(&h, cx).len(), 3);
    h.with(cx, |ws, w, cx| ws.convert_sheet_run(w, cx));
    wait(cx, |_| {
        h.file("a-processed.pdf").exists() && h.file("d-processed.pdf").exists()
    });
    cx.run_until_parked();
    assert!(!h.file("b-processed.pdf").exists());
    assert!(!h.file("c-processed.pdf").exists());
    assert_eq!(fs::read(h.file("a.pdf")).unwrap(), good);
}

#[gpui::test]
fn pipelines_are_saved_reloaded_edited_and_prompt_for_passwords(cx: &mut TestAppContext) {
    let h = harness(cx, &["start.png"], None);
    fs::write(h.file("a.pdf"), text_pdf(&["One"])).unwrap();
    builder(&h, cx, &["a.pdf"]);
    let save = |h: &Harness, cx: &mut TestAppContext, name: &str| {
        h.with(cx, |ws, w, cx| {
            ws.convert_start_save(w, cx);
            let Some(Overlay::Convert(sheet)) = ws.overlay_mut() else {
                panic!("no sheet");
            };
            let input = sheet.save_name.clone().unwrap();
            input.update(cx, |input, cx| input.set_text(name.to_owned(), w, cx));
            ws.convert_save_preset(cx);
        });
    };
    h.with(cx, |ws, _, cx| {
        ws.chain_add(NewStep::Protect { read_only: false }, cx)
    });
    save(&h, cx, "Seal");
    let written = fs::read_to_string(h.file("support/presets.toml")).unwrap();
    assert!(
        written.contains("protect") && !written.contains("password"),
        "{written}"
    );
    assert!(h.drawn(cx, "chain-saved"));
    h.with(cx, |ws, w, cx| ws.convert_sheet_cancel(w, cx));

    // Loading it back and saving under the same name edits it in place.
    builder(&h, cx, &["a.pdf"]);
    let id = h
        .library()
        .recipes
        .iter()
        .find(|r| r.name == "Seal")
        .unwrap()
        .id
        .clone();
    h.with(cx, |ws, _, cx| {
        ws.chain_load(&id, cx);
        ws.chain_add(NewStep::Split, cx);
    });
    // A step after Protect is explained inline and cannot run.
    assert!(h.drawn(cx, "chain-error"));
    h.with(cx, |ws, _, cx| {
        ws.chain_remove(1, cx);
        ws.chain_add(NewStep::Compress, cx);
        ws.chain_raise(1, cx);
    });
    save(&h, cx, "Seal");
    let saved = h.library();
    let mine: Vec<_> = saved.recipes.iter().filter(|r| !r.builtin).collect();
    assert_eq!(mine.len(), 1);
    assert_eq!((mine[0].id.clone(), mine[0].steps.len()), (id.clone(), 2));

    // A password is needed, so Run waits for one.
    h.with(cx, |ws, w, cx| {
        ws.convert_sheet_run(w, cx);
        let Some(Overlay::Convert(sheet)) = ws.overlay() else {
            panic!("ran without a password");
        };
        let password = sheet.chain.as_ref().unwrap().password.clone();
        password.update(cx, |input, cx| input.set_text("pw-123", w, cx));
        ws.convert_sheet_run(w, cx);
    });
    let output = h.file("a-processed.pdf");
    wait(cx, |_| output.exists());
    let sealed = fs::read(&output).unwrap();
    assert!(
        omni_core::pdf_permissions::PermissionPlan::unlock()
            .apply(&sealed, Some("pw-123"))
            .is_ok()
    );
    h.with(cx, |ws, _, cx| {
        ws.preset_delete(&id, false, cx);
        ws.preset_delete(&id, false, cx);
    });
    assert!(h.library().recipes.iter().all(|r| r.builtin));
}

#[gpui::test]
fn flatten_runs_through_pdfium(cx: &mut TestAppContext) {
    if crate::pdf::ensure_engine_for_test().is_err() {
        return;
    }
    let h = harness(cx, &["start.png"], None);
    fs::write(h.file("a.pdf"), text_pdf(&["One", "Two"])).unwrap();
    builder(&h, cx, &["a.pdf"]);
    h.with(cx, |ws, w, cx| {
        ws.chain_add(NewStep::Flatten, cx);
        ws.convert_sheet_run(w, cx);
    });
    let output = h.file("a-processed.pdf");
    wait(cx, |_| output.exists());
    let doc = lopdf::Document::load(&output).unwrap();
    assert_eq!(doc.get_pages().len(), 2);
}

#[gpui::test]
fn only_pdf_selections_open_the_builder(cx: &mut TestAppContext) {
    let h = harness(cx, &["start.png"], None);
    builder(&h, cx, &["start.png"]);
    assert!(h.toasts(cx).contains("Select PDF files"));
    h.with(cx, |ws, _, _| assert!(!ws.has_overlay()));
}
