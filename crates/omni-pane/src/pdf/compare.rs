//! The read-only Compare PDF tab (#599): document A against document B, one
//! aligned page pair per row, so both sides scroll together. Pages, text and
//! rasters come from the shared PDFium worker, one request per page, so
//! closing the tab stops the work between pages.

use super::*;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::viewer_commands::{CompareCommand, ViewerCommand};
use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry, ViewerShell, fill_popup_menu};
use gpui::ScrollHandle;
use gpui_component::menu::ContextMenuExt;
use omni_core::Resource;
use omni_core::jobs::{Collision, JobStage, publish_no_clobber};
use omni_core::pdf_compare::{self, Change, ChangeKind, MAX_PAGES, ReportFormat, TextComparison};
use omni_core::pdf_selection::{PageTextLayout, SelectionRect};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::collections::HashSet;

const RAIL_WIDTH: f32 = 250.;
const GAP: f32 = 12.;
/// Rows past this are reachable only through Next/Previous Change.
const LISTED_CHANGES: usize = 1000;

struct Loaded {
    handle: PdfDocHandle,
    sizes: Vec<(f64, f64)>,
    text: Arc<Vec<PageTextLayout>>,
}

enum SideState {
    Loading,
    /// Needs the open password; `true` after a rejected one.
    Locked(bool),
    Failed(String),
    Ready(Loaded),
}

struct Side {
    path: PathBuf,
    state: SideState,
    password: Entity<InputState>,
    task: Option<Task<()>>,
    rasters: HashMap<usize, (u32, Arc<RenderImage>)>,
    pending: HashSet<usize>,
}

pub(crate) struct CompareView {
    shell: ViewerShell,
    sides: [Side; 2],
    result: Option<Arc<TextComparison>>,
    diffing: Option<Task<()>>,
    current: Option<usize>,
    zoom: f32,
    rail: bool,
    scroll: ScrollHandle,
    /// The viewport width the last layout used.
    laid_out: f32,
    status: Option<String>,
}

/// What a pair of pages is laid out as, in screen pixels.
struct Row {
    top: f32,
    height: f32,
    sizes: [Option<(f32, f32)>; 2],
}

fn side_name(side: usize) -> &'static str {
    ["A", "B"][side]
}

