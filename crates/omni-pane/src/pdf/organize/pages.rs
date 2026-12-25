//! Thumbnail-rail structural actions (#600): Duplicate, Reverse, Interleave
//! and Extract.

use super::*;
use omni_core::pdf_assembly::file_stamp;
use omni_core::pdf_edit::{PdfEditOp, interleave_order, reversed_order};
use omni_core::pdf_split::{SplitMode, SplitPlan};

pub(in super::super) enum PagesPanel {
    Interleave {
        reverse: bool,
        error: Option<String>,
    },
    Extract {
        per_page: bool,
        folder: bool,
    },
}

impl PdfView {
    pub(in super::super) fn duplicate_pages(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let indices = self.selected_or_current();
        let at = indices.iter().max().map_or(0, |last| last + 1);
        self.apply_page_op(
            PdfEditOp::DuplicatePages {
                indices: indices.clone(),
            },
            PageMutation::Duplicate { indices, at },
            true,
            w,
            cx,
        );
    }

    /// Reverses the rail selection, or everything without one.
    pub(in super::super) fn reverse_pages(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let indices = self.rail_selection.selected();
        let Ok(order) = reversed_order(&indices, self.session.page_count()) else {
            return;
        };
        self.apply_page_op(
            PdfEditOp::ReversePages { indices },
            PageMutation::Arrange {
                order,
                import: None,
            },
            true,
            w,
            cx,
        );
    }

    pub(in super::super) fn open_interleave(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let blocker = self
            .page_edit_blocker()
            .or_else(|| self.redaction_export_blocker());
        self.show_organize(
            blocker,
            |_, _| {
                Organize::Pages(PagesPanel::Interleave {
                    reverse: false,
                    error: None,
                })
            },
            w,
            cx,
        );
    }

    pub(in super::super) fn open_extract(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let blocker = self
            .page_edit_blocker()
            .or_else(|| self.redaction_export_blocker())
            .or_else(|| self.doc.is_none().then_some("Wait for the PDF to load"));
        self.show_organize(
            blocker,
            |_, _| {
                Organize::Pages(PagesPanel::Extract {
                    per_page: false,
                    folder: false,
                })
            },
            w,
            cx,
        );
    }

