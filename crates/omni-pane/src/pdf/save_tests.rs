//! PDF writes through the shared save flow (#690): the real window and
//! PDFium worker over real files. Tests skip without the engine.

use super::form_window_tests::{Harness, build_form_test_pdf};
use super::*;
use crate::text_input::SetText as _;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;

/// The view's requests, stopped on their way to the worker so a test
/// decides what happens while a write is running.
pub(super) struct Held {
    real: Arc<PdfDocHandle>,
    requests: mpsc::Receiver<WorkerReq>,
}

impl Held {
    pub(super) fn new(h: &mut Harness) -> Self {
        let (tx, requests) = mpsc::channel();
        h.update(|view, _, _| {
            let id = view.session.doc().expect("open document").id;
            let real = view
                .session
                .replace_doc(Arc::new(PdfDocHandle {
                    id,
                    worker: WorkerClient::new(tx),
                }))
                .unwrap();
            Self { real, requests }
        })
    }

    /// The write waiting to run, if one was sent; the rest pass through.
    pub(super) fn write(&self) -> Option<WorkerReq> {
        let mut write = None;
        while let Ok(request) = self.requests.try_recv() {
            if matches!(
                request,
                WorkerReq::SaveDocument { .. } | WorkerReq::SetPermissions { .. }
            ) {
                assert!(write.is_none(), "two writes at once");
                write = Some(request);
            } else {
                self.release(request);
            }
        }
        write
    }

    pub(super) fn release(&self, request: WorkerReq) {
        assert!(self.real.worker.send(request), "the worker is running");
    }

    /// Hand the document back to the worker.
    fn end(self, h: &mut Harness) {
        let _ = self.write();
        h.update(|view, _, _| view.session.replace_doc(self.real));
    }
}

pub(super) const ELSEWHERE: &[u8] = b"%PDF-1.4 written by another app";

/// Nothing but `names` is left beside the document.
pub(super) fn assert_only(h: &Harness, names: &[&str]) {
    let mut found: Vec<_> = fs::read_dir(h.path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    found.sort();
    assert_eq!(found, names);
}

fn rotated(cx: &mut TestAppContext, tag: &str) -> Option<Harness> {
    let mut h = Harness::open(cx, tag, &build_form_test_pdf())?;
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::RotatePagesRight, window, cx));
    h.settle(|view| view.is_dirty() && !view.session.is_busy());
    Some(h)
}

fn turns(h: &mut Harness) -> usize {
    h.read(|view| usize::from(view.session.pages()[0].rotation.quarters()))
}

#[gpui::test]
fn a_page_save_never_overwrites_an_outside_change(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-conflict") else {
        return;
    };
    // Before the save starts.
    fs::write(&h.path, ELSEWHERE).unwrap();
    let save = h.update(|view, _, cx| view.save_edits(cx));
    h.settle(|view| !view.is_saving());
    let reason = smol::block_on(save).unwrap_err();
    assert!(reason.contains("changed on disk"), "{reason}");
    assert_eq!(h.read(|view| view.edit_status.clone()), Some(reason));
    assert_eq!(fs::read(&h.path).unwrap(), ELSEWHERE);
    assert!(h.read(|view| view.is_dirty() && view.can_undo()));

    // While it is waiting for the worker.
    let original = build_form_test_pdf();
    fs::write(&h.path, &original).unwrap();
    let stamp = Stamp::read(&h.path);
    h.update(|view, _, _| view.info.stamp = stamp);
    let held = Held::new(&mut h);
    let save = h.update(|view, _, cx| view.save_edits(cx));
    let request = held.write().expect("the save reached the worker");
    fs::write(&h.path, ELSEWHERE).unwrap();
    held.release(request);
    h.settle(|view| !view.is_saving());
    assert!(
        smol::block_on(save)
            .unwrap_err()
            .contains("changed on disk")
    );
    assert_eq!(fs::read(&h.path).unwrap(), ELSEWHERE);
    assert!(h.read(|view| view.is_dirty()));
    held.end(&mut h);
    assert_only(&h, &["form.pdf"]);

    // The edits are still there to undo.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| !view.session.is_busy());
    assert_eq!(turns(&mut h), 0);
}

