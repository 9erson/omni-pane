//! `Strip PDF Metadata Copy` and `Write Personal Bookmarks to PDF Outlines`
//! (#585). Both rewrite the file on disk through a managed job, so unsaved
//! edits are saved or reverted first. Editing goes through the shared
//! `Edit Metadata` sheet.

use super::*;
use omni_core::jobs::{
    Collision, ConcurrencyClass, Job, JobItemOutcome, JobKind, JobStage, JobState,
};
use omni_core::pdf_metadata::{load_file, strip, write_outlines};

use crate::file_watch::Revision;
use crate::jobs::JobManager;
use crate::metadata_sheet::replace_checked;

const SIGNED: &str = "This PDF is digitally signed. The stripped copy's signature \
    will no longer be valid. The original is not changed.";

fn strip_job(source: PathBuf) -> Job {
    Job::new(
        JobKind::MetadataWrite,
        ConcurrencyClass::CpuBounded,
        format!("Strip metadata of {}", name(&source)),
        vec![source],
        move |ctx, source| {
            ctx.check()?;
            let stripped = strip(&load_file(source)?)?;
            let mut file_name = source.file_stem().unwrap_or_default().to_os_string();
            file_name.push("-stripped.pdf");
            let wanted = source.with_file_name(file_name);
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("stripped.pdf");
            fs::write(&staged, stripped).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::NumberFrom(2))?;
            Ok(())
        },
    )
}

