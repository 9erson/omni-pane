//! The read-only Compare PDF tab (#599, #601): document A against document B,
//! one page pair per row, so both sides scroll together. Pages, text and
//! rasters come from the shared PDFium worker, one request per page, so
//! closing the tab stops the work between pages. The overlay mode lives in
//! `visual`.

mod visual;

use super::*;
use crate::surface_a11y::OnPress as _;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::text_input::SetText as _;
use crate::viewer_commands::{CompareCommand, ViewerCommand};
use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry, ViewerShell, fill_popup_menu};
use gpui::Role;
use gpui::StatefulInteractiveElement as _;
use gpui::{ScrollHandle, Subscription};
use gpui_component::menu::ContextMenuExt;
use gpui_component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use omni_core::Resource;
use omni_core::jobs::{Collision, JobStage, publish_no_clobber};
use omni_core::pdf_compare::{
    self, Change, ChangeKind, MAX_PAGES, OverlayStyle, PagePair, ReportFormat, TextComparison,
};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Text,
    Overlay,
    Side,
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
    status: Option<String>,
    mode: Mode,
    style: OverlayStyle,
    blend: Entity<SliderState>,
    /// Composites of the overlay rows on screen.
    overlays: HashMap<usize, visual::OverlayPage>,
    /// Side by side: page `i` of A sits beside page `i + offset` of B.
    offset: isize,
    /// Side by side: each document scrolls and zooms on its own.
    unlocked: bool,
    scroll_b: ScrollHandle,
    zoom_b: f32,
    exporting: Option<Task<()>>,
    _blend_changed: Subscription,
}

/// What a pair of pages is laid out as, in screen pixels.
struct Row {
    top: f32,
    height: f32,
    sizes: [Option<(f32, f32)>; 2],
}

