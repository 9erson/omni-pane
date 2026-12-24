//! The floating Loupe / Magnifier (#462) over the image canvas: a
//! cursor-following lens that samples the shown image's real pixels
//! without changing the tab's zoom. Lens geometry lives in
//! `omni-core::presentation`; this module owns the session and paints it.

use super::ImageView;
use gpui::{
    AnyElement, App, Context, IntoElement, Pixels, Point, Task, Window, div, img, prelude::*, px,
};
use gpui_component::ActiveTheme as _;
use omni_core::presentation::{LOUPE_SIZE, loupe_sample};
use std::sync::Arc;

/// The loupe session over one image tab. Inactive is the default.
#[derive(Default)]
pub(crate) struct Loupe {
    active: bool,
    cursor: Option<Point<Pixels>>,
    /// The shown image's real pixels (edit session applied), decoded once
    /// while the loupe is up, under the viewer's existing pixel budget.
    source: Option<Arc<image::RgbaImage>>,
    load: Option<Task<()>>,
    /// The file-watch generation the source pixels belong to; a reload
    /// invalidates them until the re-decode lands.
    generation: u64,
}

impl ImageView {
    /// Toggle Loupe: the shared verb behind the backtick shortcut, the
    /// palette row and the context menu.
    pub(crate) fn toggle_loupe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loupe.dismiss(cx) {
            return;
        }
        if self.error.is_some() || !self.probed {
            return;
        }
        self.loupe.arm(self.shell.watch.generation());
        self.loupe.load = Some(decode_source(self, cx));
        cx.notify();
        let _ = window;
    }

    /// Track the cursor while the lens is up; never blocks clicks or pans.
    pub(crate) fn loupe_pointer(&mut self, position: Point<Pixels>) {
        if self.loupe.active() {
            self.loupe.pointer(position);
        }
    }

    /// The lens element for the image surface, or `None`.
    pub(crate) fn loupe_lens(&self, cx: &App) -> Option<AnyElement> {
        let displayed = {
            let (iw, ih, vw, vh) = self.image_and_view_size();
            let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
            (x, y, dw, dh)
        };
        self.loupe.lens(self.viewport_bounds.origin, displayed, cx)
    }
}

impl Loupe {
    fn arm(&mut self, generation: u64) {
        self.active = true;
        self.generation = generation;
        self.cursor = None;
        self.source = None;
    }

    /// Drop the lens. `true` when it was showing.
    pub(crate) fn dismiss(&mut self, cx: &mut Context<ImageView>) -> bool {
        let was = self.active;
        if was {
            self.active = false;
            self.cursor = None;
            self.source = None;
            self.load = None;
            cx.notify();
        }
        was
    }

    /// A reload (file change, folder step, committed edit) invalidates the
    /// held pixels; the lens keeps following the cursor with whatever the
    /// new decode brings.
    pub(crate) fn invalidate(&mut self) {
        self.source = None;
        self.load = None;
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    fn pointer(&mut self, position: Point<Pixels>) {
        self.cursor = Some(position);
    }

    /// The lens element, or `None` while idle, before the first cursor
    /// position, before the decode lands, or off the image.
    fn lens(
        &self,
        viewport_origin: Point<Pixels>,
        displayed: (f64, f64, f64, f64),
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.active {
            return None;
        }
        let cursor = self.cursor?;
        let source = self.source.as_ref()?;
        let local = (
            f64::from(cursor.x - viewport_origin.x),
            f64::from(cursor.y - viewport_origin.y),
        );
        let (x, y, dw, dh) = displayed;
        if !(dw > 0.0 && dh > 0.0) {
            return None;
        }
        let sample = loupe_sample(
            ((local.0 - x) / dw, (local.1 - y) / dh),
            (dw, dh),
            source.dimensions(),
        )?;
        let crop = image::imageops::crop_imm(
            source.as_ref(),
            sample.source.0,
            sample.source.1,
            sample.source.2,
            sample.source.3,
        )
        .to_image();
        let texture = Arc::new(gpui::RenderImage::new([image::Frame::new(crop)]));
        let (dx, dy, dwidth, dheight) = sample.dest;
        let half = LOUPE_SIZE / 2.0;
        Some(
            div()
                .id("image-loupe")
                .absolute()
                .left(px((local.0 - half) as f32))
                .top(px((local.1 - half) as f32))
                .w(px(LOUPE_SIZE as f32))
                .h(px(LOUPE_SIZE as f32))
                .overflow_hidden()
                .rounded_md()
                .border_2()
                .border_color(cx.theme().border)
                .shadow_md()
                .bg(cx.theme().background)
                .child(
                    div()
                        .absolute()
                        .left(px(dx as f32))
                        .top(px(dy as f32))
                        .child(
                            img(texture)
                                .id("image-loupe-sample")
                                .object_fit(gpui::ObjectFit::Fill)
                                .w(px(dwidth as f32))
                                .h(px(dheight as f32)),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// Decode the shown image's real pixels on the background executor: the
/// same decode the canvas and the clipboard use (edit session applied),
/// capped at the viewer's existing pixel budget.
fn decode_source(view: &ImageView, cx: &mut Context<ImageView>) -> Task<()> {
    let Some(job) = view.pixel_job() else {
        return Task::ready(());
    };
    let generation = view.shell.watch.generation();
    cx.spawn(async move |weak, cx| {
        let work = cx
            .background_executor()
            .spawn(async move { (job.decode)() });
        let pixels = work.await.ok();
        let _ = weak.update(cx, |view: &mut ImageView, cx| {
            if !view.loupe.active || view.loupe.generation != generation {
                return;
            }
            view.loupe.load = None;
            view.loupe.source = pixels.map(Arc::new);
            cx.notify();
        });
    })
}
