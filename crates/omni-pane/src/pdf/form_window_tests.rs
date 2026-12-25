//! Windowed tests for interactive PDF form filling (#446): the real
//! `Workspace` window over the real pdfium worker, driven by clicks and
//! dispatched keystrokes. Tests skip when the engine dylib is absent.

use super::{PdfView, ensure_engine};
use crate::{Database, Workspace};
use gpui::{
    AppContext as _, BorrowAppContext as _, Context, Entity, Modifiers, TestAppContext,
    VisualTestContext, Window, px,
};
use std::{fs, path::PathBuf};

/// A minimal AcroForm fixture: one text field, one checkbox, one
/// combo box, a two-kid radio group — all merged field/widget dicts —
/// plus a page with a thin rule (a detectable blank) at y=498.
pub(crate) fn build_form_test_pdf() -> Vec<u8> {
    fn stream_obj(dict: &str, body: &str) -> String {
        format!("<< {dict} >>\nstream\n{body}\nendstream")
    }
    let ap_yes = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 12 12] /Resources << >>",
        "q 1 1 10 10 re f Q",
    );
    let ap_off = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 12 12] /Resources << >>",
        "q 0.5 0.5 11 11 re S Q",
    );
    let content = "BT /F1 12 Tf 72 700 Td (Form test) Tj ET 72 498 m 500 498 l S";
    let objects: Vec<String> = vec![
    // 1: Catalog with the AcroForm field list
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 15 0 R] >> >>"
        .into(),
    // 2: Pages
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
    // 3: the page (kept low so later edits stay simple)
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 10 0 R >> >> /Annots [4 0 R 5 0 R 6 0 R 8 0 R 9 0 R 15 0 R] /Contents 11 0 R >>"
        .into(),
    // 4: text field (merged widget)
    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (FullName) /V () /Rect [72 600 300 620] /F 4 >>"
        .into(),
    // 5: checkbox (merged widget)
    "<< /Type /Annot /Subtype /Widget /FT /Btn /T (Agree) /V /Off /AS /Off /Rect [72 560 84 572] /F 4 >>"
        .into(),
    // 6: combo box (merged widget, combo flag 1<<17)
    "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (Size) /V (Small) /Opt [(Small) (Large)] /Rect [72 520 220 540] /F 4 >>"
        .into(),
    // 7: radio group parent
    "<< /FT /Btn /Ff 32768 /T (Pick) /V /Off /Kids [8 0 R 9 0 R] >>".into(),
    // 8: radio kid 1 with the /Yes and /Off appearance states
    "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [72 480 84 492] /AS /Off /AP 14 0 R /F 4 >>"
        .into(),
    // 9: radio kid 2, same appearance states
    "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [100 480 112 492] /AS /Off /AP 14 0 R /F 4 >>"
        .into(),
    // 10: the Helvetica font resource the content stream uses
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    // 11: content stream — text plus one thin rule (a blank)
    "<< >>".into(),
    // 12: the /Yes appearance stream both radio kids share
    ap_yes,
    // 13: the /Off appearance stream both radio kids share
    ap_off,
    // 14: the shared /AP appearance dictionary
    "<< /N << /Yes 12 0 R /Off 13 0 R >> >>".into(),
        // 15: a second text field, last in tab order
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (Email) /Rect [72 440 300 460] /F 4 >>"
            .into(),
];
    // Object 11 is a stream built by hand above; patch its dict.
    // (kept simple: rebuild it with the proper /Length prefix)
    let mut objects = objects;
    objects[10] = stream_obj(&format!("/Length {}", content.len()), content);

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// The fixture's page and rule without any AcroForm: a flat paper form.
pub(super) fn build_flat_test_pdf() -> Vec<u8> {
    let mut doc = lopdf::Document::load_mem(&build_form_test_pdf()).unwrap();
    doc.catalog_mut().unwrap().remove(b"AcroForm");
    let (_, page) = doc.get_pages().into_iter().next().unwrap();
    doc.get_object_mut(page)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .remove(b"Annots");
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

pub(super) struct Harness {
    pub(super) cx: VisualTestContext,
    pub(super) view: Entity<PdfView>,
    pub(super) path: PathBuf,
}

impl Harness {
    pub(super) fn open(cx: &mut TestAppContext, tag: &str, bytes: &[u8]) -> Option<Self> {
        ensure_engine().ok()?;
        cx.executor().allow_parking();
        let dir = std::env::temp_dir().join(format!("omni-form-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("form.pdf");
        fs::write(&path, bytes).unwrap();
        let path = path.canonicalize().unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(crate::Preferences(Default::default()));
            let db = omni_core::Store::open(std::path::Path::new(":memory:")).unwrap();
            cx.set_global(Database(db));
            crate::commands::install(cx);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let for_window = slot.clone();
        let open_path = path.clone();
        let window = cx.add_window(move |window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(
                    1,
                    omni_core::Session::default(),
                    vec![open_path],
                    window,
                    cx,
                )
            });
            *for_window.borrow_mut() = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        let workspace = slot.borrow().clone().unwrap();
        let view = cx.read(|cx| {
            let workspace = workspace.read(cx);
            workspace.views[&workspace.state.current()]
                .as_pdf()
                .expect("a PDF tab")
                .clone()
        });
        let cx = VisualTestContext::from_window(window.into(), cx);
        let mut harness = Self { cx, view, path };
        harness.settle(|view| view.probed && (!view.page_sizes.is_empty() || view.error.is_some()));
        let focus = harness.read(|view| view.shell.focus.clone());
        harness.cx.update(|window, cx| window.focus(&focus, cx));
        harness.cx.run_until_parked();
        Some(harness)
    }

    pub(super) fn read<R>(&mut self, read: impl FnOnce(&PdfView) -> R) -> R {
        let view = self.view.clone();
        self.cx.update(|_, cx| read(view.read(cx)))
    }

    pub(super) fn update<R>(
        &mut self,
        update: impl FnOnce(&mut PdfView, &mut Window, &mut Context<PdfView>) -> R,
    ) -> R {
        let view = self.view.clone();
        let out = self
            .cx
            .update(|window, cx| view.update(cx, |view, cx| update(view, window, cx)));
        self.cx.run_until_parked();
        out
    }

    /// Run `body` on the PDFium thread.
    pub(super) fn on_engine<T: Send + 'static>(
        &mut self,
        body: impl FnOnce(&pdfium_render::prelude::Pdfium) -> T + Send + 'static,
    ) -> T {
        let doc = self
            .read(|view| view.session.doc().cloned())
            .expect("open document");
        smol::block_on(doc.worker.on_engine(|pdfium| Ok(body(pdfium)))).expect("the PDF worker")
    }

    /// Wait for the real worker thread until `done` holds.
    pub(super) fn settle(&mut self, done: impl Fn(&PdfView) -> bool) {
        for _ in 0..500 {
            self.cx.run_until_parked();
            self.cx
                .executor()
                .advance_clock(std::time::Duration::from_millis(10));
            if self.read(&done) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!(
            "timed out; status: {:?}",
            self.read(|view| view.edit_status.clone())
        );
    }

    /// Writes finished and the widgets re-read from the written document.
    pub(super) fn settle_form(&mut self) {
        self.settle(|view| !view.session.is_busy() && !view.session.form_writes_pending());
        // Let the newest extraction answer before reading widget state.
        for _ in 0..10 {
            self.cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn loaded(&mut self) {
        self.settle(|view| view.forms.fields().len() == 6);
    }

    pub(super) fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
        self.settle_form();
    }

    pub(super) fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// Click the middle of a normalized page rectangle on page 0.
    fn click(&mut self, rect: (f32, f32, f32, f32)) {
        let target = (rect.0 + rect.2 / 2.0, rect.1 + rect.3 / 2.0);
        let position = self.read(|view| {
            let origin = view.viewport_bounds.origin;
            (0..1200)
                .step_by(3)
                .flat_map(|y| (0..1200).step_by(3).map(move |x| (x, y)))
                .map(|(x, y)| origin + gpui::point(px(x as f32), px(y as f32)))
                .find(|&at| {
                    view.pdf_page_point(at, false).is_some_and(|(page, x, y)| {
                        page == 0
                            && (x - target.0).abs() < rect.2 / 4.0
                            && (y - target.1).abs() < rect.3 / 4.0
                    })
                })
                .expect("the rectangle is on screen")
        });
        self.cx.simulate_click(position, Modifiers::default());
        self.cx.run_until_parked();
        self.settle_form();
    }

    fn rect(&mut self, key: &str) -> (f32, f32, f32, f32) {
        self.read(|view| {
            view.forms
                .fields()
                .iter()
                .find(|f| f.key == key)
                .unwrap()
                .rect
        })
    }

    fn text(&mut self, key: &str) -> Option<String> {
        self.read(|view| {
            view.forms
                .fields()
                .iter()
                .find(|f| f.key == key)
                .and_then(|f| f.value.clone())
        })
    }

    fn checked(&mut self, key: &str) -> bool {
        self.read(|view| {
            view.forms
                .fields()
                .iter()
                .any(|f| f.key == key && f.is_checked)
        })
    }

    fn focused(&mut self) -> Option<String> {
        self.read(|view| view.forms.focused_field().map(|f| f.key.clone()))
    }

    fn editing(&mut self) -> Option<String> {
        self.read(|view| {
            view.forms
                .editing_field()
                .and_then(|i| view.forms.field(i))
                .map(|f| f.key.clone())
        })
    }

    /// The text a field holds in the file on disk.
    fn saved_value(&mut self, name: &str) -> Option<String> {
        let doc = lopdf::Document::load(&self.path).unwrap();
        doc.objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .find(|dict| {
                dict.get(b"T")
                    .and_then(lopdf::Object::as_str)
                    .is_ok_and(|t| t == name.as_bytes())
            })
            .and_then(|dict| dict.get(b"V").ok())
            .and_then(|v| lopdf::decode_text_string(v).ok())
    }
}

#[gpui::test]
fn tab_walks_every_field_and_keys_act_on_the_focused_one(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "tab", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    assert_eq!(h.editing().as_deref(), Some("FullName#0"));

    // Backspace and clipboard shortcuts stay inside the field.
    h.type_text("Adax");
    h.keys("backspace cmd-a cmd-c right cmd-v");
    h.keys("tab");
    assert_eq!(h.text("FullName#0").as_deref(), Some("AdaAda"));
    assert_eq!(h.focused().as_deref(), Some("Agree#0"));

    h.keys("space");
    assert!(h.checked("Agree#0"));
    h.keys("backspace delete");
    assert!(h.checked("Agree#0"));

    h.keys("tab down down");
    assert_eq!(h.focused().as_deref(), Some("Size#0"));
    assert_eq!(h.text("Size#0").as_deref(), Some("Large"));

    h.keys("tab space tab space");
    assert!(h.checked("Pick#1") && !h.checked("Pick#0"));
    h.keys("shift-tab space");
    assert!(h.checked("Pick#0") && !h.checked("Pick#1"));

    h.keys("tab tab");
    assert_eq!(h.editing().as_deref(), Some("Email#0"));
}

#[gpui::test]
fn the_next_editor_stays_open_while_the_previous_value_is_written(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "next", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    h.type_text("Ada");
    h.keys("shift-tab");
    assert_eq!(h.editing().as_deref(), Some("Email#0"));
    h.type_text("ada@example.invalid");
    h.keys("enter");
    assert_eq!(h.text("FullName#0").as_deref(), Some("Ada"));
    assert_eq!(h.text("Email#0").as_deref(), Some("ada@example.invalid"));
}

#[gpui::test]
fn leaving_a_field_keeps_the_text_and_undo_returns_to_clean(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "undo", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let (name, check) = (h.rect("FullName#0"), h.rect("Agree#0"));
    h.click(name);
    h.type_text("Ada");
    assert!(h.read(|view| view.is_dirty()), "a draft is unsaved content");
    // Clicking another widget commits the text and toggles the box.
    h.click(check);
    assert_eq!(h.text("FullName#0").as_deref(), Some("Ada"));
    assert!(h.checked("Agree#0"));

    h.keys("cmd-z");
    assert!(!h.checked("Agree#0"));
    h.keys("cmd-z");
    assert_eq!(h.text("FullName#0"), None);
    assert!(!h.read(|view| view.is_dirty()));
    h.keys("cmd-shift-z");
    assert_eq!(h.text("FullName#0").as_deref(), Some("Ada"));
}

#[gpui::test]
fn tabbing_through_without_typing_changes_nothing(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "clean", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    h.keys("tab tab tab tab tab tab tab escape");
    assert!(!h.read(|view| view.is_dirty() || view.can_undo()));
}

#[gpui::test]
fn saving_mid_edit_writes_the_typed_text(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "save", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    h.type_text("Ada Lovelace");
    let save = h.update(|view, _, cx| view.save_edits(cx));
    h.settle(|view| !view.is_dirty() && !view.is_saving() && !view.form_busy());
    assert_eq!(smol::block_on(save), Ok(()));
    assert_eq!(h.saved_value("FullName").as_deref(), Some("Ada Lovelace"));
}

#[gpui::test]
fn text_the_form_cannot_show_stays_in_the_open_editor(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "cjk", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    h.type_text("名");
    h.keys("tab");
    assert_eq!(h.editing().as_deref(), Some("FullName#0"));
    assert!(h.read(|view| view.is_dirty()));
    let save = h.update(|view, _, cx| view.save_edits(cx));
    h.settle(|view| !view.is_saving());
    assert!(smol::block_on(save).is_err(), "a close must keep the tab");
    h.keys("escape");
    assert!(!h.read(|view| view.is_dirty()));
}

#[gpui::test]
fn detected_blanks_take_text_on_every_page(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-form-flat-src-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let flat = build_flat_test_pdf();
    let Some(mut h) = Harness::open(cx, "flat", &flat) else {
        return;
    };
    // A second identical page, so detection has to queue two batches.
    let extra = dir.join("flat.pdf");
    fs::write(&extra, &flat).unwrap();
    h.update(|view, window, cx| view.insert_pages_from_file(extra, 1, window, cx));
    h.settle(|view| !view.session.is_busy() && view.page_sizes.len() == 2);

    h.update(|view, window, cx| {
        view.apply_pdf_command(
            crate::viewer_commands::PdfCommand::DetectFormFields,
            window,
            cx,
        )
    });
    h.settle(|view| {
        view.session
            .pages()
            .iter()
            .all(|page| page.form_overlays.len() == 1)
    });
    h.settle_form();

    h.keys("tab");
    h.type_text("Ada");
    h.keys("tab");
    h.type_text("Grace");
    h.keys("enter");
    let texts = h.read(|view| {
        view.session
            .pages()
            .iter()
            .map(|page| page.form_overlays[0].text.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(texts, ["Ada", "Grace"]);
}

#[gpui::test]
fn autofill_asks_first_and_only_fills_on_a_pick(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "autofill", &build_form_test_pdf()) else {
        return;
    };
    h.loaded();
    let name = h.rect("FullName#0");
    h.click(name);
    assert!(
        !h.cx.has_pending_prompt(),
        "off by default: nothing is asked"
    );
    h.keys("escape");

    h.cx.update(|_, cx| {
        cx.update_global::<crate::Preferences, _>(|prefs, _| prefs.0.pdf_contacts_autofill = true)
    });
    h.click(name);
    assert!(h.cx.has_pending_prompt());
    h.cx.simulate_prompt_answer("Allow");
    h.cx.run_until_parked();
    h.update(|view, _, _| {
        view.forms
            .set_suggestions(vec![omni_core::pdf_forms::AutofillSuggestion {
                kind: omni_core::pdf_forms::AutofillKind::FullName,
                value: "Ada Lovelace".into(),
            }]);
    });
    let index = h
        .read(|view| view.forms.editing_field())
        .expect("still editing");
    let view = h.view.clone();
    let offered =
        h.cx.update(|_, cx| view.read(cx).autofill_candidates(index, cx));
    assert_eq!(offered, ["Ada Lovelace"]);
    assert_eq!(h.text("FullName#0"), None, "a suggestion is only offered");
    h.update(|view, window, cx| view.apply_autofill_suggestion("Ada Lovelace".into(), window, cx));
    h.settle_form();
    assert_eq!(h.text("FullName#0").as_deref(), Some("Ada Lovelace"));
}

#[gpui::test]
fn the_first_edit_of_a_pdf_promotes_its_tab_without_reentry(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "probe", &build_form_test_pdf()) else {
        return;
    };
    h.update(|view, window, cx| {
        view.apply_pdf_command(
            crate::viewer_commands::PdfCommand::RotatePagesRight,
            window,
            cx,
        )
    });
}
