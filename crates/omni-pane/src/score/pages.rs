//! The page track of the Score tab: layout, scrolling, zoom and page bitmaps.

use super::{track::Track, *};
use crate::pdf::{
    PAGE_GAP_PX, PAGE_SIDE_PAD_PX, SINGLE_PAGE_WHEEL_STEP, ZOOM_DEBOUNCE_MS, quantize_scale_key,
    target_raster_dimensions,
};
use crate::viewer::px_f64;
use gpui::{
    ListHorizontalSizingBehavior, ObjectFit, Point, ScrollDelta, ScrollWheelEvent,
    UniformListDecoration, WeakEntity, img, point, uniform_list,
};
use std::{ops::Range, time::Duration};

impl ScoreView {
    fn columns(&self) -> usize {
        self.layout.columns(self.pages())
    }

    /// Displayed pixels per point of paper.
    pub(super) fn scale(&self) -> f64 {
        let view = (
            px_f64(self.viewport.size.width) / self.columns() as f64 - PAGE_SIDE_PAD_PX,
            px_f64(self.viewport.size.height) - PAGE_GAP_PX,
        );
        let (width, height) = self.page_size;
        if self.zoom.fit_page {
            self.zoom
                .effective_page_scale(width, height, view.0, view.1)
        } else {
            self.zoom.effective_width_scale(width, view.0)
        }
    }

    pub(super) fn zoom_label(&self) -> String {
        let percent = (self.scale() / self.print_unit.max(0.001) * 100.).round();
        match self.zoom.scale {
            Some(_) => format!("{percent}%"),
            None if self.zoom.fit_page => format!("{percent}% (Fit Page)"),
            None => format!("{percent}% (Fit Width)"),
        }
    }

    pub(super) fn track(&self) -> Track {
        let scale = self.scale();
        Track {
            view: (
                px_f64(self.viewport.size.width),
                px_f64(self.viewport.size.height),
            ),
            page: (self.page_size.0 * scale, self.page_size.1 * scale),
            pages: self.pages(),
            columns: self.columns(),
            only: (self.layout == PdfLayoutMode::SinglePage).then_some(self.page),
        }
    }

    pub(super) fn scroll_position(&self) -> (f64, f64) {
        let offset = self.scroll.0.borrow().base_handle.offset();
        (-px_f64(offset.x), -px_f64(offset.y))
    }

