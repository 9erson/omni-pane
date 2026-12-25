//! Search & Redact end to end: real window, PDFium worker and written
//! files (#594). Tests skip without the engine.

use super::super::form_window_tests::Harness;
use super::*;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use lopdf::{Document, Object, Stream, dictionary};

/// Two pages of personal data, each value its own text object. `stash`
/// hides an extra copy of a string outside the pages.
fn fixture(stash: Option<&str>) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::new();
    for lines in [
        [
            "mail ann@example.com today",
            "SSN 078-05-1120",
            "public line",
        ],
        ["again ann@example.com", "host 10.1.2.3", "nothing else"],
    ] {
        let content: String = lines
            .iter()
            .enumerate()
            .map(|(i, line)| format!("BT /F 12 Tf 20 {} Td ({line}) Tj ET\n", 150 - 40 * i))
            .collect();
        let mut stream = Stream::new(Default::default(), content.into_bytes());
        stream.compress().unwrap();
        let content = doc.add_object(stream);
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 200.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F" => font } },
        });
        kids.push(Object::from(page));
    }
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => kids }.into(),
    );
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages };
    if let Some(text) = stash {
        let hidden = doc.add_object(Stream::new(Default::default(), text.into()));
        catalog.set("Stash", hidden);
    }
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    let info = doc.add_object(dictionary! {
        "Author" => Object::string_literal("ann@example.com"),
    });
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn search(h: &mut Harness, patterns: &[usize]) -> Vec<(u32, String)> {
    h.update(|view, window, cx| {
        view.apply_pdf_command(PdfCommand::SearchAndRedact, window, cx);
        for &i in patterns {
            view.toggle_redact_pattern(i, cx);
        }
        view.search_for_redactions(cx);
    });
    h.settle(|view| view.redact_hits().is_some());
    h.read(|view| {
        view.redact_hits()
            .unwrap()
            .into_iter()
            .map(|(page, text)| (page, text.to_owned()))
            .collect()
    })
}

fn save_copy(h: &mut Harness) -> String {
    h.update(|view, window, cx| {
        view.begin_redaction_confirmation(cx);
        view.save_redacted_copy(window, cx);
    });
    h.settle(|view| {
        view.edit_status
            .as_deref()
            .is_some_and(|s| s.starts_with("Saved copy") || s.starts_with("Copy failed"))
    });
    h.read(|view| view.edit_status.clone()).unwrap()
}

fn holds(bytes: &[u8], text: &str) -> bool {
    !verify_redacted_bytes(bytes, &[], &[text.to_owned()])
        .unwrap()
        .is_empty()
}

#[gpui::test]
fn reviewed_hits_are_destroyed_and_verified_in_copy_and_in_place(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "search-redact", &fixture(None)) else {
        return;
    };
    // Email, SSN and IPv4.
    let hits = search(&mut h, &[0, 2, 4]);
    assert_eq!(
        hits,
        [
            (0, "ann@example.com".to_owned()),
            (0, "078-05-1120".into()),
            (1, "ann@example.com".into()),
            (1, "10.1.2.3".into()),
        ]
    );
    h.update(|view, window, cx| {
        view.tick_redact_hit(3, false, cx);
        view.mark_redact_hits(window, cx);
    });
    h.settle(|view| !view.page_mutation);
    h.read(|view| {
        assert!(view.search_panel.is_none());
        assert_eq!(view.pending_redactions().len(), 2);
    });

    let status = save_copy(&mut h);
    assert!(status.contains("Verified: none of the 2"), "{status}");
    let copy = fs::read(h.path.with_file_name("form-redacted.pdf")).unwrap();
    for gone in ["ann@example.com", "078-05-1120"] {
        assert!(!holds(&copy, gone), "{gone}");
    }
    assert!(holds(&copy, "10.1.2.3"), "the unticked hit stays");
    assert!(holds(&copy, "public line"));
    let doc = Document::load_mem(&copy).unwrap();
    assert!(doc.trailer.get(b"Info").is_err() && doc.trailer.get(b"ID").is_err());

    // The same marks, saved in place.
    h.update(|view, _, cx| {
        view.begin_redaction_confirmation(cx);
        view.save_edits_redacted(cx).detach();
    });
    h.settle(|view| !view.is_saving());
    let status = h.read(|view| view.edit_status.clone()).unwrap();
    assert!(status.contains("Verified"), "{status}");
    assert!(!holds(&fs::read(&h.path).unwrap(), "078-05-1120"));
}

#[gpui::test]
fn a_copy_hidden_elsewhere_refuses_the_write(cx: &mut TestAppContext) {
    let original = fixture(Some("note: 078-05-1120"));
    let Some(mut h) = Harness::open(cx, "search-redact-leak", &original) else {
        return;
    };
    assert_eq!(search(&mut h, &[2]).len(), 1);
    h.update(|view, window, cx| view.mark_redact_hits(window, cx));
    h.settle(|view| !view.page_mutation);
    let status = save_copy(&mut h);
    assert!(status.contains("Redaction check failed"), "{status}");
    assert!(status.contains("nothing was written"));
    assert!(!h.path.with_file_name("form-redacted.pdf").exists());

    h.update(|view, _, cx| view.save_edits_redacted(cx).detach());
    h.settle(|view| !view.is_saving());
    assert_eq!(fs::read(&h.path).unwrap(), original);
    assert!(h.read(|view| view.is_dirty()), "the marks are kept");
}