#[gpui::test]
fn one_page_save_runs_at_a_time_and_blocks_edits(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-twice") else {
        return;
    };
    let held = Held::new(&mut h);
    let first = h.update(|view, _, cx| view.save_edits(cx));
    let request = held.write().expect("the first save");
    let second = h.update(|view, _, cx| view.save_edits(cx));
    assert!(smol::block_on(second).is_err());
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    assert!(held.write().is_none(), "no second write");
    assert_eq!(turns(&mut h), 1, "an edit waits for the save");

    held.release(request);
    h.settle(|view| !view.is_saving());
    assert_eq!(smol::block_on(first), Ok(()));
    assert!(h.read(|view| !view.is_dirty()));
    held.end(&mut h);
}

#[gpui::test]
fn a_worker_that_disappears_leaves_the_edits_to_save_again(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-gone") else {
        return;
    };
    let original = fs::read(&h.path).unwrap();
    let held = Held::new(&mut h);
    let save = h.update(|view, _, cx| view.save_edits(cx));
    drop(held.write().expect("the save"));
    h.settle(|view| !view.is_saving());
    assert_eq!(smol::block_on(save), Err(client::ENGINE_STOPPED.to_owned()));
    assert_eq!(fs::read(&h.path).unwrap(), original);
    assert!(h.read(|view| view.is_dirty()));

    held.end(&mut h);
    let save = h.update(|view, _, cx| view.save_edits(cx));
    h.settle(|view| !view.is_saving());
    assert_eq!(smol::block_on(save), Ok(()));
    assert_ne!(fs::read(&h.path).unwrap(), original);
}

#[gpui::test]
fn a_save_whose_tab_moved_does_not_touch_the_new_document(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-moved") else {
        return;
    };
    let other = h.path.with_file_name("other.pdf");
    fs::write(&other, build_form_test_pdf()).unwrap();
    let held = Held::new(&mut h);
    let save = h.update(|view, _, cx| view.save_edits(cx));
    let request = held.write().expect("the save");
    let next = other.clone();
    h.update(|view, window, cx| view.set_path(next, window, cx));
    h.settle(|view| view.probed && view.session.doc().is_some());
    // An unsaved edit in the new document.
    h.update(|view, _, _| {
        let op = omni_core::pdf_edit::PdfEditOp::RotatePages {
            indices: vec![0],
            quarter_turns: 1,
        };
        let rotate = PageMutation::Rotate {
            deltas: vec![(0, 1)],
        };
        let edit = view.session.edit(&op, rotate).unwrap().expect("a change");
        view.session.finish(smol::block_on(edit.answer()));
        assert!(view.session.is_dirty());
    });

    held.release(request);
    h.settle(|view| !view.is_saving());
    assert_eq!(
        smol::block_on(save),
        Err("The PDF tab moved while saving".to_owned())
    );
    assert_eq!(fs::read(&other).unwrap(), build_form_test_pdf());
    let stamp = Stamp::read(&other);
    h.read(|view| {
        assert!(view.session.is_dirty(), "the new edits stay unsaved");
        assert_eq!(view.info.stamp, stamp);
        assert_eq!(view.shell.watch.observed(), Some(stamp));
    });
}

#[gpui::test]
fn a_refresh_during_a_page_save_does_not_lose_its_result(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-refresh") else {
        return;
    };
    let save = h.update(|view, window, cx| {
        let save = view.save_edits(cx);
        view.reload(window, cx);
        save
    });
    h.settle(|view| !view.is_saving() && view.probed && view.session.doc().is_some());
    assert_eq!(smol::block_on(save), Ok(()));
    let stamp = Stamp::read(&h.path);
    h.read(|view| {
        assert!(!view.is_dirty());
        assert_eq!(view.info.stamp, stamp);
    });
}

/// Make the next reload wait in its open. The returned call lets it finish.
fn held_open(h: &mut Harness) -> impl FnOnce(&mut Harness) + use<> {
    let (tx, requests) = mpsc::channel();
    let held = WorkerClient::new(tx);
    h.update(|view, _, _| view.connect = Arc::new(move || Ok(held.clone())));
    let real = ensure_engine().expect("the PDF worker");
    move |h| {
        assert!(!h.read(|view| view.probed), "the reload is still waiting");
        let open = requests.try_recv().expect("the reload's open");
        assert!(matches!(open, WorkerReq::Open { .. }));
        assert!(real.send(open), "the worker is running");
        h.settle(|view| view.probed);
        // Back to the engine, with what queued up behind the open.
        for request in requests.try_iter() {
            assert!(real.send(request), "the worker is running");
        }
        h.update(|view, _, _| {
            let id = view.session.doc().expect("open document").id;
            let handle = PdfDocHandle { id, worker: real };
            view.session.replace_doc(Arc::new(handle));
        });
    }
}

