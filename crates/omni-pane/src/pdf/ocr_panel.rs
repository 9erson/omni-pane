//! The OCR panel: page scope, languages, the bounded review and its actions.
use super::export::Format;
use super::*;
use crate::text_input::SetText as _;
use omni_core::pdf_ocr::{OcrPageMode, language_name};

/// Most recognized pages, and characters of each, the review draws. The
/// exports still carry everything.
const PREVIEW_PAGES: usize = 25;
const PREVIEW_CHARS: usize = 1500;

/// What happens once recognition finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Then {
    #[default]
    Review,
    Save(Format),
}

/// Choices persist while the document stays open.
#[derive(Default)]
pub(super) struct OcrState {
    pub options: ocr::Options,
    pub then: Then,
    pub review: Option<Arc<ocr::Review>>,
    /// Languages Vision reports, or why it cannot.
    supported: Option<Result<Vec<String>, String>>,
    pick_languages: bool,
}

impl PdfView {
    pub(super) fn open_ocr(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.edit_export(Format::Recognize, 1, w, cx);
        if self.export_format != Some(Format::Recognize) {
            return;
        }
        let total = self.page_sizes.len();
        let all = if total > 1 {
            format!("1-{total}")
        } else {
            "1".into()
        };
        self.range_input
            .update(cx, |input, cx| input.set_text(all, w, cx));
        if self.ocr.supported.is_none() {
            let query = cx
                .background_executor()
                .spawn(async { ocr::supported_languages() });
            cx.spawn(async move |weak, cx| {
                let supported = query.await;
                let _ = weak.update(cx, |this, cx| {
                    this.ocr.supported = Some(supported);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub(super) fn follow_ocr_progress(
        &self,
        job: omni_core::jobs::JobId,
        mut pages: futures::channel::mpsc::UnboundedReceiver<(usize, usize)>,
        cx: &mut Context<Self>,
    ) {
        use futures::StreamExt;
        cx.spawn(async move |weak, cx| {
            while let Some((page, total)) = pages.next().await {
                let alive = weak.update(cx, |this, cx| {
                    if this.exporting == Some(job) {
                        this.export_message = Some(format!("Recognizing page {page} of {total}…"));
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Save straight away when that was asked for up front.
    pub(super) fn finish_ocr(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let (Then::Save(format), Some(review)) = (self.ocr.then, &self.ocr.review) {
            let pages = review.pages.clone();
            self.start_export(format, pages, None, w, cx);
        }
    }

    /// Add the reviewed text to the open document: undoable, saved by ⌘S.
    pub(super) fn apply_ocr(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_busy() || self.is_saving() || self.exporting.is_some() {
            return;
        }
        if self.form_busy() || self.forms.has_draft() || self.shape_text_draft {
            self.export_message = Some("Finish the pending form or text edit first".into());
            cx.notify();
            return;
        }
        let Some(review) = self.ocr.review.clone() else {
            return;
        };
        let pages: Vec<_> = review
            .scans
            .iter()
            .map(|scan| (scan.page as usize, scan.spans(review.mode)))
            .collect();
        let indices = pages.iter().map(|&(page, _)| page).collect();
        self.edit_status = None;
        self.apply_page_op(
            omni_core::pdf_edit::PdfEditOp::Stamp { indices },
            PageMutation::OcrLayer(pages),
            false,
            w,
            cx,
        );
        // A refused edit keeps the review and says why.
        self.export_message = Some(match &self.edit_status {
            Some(reason) => reason.clone(),
            None => {
                self.export_format = None;
                "Added the text layer · Undo reverts, ⌘S saves".into()
            }
        });
        cx.notify();
    }

    pub(super) fn ocr_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let row = || div().flex().items_center().gap_1().flex_wrap();
        let choice = |id: gpui::ElementId, label: String, on: bool| {
            crate::ui::labeled_button(id, gpui_component::Size::Small)
                .label(label)
                .when(on, |b| b.primary())
                .toggled(on)
        };
        let mut modes = row().child(gpui::text!("Pages:"));
        for (i, mode) in OcrPageMode::ALL.into_iter().enumerate() {
            modes = modes.child(
                choice(
                    ("pdf-ocr-mode", i).into(),
                    mode.label().into(),
                    self.ocr.options.mode == mode,
                )
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.ocr.options.mode = mode;
                    cx.notify();
                })),
            );
        }
        let chosen = &self.ocr.options.languages;
        let priority = chosen
            .iter()
            .map(|tag| language_name(tag))
            .collect::<Vec<_>>()
            .join(", then ");
        let languages = row()
            .child(gpui::text!("Language:"))
            .child(
                choice(
                    "pdf-ocr-auto".into(),
                    "Auto-Detect".into(),
                    chosen.is_empty(),
                )
                .on_press(cx.listener(|this, _, _, cx| {
                    this.ocr.options.languages.clear();
                    this.ocr.pick_languages = false;
                    cx.notify();
                })),
            )
            .child(
                choice(
                    "pdf-ocr-pick".into(),
                    if priority.is_empty() {
                        "Choose languages…".into()
                    } else {
                        priority
                    },
                    !chosen.is_empty(),
                )
                .on_press(cx.listener(|this, _, _, cx| {
                    this.ocr.pick_languages = !this.ocr.pick_languages;
                    cx.notify();
                })),
            );
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(modes)
            .child(languages);
        if self.ocr.pick_languages {
            panel = panel.child(match &self.ocr.supported {
                None => div().child(gpui::text!("Asking Vision…")),
                Some(Err(reason)) => div().child(gpui::text!(reason.clone())),
                Some(Ok(supported)) => {
                    let mut all = row();
                    for (i, tag) in supported.iter().enumerate() {
                        let place = chosen.iter().position(|t| t == tag);
                        let label = match place {
                            Some(place) => format!("{}. {}", place + 1, language_name(tag)),
                            None => language_name(tag),
                        };
                        let tag = tag.clone();
                        all = all.child(
                            choice(("pdf-ocr-language", i).into(), label, place.is_some())
                                .on_press(cx.listener(move |this, _, _, cx| {
                                    let chosen = &mut this.ocr.options.languages;
                                    match chosen.iter().position(|t| *t == tag) {
                                        Some(at) => {
                                            chosen.remove(at);
                                        }
                                        None => chosen.push(tag.clone()),
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                    all
                }
            });
        }
        let mut after = row().child(gpui::text!("Then:"));
        for (i, (label, then)) in [
            ("Review", Then::Review),
            ("Save Searchable PDF", Then::Save(Format::Searchable)),
            ("Save TXT", Then::Save(Format::OcrText)),
        ]
        .into_iter()
        .enumerate()
        {
            after = after.child(
                choice(
                    ("pdf-ocr-then", i).into(),
                    label.into(),
                    self.ocr.then == then,
                )
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.ocr.then = then;
                    cx.notify();
                })),
            );
        }
        panel.child(after).into_any_element()
    }

    pub(super) fn ocr_review(&self, review: &ocr::Review) -> AnyElement {
        let mut list = div().id("pdf-ocr-review").h(px(148.)).overflow_y_scroll();
        for scan in review.scans.iter().take(PREVIEW_PAGES) {
            let text = scan.text();
            let shown = match text.char_indices().nth(PREVIEW_CHARS) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text,
            };
            list =
                list.child(div().py_1().font_weight(gpui::FontWeight::SEMIBOLD).child(
                    gpui::Text::new(
                        ("ocr-page", scan.page as usize).into(),
                        format!("Page {} · {}", scan.page + 1, scan.summary()).into(),
                    ),
                ))
                .child(gpui::Text::new(
                    ("ocr-text", scan.page as usize).into(),
                    shown.into(),
                ));
        }
        if let Some(more) = review.scans.len().checked_sub(PREVIEW_PAGES + 1) {
            list = list.child(gpui::text!(format!(
                "{} more pages not previewed · saved output has them all",
                more + 1
            )));
        }
        div()
            .child(gpui::text!(review.summary(&self.ocr.options.languages)))
            .child(list)
            .into_any_element()
    }

    pub(super) fn ocr_actions(&self, cx: &mut Context<Self>) -> Vec<Button> {
        let mut buttons: Vec<Button> = [
            ("pdf-ocr-text", "Save TXT", Format::OcrText),
            ("pdf-ocr-md", "Save Markdown", Format::OcrMarkdown),
            ("pdf-ocr-pdf", "Searchable PDF", Format::Searchable),
        ]
        .into_iter()
        .map(|(id, label, format)| {
            crate::ui::labeled_button(id, gpui_component::Size::Small)
                .label(label)
                .on_press(cx.listener(move |this, _, w, cx| {
                    if let Some(review) = &this.ocr.review {
                        let pages = review.pages.clone();
                        this.start_export(format, pages, None, w, cx);
                    }
                }))
        })
        .collect();
        buttons.push(
            crate::ui::labeled_button("pdf-ocr-apply", gpui_component::Size::Small)
                .label("Apply to Document")
                .on_press(cx.listener(|this, _, w, cx| this.apply_ocr(w, cx))),
        );
        buttons
    }
}
