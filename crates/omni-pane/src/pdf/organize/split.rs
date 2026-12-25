//! The Split PDF panel (#586).

use super::*;
use omni_core::pdf_assembly::{FileStamp, file_stamp};
use omni_core::pdf_split::{SplitMode, SplitPlan, parse_ranges, parse_size};

const MODES: [(&str, &str); 5] = [
    (
        "Ranges",
        "Page ranges, one PDF each (e.g. 1-4, 10-15, 22-30)",
    ),
    ("Every N", "Pages per file"),
    ("Burst", "One PDF per page"),
    ("Size", "Largest file size (e.g. 10 MB or 500 KB)"),
    ("Bookmarks", "One PDF per top-level bookmark"),
];

pub(in super::super) struct SplitPanel {
    pub(super) mode: usize,
    pub(super) value: Entity<InputState>,
    pub(super) merge: bool,
    pub(super) folder: bool,
    /// The file as it was when the panel opened.
    stamp: FileStamp,
    /// Whether the file has outline entries to split at; `None` while read.
    pub(super) bookmarks: Option<bool>,
    error: Option<String>,
}

impl SplitPanel {
    fn plan(&self, total: usize, cx: &App) -> Result<SplitPlan, String> {
        let value = self.value.read(cx).value().trim().to_string();
        let mode = match self.mode {
            0 => {
                parse_ranges(&value, total)?;
                SplitMode::Ranges {
                    ranges: value,
                    merge: self.merge,
                }
            }
            1 => SplitMode::Every(
                value
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or("Enter a number of pages")?,
            ),
            2 => SplitMode::Burst,
            3 => SplitMode::MaxBytes(parse_size(&value)?),
            _ => SplitMode::Bookmarks,
        };
        Ok(SplitPlan {
            mode,
            folder: self.folder,
        })
    }
}

impl PdfView {
    pub(in super::super) fn open_split(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let blocker = self.organize_blocker();
        let stamp = file_stamp(&self.path);
        let range = format!("1-{}", self.page_sizes.len());
        self.show_organize(
            blocker,
            move |w, cx| {
                let value = cx.new(|cx| InputState::new(w, cx).default_value(range));
                Organize::Split(SplitPanel {
                    mode: 0,
                    value,
                    merge: false,
                    folder: false,
                    stamp,
                    bookmarks: None,
                    error: None,
                })
            },
            w,
            cx,
        );
        if matches!(self.organize, Some(Organize::Split(_))) {
            self.probe_bookmarks(cx);
        }
    }

    fn probe_bookmarks(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let found = cx.background_spawn(async move {
            let bytes = omni_core::pdf_compress::load_file(&path)?;
            let source = omni_core::pdf_assembly::Source::load(&bytes)?;
            Ok::<_, String>(source.outline().iter().any(|b| b.page.is_some()))
        });
        cx.spawn(async move |weak, cx| {
            let found = found.await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(Organize::Split(panel)) = &mut this.organize {
                    // An unreadable file is explained by the job itself.
                    panel.bookmarks = found.ok();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Queue the split; the panel stays open to explain a bad entry.
    pub(super) fn submit_split(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let total = self.page_sizes.len();
        let dirty = self.is_dirty();
        let Some(Organize::Split(panel)) = &mut self.organize else {
            return;
        };
        let plan = match panel.plan(total, cx) {
            _ if dirty => Err("Save or revert this PDF's edits first".into()),
            Ok(plan) if plan.mode == SplitMode::Bookmarks && panel.bookmarks == Some(false) => {
                Err(omni_core::pdf_split::NO_BOOKMARKS.into())
            }
            plan => plan,
        };
        match plan {
            Ok(plan) => {
                let job = omni_core::pdf_split::job(self.path.clone(), panel.stamp, plan);
                crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.submit(job, cx));
                self.close_organize(w, cx);
                self.export_message = Some("Splitting PDF".into());
            }
            Err(reason) => panel.error = Some(reason),
        }
        cx.notify();
    }

    pub(super) fn split_body(&self, panel: &SplitPanel, cx: &mut Context<Self>) -> AnyElement {
        let mut modes = row();
        for (i, (label, _)) in MODES.iter().enumerate() {
            modes = modes.child(chip(
                ("pdf-split-mode", i),
                label,
                panel.mode == i,
                move |this, cx| {
                    let Some(Organize::Split(panel)) = &mut this.organize else {
                        return;
                    };
                    panel.mode = i;
                    panel.error = None;
                    cx.notify();
                },
                cx,
            ));
        }
        let takes_value = matches!(panel.mode, 0 | 1 | 3);
        let toggle = |id: &'static str,
                      label: &'static str,
                      on: bool,
                      flip: fn(&mut SplitPanel),
                      cx: &mut Context<Self>| {
            chip(
                id,
                label,
                on,
                move |this, _| {
                    if let Some(Organize::Split(panel)) = &mut this.organize {
                        flip(panel);
                    }
                },
                cx,
            )
        };
        let options = row()
            .when(panel.mode == 0, |el| {
                el.child(toggle(
                    "pdf-split-merge",
                    "Merge all ranges into one PDF",
                    panel.merge,
                    |p| p.merge = !p.merge,
                    cx,
                ))
            })
            .child(toggle(
                "pdf-split-folder",
                "Put files in a new folder",
                panel.folder,
                |p| p.folder = !p.folder,
                cx,
            ));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Split PDF"))
            .child(modes)
            .child(gpui::text!(MODES[panel.mode].1))
            .when(panel.mode == 4 && panel.bookmarks == Some(false), |el| {
                el.child(gpui::text!(omni_core::pdf_split::NO_BOOKMARKS))
            })
            .when(takes_value, |el| {
                let name = MODES[panel.mode].0;
                el.child(Input::new(&panel.value).aria_label(name).small())
            })
            .child(options)
            .child(gpui::text!(
                "Bookmarks are kept. Forms and tags are not carried over."
            ))
            .when_some(panel.error.clone(), |el, reason| {
                el.child(failure(reason, cx))
            })
            .child(
                row()
                    .child(
                        crate::ui::labeled_button("pdf-split-run", gpui_component::Size::Small)
                            .primary()
                            .label("Split")
                            .on_press(cx.listener(|this, _, w, cx| this.submit_split(w, cx))),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-split-cancel", gpui_component::Size::Small)
                            .label("Cancel")
                            .on_press(cx.listener(|this, _, w, cx| this.close_organize(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