/// The sheet an overlay row draws: large enough for both pages.
fn sheet(row: &Row) -> (f32, f32) {
    row.sizes
        .iter()
        .flatten()
        .fold((0., 0.), |(w, h), s| (w.max(s.0), h.max(s.1)))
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
        #[cfg(test)]
        crate::allow_foreign_threads(cx);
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
        cx.on_release(|this, cx| this.clear_overlays(None, cx))
            .detach();
        let blend = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(1.)
                .step(0.05)
                .default_value(0.5)
        });
        let blend_changed = cx.subscribe(&blend, |this, _, event, cx| {
            let SliderEvent::Change(value) = event else {
                return;
            };
            this.set_blend(
                match *value {
                    SliderValue::Single(value) => value,
                    SliderValue::Range(_, end) => end,
                },
                cx,
            );
        });
        let mut this = Self {
            mode: Mode::Text,
            style: OverlayStyle::default(),
            blend,
            overlays: HashMap::new(),
            offset: 0,
            unlocked: false,
            scroll_b: ScrollHandle::new(),
            zoom_b: 1.,
            exporting: None,
            _blend_changed: blend_changed,
            shell,
            sides,
            result: None,
            diffing: None,
            current: None,
            zoom: 1.,
            rail: true,
            scroll: ScrollHandle::new(),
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
        self.exporting = None;
        self.clear_overlays(None, cx);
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
        input.update(cx, |input, cx| input.set_text("", window, cx));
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

    /// The page pairs the current mode lays out.
    fn pairs(&self) -> Vec<PagePair> {
        let Some(result) = &self.result else {
            return Vec::new();
        };
        if self.mode != Mode::Side {
            return result.pairs.clone();
        }
        let [a, b] = [0, 1].map(|side| {
            self.loaded(side)
                .map_or(0, |loaded| loaded.sizes.len() as isize)
        });
        let offset = self.offset;
        (0.min(-offset)..a.max(b - offset))
            .filter_map(|i| {
                let pair = PagePair {
                    a: (0..a).contains(&i).then_some(i as usize),
                    b: (0..b)
                        .contains(&(i + offset))
                        .then_some((i + offset) as usize),
                };
                (pair.a.is_some() || pair.b.is_some()).then_some(pair)
            })
            .collect()
    }

    /// Rows for `pairs` showing `columns` (sides) across `width`. An overlay
    /// stacks both pages in one column.
    fn rows(&self, pairs: &[PagePair], columns: &[usize], width: f32, zoom: f32) -> Vec<Row> {
        let sizes = [0, 1].map(|side| self.loaded(side).map(|l| l.sizes.as_slice()));
        let widest = columns
            .iter()
            .filter_map(|&side| sizes[side])
            .flat_map(|s| s.iter().map(|&(w, _)| w))
            .fold(1.0_f64, f64::max) as f32;
        let across = if self.mode == Mode::Overlay {
            1
        } else {
            columns.len()
        } as f32;
        let scale = ((width - (across + 1.) * GAP) / across / widest).max(0.05) * zoom;
        let mut top = GAP;
        pairs
            .iter()
            .map(|pair| {
                let sizes = [(0, pair.a), (1, pair.b)].map(|(side, page)| {
                    if !columns.contains(&side) {
                        return None;
                    }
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

    /// The scroll panes on screen: handle, sides shown and zoom.
    fn panes(&self) -> Vec<Pane> {
        if self.mode == Mode::Side && self.unlocked {
            vec![
                (self.scroll.clone(), vec![0], self.zoom),
                (self.scroll_b.clone(), vec![1], self.zoom_b),
            ]
        } else {
            vec![(self.scroll.clone(), vec![0, 1], self.zoom)]
        }
    }

    fn layout(&self, pane: &Pane) -> Vec<Row> {
        self.rows(&self.pairs(), &pane.1, viewport(&pane.0).0, pane.2)
    }

    fn scroll_to(handle: &ScrollHandle, y: f32) {
        handle.set_offset(point(handle.offset().x, px(-y.max(0.))));
    }

    /// Move every pane one page pair forward or back.
    fn step_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        for pane in self.panes() {
            let rows = self.layout(&pane);
            let top = -f32::from(pane.0.offset().y);
            let current = rows
                .iter()
                .position(|r| r.top + r.height > top + GAP + 1.)
                .unwrap_or_default();
            let target = if forward {
                (current + 1).min(rows.len().saturating_sub(1))
            } else {
                current.saturating_sub(1)
            };
            if let Some(row) = rows.get(target) {
                Self::scroll_to(&pane.0, row.top - GAP);
            }
        }
        cx.notify();
    }

    fn show(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        if mode != Mode::Overlay {
            self.clear_overlays(None, cx);
        }
        cx.notify();
    }

    /// Select change `index` and bring it into view on both sides.
    fn jump(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(change) = self.result.as_ref().and_then(|r| r.changes.get(index)) else {
            return;
        };
        let pairs = self.pairs();
        for pane in self.panes() {
            let rows = self.layout(&pane);
            // The change's page on a side this pane shows.
            let found = [
                (1, change.page_b, &change.rects_b),
                (0, change.page_a, &change.rects_a),
            ]
            .into_iter()
            .filter(|(side, ..)| pane.1.contains(side))
            .find_map(|(side, page, rects)| {
                page?;
                let row = pairs.iter().position(|p| [p.a, p.b][side] == page)?;
                Some((side, rows.get(row)?, rects.first().copied()))
            });
            let Some((side, row, rect)) = found else {
                continue;
            };
            let within = rect
                .zip(row.sizes[side])
                .map_or(0., |(rect, size)| rect.y * size.1);
            Self::scroll_to(&pane.0, row.top + within - viewport(&pane.0).1 / 3.);
        }
        self.current = Some(index);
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

    fn report(&self, visual: &[f32], format: ReportFormat) -> Option<String> {
        let result = self.result.as_ref()?;
        Some(pdf_compare::report(
            &name(&self.sides[0].path),
            &name(&self.sides[1].path),
            result,
            Some(visual),
            format,
        ))
    }

    /// Render every pair for its visual summary, then write the report to
    /// `wanted`; an existing file is never replaced.
    pub(crate) fn export_to(&mut self, wanted: PathBuf, cx: &mut Context<Self>) {
        let Some(result) = self.result.clone() else {
            return;
        };
        self.exporting = Some(cx.spawn(async move |this, cx| {
            let written = async {
                let gone = || "The comparison changed".to_owned();
                let total = result.pairs.len();
                let mut ratios = Vec::with_capacity(total);
                for (i, &pair) in result.pairs.iter().enumerate() {
                    let pages = this
                        .update(cx, |this, cx| {
                            this.status = Some(format!("Comparing page {} of {total}…", i + 1));
                            cx.notify();
                            this.pair_rasters(pair)
                        })
                        .map_err(|_| gone())?;
                    let (a, b) = pages.await?;
                    let drawn = cx.background_executor().spawn(async move {
                        pdf_compare::overlay(&a, &b, OverlayStyle::default()).changed
                    });
                    ratios.push(drawn.await);
                }
                let report = this
                    .update(cx, |this, _| {
                        this.report(&ratios, ReportFormat::from_path(&wanted))
                    })
                    .map_err(|_| gone())?
                    .ok_or_else(gone)?;
                cx.background_executor()
                    .spawn(async move {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let staged = stage.file("report");
                        std::fs::write(&staged, report).map_err(|e| e.to_string())?;
                        publish_no_clobber(&staged, &wanted, Collision::Refuse)
                            .map_err(|e| e.to_string())
                    })
                    .await
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.status = Some(match written {
                    Ok(path) => format!("Saved report · {}", name(&path)),
                    Err(reason) => format!("Report not saved · {reason}"),
                });
                cx.notify();
            });
        }));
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
            CompareCommand::ZoomIn => {
                self.zoom = (self.zoom * 1.25).min(4.);
                self.zoom_b = (self.zoom_b * 1.25).min(4.);
            }
            CompareCommand::ZoomOut => {
                self.zoom = (self.zoom / 1.25).max(0.25);
                self.zoom_b = (self.zoom_b / 1.25).max(0.25);
            }
            CompareCommand::ZoomFit => {
                self.zoom = 1.;
                self.zoom_b = 1.;
            }
            CompareCommand::Reload => self.reload(cx),
            CompareCommand::ShowTextDiff => self.show(Mode::Text, cx),
            CompareCommand::ShowOverlay => self.show(Mode::Overlay, cx),
            CompareCommand::ShowSideBySide => self.show(Mode::Side, cx),
            CompareCommand::ToggleDiffsOnly => self.style.diffs_only = !self.style.diffs_only,
            CompareCommand::NextPage => self.step_page(true, cx),
            CompareCommand::PreviousPage => self.step_page(false, cx),
            CompareCommand::ToggleScrollLock => {
                self.unlocked = !self.unlocked;
                // B starts where the locked view was.
                if self.unlocked {
                    self.scroll_b.set_offset(self.scroll.offset());
                    self.zoom_b = self.zoom;
                }
            }
            CompareCommand::OffsetEarlier => self.shift(-1),
            CompareCommand::OffsetLater => self.shift(1),
        }
        cx.notify();
    }

    /// Change which page of B sits beside each page of A.
    fn shift(&mut self, by: isize) {
        let longest = [0, 1]
            .map(|side| self.loaded(side).map_or(0, |l| l.sizes.len() as isize))
            .into_iter()
            .fold(1, isize::max);
        self.offset = (self.offset + by).clamp(1 - longest, longest - 1);
    }

    fn set_blend(&mut self, blend: f32, cx: &mut Context<Self>) {
        self.style.blend = blend.clamp(0., 1.);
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
        let Some(&(w, h)) = self.loaded(side).and_then(|l| l.sizes.get(page)) else {
            return;
        };
        let height = (f64::from(width) * h / w.max(1.)).round().max(1.) as u32;
        let Some(answer) = self.request_raster(side, page, width, height) else {
            return;
        };
        if !self.sides[side].pending.insert(page) {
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

    fn request_raster(
        &self,
        side: usize,
        page: usize,
        width: u32,
        height: u32,
    ) -> Option<oneshot::Receiver<Result<RasterBitmap, String>>> {
        let loaded = self.loaded(side)?;
        let (reply, answer) = oneshot::channel();
        loaded
            .handle
            .worker
            .tx
            .send(WorkerReq::Raster {
                doc_id: loaded.handle.id,
                page_index: page as u32,
                pixel_w: width,
                pixel_h: height,
                expected_gen: 0,
                active_gen: Arc::new(AtomicU64::new(0)),
                reply,
            })
            .ok()?;
        Some(answer)
    }

    /// Why a side cannot be shown, with the way to fix it.
    fn side_notice(&self, side: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        let this = &self.sides[side];
        let title = format!("{} · {}", side_name(side), name(&this.path));
        let body = div()
            .id(("compare-side", side))
            .flex()
            .flex_col()
            .gap_1()
            .child(gpui::text!(title));
        let body =
            match &this.state {
                SideState::Ready(_) => return None,
                SideState::Loading => {
                    body.child(div().text_color(muted).child(gpui::text!("Reading…")))
                }
                SideState::Failed(reason) => {
                    body.child(div().text_color(danger).child(gpui::text!(reason.clone())))
                }
                SideState::Locked(rejected) => body
                    .child(div().text_color(danger).child(gpui::text!(if *rejected {
                        "That password did not open this document"
                    } else {
                        "Locked PDF. Enter its password to compare it"
                    })))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div().w(px(220.)).child(
                                    Input::new(&this.password)
                                        .aria_label(format!("Password for {}", name(&this.path))),
                                ),
                            )
                            .child(
                                crate::ui::labeled_button(
                                    ("compare-unlock", side),
                                    gpui_component::Size::Medium,
                                )
                                .label("Unlock")
                                .on_press(cx.listener(
                                    move |this, _, window, cx| this.unlock(side, window, cx),
                                )),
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
        aligned: Option<usize>,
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
            .filter(|(_, c)| Some(c.pair) == aligned && !c.whole_page)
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
            .any(|c| Some(c.pair) == aligned && c.whole_page);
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
        if self.result.is_none() {
            return div()
                .flex_1()
                .p_4()
                .child(gpui::text!("Comparing…"))
                .into_any_element();
        }
        let pairs = self.pairs();
        let mut shown: [HashSet<usize>; 2] = Default::default();
        let mut rows_shown = HashSet::new();
        let mut elements = Vec::new();
        for (index, pane) in self.panes().into_iter().enumerate() {
            let (scroll, columns, zoom) = pane;
            let (width, height) = viewport(&scroll);
            let rows = self.rows(&pairs, &columns, width, zoom);
            let total = rows.last().map_or(0., |r| r.top + r.height + GAP);
            let top = (-f32::from(scroll.offset().y)).max(0.);
            let backing = window.scale_factor();
            // A screen of slack either way keeps scrolling from showing blanks.
            let visible = (0..rows.len()).filter(|&i| {
                rows[i].top + rows[i].height >= top - height && rows[i].top <= top + 2. * height
            });
            let mut cards = Vec::new();
            for i in visible {
                let (pair, row) = (pairs[i], &rows[i]);
                let children = if self.mode == Mode::Overlay {
                    rows_shown.insert(i);
                    self.want_overlay(i, pair, cx);
                    vec![self.overlay_card(i, sheet(row), cx)]
                } else {
                    let aligned = (self.mode == Mode::Text).then_some(i);
                    columns
                        .iter()
                        .map(|&side| {
                            let page = [pair.a, pair.b][side];
                            if let (Some(page), Some((w, _))) = (page, row.sizes[side]) {
                                shown[side].insert(page);
                                if !self.sides[side].pending.contains(&page) {
                                    let pixels = ((w * backing).round() as u32).clamp(16, 4096);
                                    self.want_raster(side, page, pixels, cx);
                                }
                            }
                            self.page_card(side, page, row.sizes[side], aligned, cx)
                        })
                        .collect()
                };
                cards.push(
                    div()
                        .absolute()
                        .top(px(row.top))
                        .left_0()
                        .w_full()
                        .h(px(row.height))
                        .px(px(GAP))
                        .flex()
                        .gap(px(GAP))
                        .children(children),
                );
            }
            // The first frame has no measured viewport yet.
            let handle = scroll.clone();
            cx.on_next_frame(window, move |_, _, cx| {
                if (viewport(&handle).0 - width).abs() > 1. {
                    cx.notify();
                }
            });
            elements.push(
                div()
                    .id(("compare-pane", index))
                    .debug_selector(move || format!("compare-pane-{index}"))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_scroll()
                    .track_scroll(&scroll)
                    .child(div().relative().w_full().h(px(total)).children(cards)),
            );
        }
        // Pages that scrolled away give their textures back.
        for side in 0..2 {
            let stale: Vec<usize> = self.sides[side]
                .rasters
                .keys()
                .filter(|p| !shown[side].contains(p))
                .copied()
                .collect();
            for page in stale {
                if let Some((_, image)) = self.sides[side].rasters.remove(&page) {
                    cx.drop_image(image, Some(window));
                }
            }
        }
        if self.mode == Mode::Overlay {
            self.clear_overlays(Some((&rows_shown, window)), cx);
        }
        div()
            .debug_selector(|| "compare-pages".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .children(elements)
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
                    .role(Role::ListBoxOption)
                    .aria_label(format!(
                        "{} {}: {}",
                        change.kind.label(),
                        change.location(),
                        change.summary()
                    ))
                    .aria_selected(self.current == Some(index))
                    .aria_position_in_set(index + 1)
                    .aria_size_of_set(changes.len().min(LISTED_CHANGES))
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
                    .on_press(cx.listener(move |this, _, _, cx| this.jump(index, cx)))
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
            .child(div().p_2().child(gpui::text!(format!(
                "Changes: {} · {added} added, {removed} removed, {modified} changed",
                changes.len()
            ))))
            .child(
                div()
                    .id("compare-changes")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(changes.len() > LISTED_CHANGES, |el| {
                        el.child(div().p_2().text_color(muted).child(gpui::text!(
                            "More changes: use Next Change, or export the report"
                        )))
                    }),
            )
            .into_any_element()
    }

    fn mode_button(
        &self,
        id: &'static str,
        label: &'static str,
        mode: Mode,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        crate::ui::labeled_button(id, gpui_component::Size::XSmall)
            .label(label)
            .when(self.mode == mode, |b| b.primary())
            .toggled(self.mode == mode)
            .on_press(cx.listener(move |this, _, _, cx| this.show(mode, cx)))
            .into_any_element()
    }

    /// The controls only one mode has.
    fn mode_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let button = |id: &'static str, label: String, command: CompareCommand| {
            let name = crate::command_registry::palette_label(&Command::Viewer(
                ViewerCommand::Compare(command),
            ));
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .when(!label.chars().any(char::is_alphanumeric), |b| {
                    b.when_some(name, |b, name| b.accessibility_label(name))
                })
                .label(label)
                .on_press(cx.listener(move |this, _, window, cx| this.apply(command, window, cx)))
                .into_any_element()
        };
        let text = |label: String| div().child(label).into_any_element();
        match self.mode {
            Mode::Text => Vec::new(),
            Mode::Overlay => vec![
                text("A".into()),
                div()
                    .w(px(140.))
                    .child(Slider::new(&self.blend).accessibility_label("Blend from A to B"))
                    .into_any_element(),
                text("B".into()),
                button(
                    "compare-diffs-only",
                    if self.style.diffs_only {
                        "✓ Highlight diffs only".into()
                    } else {
                        "Highlight diffs only".into()
                    },
                    CompareCommand::ToggleDiffsOnly,
                ),
            ],
            Mode::Side => vec![
                button(
                    "compare-lock",
                    if self.unlocked {
                        "Lock Scrolling".into()
                    } else {
                        "Unlock Scrolling".into()
                    },
                    CompareCommand::ToggleScrollLock,
                ),
                button("compare-earlier", "−".into(), CompareCommand::OffsetEarlier),
                div()
                    .child(gpui::text!(format!("B offset {:+}", self.offset)))
                    .into_any_element(),
                button("compare-later", "+".into(), CompareCommand::OffsetLater),
            ],
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let modes = [
            self.mode_button("compare-mode-text", "Text Diff", Mode::Text, cx),
            self.mode_button("compare-mode-overlay", "Visual Overlay", Mode::Overlay, cx),
            self.mode_button("compare-mode-side", "Side-by-Side", Mode::Side, cx),
        ];
        let controls = self.mode_controls(cx);
        let button = |id: &'static str, label: &'static str, command: CompareCommand| {
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .label(label)
                .on_press(cx.listener(move |this, _, window, cx| this.apply(command, window, cx)))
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
            .child(div().truncate().child(gpui::text!(format!(
                "A: {}  ↔  B: {}",
                name(&self.sides[0].path),
                name(&self.sides[1].path)
            ))))
            .child(div().flex_1())
            .children(self.status.clone().map(|s| {
                div()
                    .text_color(muted)
                    .child(LiveRegion::new("compare-status", s))
            }))
            .child(
                div()
                    .text_color(muted)
                    .child(LiveRegion::new("compare-position", position)),
            )
            .children(modes)
            .children(controls)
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

    #[cfg(test)]
    pub(crate) fn pairs_for_test(&self) -> Vec<(Option<usize>, Option<usize>)> {
        self.pairs().into_iter().map(|p| (p.a, p.b)).collect()
    }

    #[cfg(test)]
    pub(crate) fn scroll_b_for_test(&mut self, y: f32) {
        Self::scroll_to(&self.scroll_b, y);
    }

    /// Scroll offsets of the two panes.
    #[cfg(test)]
    pub(crate) fn offsets_for_test(&self) -> (f32, f32) {
        (
            -f32::from(self.scroll.offset().y),
            -f32::from(self.scroll_b.offset().y),
        )
    }

    /// Each composited row's changed ratio.
    #[cfg(test)]
    pub(crate) fn overlays_for_test(&self) -> std::collections::BTreeMap<usize, f32> {
        self.overlays
            .iter()
            .filter_map(|(&i, page)| Some((i, page.ratio()?)))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn set_blend_for_test(&mut self, blend: f32, cx: &mut Context<Self>) {
        self.set_blend(blend, cx);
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
            input.set_text(password.to_owned(), window, cx)
        });
        self.unlock(side, window, cx);
    }
}

/// A pane's size, with a stand-in before its first paint.
fn viewport(handle: &ScrollHandle) -> (f32, f32) {
    let size = handle.bounds().size;
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    (
        if width > 0. { width } else { 800. },
        if height > 0. { height } else { 600. },
    )
}

/// A scroll pane: its handle, the sides it shows and its zoom.
type Pane = (ScrollHandle, Vec<usize>, f32);

/// Open `path` on the worker and read every page's text.
async fn read(path: PathBuf, password: Option<String>) -> Result<Loaded, String> {
    let worker = ensure_engine()?;
    let gone = || "PDF worker unavailable".to_owned();
    let doc_id = NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed);
    // Dropped on every early return, so the worker never keeps the document.
    let handle = PdfDocHandle {
        id: doc_id,
        worker: worker.clone(),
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