/// A copy of `source` inside `stage` carrying `bookmarks` in its outline.
fn stage_outlines(
    source: &Path,
    bookmarks: &[(u32, String)],
    stage: &JobStage,
) -> Result<PathBuf, String> {
    let (bytes, added) = write_outlines(&load_file(source)?, bookmarks)?;
    if added == 0 {
        return Err("Every bookmark is already in the Table of Contents".into());
    }
    let staged = stage.file("outlined.pdf");
    // Copy first so permissions and extended attributes survive the write.
    fs::copy(source, &staged)
        .and_then(|_| fs::write(&staged, bytes))
        .and_then(|()| fs::File::open(&staged)?.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(staged)
}

fn outline_job(source: PathBuf, bookmarks: Vec<(u32, String)>, copy: bool) -> Job {
    Job::new(
        JobKind::MetadataWrite,
        ConcurrencyClass::CpuBounded,
        format!("Write bookmarks into {}", name(&source)),
        vec![source],
        move |ctx, source| {
            ctx.check()?;
            let revision = Revision::read(source);
            if copy {
                let wanted = omni_core::audio_tags::copy_path(source);
                let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                let staged = stage_outlines(source, &bookmarks, &stage)?;
                revision.check(source)?;
                ctx.publish(&staged, &wanted, Collision::NumberFrom(2))?;
            } else {
                let bytes = replace_checked(source, revision, &|| ctx.check(), |stage| {
                    stage_outlines(source, &bookmarks, stage)
                })?;
                ctx.record(JobItemOutcome::Written {
                    source: source.to_path_buf(),
                    output: source.to_path_buf(),
                    bytes,
                });
            }
            Ok(())
        },
    )
}

impl PdfView {
    /// Why the file on disk can't be rewritten or copied right now.
    fn metadata_blocker(&self) -> Option<&'static str> {
        if self.info.protected || self.session.doc().is_none() {
            Some("Locked PDF · its metadata and outline can't be changed")
        } else if self.is_dirty() || self.session.is_busy() || self.is_saving() {
            Some("Save or revert your edits first")
        } else {
            None
        }
    }

    fn refuse_metadata(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.edit_status = Some(reason.to_owned());
        cx.notify();
    }

    /// #588: not for password prompts, or files that are missing or empty.
    pub(super) fn offers_repair(&self) -> bool {
        self.error
            .as_deref()
            .is_some_and(|reason| reason != ENCRYPTED_REASON)
            && fs::metadata(&self.path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    }

    /// #582: compression reads the file on disk, so it is refused while that
    /// differs from what is on screen.
    pub(super) fn compress_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.info.protected || self.session.doc().is_none() {
            return self.refuse_metadata("Locked PDF · it can't be compressed", cx);
        }
        if self.is_dirty() || self.session.is_busy() || self.is_saving() {
            return self.refuse_metadata("Save or revert your edits first", cx);
        }
        // Deferred: the sheet reads this view as it opens.
        if let Some(run) = self.shell.workspace_run.clone() {
            window.defer(cx, move |window, cx| run(Command::Optimize, window, cx));
        }
    }

    pub(super) fn strip_metadata_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.metadata_blocker() {
            return self.refuse_metadata(reason, cx);
        }
        let path = self.path.clone();
        let signed = cx.background_executor().spawn({
            let path = path.clone();
            async move { load_file(&path).map(|b| omni_core::pdf_keywords::is_signed(&b)) }
        });
        cx.spawn_in(window, async move |weak, cx| {
            match signed.await {
                Ok(false) => {}
                Ok(true) => {
                    let Ok(answer) = cx.update(|window, cx| {
                        window.prompt(
                            PromptLevel::Warning,
                            "Strip a signed PDF?",
                            Some(SIGNED),
                            &["Strip Copy", "Cancel"],
                            cx,
                        )
                    }) else {
                        return;
                    };
                    if !matches!(answer.await, Ok(0)) {
                        return;
                    }
                }
                Err(reason) => {
                    let _ = weak.update(cx, |this, cx| this.refuse_metadata(&reason, cx));
                    return;
                }
            }
            let _ = weak.update(cx, |this, cx| {
                this.run_metadata_job(strip_job(path), "Stripped copy", cx)
            });
        })
        .detach();
    }

    pub(super) fn write_bookmarks_to_outlines(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.metadata_blocker() {
            return self.refuse_metadata(reason, cx);
        }
        let bookmarks: Vec<(u32, String)> = self
            .bookmarks
            .entries()
            .iter()
            .map(|mark| {
                let title = mark.name.clone();
                (
                    mark.page,
                    title.unwrap_or_else(|| format!("Page {}", mark.page + 1)),
                )
            })
            .collect();
        if bookmarks.is_empty() {
            return self.refuse_metadata("No personal bookmarks yet", cx);
        }
        let path = self.path.clone();
        // Illustrator files and localized bundles only ever get a copy.
        let actions: &[&str] = if read_only_source(&path) {
            &["Save Copy", "Cancel"]
        } else {
            &["Save", "Save Copy", "Cancel"]
        };
        let count = actions.len();
        let answer = window.prompt(
            PromptLevel::Info,
            "Write bookmarks to the PDF's Table of Contents?",
            Some("Save adds them to this file. Save Copy keeps it unchanged."),
            actions,
            cx,
        );
        cx.spawn(async move |weak, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            if choice + 1 >= count {
                return;
            }
            let copy = count == 2 || choice == 1;
            let done = if copy {
                "Saved copy"
            } else {
                "Added bookmarks to"
            };
            let _ = weak.update(cx, |this, cx| {
                this.run_metadata_job(outline_job(path, bookmarks, copy), done, cx)
            });
        })
        .detach();
    }

    fn run_metadata_job(&mut self, job: Job, done: &'static str, cx: &mut Context<Self>) {
        let (_, finished) =
            JobManager::global(cx).update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn(async move |weak, cx| {
            let Ok(result) = finished.await else {
                return;
            };
            let output = match result.outputs.first() {
                Some(path) if result.state == JobState::Succeeded => Ok(path.clone()),
                _ => Err(result.first_error.unwrap_or_else(|| "Cancelled".to_owned())),
            };
            let output = crate::import_copy::place_copy(output, cx).await;
            let _ = weak.update(cx, |this, cx| {
                this.edit_status = Some(match output {
                    Ok(path) => format!("{done} · {}", name(&path)),
                    Err(reason) => reason,
                });
                cx.notify();
            });
        })
        .detach();
    }
}
