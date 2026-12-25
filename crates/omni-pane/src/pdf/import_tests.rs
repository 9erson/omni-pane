//! Saving an edited, never-saved PDF import (#460) through the real
//! `Workspace` and the real pdfium worker. Skips when the engine is absent.

use super::ensure_engine;
use super::form_window_tests::build_form_test_pdf;
use crate::commands::Command;
use crate::viewer_commands::PdfCommand;
use crate::{Database, Workspace};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use std::path::{Path, PathBuf};

struct Import {
    cx: VisualTestContext,
    workspace: Entity<Workspace>,
    staged: PathBuf,
}

impl Import {
    /// Paste the fixture PDF, then turn its only page a quarter right.
    fn edited(cx: &mut TestAppContext) -> Option<Self> {
        ensure_engine().ok()?;
        cx.executor().allow_parking();
        crate::clipboard_import::pasteboard_fixture(vec![(
            "com.adobe.pdf".to_owned(),
            build_form_test_pdf(),
        )]);
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(crate::Preferences(Default::default()));
            let db = omni_core::Store::open(Path::new(":memory:")).unwrap();
            cx.set_global(Database(db));
            crate::commands::install(cx);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let captured = slot.clone();
        let window = cx.add_window(move |window, cx| {
            let workspace =
                cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![], window, cx));
            *captured.borrow_mut() = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        let workspace = slot.borrow().clone().unwrap();
        let mut import = Self {
            cx: VisualTestContext::from_window(window.into(), cx),
            workspace,
            staged: PathBuf::new(),
        };
        import.run(Command::NewFromClipboard);
        import.staged = import.path();
        import.settle(|view| view.probed && !view.page_sizes.is_empty());
        import.run(Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(
            PdfCommand::RotatePagesRight,
        )));
        import.settle(|view| view.is_dirty() && !view.page_mutation);
        Some(import)
    }

    fn run(&mut self, command: Command) {
        let workspace = self.workspace.clone();
        self.cx
            .update(|w, cx| workspace.update(cx, |ws, cx| ws.run(command, w, cx)));
        self.cx.run_until_parked();
    }

    fn path(&mut self) -> PathBuf {
        let workspace = self.workspace.clone();
        self.cx.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.path(ws.state.current()).cloned().unwrap()
        })
    }

    fn dirty(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx.update(|_, cx| {
            let ws = workspace.read(cx);
            ws.dirty(ws.state.current(), cx)
        })
    }

    fn wait(&mut self, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..500 {
            self.cx.run_until_parked();
            if done(self) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out");
    }

    fn settle(&mut self, done: impl Fn(&super::PdfView) -> bool) {
        self.wait(|this| {
            let workspace = this.workspace.clone();
            this.cx.update(|_, cx| {
                let ws = workspace.read(cx);
                let view = ws.views[&ws.state.current()].as_pdf().expect("a PDF tab");
                done(view.read(cx))
            })
        });
    }

    fn save_to(&mut self, destination: &Path) {
        self.run(Command::Save);
        let destination = destination.to_owned();
        self.cx
            .simulate_new_path_selection(|_| Some(destination.clone()));
    }
}

fn rotation(path: &Path) -> i64 {
    let doc = lopdf::Document::load(path).unwrap();
    let page = *doc.get_pages().values().next().unwrap();
    doc.get_dictionary(page)
        .unwrap()
        .get(b"Rotate")
        .and_then(lopdf::Object::as_i64)
        .unwrap_or(0)
}

#[gpui::test]
fn saving_an_edited_import_writes_the_edits_then_drops_the_staged_file(cx: &mut TestAppContext) {
    let Some(mut import) = Import::edited(cx) else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-460-pdf-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let destination = dir.join("kept.pdf");
    let staged = import.staged.clone();
    assert_eq!(rotation(&staged), 0, "the edit is not on disk yet");

    import.save_to(&destination);
    import.wait(|this| this.path() == destination);
    assert_eq!(rotation(&destination), 90, "the edit reached the new file");
    // Parallel tests may already have reused the freed staging name.
    let saved = std::fs::read(&destination).unwrap();
    assert!(!std::fs::read(&staged).is_ok_and(|bytes| bytes == saved));
    assert!(!import.dirty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn a_failed_import_save_keeps_the_edited_document(cx: &mut TestAppContext) {
    let Some(mut import) = Import::edited(cx) else {
        return;
    };
    let staged = import.staged.clone();
    let missing = std::env::temp_dir().join("omni-460-no-such-folder/kept.pdf");
    import.save_to(&missing);
    let workspace = import.workspace.clone();
    import.wait(|this| {
        this.cx.update(|_, cx| {
            let toasts = &workspace.read(cx).toasts;
            toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.contains("Cannot save"))
        })
    });
    assert_eq!(import.path(), staged);
    assert!(import.dirty(), "still an unsaved import");
    assert_eq!(rotation(&staged), 90, "holding the edited document");
    omni_core::clipboard_import::remove_staged(&staged);
}

#[gpui::test]
fn printing_an_edited_pdf_prints_the_edits(cx: &mut TestAppContext) {
    let Some(mut import) = Import::edited(cx) else {
        return;
    };
    let staged = import.staged.clone();
    import.run(Command::Print);
    let mut printed = Vec::new();
    import.wait(|_| {
        printed = crate::print::take_printed();
        !printed.is_empty()
    });
    let Some(crate::print::PrintContent::Pdf(crate::print::PdfSource::Bytes(bytes))) =
        printed.pop()
    else {
        panic!("the live document prints, not the file");
    };
    let output = staged.with_extension("printed");
    std::fs::write(&output, bytes).unwrap();
    assert_eq!(rotation(&output), 90);
    assert_eq!(rotation(&staged), 0, "printing saves nothing");
    std::fs::remove_file(&output).unwrap();
    omni_core::clipboard_import::remove_staged(&staged);
}

/// PDFKit gets no password, so a locked PDF prints from an unlocked copy.
#[test]
fn a_locked_pdf_prints_from_an_unlocked_copy() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    let plan =
        omni_core::pdf_permissions::PermissionPlan::new("reader".into(), "admin".into(), [true; 5])
            .unwrap();
    let locked = plan.apply(&build_form_test_pdf(), None).unwrap();
    let (reply, rx) = std::sync::mpsc::channel();
    worker
        .tx
        .send(super::WorkerReq::OnEngine(Box::new(move |pdfium| {
            let doc = pdfium
                .load_pdf_from_byte_vec(locked, Some("reader"))
                .unwrap();
            let _ = reply.send(super::print_source::print_bytes(pdfium, &doc));
        })))
        .unwrap();
    let copy = lopdf::Document::load_mem(&rx.recv().unwrap().unwrap()).unwrap();
    assert!(!copy.is_encrypted() && !copy.was_encrypted());
    assert_eq!(copy.get_pages().len(), 1);
}
