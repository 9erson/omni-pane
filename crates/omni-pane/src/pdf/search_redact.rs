//! Search & Redact (#594): find patterns on every page, review the hits,
//! mark the ticked ones as ordinary redaction regions (#445), and verify
//! that the written file no longer holds them. Matched text stays in viewer
//! memory: it is never logged or stored.
use super::*;
use crate::surface_a11y::OnTick as _;
use gpui_component::{checkbox::Checkbox, input::Escape};
use omni_core::pdf_edit::{PdfEditOp, PdfPageEntry};
use omni_core::pdf_redact::RedactionMark;
use omni_core::pdf_redact_patterns::{
    Builtin, Hit, Leak, MAX_HITS, Matcher, verify_redacted_bytes,
};

/// Progress update streamed from the PDF worker as each page is scanned.
pub(super) enum ScanUpdate {
    Progress {
        hits: Vec<(u32, Hit)>,
        scanned: usize,
        total: usize,
    },
    Done {
        /// Pages without a text layer: scans are never searched.
        blank: usize,
    },
    Error(String),
    Cancelled,
}

pub(super) fn find_in_worker(
    doc: &PdfDocument<'_>,
    matcher: &Matcher,
    cancel: &std::sync::atomic::AtomicBool,
    tx: &futures::channel::mpsc::UnboundedSender<ScanUpdate>,
) {
    let total = usize::from(doc.pages().len());
    let mut blank = 0usize;
    let mut total_hits = 0usize;
    for page in 0..u32::from(doc.pages().len()) {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = tx.unbounded_send(ScanUpdate::Cancelled);
            return;
        }
        let Some(layout) = extract_page_text_in_worker(doc, page) else {
            let _ = tx.unbounded_send(ScanUpdate::Error(format!(
                "Page {} can't be searched completely",
                page + 1
            )));
            return;
        };
        if layout.text.trim().is_empty() {
            blank += 1;
        }
        let page_hits = match matcher.find(&layout) {
            Ok(hits) => hits.into_iter().map(|hit| (page, hit)).collect::<Vec<_>>(),
            Err(reason) => {
                let _ = tx.unbounded_send(ScanUpdate::Error(reason));
                return;
            }
        };
        total_hits += page_hits.len();
        if total_hits > MAX_HITS {
            let _ = tx.unbounded_send(ScanUpdate::Error(
                "Too many matches · narrow the search".into(),
            ));
            return;
        }
        if tx
            .unbounded_send(ScanUpdate::Progress {
                hits: page_hits,
                scanned: page as usize + 1,
                total,
            })
            .is_err()
        {
            return;
        }
    }
    let _ = tx.unbounded_send(ScanUpdate::Done { blank });
}

/// What a confirmed redacted save must prove, and where it reports.
#[derive(Clone, Default)]
pub(super) struct RedactionCheck {
    /// Strings that must be gone.
    pub terms: Vec<String>,
    /// One entry per occurrence the user left on purpose: that many in the
    /// visible text are reported, not refused.
    pub kept: Vec<String>,
    /// Also remove document IDs and other hidden data.
    pub strip: bool,
    pub verdict: Arc<Mutex<Option<String>>>,
}

fn quoted(leaks: &[Leak]) -> String {
    let mut list: Vec<String> = leaks
        .iter()
        .take(3)
        .map(|leak| format!("“{}” in {}", leak.term, leak.place))
        .collect();
    if leaks.len() > 3 {
        list.push(format!("{} more", leaks.len() - 3));
    }
    list.join(", ")
}

impl RedactionCheck {
    /// The bytes to write. Refuses, with nothing written, when a redacted
    /// string survives that the user did not choose to keep.
    pub(super) fn prepare(&self, pdfium: &Pdfium, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
        let bytes = if self.strip {
            omni_core::pdf_metadata::strip(&bytes)?
        } else {
            bytes
        };
        self.audit(pdfium, &bytes)
            .map_err(|reason| format!("{reason} · nothing was written"))?;
        Ok(bytes)
    }