#[gpui::test]
fn one_undo_removes_the_batch_and_repeats_left_behind_are_flagged(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "search-redact-undo", &fixture(None)) else {
        return;
    };
    assert_eq!(search(&mut h, &[0]).len(), 2);
    h.update(|view, window, cx| {
        view.tick_redact_hit(1, false, cx);
        view.mark_redact_hits(window, cx);
    });
    h.settle(|view| !view.page_mutation);
    let status = save_copy(&mut h);
    assert!(status.contains("you left in place"), "{status}");
    assert!(status.contains("ann@example.com"));

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| !view.page_mutation);
    assert!(h.read(|view| !view.is_dirty()));
}

#[gpui::test]
fn keeping_one_occurrence_does_not_excuse_a_hidden_copy(cx: &mut TestAppContext) {
    let original = fixture(Some("note: ann@example.com"));
    let Some(mut h) = Harness::open(cx, "search-redact-kept", &original) else {
        return;
    };
    assert_eq!(search(&mut h, &[0]).len(), 2);
    h.update(|view, window, cx| {
        view.tick_redact_hit(1, false, cx);
        view.mark_redact_hits(window, cx);
    });
    h.settle(|view| !view.page_mutation);
    let status = save_copy(&mut h);
    assert!(status.contains("Redaction check failed"), "{status}");
    assert!(!h.path.with_file_name("form-redacted.pdf").exists());
}

#[gpui::test]
fn the_worker_refuses_every_unscrubbed_copy_while_marks_are_pending(cx: &mut TestAppContext) {
    let original = fixture(None);
    let Some(mut h) = Harness::open(cx, "search-redact-guard", &original) else {
        return;
    };
    assert_eq!(search(&mut h, &[2]).len(), 1);
    h.update(|view, window, cx| view.mark_redact_hits(window, cx));
    h.settle(|view| !view.page_mutation);
    let (serialize, a) = oneshot::channel();
    let (print, b) = oneshot::channel();
    let (flatten, c) = oneshot::channel();
    let (copy, d) = oneshot::channel();
    let source = h.path.clone();
    h.read(|view| {
        let doc = view.doc.as_ref().unwrap();
        let doc_id = doc.id;
        for request in [
            WorkerReq::Serialize {
                doc_id,
                reply: serialize,
            },
            WorkerReq::PrintBytes {
                doc_id,
                reply: print,
            },
            WorkerReq::SaveFlattenedCopy {
                doc_id,
                source: source.clone(),
                mode: omni_core::pdf_flatten::FlattenMode::Display,
                reply: flatten,
            },
            WorkerReq::SaveCopy {
                doc_id,
                source: source.clone(),
                suffix: "copy",
                redactions: Vec::new(),
                check: None,
                reply: copy,
            },
        ] {
            assert!(doc.worker.tx.send(request).is_ok());
        }
    });
    assert!(smol::block_on(a).unwrap().is_err(), "serialize");
    assert!(smol::block_on(b).unwrap().is_err(), "print");
    assert!(smol::block_on(c).unwrap().is_err(), "flatten");
    assert!(smol::block_on(d).unwrap().is_err(), "copy");

    // Removing the marks lifts the refusal.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| !view.page_mutation);
    let (reply, rx) = oneshot::channel();
    h.read(|view| {
        let doc = view.doc.as_ref().unwrap();
        let doc_id = doc.id;
        assert!(
            doc.worker
                .tx
                .send(WorkerReq::Serialize { doc_id, reply })
                .is_ok()
        );
    });
    assert!(smol::block_on(rx).unwrap().is_ok());
}

#[gpui::test]
fn a_redacted_save_that_cannot_publish_keeps_marks_and_history(cx: &mut TestAppContext) {
    use super::super::save_tests::{ELSEWHERE, assert_only};
    let original = fixture(None);
    let Some(mut h) = Harness::open(cx, "search-redact-conflict", &original) else {
        return;
    };
    assert_eq!(search(&mut h, &[2]).len(), 1);
    h.update(|view, window, cx| view.mark_redact_hits(window, cx));
    h.settle(|view| !view.page_mutation);
    fs::write(&h.path, ELSEWHERE).unwrap();
    let save = h.update(|view, _, cx| view.save_edits_redacted(cx));
    h.settle(|view| !view.is_saving());
    assert!(
        smol::block_on(save)
            .unwrap_err()
            .contains("changed on disk")
    );
    assert_eq!(fs::read(&h.path).unwrap(), ELSEWHERE);
    assert_only(&h, &["form.pdf"]);
    assert_eq!(h.read(|view| view.pending_redactions().len()), 1);

    // The worker still holds the unredacted document and its history.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| !view.page_mutation);
    assert!(h.read(|view| view.pending_redactions().is_empty() && !view.is_dirty()));
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Redo, window, cx));
    h.settle(|view| !view.page_mutation);

    // With the file back, the confirmation's own button finishes the job.
    fs::write(&h.path, &original).unwrap();
    let stamp = Stamp::read(&h.path);
    h.update(|view, _, cx| {
        view.info.stamp = stamp;
        view.begin_redaction_confirmation(cx);
    });
    let button = h.cx.debug_bounds("pdf-redaction-save").expect("button");
    h.cx.simulate_click(button.center(), Default::default());
    h.settle(|view| !view.is_saving() && !view.is_dirty());
    assert!(!holds(&fs::read(&h.path).unwrap(), "078-05-1120"));
    assert!(h.read(|view| !view.can_undo()), "nothing leads back");
}