impl CompareView {
    pub(crate) fn new(
        a: PathBuf,
        b: PathBuf,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            for side in &mut this.sides {
                for (_, (_, image)) in side.rasters.drain() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        let shell = ViewerShell::new(&a, run, cx);
        let mut side = |path: PathBuf, cx: &mut Context<Self>| {
            let password = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Document password")
            });
            Side {
                path,
                state: SideState::Loading,
                password,
                task: None,
                rasters: HashMap::new(),
                pending: HashSet::new(),
            }
        };
        let sides = [side(a, cx), side(b, cx)];
        for (index, side) in sides.iter().enumerate() {
            cx.subscribe_in(&side.password, window, move |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.unlock(index, window, cx);
                }
            })
            .detach();
        }
        let mut this = Self {
            shell,
            sides,
            result: None,
            diffing: None,
            current: None,
            zoom: 1.,
            rail: true,
            scroll: ScrollHandle::new(),
            laid_out: 0.,
            status: None,
        };
        this.load(0, None, cx);
        this.load(1, None, cx);
        this
    }

    fn load(&mut self, side: usize, password: Option<String>, cx: &mut Context<Self>) {
        let retried = password.is_some();
        let path = self.sides[side].path.clone();
        self.sides[side].state = SideState::Loading;
        self.result = None;
        self.current = None;
        self.sides[side].task = Some(cx.spawn(async move |this, cx| {
            let state = match read(path, password).await {
                Ok(loaded) => SideState::Ready(loaded),
                Err(reason) if reason == ENCRYPTED_REASON => SideState::Locked(retried),
                Err(reason) => SideState::Failed(reason),
            };
            let _ = this.update(cx, |this, cx| {
                this.sides[side].state = state;
                this.diff(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn unlock(&mut self, side: usize, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.sides[side].password.clone();
        let password = input.read(cx).value().to_string();
        input.update(cx, |input, cx| input.set_value("", window, cx));
        if !password.is_empty() {
            self.load(side, Some(password), cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        for side in 0..2 {
            for (_, (_, image)) in self.sides[side].rasters.drain() {
                cx.drop_image(image, None);
            }
            self.sides[side].pending.clear();
            self.load(side, None, cx);
        }
    }

    fn loaded(&self, side: usize) -> Option<&Loaded> {
        match &self.sides[side].state {
            SideState::Ready(loaded) => Some(loaded),
            _ => None,
        }
    }

    /// Compare once both sides are in.
    fn diff(&mut self, cx: &mut Context<Self>) {
        let (Some(a), Some(b)) = (self.loaded(0), self.loaded(1)) else {
            return;
        };
        let (a, b) = (a.text.clone(), b.text.clone());
        let work = cx
            .background_executor()
            .spawn(async move { pdf_compare::compare_text(&a, &b) });
        self.diffing = Some(cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                this.result = Some(Arc::new(found));
                cx.notify();
            });
        }));
    }

    fn rows(&self, width: f32) -> Vec<Row> {
        let Some(result) = &self.result else {
            return Vec::new();
        };
        let sizes = [0, 1].map(|side| self.loaded(side).map(|l| l.sizes.as_slice()));
        let widest = sizes
            .iter()
            .flatten()
            .flat_map(|s| s.iter().map(|&(w, _)| w))
            .fold(1.0_f64, f64::max) as f32;
        let scale = ((width - 3. * GAP) / 2. / widest).max(0.05) * self.zoom;
        let mut top = GAP;
        result
            .pairs
            .iter()
            .map(|pair| {
                let sizes = [(0, pair.a), (1, pair.b)].map(|(side, page)| {
                    let &(w, h) = sizes[side]?.get(page?)?;
                    Some((w as f32 * scale, h as f32 * scale))
                });
                let height = sizes.iter().flatten().map(|s| s.1).fold(40., f32::max);
                let row = Row { top, height, sizes };
                top += height + GAP;
                row
            })
            .collect()
    }

    fn viewport(&self) -> (f32, f32) {
        let size = self.scroll.bounds().size;
        let width = f32::from(size.width);
        let height = f32::from(size.height);
        (
            if width > 0. { width } else { 800. },
            if height > 0. { height } else { 600. },
        )
    }

    /// Select change `index` and bring it into view on both sides.
    fn jump(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(change) = self.result.as_ref().and_then(|r| r.changes.get(index)) else {
            return;
        };
        let (width, height) = self.viewport();
        let rows = self.rows(width);
        let Some(row) = rows.get(change.pair) else {
            return;
        };
        let (side, rect) = match (change.rects_b.first(), change.rects_a.first()) {
            (Some(rect), _) => (1, Some(*rect)),
            (None, rect) => (0, rect.copied()),
        };
        let within = rect
            .zip(row.sizes[side])
            .map_or(0., |(rect, size)| rect.y * size.1);
        let y = (row.top + within - height / 3.).max(0.);
        self.current = Some(index);
        self.scroll
            .set_offset(point(self.scroll.offset().x, px(-y)));
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let total = self.result.as_ref().map_or(0, |r| r.changes.len());
        if total == 0 {
            return;
        }
        let next = match self.current {
            None if forward => 0,
            None => total - 1,
            Some(i) if forward => (i + 1) % total,
            Some(i) => (i + total - 1) % total,
        };
        self.jump(next, cx);
    }

    fn report(&self, format: ReportFormat) -> Option<String> {
        let result = self.result.as_ref()?;
        Some(pdf_compare::report(
            &name(&self.sides[0].path),
            &name(&self.sides[1].path),
            result,
            format,
        ))
    }

    /// Write the report to `wanted`; an existing file is never replaced.
    pub(crate) fn export_to(&mut self, wanted: PathBuf, cx: &mut Context<Self>) {
        let Some(report) = self.report(ReportFormat::from_path(&wanted)) else {
            return;
        };
        let write = cx.background_executor().spawn(async move {
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("report");
            std::fs::write(&staged, report).map_err(|e| e.to_string())?;
            publish_no_clobber(&staged, &wanted, Collision::Refuse).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match result {
                    Ok(path) => format!("Saved report · {}", name(&path)),
                    Err(reason) => format!("Report not saved · {reason}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn export_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.result.is_none() {
            self.status = Some("Nothing to report until both documents are compared".into());
            cx.notify();
            return;
        }
        let stem = |side: usize| {
            self.sides[side]
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let suggested = format!("{}-vs-{}-comparison.md", stem(0), stem(1));
        let directory = self.sides[0]
            .path
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let answer = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(wanted))) = answer.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.export_to(wanted, cx));
        })
        .detach();
    }

    fn apply(&mut self, command: CompareCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            CompareCommand::NextChange => self.step(true, cx),
            CompareCommand::PreviousChange => self.step(false, cx),
            CompareCommand::ToggleChanges => self.rail = !self.rail,
            CompareCommand::ExportReport => self.export_report(window, cx),
            CompareCommand::ZoomIn => self.zoom = (self.zoom * 1.25).min(4.),
            CompareCommand::ZoomOut => self.zoom = (self.zoom / 1.25).max(0.25),
            CompareCommand::ZoomFit => self.zoom = 1.,
            CompareCommand::Reload => self.reload(cx),
        }
        cx.notify();
    }

    fn menu_rows(&self) -> Vec<ViewerMenuEntry> {
        ViewerMenuBuilder::registry(|command| {
            matches!(command, Command::Viewer(ViewerCommand::Compare(_)))
        })
        .build()
    }

    /// Ask the worker for page `page` of `side` at `width` pixels.
    fn want_raster(&mut self, side: usize, page: usize, width: u32, cx: &mut Context<Self>) {
        if self.sides[side]
            .rasters
            .get(&page)
            .is_some_and(|(have, _)| *have == width)
        {
            return;
        }
        let Some(loaded) = self.loaded(side) else {
            return;
        };
        let Some(&(w, h)) = loaded.sizes.get(page) else {
            return;
        };
        let height = (f64::from(width) * h / w.max(1.)).round().max(1.) as u32;
        let (reply, answer) = oneshot::channel();
        let request = WorkerReq::Raster {
            doc_id: loaded.handle.id,
            page_index: page as u32,
            pixel_w: width,
            pixel_h: height,
            expected_gen: 0,
            active_gen: Arc::new(AtomicU64::new(0)),
            reply,
        };
        if loaded.handle.tx.send(request).is_err() || !self.sides[side].pending.insert(page) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let bitmap = answer.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                let side = &mut this.sides[side];
                side.pending.remove(&page);
                if let Some(image) = bitmap.and_then(PdfView::bitmap_to_render_image)
                    && let Some((_, old)) = side.rasters.insert(page, (width, image))
                {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Why a side cannot be shown, with the way to fix it.
    fn side_notice(&self, side: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        let this = &self.sides[side];
        let title = format!("{} · {}", side_name(side), name(&this.path));
        let body = div().flex().flex_col().gap_1().child(title);
        let body = match &this.state {
            SideState::Ready(_) => return None,
            SideState::Loading => body.child(div().text_color(muted).child("Reading…")),
            SideState::Failed(reason) => body.child(div().text_color(danger).child(reason.clone())),
            SideState::Locked(rejected) => body
                .child(div().text_color(danger).child(if *rejected {
                    "That password did not open this document"
                } else {
                    "Locked PDF. Enter its password to compare it"
                }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().w(px(220.)).child(Input::new(&this.password)))
                        .child(
                            Button::new(("compare-unlock", side))
                                .label("Unlock")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.unlock(side, window, cx)
                                })),
                        ),
                ),
        };
        Some(
            body.flex_1()
                .p_3()
                .debug_selector(move || format!("compare-notice-{}", side_name(side)))
                .into_any_element(),
        )
    }

    fn page_card(
        &self,
        side: usize,
        page: Option<usize>,
        size: Option<(f32, f32)>,
        pair: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(page), Some((w, h))) = (page, size) else {
            return div()
                .flex_1()
                .flex()
                .justify_center()
                .items_center()
                .text_color(cx.theme().muted_foreground)
                .child(match side {
                    0 => "No matching page in A",
                    _ => "No matching page in B",
                })
                .into_any_element();
        };
        let image = self.sides[side].rasters.get(&page).map(|(_, i)| i.clone());
        let changes = self
            .result
            .iter()
            .flat_map(|r| r.changes.iter().enumerate());
        let marks: Vec<(SelectionRect, ChangeKind, bool)> = changes
            .filter(|(_, c)| c.pair == pair && !c.whole_page)
            .flat_map(|(index, c)| {
                let rects = if side == 0 { &c.rects_a } else { &c.rects_b };
                let current = self.current == Some(index);
                rects.iter().map(move |r| (*r, c.kind, current))
            })
            .collect();
        let whole = self
            .result
            .iter()
            .flat_map(|r| r.changes.iter())
            .any(|c| c.pair == pair && c.whole_page);
        let border = if whole {
            tint(if side == 0 {
                ChangeKind::Removed
            } else {
                ChangeKind::Added
            })
        } else {
            gpui::hsla(0., 0., 0.5, 0.4)
        };
        div()
            .flex_1()
            .flex()
            .justify_center()
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(w))
                    .h(px(h))
                    .bg(gpui::white())
                    .border_2()
                    .border_color(border)
                    .children(image.map(|image| img(image).size_full()))
                    .children(marks.into_iter().map(move |(r, kind, current)| {
                        let mut color = tint(kind);
                        color.a = if current { 0.55 } else { 0.28 };
                        div()
                            .absolute()
                            .left(px(r.x * w))
                            .top(px(r.y * h))
                            .w(px(r.w * w))
                            .h(px(r.h * h))
                            .bg(color)
                    })),
            )
            .into_any_element()
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let notices: Vec<_> = (0..2).filter_map(|s| self.side_notice(s, cx)).collect();
        if !notices.is_empty() {
            return div().flex_1().flex().children(notices).into_any_element();
        }
        let Some(result) = self.result.clone() else {
            return div().flex_1().p_4().child("Comparing…").into_any_element();
        };
        let (width, height) = self.viewport();
        self.laid_out = width;
        let rows = self.rows(width);
        let total = rows.last().map_or(0., |r| r.top + r.height + GAP);
        let top = (-f32::from(self.scroll.offset().y)).max(0.);
        // A screen of slack either way keeps scrolling from showing blanks.
        let visible: Vec<usize> = (0..rows.len())
            .filter(|&i| {
                rows[i].top + rows[i].height >= top - height && rows[i].top <= top + 2. * height
            })
            .collect();
        let backing = window.scale_factor();
        for side in 0..2 {
            let shown: HashSet<usize> = visible
                .iter()
                .filter_map(|&i| [result.pairs[i].a, result.pairs[i].b][side])
                .collect();
            let stale: Vec<usize> = self.sides[side]
                .rasters
                .keys()
                .filter(|p| !shown.contains(p))
                .copied()
                .collect();
            for page in stale {
                if let Some((_, image)) = self.sides[side].rasters.remove(&page) {
                    cx.drop_image(image, Some(window));
                }
            }
        }
        for &i in &visible {
            for (side, page) in [(0, result.pairs[i].a), (1, result.pairs[i].b)] {
                if let (Some(page), Some((w, _))) = (page, rows[i].sizes[side])
                    && !self.sides[side].pending.contains(&page)
                {
                    let pixels = ((w * backing).round() as u32).clamp(16, 4096);
                    self.want_raster(side, page, pixels, cx);
                }
            }
        }
        let cards: Vec<AnyElement> = visible
            .iter()
            .map(|&i| {
                let pair = result.pairs[i];
                let row = &rows[i];
                div()
                    .absolute()
                    .top(px(row.top))
                    .left_0()
                    .w_full()
                    .h(px(row.height))
                    .px(px(GAP))
                    .flex()
                    .gap(px(GAP))
                    .child(self.page_card(0, pair.a, row.sizes[0], i, cx))
                    .child(self.page_card(1, pair.b, row.sizes[1], i, cx))
                    .into_any_element()
            })
            .collect();
        // The first frame has no measured viewport yet.
        let measured = self.laid_out;
        cx.on_next_frame(window, move |this, _, cx| {
            if (this.viewport().0 - measured).abs() > 1. {
                cx.notify();
            }
        });
        div()
            .id("compare-pages")
            .debug_selector(|| "compare-pages".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .child(div().relative().w_full().h(px(total)).children(cards))
            .into_any_element()
    }

    fn rail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, selected) = (theme.muted_foreground, theme.border, theme.accent);
        let changes: &[Change] = self.result.as_ref().map_or(&[], |r| &r.changes);
        let (added, removed, modified) = self.result.as_ref().map_or((0, 0, 0), |r| r.counts());
        let rows: Vec<AnyElement> = changes
            .iter()
            .enumerate()
            .take(LISTED_CHANGES)
            .map(|(index, change)| {
                div()
                    .id(("compare-change", index))
                    .debug_selector(move || format!("compare-change-{index}"))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .when(self.current == Some(index), |el| el.bg(selected))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .text_color(tint(change.kind))
                                    .child(change.kind.label()),
                            )
                            .child(div().text_color(muted).child(change.location())),
                    )
                    .child(div().truncate().child(change.summary()))
                    .on_click(cx.listener(move |this, _, _, cx| this.jump(index, cx)))
                    .into_any_element()
            })
            .collect();
        div()
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(border)
            .child(div().p_2().child(format!(
                "Changes: {} · {added} added, {removed} removed, {modified} changed",
                changes.len()
            )))
            .child(
                div()
                    .id("compare-changes")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(changes.len() > LISTED_CHANGES, |el| {
                        el.child(
                            div()
                                .p_2()
                                .text_color(muted)
                                .child("More changes: use Next Change, or export the report"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let button = |id: &'static str, label: &'static str, command: CompareCommand| {
            Button::new(id)
                .xsmall()
                .label(label)
                .on_click(cx.listener(move |this, _, window, cx| this.apply(command, window, cx)))
        };
        let position = match (&self.result, self.current) {
            (Some(r), Some(i)) => format!("{} of {}", i + 1, r.changes.len()),
            (Some(r), None) => format!("{} changes", r.changes.len()),
            (None, _) => String::new(),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .p_1()
            .border_b_1()
            .border_color(border)
            .child(div().truncate().child(format!(
                "A: {}  ↔  B: {}",
                name(&self.sides[0].path),
                name(&self.sides[1].path)
            )))
            .child(div().flex_1())
            .children(
                self.status
                    .clone()
                    .map(|s| div().text_color(muted).child(s)),
            )
            .child(div().text_color(muted).child(position))
            .child(button(
                "compare-previous",
                "Previous",
                CompareCommand::PreviousChange,
            ))
            .child(button("compare-next", "Next", CompareCommand::NextChange))
            .child(button(
                "compare-rail",
                "Changes",
                CompareCommand::ToggleChanges,
            ))
            .child(button(
                "compare-export",
                "Export Report…",
                CompareCommand::ExportReport,
            ))
            .into_any_element()
    }

    #[cfg(test)]
    pub(crate) fn result_for_test(&self) -> Option<Arc<TextComparison>> {
        self.result.clone()
    }

    #[cfg(test)]
    pub(crate) fn current_for_test(&self) -> (Option<usize>, f32) {
        (self.current, -f32::from(self.scroll.offset().y))
    }

    /// Each side's failure, `locked` or `ready`.
    #[cfg(test)]
    pub(crate) fn sides_for_test(&self) -> [String; 2] {
        [0, 1].map(|side| match &self.sides[side].state {
            SideState::Loading => "loading".into(),
            SideState::Locked(_) => "locked".into(),
            SideState::Failed(reason) => reason.clone(),
            SideState::Ready(_) => "ready".into(),
        })
    }

    #[cfg(test)]
    pub(crate) fn unlock_for_test(
        &mut self,
        side: usize,
        password: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.sides[side].password.clone();
        input.update(cx, |input, cx| {
            input.set_value(password.to_owned(), window, cx)
        });
        self.unlock(side, window, cx);
    }
}

/// Open `path` on the worker and read every page's text.
async fn read(path: PathBuf, password: Option<String>) -> Result<Loaded, String> {
    let worker = ensure_engine()?;
    let gone = || "PDF worker unavailable".to_owned();
    let doc_id = NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed);
    // Dropped on every early return, so the worker never keeps the document.
    let handle = PdfDocHandle {
        id: doc_id,
        tx: worker.tx.clone(),
    };
    let (reply, opened) = oneshot::channel();
    worker
        .tx
        .send(WorkerReq::Open {
            doc_id,
            path,
            password,
            reply,
        })
        .map_err(|_| gone())?;
    let sizes = opened.await.map_err(|_| gone())?.result?.page_sizes;
    if sizes.len() > MAX_PAGES {
        return Err(format!("Compare takes up to {MAX_PAGES} pages"));
    }
    let active = Arc::new(AtomicU64::new(0));
    let mut text = Vec::with_capacity(sizes.len());
    for page_index in 0..sizes.len() as u32 {
        let (reply, page) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExtractText {
                doc_id,
                page_index,
                expected_gen: 0,
                active_gen: active.clone(),
                reply,
            })
            .map_err(|_| gone())?;
        let page = page.await.map_err(|_| gone())?;
        text.push(page.and_then(|p| p.layout).unwrap_or_default());
    }
    Ok(Loaded {
        handle,
        sizes,
        text: Arc::new(text),
    })
}

fn tint(kind: ChangeKind) -> gpui::Hsla {
    match kind {
        ChangeKind::Added => gpui::hsla(0.36, 0.7, 0.42, 1.),
        ChangeKind::Removed => gpui::hsla(0.0, 0.75, 0.52, 1.),
        ChangeKind::Modified => gpui::hsla(0.11, 0.9, 0.5, 1.),
    }
}

impl Focusable for CompareView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toolbar = self.toolbar(cx);
        let body = self.body(window, cx);
        let rail = (self.rail && self.result.is_some()).then(|| self.rail(cx));
        let theme = cx.theme();
        let (background, foreground) = (theme.background, theme.foreground);
        let rows = self.menu_rows();
        let run = self.shell.workspace_run.clone();
        self.shell
            .surface("compare-surface", crate::command_registry::KEY_CTX_COMPARE)
            .bg(background)
            .text_color(foreground)
            .text_size(px(12.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(div().flex_1().min_h_0().flex().child(body).children(rail))
            .context_menu(move |menu, window, _| fill_popup_menu(menu, &rows, &run, window))
    }
}

impl ViewerVerbs for Entity<CompareView> {
    fn zoom_command(&self, gesture: ZoomGesture) -> Option<ViewerCommand> {
        Some(ViewerCommand::Compare(match gesture {
            ZoomGesture::SmartMagnify => CompareCommand::ZoomFit,
            ZoomGesture::Magnify(by) if by >= 1. => CompareCommand::ZoomIn,
            ZoomGesture::Magnify(_) => CompareCommand::ZoomOut,
        }))
    }

    fn dispatch(&self, command: ViewerCommand, window: &mut Window, cx: &mut App) -> bool {
        let ViewerCommand::Compare(command) = command else {
            return false;
        };
        self.update(cx, |this, cx| this.apply(command, window, cx));
        true
    }
}

impl TabCapabilities for Entity<CompareView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }
    fn activity(&self, _: &App) -> Activity {
        Activity::Idle
    }
    fn is_oversized(&self) -> bool {
        false
    }
    fn summary(&self, _: Option<&Path>, cx: &App) -> TabSummary {
        let view = self.read(cx);
        TabSummary::Pdf {
            pages: view.result.as_ref().map(|r| r.pairs.len()),
            title: Some("Comparison".into()),
            zoom_label: format!("{:.0}%", view.zoom * 100.),
            file_size: 0,
            has_size: false,
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let mut rows = vec![
            (
                "Document A".into(),
                view.sides[0].path.display().to_string(),
            ),
            (
                "Document B".into(),
                view.sides[1].path.display().to_string(),
            ),
        ];
        if let Some(result) = &view.result {
            let (added, removed, modified) = result.counts();
            rows.push((
                "Changes".into(),
                format!("{added} added, {removed} removed, {modified} changed"),
            ));
        }
        rows
    }
    fn footer_detail(&self, _: &TabSummary, _: &mut TabFooterInfo, _: &App) -> Option<String> {
        None
    }
    fn live_resource(&self, _: &App) -> Option<Resource> {
        None
    }
    fn live_title(&self, cx: &App) -> Option<String> {
        let view = self.read(cx);
        Some(format!(
            "{} ↔ {}",
            name(&view.sides[0].path),
            name(&view.sides[1].path)
        ))
    }
    /// A rename of document A; B follows the tab's stored resource.
    fn set_path(&self, path: PathBuf, _: &mut Window, cx: &mut App) {
        self.update(cx, |view, cx| {
            view.sides[0].path = path.clone();
            view.shell.watch.set_path(path);
            cx.notify();
        });
    }
    fn toolbar_state(
        &self,
        _: &App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.read(cx).focus_handle(cx))
    }
    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}