#[gpui::test]
fn a_reload_finishing_after_a_save_keeps_what_the_save_said(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "save-before-reload") else {
        return;
    };
    let finish_reload = held_open(&mut h);
    let save = h.update(|view, window, cx| {
        let save = view.save_edits(cx);
        view.reload(window, cx);
        save
    });
    h.settle(|view| !view.is_saving());
    assert_eq!(smol::block_on(save), Ok(()));
    finish_reload(&mut h);
    assert_eq!(
        h.read(|view| view.edit_status.clone()).as_deref(),
        Some("Saved PDF")
    );

    // The same when the tab moved on to another document.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::RotatePagesRight, window, cx));
    h.settle(|view| view.is_dirty() && !view.session.is_busy());
    let other = h.path.with_file_name("other.pdf");
    fs::write(&other, build_form_test_pdf()).unwrap();
    let held = Held::new(&mut h);
    let save = h.update(|view, _, cx| view.save_edits(cx));
    let request = held.write().expect("the save");
    let finish_reload = held_open(&mut h);
    h.update(|view, window, cx| view.set_path(other, window, cx));
    held.release(request);
    h.settle(|view| !view.is_saving());
    assert!(smol::block_on(save).is_err());
    let said = h.read(|view| view.edit_status.clone()).expect("a status");
    assert!(said.contains("The PDF tab moved while saving"), "{said}");
    finish_reload(&mut h);
    assert_eq!(h.read(|view| view.edit_status.clone()), Some(said));
}

/// Protect PDF…, with an owner password typed.
fn protecting(h: &mut Harness) {
    h.update(|view, window, cx| {
        view.apply_pdf_command(PdfCommand::ProtectPdf, window, cx);
        let owner = view
            .permission_dialog
            .as_ref()
            .expect("dialog")
            .owner
            .clone();
        owner.update(cx, |input, cx| input.set_text("admin", window, cx));
    });
}

fn dialog_error(h: &mut Harness) -> Option<String> {
    h.read(|view| {
        let dialog = view.permission_dialog.as_ref().expect("the dialog is open");
        dialog.error.clone()
    })
}

#[gpui::test]
fn a_permission_change_never_overwrites_an_outside_change(cx: &mut TestAppContext) {
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "protect-conflict", &original) else {
        return;
    };
    protecting(&mut h);
    fs::write(&h.path, ELSEWHERE).unwrap();
    h.update(|view, _, cx| view.write_permissions(false, cx));
    h.settle(|view| !view.is_saving());
    assert!(dialog_error(&mut h).unwrap().contains("changed on disk"));
    assert_eq!(fs::read(&h.path).unwrap(), ELSEWHERE);

    // Again, with the change landing while the write is waiting.
    fs::write(&h.path, &original).unwrap();
    let stamp = Stamp::read(&h.path);
    h.update(|view, _, _| view.info.stamp = stamp);
    let held = Held::new(&mut h);
    h.update(|view, _, cx| view.write_permissions(false, cx));
    assert_eq!(dialog_error(&mut h), None);
    let request = held.write().expect("the permission change");
    fs::write(&h.path, ELSEWHERE).unwrap();
    held.release(request);
    h.settle(|view| !view.is_saving());
    assert!(dialog_error(&mut h).unwrap().contains("changed on disk"));
    assert_eq!(fs::read(&h.path).unwrap(), ELSEWHERE);
    assert_only(&h, &["form.pdf"]);
    held.end(&mut h);
}

#[gpui::test]
fn the_permission_dialog_learns_the_result_through_a_refresh(cx: &mut TestAppContext) {
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "protect-refresh", &original) else {
        return;
    };
    // A failure is still shown in the dialog.
    protecting(&mut h);
    let held = Held::new(&mut h);
    h.update(|view, window, cx| {
        view.write_permissions(false, cx);
        view.reload(window, cx);
    });
    drop(held.write().expect("the permission change"));
    h.settle(|view| !view.is_saving() && view.probed && view.session.doc().is_some());
    assert_eq!(
        dialog_error(&mut h).as_deref(),
        Some(client::ENGINE_STOPPED)
    );
    assert_eq!(fs::read(&h.path).unwrap(), original);
    drop(held);

    // Success closes it.
    h.update(|view, window, cx| {
        view.write_permissions(false, cx);
        view.reload(window, cx);
    });
    h.settle(|view| view.permission_dialog.is_none() && view.probed && view.info.protected);
    assert!(h.read(|view| !view.is_saving() && !view.is_dirty()));
    assert_ne!(fs::read(&h.path).unwrap(), original);
}

