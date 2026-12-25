//! `Repair PDF…` (#588): `omni_core::pdf_repair` first, pdfium's lenient
//! reader as a second stage, and every candidate reopened by pdfium before
//! anything is published. The original is only read.

use std::sync::{Arc, Mutex};

use super::*;
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage, JobState};
use omni_core::pdf_repair::{self, RepairError, UNRECOVERABLE};

use crate::Workspace;
use crate::jobs::JobManager;

/// Pages in `bytes`, provided pdfium opens it and loads every one.
pub(super) fn verified_pages(pdfium: &Pdfium, bytes: &[u8]) -> Option<usize> {
    let doc = pdfium.load_pdf_from_byte_slice(bytes, None).ok()?;
    let pages = doc.pages();
    let count = pages.len();
    (count > 0 && (0..count).all(|index| pages.get(index).is_ok())).then_some(usize::from(count))
}

/// Whatever pages pdfium can read, copied into a fresh document.
fn salvage(pdfium: &Pdfium, bytes: &[u8]) -> Option<Vec<u8>> {
    let source = pdfium.load_pdf_from_byte_slice(bytes, None).ok()?;
    let mut copy = pdfium.create_new_pdf().ok()?;
    for index in 0..source.pages().len() {
        let at = copy.pages().len();
        // A page that cannot be copied is left out.
        let _ = copy.pages_mut().copy_page_from_document(&source, index, at);
    }
    copy.save_to_bytes().ok()
}

/// The repaired bytes and what to say about them.
pub(super) fn recover(input: Vec<u8>) -> Result<(Vec<u8>, String), String> {
    let core = match pdf_repair::repair(&input) {
        Err(RepairError::Encrypted) => return Err(pdf_repair::ENCRYPTED.into()),
        other => other.ok(),
    };
    super::thumbs::on_engine(move |pdfium| {
        let core = core.filter(|c| verified_pages(pdfium, &c.bytes) == Some(c.pages));
        let lenient = salvage(pdfium, &input)
            .and_then(|bytes| Some((verified_pages(pdfium, &bytes)?, bytes)))
            .filter(|(pages, _)| core.as_ref().is_none_or(|c| *pages > c.pages));
        if let Some((pages, bytes)) = lenient {
            let claimed = core.map_or(0, |c| c.expected);
            let expected = claimed.max(pdf_repair::page_evidence(&input)).max(pages);
            return Ok((bytes, pdf_repair::summary(pages, expected, true)));
        }
        let done = core.ok_or(UNRECOVERABLE)?;
        let message = pdf_repair::summary(done.pages, done.expected, done.lost);
        Ok((done.bytes, message))
    })
}

fn repair_job(source: PathBuf, report: Arc<Mutex<String>>) -> Job {
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        format!("Repair {}", name(&source)),
        vec![source],
        move |ctx, source| {
            ctx.check()?;
            ctx.step("Recovering pages");
            let (bytes, message) = recover(omni_core::pdf_compress::load_file(source)?)?;
            ctx.check()?;
            let mut file_name = source.file_stem().unwrap_or_default().to_os_string();
            file_name.push("-repaired.pdf");
            let wanted = source.with_file_name(file_name);
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("repaired.pdf");
            fs::write(&staged, bytes).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
            ctx.completion_message(message.clone());
            *report.lock().unwrap_or_else(|e| e.into_inner()) = message;
            Ok(())
        },
    )
}

impl Workspace {
    /// Repair the menu's target, else the active tab's file, and offer to open
    /// the copy.
    pub(crate) fn repair_pdf(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = match explicit {
            Some(targets) => targets.into_iter().next(),
            None => self.path(self.state.current()).cloned(),
        };
        let Some(path) = path.filter(|p| p.is_file()) else {
            return self.report_toast("Select a saved PDF first", cx);
        };
        let report = Arc::new(Mutex::new(String::new()));
        let job = repair_job(path, report.clone());
        let (_, finished) =
            JobManager::global(cx).update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(result) = finished.await else {
                return;
            };
            let output = match result.outputs.first() {
                Some(path) if result.state == JobState::Succeeded => Ok(path.clone()),
                _ => Err(result.first_error.unwrap_or_else(|| "Cancelled".to_owned())),
            };
            let output = crate::import_copy::place_copy(output, cx).await;
            let output = match output {
                Ok(output) => output,
                Err(reason) => {
                    let _ = weak.update(cx, |ws, cx| ws.report_failure(&reason, cx));
                    return;
                }
            };
            let message = report.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Ok(answer) = cx.update(|window, cx| {
                window.prompt(
                    PromptLevel::Info,
                    &format!("Saved {}", name(&output)),
                    Some(&message),
                    &["Open Repaired Copy", "Not Now"],
                    cx,
                )
            }) else {
                return;
            };
            if matches!(answer.await, Ok(0)) {
                let _ =
                    weak.update_in(cx, |ws, window, cx| ws.open_path(output, false, window, cx));
            }
        })
        .detach();
    }
}
