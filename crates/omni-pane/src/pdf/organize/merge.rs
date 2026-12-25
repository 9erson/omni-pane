//! The Merge PDFs panel (#592), from the viewer or an Explorer selection.

use super::*;
use omni_core::pdf_merge::{MergeInput, MergePlan};
use omni_core::pdf_normalize::{PAGE_SIZES, PageSize};

pub(in super::super) struct MergeRow {
    pub(super) input: MergeInput,
    pub(super) range: Entity<InputState>,
    /// Page count, or why the file can't be merged; `None` while probed.
    pub(super) pages: Option<Result<u32, String>>,
    key: u64,
}

pub(in super::super) struct MergePanel {
    pub(super) rows: Vec<MergeRow>,
    pub(super) wrap: bool,
    pub(super) size: Option<PageSize>,
    pub(super) error: Option<String>,
    next_key: u64,
}

impl MergePanel {
    pub(super) fn plan(&self, cx: &App) -> Result<MergePlan, String> {
        if self.rows.len() < 2 {
            return Err("Add at least one more PDF".into());
        }
        let inputs = self
            .rows
            .iter()
            .map(|row| {
                let mut input = row.input.clone();
                input.range = row.range.read(cx).value().to_string();
                let file = name(&input.path);
                match &row.pages {
                    None => return Err(format!("Still reading {file}")),
                    Some(Err(reason)) => return Err(format!("Remove {file}: {reason}")),
                    Some(Ok(total)) => input
                        .pages(*total as usize)
                        .map_err(|e| format!("{file}: {e}"))?,
                };
                Ok(input)
            })
            .collect::<Result<_, _>>()?;
        Ok(MergePlan {
            inputs,
            wrap: self.wrap,
            size: self.size,
        })
    }

    /// Move row `from` one place up or down.
    pub(super) fn shift(&mut self, from: usize, down: bool) {
        let to = if down { from + 1 } else { from.wrapping_sub(1) };
        if from < self.rows.len() && to < self.rows.len() {
            self.rows.swap(from, to);
        }
    }
}

impl PdfView {
    /// Open the panel over this file followed by `others`.
    pub(in super::super) fn open_merge(
        &mut self,
        others: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocker = self.organize_blocker();
        self.show_organize(
            blocker,
            |_, _| {
                Organize::Merge(MergePanel {
                    rows: Vec::new(),
                    wrap: true,
                    size: None,
                    error: None,
                    next_key: 0,
                })
            },
            w,
            cx,
        );
        if matches!(self.organize, Some(Organize::Merge(_))) {
            let mut paths = vec![self.path.clone()];
            paths.extend(others);
            self.add_merge_files(paths, w, cx);
        }
    }

    pub(super) fn add_merge_files(
        &mut self,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in paths {
            let range = cx.new(|cx| InputState::new(w, cx).placeholder("All pages"));
            let Some(Organize::Merge(panel)) = &mut self.organize else {
                return;
            };
            let key = panel.next_key;
            panel.next_key += 1;
            panel.error = None;
            panel.rows.push(MergeRow {
                input: MergeInput::new(path.clone()),
                range,
                pages: None,
                key,
            });
            self.probe_merge_row(key, path, cx);
        }
        cx.notify();
    }