    fn pick_interleave_file(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose the even pages".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = weak.update_in(cx, |this, w, cx| this.interleave_with(path, w, cx));
            }
        })
        .detach();
    }

    /// Probe the second PDF, then collate it in as one edit.
    pub(super) fn interleave_with(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Organize::Pages(PagesPanel::Interleave { reverse, .. })) = self.organize else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        let sent = self.doc.as_ref().is_some_and(|doc| {
            let path = path.clone();
            doc.worker
                .tx
                .send(WorkerReq::ProbeFile { path, reply })
                .is_ok()
        });
        let generation = self.shell.watch.generation();
        cx.spawn_in(w, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(count) => {
                        let count = count as usize;
                        let order = interleave_order(this.session.page_count(), count, reverse);
                        this.close_organize(w, cx);
                        this.apply_page_op(
                            PdfEditOp::InterleaveFromFile {
                                path: path.clone(),
                                count,
                                reverse,
                            },
                            PageMutation::Arrange {
                                order,
                                import: Some(path),
                            },
                            true,
                            w,
                            cx,
                        );
                    }
                    Err(reason) => {
                        if let Some(Organize::Pages(PagesPanel::Interleave { error, .. })) =
                            &mut this.organize
                        {
                            *error = Some(reason);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Write the selected pages, as edited, through the split publisher.
    pub(super) fn submit_extract(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Organize::Pages(PagesPanel::Extract { per_page, folder })) = self.organize else {
            return;
        };
        if self.page_mutation {
            return;
        }
        // Marks can be added while the panel is open.
        if let Some(reason) = self.redaction_export_blocker() {
            self.close_organize(w, cx);
            self.export_message = Some(reason.into());
            return cx.notify();
        }
        let ranges = self
            .selected_or_current()
            .iter()
            .map(|i| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join(",");
        let plan = SplitPlan {
            mode: SplitMode::Ranges {
                ranges,
                merge: !per_page,
            },
            folder,
        };
        let Some(doc) = &self.doc else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        let _ = doc.worker.tx.send(WorkerReq::Serialize {
            doc_id: doc.id,
            reply,
        });
        let path = self.path.clone();
        let stamp = file_stamp(&path);
        self.close_organize(w, cx);
        self.export_message = Some("Extracting pages".into());
        cx.spawn(async move |weak, cx| {
            let bytes = rx
                .await
                .unwrap_or_else(|_| Err("PDF worker unavailable".into()));
            let _ = weak.update(cx, |this, cx| {
                match bytes.and_then(|bytes| {
                    this.redaction_export_blocker()
                        .map_or(Ok(bytes), |reason| Err(reason.to_owned()))
                }) {
                    Ok(bytes) => {
                        let job = omni_core::pdf_split::job_from_bytes(path, bytes, stamp, plan);
                        crate::jobs::JobManager::global(cx)
                            .update(cx, |jobs, cx| jobs.submit(job, cx));
                    }
                    Err(reason) => {
                        this.export_message = Some(reason);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn pages_body(&self, panel: &PagesPanel, cx: &mut Context<Self>) -> AnyElement {
        let edit = |change: fn(&mut PagesPanel)| {
            move |this: &mut PdfView, _: &mut Context<PdfView>| {
                if let Some(Organize::Pages(panel)) = &mut this.organize {
                    change(panel);
                }
            }
        };
        let body = div().flex().flex_col().gap_2();
        let cancel = crate::ui::labeled_button("pdf-pages-cancel", gpui_component::Size::Small)
            .label("Cancel")
            .on_press(cx.listener(|this, _, w, cx| this.close_organize(w, cx)));
        match panel {
            PagesPanel::Interleave { reverse, error } => body
                .child(heading("Interleave / Collate Pages"))
                .child(gpui::text!(
                    "This PDF holds the odd pages. Choose the PDF with the even pages."
                ))
                .child(row().child(chip(
                    "pdf-interleave-reverse",
                    "Second stack is in reverse order",
                    *reverse,
                    edit(|p| {
                        if let PagesPanel::Interleave { reverse, .. } = p {
                            *reverse = !*reverse;
                        }
                    }),
                    cx,
                )))
                .when_some(error.clone(), |el, reason| el.child(failure(reason, cx)))
                .child(
                    row()
                        .child(
                            crate::ui::labeled_button(
                                "pdf-interleave-choose",
                                gpui_component::Size::Small,
                            )
                            .primary()
                            .label("Choose PDF…")
                            .on_press(
                                cx.listener(|this, _, w, cx| this.pick_interleave_file(w, cx)),
                            ),
                        )
                        .child(cancel),
                )
                .into_any_element(),
            PagesPanel::Extract { per_page, folder } => body
                .child(heading("Extract Selected Pages"))
                .child(gpui::text!(format!(
                    "{} selected",
                    self.selected_or_current().len()
                )))
                .child(
                    row()
                        .child(chip(
                            "pdf-extract-single",
                            "Single PDF",
                            !per_page,
                            edit(|p| {
                                if let PagesPanel::Extract { per_page, .. } = p {
                                    *per_page = false;
                                }
                            }),
                            cx,
                        ))
                        .child(chip(
                            "pdf-extract-each",
                            "One PDF per Page",
                            *per_page,
                            edit(|p| {
                                if let PagesPanel::Extract { per_page, .. } = p {
                                    *per_page = true;
                                }
                            }),
                            cx,
                        ))
                        .child(chip(
                            "pdf-extract-folder",
                            "Put files in a new folder",
                            *folder,
                            edit(|p| {
                                if let PagesPanel::Extract { folder, .. } = p {
                                    *folder = !*folder;
                                }
                            }),
                            cx,
                        )),
                )
                .child(
                    row()
                        .child(
                            crate::ui::labeled_button(
                                "pdf-extract-run",
                                gpui_component::Size::Small,
                            )
                            .primary()
                            .label("Extract")
                            .on_press(cx.listener(|this, _, w, cx| this.submit_extract(w, cx))),
                        )
                        .child(cancel),
                )
                .into_any_element(),
        }
    }
}