    pub(super) fn scroll_to(&self, (x, y): (f64, f64)) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        handle.set_offset(point(px(-x as f32), px(-y as f32)));
    }

    pub(super) fn is_laid_out(&self) -> bool {
        self.pages() > 0 && px_f64(self.viewport.size.width) > 1.
    }

    /// Turn to the next or previous page.
    pub(super) fn turn(&mut self, step: isize, cx: &mut Context<Self>) {
        if self.pages() > 0 {
            let page = self.page.saturating_add_signed(step).min(self.pages() - 1);
            self.goal = Some(Goal::Page(page));
            self.reveal_hud(cx);
            cx.notify();
        }
    }

    pub(super) fn set_layout(&mut self, layout: PdfLayoutMode, cx: &mut Context<Self>) {
        if self.layout == layout || self.pages() == 0 {
            return;
        }
        // Stay on the measure that was jumped to, else on the page.
        let goal = self.marked.map_or(Goal::Page(self.page), Goal::Measure);
        self.goal.get_or_insert(goal);
        self.layout = layout;
        self.settle(cx);
        self.reveal_hud(cx);
        cx.notify();
    }

    /// Change the zoom, holding still what is `anchor` below the top of the
    /// viewport, or its middle. `change` gets the zoom, the scale now and the
    /// scale of 100%.
    pub(super) fn rescale(
        &mut self,
        anchor: Option<f64>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ZoomState, f64, f64),
    ) {
        if self.pages() == 0 {
            return;
        }
        let old = self.track();
        let (scale, unit) = (self.scale(), self.print_unit);
        change(&mut self.zoom, scale, unit);
        if self.is_laid_out() {
            self.carry(&old, anchor.unwrap_or(old.view.1 / 2.));
        }
        self.settle(cx);
        self.reveal_hud(cx);
        cx.notify();
    }

    /// Move the scroll position from the `old` geometry to the present one.
    fn carry(&mut self, old: &Track, anchor: f64) {
        let to = self.track().carry(old, self.scroll_position(), anchor);
        self.scroll_to(to);
        if self.pinned.is_some() {
            self.pinned = Some(to.1);
        }
    }

    /// Make bitmaps for the present scale once it has rested.
    fn settle(&mut self, cx: &mut Context<Self>) {
        self.settling = Some(cx.spawn(async move |weak, cx| {
            let rest = Duration::from_millis(ZOOM_DEBOUNCE_MS);
            cx.background_executor().timer(rest).await;
            let _ = weak.update(cx, |this, cx| {
                this.settling = None;
                this.settled = Some(this.scale());
                cx.notify();
            });
        }));
    }

    /// Called by the page list with the place it was given on every layout.
    fn laid_out(
        &mut self,
        visible: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let old = self.track();
        let first = !self.is_laid_out();
        self.viewport = bounds;
        self.backing_scale = f64::from(window.scale_factor()).clamp(1., 2.);
        if !self.is_laid_out() {
            return;
        }
        let (page, measure) = (self.page, self.measure);
        let track = self.track();
        if first {
            self.settled = Some(self.scale());
        } else if track != old {
            self.carry(&old, 0.);
            if track.page != old.page {
                self.settle(cx);
            }
        }
        let moved = self.reach_goal() || first || track != old;
        if !moved {
            self.follow_scroll();
        } else if self.measure.is_none() {
            self.measure = self.map.first_visible(self.page, 0.);
        }
        self.laid_out_at = self.scroll_position().1;
        if moved || (page, measure) != (self.page, self.measure) {
            // This frame is being drawn already; draw another.
            cx.spawn(async move |weak, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        let pages = visible.start.min(track.rows())..visible.end.min(track.rows());
        self.request_rasters(pages.flat_map(|row| self.track().row(row)).collect(), cx);
    }

    /// Scroll to where a jump asked, if that place is known by now.
    fn reach_goal(&mut self) -> bool {
        let Some(goal) = self.goal else {
            return false;
        };
        let (page, place) = match goal {
            Goal::Page(page) | Goal::Foot(page) => (page.min(self.pages() - 1), None),
            Goal::Measure(measure) | Goal::Follow(measure) => match self.map.locate(measure) {
                Some((page, place)) => (page, Some(place)),
                // Not on any page: give up once all of them are known.
                None => {
                    if self.map.is_complete() {
                        self.goal = None;
                    }
                    return false;
                }
            },
        };
        self.goal = None;
        self.page = page;
        self.wheel_travel = 0.;
        // After `page`, which decides what Single Page holds.
        let track = self.track();
        let to = match (goal, &place) {
            (Goal::Foot(_), _) => track.clamp((track.reveal_page(page).0, f64::MAX)),
            (_, Some(place)) => track.reveal_measure(page, place),
            (_, None) => track.reveal_page(page),
        };
        self.scroll_to(to);
        self.pinned = Some(to.1);
        match goal {
            Goal::Measure(measure) => {
                self.measure = Some(measure);
                self.marked = Some(measure);
            }
            Goal::Follow(measure) => {
                self.measure = Some(measure);
                self.marked = None;
            }
            _ => {
                self.measure = self.map.first_visible(page, 0.);
                self.marked = None;
            }
        }
        true
    }

    pub(super) fn is_in_view(&self, page: usize, place: &score::MeasureBox) -> bool {
        // Before the first layout there is nothing to move.
        !self.is_laid_out() || self.track().shows(page, place, self.scroll_position())
    }

    /// A window position as fractions of `page`.
    pub(super) fn place_on_page(&self, page: usize, at: Point<Pixels>) -> (f64, f64) {
        let track = self.track();
        let ((left, top), (x, y)) = (track.page_origin(page), self.scroll_position());
        let at = at - self.viewport.origin;
        (
            (px_f64(at.x) + x - left) / track.page.0,
            (px_f64(at.y) + y - top) / track.page.1,
        )
    }

    /// The window position of a place on `page`.
    #[cfg(test)]
    pub(super) fn point_for_test(&self, page: usize, place: (f64, f64)) -> Point<Pixels> {
        let track = self.track();
        let ((left, top), (x, y)) = (track.page_origin(page), self.scroll_position());
        let across = left - x + place.0 * track.page.0;
        let down = top - y + place.1 * track.page.1;
        self.viewport.origin + point(px(across as f32), px(down as f32))
    }

    /// Track the page and measure in view as the user scrolls.
    fn follow_scroll(&mut self) {
        let (_, y) = self.scroll_position();
        if let Some(pinned) = self.pinned {
            if (pinned - y).abs() < 2. {
                if self.measure.is_none() {
                    self.measure = self.map.first_visible(self.page, 0.);
                }
                return;
            }
            self.pinned = None;
            self.marked = None;
        }
        let (page, top) = self.track().at(y);
        self.page = page;
        self.measure = self.map.first_visible(page, top);
    }

    /// Bitmaps of an engraving at a scale. An older edition's stay usable as
    /// stand-ins.
    fn raster_key(&self, page: usize, scale: f64) -> (u32, u32) {
        let scale = quantize_scale_key(scale, self.backing_scale).min(0xF_FFFF);
        (page as u32, self.edition << 20 | scale)
    }

    fn request_rasters(&mut self, visible: Vec<usize>, cx: &mut Context<Self>) {
        let (Some(engraver), Some(scale)) = (self.engraver.clone(), self.settled) else {
            return;
        };
        let mut wanted = visible.clone();
        // Neighbours would push visible pages out of the cache in a spread.
        if let [only] = visible[..] {
            wanted.extend([only + 1].into_iter().filter(|p| *p < self.pages()));
            wanted.extend(only.checked_sub(1));
        }
        for page in wanted {
            let key = self.raster_key(page, scale);
            if self.rasters.contains(key)
                || self.in_flight.contains(&key)
                || self.failed.contains_key(&page)
            {
                continue;
            }
            self.in_flight.insert(key);
            let (width, height) = self.page_size;
            let mut target = target_raster_dimensions(width, height, scale, self.backing_scale);
            // Four pages of a scrolled spread share the cache.
            let pixels = f64::from(target.0) * f64::from(target.1);
            if self.columns() > 1 && pixels > 3e6 {
                let shrink = (3e6 / pixels).sqrt();
                let side = |n: u32| ((f64::from(n) * shrink) as u32).max(1);
                target = (side(target.0), side(target.1));
            }
            let source = engraver.clone();
            let work = cx.background_executor().spawn(async move {
                let svg = source.page_svg(page)?;
                crate::svg_raster::rasterize_page(&svg, target)
            });
            let engraver = engraver.clone();
            cx.spawn(async move |weak, cx| {
                let image = work.await;
                let _ = weak.update(cx, |this, cx| {
                    if !this.is_showing(&engraver) {
                        return;
                    }
                    this.in_flight.remove(&key);
                    match image {
                        Ok(image) => {
                            for old in this.rasters.insert(key, target.0, target.1, image) {
                                cx.drop_image(old, None);
                            }
                        }
                        Err(error) => {
                            this.failed.insert(page, error);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(factor) = crate::viewer::scroll_zoom_factor(event) {
            let anchor = px_f64(event.position.y - self.viewport.origin.y).max(0.);
            self.rescale(Some(anchor), cx, |zoom, now, _| {
                zoom.set_scale(now * factor)
            });
            cx.stop_propagation();
            return;
        }
        if self.layout != PdfLayoutMode::SinglePage {
            return;
        }
        // One page at a time: past its edge, the wheel turns pages.
        let travel = match event.delta {
            ScrollDelta::Pixels(delta) => px_f64(delta.y),
            ScrollDelta::Lines(delta) => f64::from(delta.y) * 40.,
        };
        // The list has applied this event already; the edge must have been
        // reached before it.
        let y = self.laid_out_at;
        let (_, foot) = self.track().clamp((0., f64::MAX));
        let past = if travel < 0. { y >= foot - 1. } else { y <= 1. };
        if !past || travel * self.wheel_travel < 0. {
            self.wheel_travel = 0.;
        }
        if past {
            self.wheel_travel += travel;
        }
        if self.wheel_travel <= -SINGLE_PAGE_WHEEL_STEP && self.page + 1 < self.pages() {
            self.turn(1, cx);
            self.wheel_travel = 0.;
        } else if self.wheel_travel >= SINGLE_PAGE_WHEEL_STEP && self.page > 0 {
            self.goal = Some(Goal::Foot(self.page - 1));
            self.wheel_travel = 0.;
            self.reveal_hud(cx);
            cx.notify();
        }
    }

    pub(super) fn render_pages(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let list = uniform_list(
            "score-pages",
            self.track().rows(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range.map(|row| this.render_row(row, cx)).collect()
            }),
        )
        .track_scroll(self.scroll.clone())
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_decoration(LayoutProbe { view })
        .size_full();
        div()
            .size_full()
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_mouse_move(cx.listener(|this, _, _, cx| this.reveal_hud(cx)))
            .child(list)
            .into_any_element()
    }

    fn render_row(&mut self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let track = self.track();
        let (width, height) = (track.column_width(), track.slot_height());
        div()
            .flex()
            .w(px((width * track.columns as f64) as f32))
            .h(px(height as f32))
            .children(track.row(row).map(|page| {
                div()
                    .w(px(width as f32))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.render_page(page, track.page, cx))
            }))
            .into_any_element()
    }

    fn render_page(
        &mut self,
        page: usize,
        (width, height): (f64, f64),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = self.raster_key(page, self.scale());
        let image = self.rasters.get(key).cloned();
        let image = image.or_else(|| self.rasters.get_fallback(page as u32).cloned());
        let marked = self.marked.and_then(|measure| self.map.locate(measure));
        let accent = cx.theme().primary;
        let playhead = self.render_playhead(page, (width, height), cx);
        div()
            .id(("score-page", page))
            .on_click(cx.listener(move |this, event, _, cx| this.click_page(page, event, cx)))
            .flex_none()
            .relative()
            .w(px(width as f32))
            .h(px(height as f32))
            .overflow_hidden()
            .bg(gpui::white())
            .shadow_sm()
            .children(marked.filter(|(on, _)| *on == page).map(|(_, place)| {
                let (x, y) = (place.x * width, place.y * height);
                let (w, h) = (place.width * width, place.height * height);
                div()
                    .absolute()
                    .left(px(x as f32))
                    .top(px((y - 6.) as f32))
                    .w(px(w as f32))
                    .h(px((h + 12.) as f32))
                    .rounded(px(3.))
                    .bg(accent.opacity(0.14))
            }))
            .children(image.map(|image| {
                img(image)
                    .absolute()
                    .size_full()
                    .object_fit(ObjectFit::Fill)
            }))
            .children(playhead)
            .children(self.failed.get(&page).map(|error| {
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .text_color(cx.theme().danger)
                    .child(format!("Page {}: {error}", page + 1))
            }))
            .into_any_element()
    }
}

/// Tells the view where its list was laid out, and what is in view.
struct LayoutProbe {
    view: WeakEntity<ScoreView>,
}

impl UniformListDecoration for LayoutProbe {
    fn compute(
        &self,
        visible: Range<usize>,
        bounds: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let _ = self
            .view
            .update(cx, |view, cx| view.laid_out(visible, bounds, window, cx));
        div().into_any_element()
    }
}