    /// Refuse locked, corrupt and empty files before anything is merged.
    fn probe_merge_row(&mut self, key: u64, path: PathBuf, cx: &mut Context<Self>) {
        let (reply, rx) = oneshot::channel();
        let sent = self.doc.as_ref().is_some_and(|doc| {
            doc.worker
                .tx
                .send(WorkerReq::ProbeFile { path, reply })
                .is_ok()
        });
        cx.spawn(async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update(cx, |this, cx| {
                if let Some(Organize::Merge(panel)) = &mut this.organize
                    && let Some(row) = panel.rows.iter_mut().find(|row| row.key == key)
                {
                    row.pages = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn pick_merge_files(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add PDFs".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, w, cx| this.add_merge_files(paths, w, cx));
        })
        .detach();
    }

    pub(super) fn submit_merge(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dirty = self.is_dirty();
        let Some(Organize::Merge(panel)) = &mut self.organize else {
            return;
        };
        let plan = match dirty {
            true => Err("Save or revert this PDF's edits first".into()),
            false => panel.plan(cx),
        };
        match plan {
            Ok(plan) => {
                let count = plan.inputs.len();
                let job = omni_core::pdf_merge::job(plan);
                crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.submit(job, cx));
                self.close_organize(w, cx);
                self.export_message = Some(format!("Merging {count} PDFs"));
            }
            Err(reason) => panel.error = Some(reason),
        }
        cx.notify();
    }

    fn edit_merge(&mut self, edit: impl FnOnce(&mut MergePanel), cx: &mut Context<Self>) {
        if let Some(Organize::Merge(panel)) = &mut self.organize {
            edit(panel);
            panel.error = None;
            cx.notify();
        }
    }

    fn merge_row(&self, i: usize, row: &MergeRow, cx: &mut Context<Self>) -> AnyElement {
        let status = match &row.pages {
            None => "Reading…".to_owned(),
            Some(Ok(n)) => format!("{n} pages"),
            Some(Err(reason)) => reason.clone(),
        };
        let file = name(&row.input.path);
        let button = |id: &'static str, label: &'static str, action: &str| {
            crate::ui::labeled_button((id, row.key as usize), gpui_component::Size::Small)
                .label(label)
                .accessibility_label(format!("{action} {file}"))
        };
        self::row()
            .capture_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if event.keystroke.modifiers.alt && matches!(key, "up" | "down") {
                    this.edit_merge(|p| p.shift(i, key == "down"), cx);
                    cx.stop_propagation();
                }
            }))
            .child(gpui::Text::new(
                ("pdf-merge-file", row.key as usize).into(),
                format!("{}. {file}", i + 1).into(),
            ))
            .child(LiveRegion::new(
                ("pdf-merge-status", row.key as usize),
                status,
            ))
            .child(
                div().w(px(130.)).child(
                    Input::new(&row.range)
                        .aria_label(format!("Pages of {file}"))
                        .small(),
                ),
            )
            .child(button("pdf-merge-up", "↑", "Move up").on_press(
                cx.listener(move |this, _, _, cx| this.edit_merge(|p| p.shift(i, false), cx)),
            ))
            .child(button("pdf-merge-down", "↓", "Move down").on_press(
                cx.listener(move |this, _, _, cx| this.edit_merge(|p| p.shift(i, true), cx)),
            ))
            .child(
                button("pdf-merge-remove", "Remove", "Remove").on_press(cx.listener(
                    move |this, _, _, cx| {
                        this.edit_merge(
                            |p| {
                                p.rows.remove(i);
                            },
                            cx,
                        )
                    },
                )),
            )
            .into_any_element()
    }

    pub(super) fn merge_body(&self, panel: &MergePanel, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap_2().child(heading("Merge PDFs"));
        for (i, entry) in panel.rows.iter().enumerate() {
            body = body.child(self.merge_row(i, entry, cx));
        }
        let mut sizes = row().child(gpui::text!("Page size")).child(chip(
            "pdf-merge-keep",
            "Keep Original",
            panel.size.is_none(),
            |this, cx| this.edit_merge(|p| p.size = None, cx),
            cx,
        ));
        for (i, (size, label)) in PAGE_SIZES.into_iter().enumerate() {
            sizes = sizes.child(chip(
                ("pdf-merge-size", i),
                label,
                panel.size == Some(size),
                move |this, cx| this.edit_merge(|p| p.size = Some(size), cx),
                cx,
            ));
        }
        body.child(sizes)
            .child(row().child(chip(
                "pdf-merge-wrap",
                "Bookmark each file",
                panel.wrap,
                |this, cx| this.edit_merge(|p| p.wrap = !p.wrap, cx),
                cx,
            )))
            .child(gpui::text!(
                "Option-↑/↓ moves the file whose range is focused. Forms and tags are lost."
            ))
            .when_some(panel.error.clone(), |el, reason| {
                el.child(failure(reason, cx))
            })
            .child(
                row()
                    .child(
                        crate::ui::labeled_button("pdf-merge-add", gpui_component::Size::Small)
                            .label("Add PDFs…")
                            .on_press(cx.listener(|this, _, w, cx| this.pick_merge_files(w, cx))),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-merge-run", gpui_component::Size::Small)
                            .primary()
                            .label("Merge")
                            .on_press(cx.listener(|this, _, w, cx| this.submit_merge(w, cx))),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-merge-cancel", gpui_component::Size::Small)
                            .label("Cancel")
                            .on_press(cx.listener(|this, _, w, cx| this.close_organize(w, cx))),
                    ),
            )
            .into_any_element()
    }

    /// `Merge Selected PDFs…`: opens once the first file has loaded.
    pub(crate) fn merge_batch(&mut self, others: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.organize = None;
        self.pending_merge = Some(others);
        cx.notify();
    }

    /// Called on every render.
    pub(in super::super) fn sync_organize(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.doc.is_none() && self.error.is_none() {
            return;
        }
        if let Some(others) = self.pending_merge.take() {
            self.open_merge(others, w, cx);
        }
    }
}

impl crate::Workspace {
    /// Open the first PDF with the Merge panel over the whole selection.
    pub(crate) fn merge_pdfs(
        &mut self,
        mut paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !omni_core::pdf_merge::selection_applicable(&paths) {
            return;
        }
        let first = paths.remove(0);
        self.open_path(first, false, w, cx);
        if let Some(crate::tab_view::TabView::Pdf(view)) = self.active_view() {
            view.clone()
                .update(cx, |view, cx| view.merge_batch(paths, cx));
        }
    }
}