#[gpui::test]
fn a_protected_copy_blocks_other_saves_and_leaves_the_original_alone(cx: &mut TestAppContext) {
    let Some(mut h) = rotated(cx, "protect-copy") else {
        return;
    };
    let original = fs::read(&h.path).unwrap();
    let before = h.read(|view| (view.info.stamp, view.shell.watch.observed()));
    protecting(&mut h);
    let held = Held::new(&mut h);
    h.update(|view, _, cx| view.write_permissions(true, cx));
    let copy = held.write().expect("the copy");
    let save = h.update(|view, _window, cx| {
        view.write_permissions(false, cx);
        view.save_edits(cx)
    });
    assert!(smol::block_on(save).is_err());
    assert!(held.write().is_none(), "nothing else is written meanwhile");
    held.release(copy);
    h.settle(|view| !view.is_saving());
    held.end(&mut h);

    assert_only(&h, &["form-copy.pdf", "form.pdf"]);
    assert_eq!(fs::read(&h.path).unwrap(), original);
    h.read(|view| {
        assert!(view.permission_dialog.is_none());
        assert_eq!(
            view.export_message.as_deref(),
            Some("Saved copy · form-copy.pdf")
        );
        assert!(view.is_dirty(), "the edits are still unsaved");
        assert_eq!((view.info.stamp, view.shell.watch.observed()), before);
    });
    let save = h.update(|view, _, cx| view.save_edits(cx));
    h.settle(|view| !view.is_saving());
    assert_eq!(smol::block_on(save), Ok(()));
}

#[gpui::test]
fn a_file_made_read_only_refuses_a_permission_change(cx: &mut TestAppContext) {
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "protect-read-only", &original) else {
        return;
    };
    protecting(&mut h);
    let held = Held::new(&mut h);
    h.update(|view, _, cx| view.write_permissions(false, cx));
    let request = held.write().expect("the permission change");
    let mut permissions = fs::metadata(&h.path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&h.path, permissions).unwrap();
    held.release(request);
    h.settle(|view| !view.is_saving());
    assert_eq!(
        dialog_error(&mut h).as_deref(),
        Some("Read-only PDF · export a copy instead")
    );
    assert_eq!(fs::read(&h.path).unwrap(), original);
    held.end(&mut h);
}

#[gpui::test]
fn the_watcher_reloads_only_when_nothing_would_be_lost(cx: &mut TestAppContext) {
    let original = build_form_test_pdf();
    let Some(mut h) = Harness::open(cx, "watch", &original) else {
        return;
    };
    let tick = |h: &mut Harness| {
        h.cx.executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        h.cx.run_until_parked();
    };
    let generation = |h: &mut Harness| h.read(|view| view.shell.watch.generation());
    let (mut changed, loaded) = (original.clone(), generation(&mut h));
    let mut touch = |h: &Harness| {
        changed.push(b'\n');
        fs::write(&h.path, &changed).unwrap();
    };

    // An open dialog, a running write and an edit in progress all wait.
    protecting(&mut h);
    touch(&h);
    tick(&mut h);
    let held = Held::new(&mut h);
    h.update(|view, _, cx| view.write_permissions(true, cx));
    touch(&h);
    tick(&mut h);
    assert_eq!(generation(&mut h), loaded);
    drop(held.write().expect("the copy"));
    h.settle(|view| !view.is_saving());
    held.end(&mut h);
    let measure = h.update(|view, _, _| {
        view.permission_dialog = None;
        view.session.measure(vec![0], 0.).expect("an idle document")
    });
    touch(&h);
    tick(&mut h);
    assert_eq!(generation(&mut h), loaded);
    let measured = smol::block_on(measure.answer());
    h.update(|view, _, _| {
        let result = view.session.finish_measure(measured);
        assert!(result.is_some_and(|boxes| boxes.is_ok()));
    });
    h.settle(|view| !view.forms.fields().is_empty());
    h.update(|view, window, cx| view.begin_form_edit(0, window, cx));
    h.type_text("typed");
    assert!(h.read(|view| view.forms.has_draft()));
    touch(&h);
    tick(&mut h);
    assert_eq!(generation(&mut h), loaded);

    h.update(|view, window, cx| view.cancel_form(window, cx));
    touch(&h);
    tick(&mut h);
    assert_eq!(generation(&mut h), loaded + 1, "an idle view reloads");
}