    /// The post-save pass, over what is actually on disk.
    pub(super) fn confirm(&self, pdfium: &Pdfium, path: &Path) -> Result<(), String> {
        let bytes = fs::read(path).map_err(|_| "Cannot re-read the saved PDF".to_owned())?;
        self.audit(pdfium, &bytes)
    }

    fn audit(&self, pdfium: &Pdfium, bytes: &[u8]) -> Result<(), String> {
        if self.terms.is_empty() {
            return Ok(());
        }
        let unreadable = |_| "Cannot verify the redacted PDF".to_owned();
        let doc = pdfium
            .load_pdf_from_byte_slice(bytes, None)
            .map_err(unreadable)?;
        let texts = doc
            .pages()
            .iter()
            .map(|page| page.text().map(|text| text.all()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(unreadable)?;
        let (kept, leaked): (Vec<Leak>, Vec<Leak>) =
            verify_redacted_bytes(bytes, &texts, &self.terms)?
                .into_iter()
                .partition(|leak| leak.left_in_place(&self.kept));
        if !leaked.is_empty() {
            return Err(format!("Redaction check failed: found {}", quoted(&leaked)));
        }
        let verdict = if kept.is_empty() {
            format!(
                "Verified: none of the {} redacted strings remain in text, data or metadata (images are not read)",
                self.terms.len()
            )
        } else {
            format!("Residual matches you left in place: {}", quoted(&kept))
        };
        *self.verdict.lock().unwrap_or_else(|e| e.into_inner()) = Some(verdict);
        Ok(())
    }

    /// `status` followed by the verification result, if one ran.
    pub(super) fn status(&self, status: String) -> String {
        match &*self.verdict.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(verdict) => format!("{status} · {verdict}"),
            None => status,
        }
    }
}

struct Row {
    page: u32,
    hit: Hit,
    ticked: bool,
}

pub(super) struct SearchPanel {
    builtins: [bool; 5],
    pub(super) custom: Entity<InputState>,
    pub(super) regex: bool,
    rows: Vec<Row>,
    /// The page list the hits were found in; an edit makes them stale.
    pages: Vec<PdfPageEntry>,
    searching: bool,
    message: Option<String>,
    /// Answers from an earlier search are dropped.
    request: u64,
    /// Set when a new search replaces this one or when the panel is dropped.
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for SearchPanel {
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Where the text of each queued mark is remembered until it is written.
#[derive(Default)]
pub(super) struct Queued {
    /// One entry per marked hit; a hit across lines has several regions.
    marks: Vec<(Vec<RedactionMark>, String)>,
    unticked: Vec<String>,
}

fn same_region(a: RedactionMark, b: RedactionMark) -> bool {
    // Marks turn with their page.
    (0..4).any(|turns| {
        let (a, b) = (a.rotated(turns).rect, b.rect);
        [a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3]
            .iter()
            .all(|d| d.abs() < 1e-9)
    })
}

fn still_pending(pending: &[PageRedaction], mark: RedactionMark) -> bool {
    pending
        .iter()
        .any(|page| page.marks.iter().any(|&m| same_region(mark, m)))
}

impl Queued {
    /// The check for a save of `pending` marks.
    pub(super) fn check(&self, pending: &[PageRedaction], strip: bool) -> RedactionCheck {
        let is_pending = |marks: &[RedactionMark]| marks.iter().all(|&m| still_pending(pending, m));
        let mut check = RedactionCheck {
            strip,
            ..Default::default()
        };
        for (marks, term) in &self.marks {
            if marks.iter().any(|&m| still_pending(pending, m)) && !check.terms.contains(term) {
                check.terms.push(term.clone());
            }
        }
        // A mark deleted from the sidebar was left in place on purpose too.
        check.kept = self
            .marks
            .iter()
            .filter(|(marks, _)| !is_pending(marks))
            .map(|(_, term)| term)
            .chain(&self.unticked)
            .cloned()
            .collect();
        check
    }
}

impl PdfView {
    pub(super) fn open_search_redact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        self.cancel_redact_tool(cx);
        self.close_search(window, cx);
        let custom =
            cx.new(|cx| InputState::new(window, cx).placeholder("Word, name or expression"));
        cx.subscribe(&custom, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.search_for_redactions(cx);
            }
        })
        .detach();
        custom.update(cx, |input, cx| input.focus(window, cx));
        self.search_panel = Some(SearchPanel {
            builtins: [false; 5],
            custom,
            regex: false,
            rows: Vec::new(),
            pages: Vec::new(),
            searching: false,
            message: None,
            request: 0,
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        cx.notify();
    }

    pub(super) fn close_search_redact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_panel = None;
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    pub(super) fn toggle_redact_pattern(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.search_panel {
            panel.builtins[index] = !panel.builtins[index];
            cx.notify();
        }
    }

    pub(super) fn search_for_redactions(&mut self, cx: &mut Context<Self>) {
        let pages = self.session.pages().to_vec();
        let (Some(panel), Some(doc)) = (&mut self.search_panel, self.session.doc()) else {
            return;
        };
        let builtins: Vec<Builtin> = Builtin::ALL
            .into_iter()
            .zip(panel.builtins)
            .filter_map(|(builtin, on)| on.then_some(builtin))
            .collect();
        let custom = panel.custom.read(cx).value().to_string();
        panel.rows.clear();
        panel.request += 1;
        panel
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        panel.cancel = Arc::clone(&cancel);
        let request = panel.request;
        let matcher = match Matcher::new(&builtins, custom.trim(), panel.regex) {
            Ok(matcher) => matcher,
            Err(reason) => {
                panel.searching = false;
                panel.message = Some(reason);
                cx.notify();
                return;
            }
        };
        let Some(mut updates) = doc.find_redactions(matcher, cancel) else {
            panel.searching = false;
            panel.message = Some(client::ENGINE_STOPPED.to_owned());
            cx.notify();
            return;
        };
        panel.pages = pages;
        panel.searching = true;
        panel.message = None;
        cx.notify();
        cx.spawn(async move |weak, cx| {
            use futures::StreamExt as _;
            let mut finished = false;
            while let Some(first) = updates.next().await {
                let mut batch = vec![first];
                while let Ok(Some(next)) = updates.try_next() {
                    batch.push(next);
                }
                let keep_going = weak
                    .update(cx, |this, cx| {
                        let Some(panel) = &mut this.search_panel else {
                            return false;
                        };
                        if panel.request != request {
                            return false;
                        }
                        for update in batch {
                            match update {
                                ScanUpdate::Progress {
                                    hits,
                                    scanned,
                                    total,
                                } => {
                                    panel.rows.extend(hits.into_iter().map(|(page, hit)| Row {
                                        page,
                                        hit,
                                        ticked: true,
                                    }));
                                    let count = panel.rows.len();
                                    let matches = match count {
                                        0 => "0 matches".to_owned(),
                                        1 => "1 match".to_owned(),
                                        n => format!("{n} matches"),
                                    };
                                    panel.message = Some(format!(
                                        "Scanning page {scanned}/{total} — {matches}…"
                                    ));
                                }
                                ScanUpdate::Done { blank } => {
                                    panel.searching = false;
                                    let mut message = match panel.rows.len() {
                                        0 => "No matches".to_owned(),
                                        1 => "1 match".to_owned(),
                                        n => format!("{n} matches"),
                                    };
                                    if blank > 0 {
                                        message.push_str(&format!(
                                            " · {} without searchable text (scans are not searched)",
                                            match blank {
                                                1 => "1 page".to_owned(),
                                                n => format!("{n} pages"),
                                            }
                                        ));
                                    }
                                    panel.message = Some(message);
                                    finished = true;
                                }
                                ScanUpdate::Error(reason) => {
                                    panel.searching = false;
                                    panel.message = Some(reason);
                                    finished = true;
                                }
                                ScanUpdate::Cancelled => {
                                    panel.searching = false;
                                    finished = true;
                                }
                            }
                        }
                        cx.notify();
                        !finished
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
            if !finished {
                let _ = weak.update(cx, |this, cx| {
                    let Some(panel) = &mut this.search_panel else {
                        return;
                    };
                    if panel.request != request {
                        return;
                    }
                    panel.searching = false;
                    panel.message = Some(client::ENGINE_STOPPED.to_owned());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn tick_redact_hit(&mut self, index: usize, ticked: bool, cx: &mut Context<Self>) {
        if let Some(row) = self
            .search_panel
            .as_mut()
            .and_then(|panel| panel.rows.get_mut(index))
        {
            row.ticked = ticked;
            cx.notify();
        }
    }

    fn tick_all_redact_hits(&mut self, ticked: bool, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.search_panel {
            panel.rows.iter_mut().for_each(|row| row.ticked = ticked);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn redact_hits(&self) -> Option<Vec<(u32, &str)>> {
        let panel = self.search_panel.as_ref().filter(|p| !p.searching)?;
        Some(
            panel
                .rows
                .iter()
                .map(|row| (row.page, row.hit.text.as_str()))
                .collect(),
        )
    }

    /// Queue every ticked hit as one undoable step.
    pub(super) fn mark_redact_hits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_busy() {
            return;
        }
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        let Some(panel) = &mut self.search_panel else {
            return;
        };
        if panel.pages != self.session.pages() {
            panel.rows.clear();
            panel.message = Some("The document changed · search again".into());
            cx.notify();
            return;
        }
        let mut pages = std::collections::BTreeMap::<usize, Vec<RedactionMark>>::new();
        for row in panel.rows.iter().filter(|row| row.ticked) {
            pages
                .entry(row.page as usize)
                .or_default()
                .extend(&row.hit.marks);
        }
        if pages.is_empty() {
            panel.message = Some("Tick at least one match".into());
            cx.notify();
            return;
        }
        let mut steps = Vec::new();
        for (&page, marks) in &pages {
            let signatures = self.signature_list(page);
            let contents = match self.signature_contents_for(&signatures) {
                Ok(contents) => contents,
                Err(reason) => {
                    self.edit_status = Some(reason);
                    cx.notify();
                    return;
                }
            };
            let shapes = self.shape_list(page);
            let overlays = self.overlay_list(page);
            let mut redactions = self.redaction_list(page);
            let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
            for mark in marks {
                if !redactions.contains(mark) {
                    redactions.push(*mark);
                }
            }
            steps.push(PageMutation::Shapes {
                page: page as u32,
                tail,
                overlays_before: overlays.len(),
                shapes,
                signatures,
                contents,
                redactions,
                overlays,
            });
        }
        let Some(mut panel) = self.search_panel.take() else {
            return;
        };
        let started = self.apply_page_op(
            PdfEditOp::AddRedactions {
                pages: pages.into_iter().collect(),
            },
            PageMutation::Batch(steps),
            false,
            window,
            cx,
        );
        if started.is_none() {
            // Refused (too many marks on a page): keep the review open.
            self.search_panel = Some(panel);
            return;
        }
        // This review replaces earlier choices about the same strings, so
        // nothing left in place is counted twice.
        let reviewed = |text: &String| panel.rows.iter().any(|row| row.hit.text == *text);
        let pending = self.pending_redactions();
        let queue = &mut self.redaction_queue;
        queue.unticked.retain(|text| !reviewed(text));
        queue.marks.retain(|(marks, text)| {
            !reviewed(text) || marks.iter().all(|&m| still_pending(&pending, m))
        });
        for row in std::mem::take(&mut panel.rows) {
            let entry = (row.hit.marks, row.hit.text);
            if row.ticked {
                if !queue.marks.contains(&entry) {
                    queue.marks.push(entry);
                }
            } else if !entry.0.iter().all(|&m| still_pending(&pending, m)) {
                // Unticked but already marked is not left in place.
                queue.unticked.push(entry.1);
            }
        }
        self.rail = Some(Rail::Notes);
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    pub(super) fn search_redact_panel(
        &self,
        panel: &SearchPanel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut patterns = div().flex().flex_wrap().gap_2();
        for (i, builtin) in Builtin::ALL.into_iter().enumerate() {
            patterns = patterns.child(
                Checkbox::new(("pdf-redact-pattern", i))
                    .label(builtin.label())
                    .checked(panel.builtins[i])
                    .on_tick(
                        cx.listener(move |this, _: &bool, _, cx| this.toggle_redact_pattern(i, cx)),
                    ),
            );
        }
        let ticked = panel.rows.iter().filter(|row| row.ticked).count();
        let rows = panel.rows.len();
        let list = gpui::uniform_list(
            "pdf-redact-hits",
            rows,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| {
                        let row = this.search_panel.as_ref()?.rows.get(i)?;
                        let label = format!(
                            "p.{}  {}  —  {}",
                            row.page + 1,
                            row.hit
                                .text
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" "),
                            row.hit.context
                        );
                        Some(
                            div().w_full().h(px(24.)).overflow_hidden().child(
                                Checkbox::new(("pdf-redact-hit", i))
                                    .label(label)
                                    .checked(row.ticked)
                                    .on_tick(cx.listener(move |this, ticked: &bool, _, cx| {
                                        this.tick_redact_hit(i, *ticked, cx)
                                    })),
                            ),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h(px(24. * rows.min(8) as f32));
        div()
            .id("pdf-search-redact")
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.close_search_redact(w, cx)))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(gpui::text!("Search & Redact")),
            )
            .child(patterns)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&panel.custom).aria_label("Search text").small()),
                    )
                    .child(
                        Checkbox::new("pdf-redact-regex")
                            .label("Regular expression")
                            .checked(panel.regex)
                            .on_tick(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(panel) = &mut this.search_panel {
                                    panel.regex = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-redact-find", gpui_component::Size::Small)
                            .label(if panel.searching {
                                "Searching…"
                            } else {
                                "Find"
                            })
                            .on_press_unless(
                                panel.searching,
                                cx.listener(|this, _, _, cx| this.search_for_redactions(cx)),
                            ),
                    ),
            )
            .when_some(panel.message.clone(), |el, message| {
                el.child(LiveRegion::new("pdf-redact-message", message))
            })
            .when(rows > 0, |el| el.child(list))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        crate::ui::labeled_button("pdf-redact-mark", gpui_component::Size::Small)
                            .primary()
                            .label(format!("Mark {ticked} for Redaction"))
                            .on_press_unless(
                                ticked == 0 || self.session.is_busy(),
                                cx.listener(|this, _, w, cx| this.mark_redact_hits(w, cx)),
                            ),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-redact-all", gpui_component::Size::Small)
                            .label("Select All")
                            .on_press_unless(
                                ticked == rows,
                                cx.listener(|this, _, _, cx| this.tick_all_redact_hits(true, cx)),
                            ),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-redact-none", gpui_component::Size::Small)
                            .label("Select None")
                            .on_press_unless(
                                ticked == 0,
                                cx.listener(|this, _, _, cx| this.tick_all_redact_hits(false, cx)),
                            ),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-redact-close", gpui_component::Size::Small)
                            .debug_selector(|| "pdf-redact-close".into())
                            .label("Close")
                            .on_press(
                                cx.listener(|this, _, w, cx| this.close_search_redact(w, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "search_redact_tests.rs"]
mod tests;