/// The two files picked from a PDF tab, for `Command::ComparePdfs`, which
/// cannot carry paths.
struct PickedPair(Option<Vec<PathBuf>>);

impl gpui::Global for PickedPair {}

impl crate::Workspace {
    /// Open the Compare tab for exactly two PDFs: the pair picked from a PDF
    /// tab, else `selection`.
    pub(crate) fn compare_pdfs(
        &mut self,
        selection: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx
            .has_global::<PickedPair>()
            .then(|| cx.global_mut::<PickedPair>().0.take());
        let paths = picked.flatten().unwrap_or(selection);
        let [a, b] = paths.as_slice() else {
            self.report_toast("Select two PDF files to compare", cx);
            return;
        };
        let resource = Resource::Media {
            path: a.clone(),
            state: omni_core::MediaState::Compare { other: b.clone() },
        };
        self.add(resource, false, window, cx);
    }
}

impl PdfView {
    /// Choose document B for this tab's file.
    pub(super) fn compare_with(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.path.clone();
        let Some(run) = self.shell.workspace_run.clone() else {
            return;
        };
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(chosen))) = response.await else {
                return;
            };
            let Some(b) = chosen.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if b.extension().is_none_or(|e| !e.eq_ignore_ascii_case("pdf")) {
                    this.edit_status = Some("Choose a PDF to compare with".into());
                    cx.notify();
                    return;
                }
                cx.set_global(PickedPair(Some(vec![a, b])));
                // The workspace reads this view back, so run after its update.
                window.defer(cx, move |window, cx| run(Command::ComparePdfs, window, cx));
            });
        })
        .detach();
    }
}
