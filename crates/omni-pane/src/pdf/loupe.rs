//! The floating Loupe / Magnifier (#462) over PDF pages: a
//! cursor-following lens sampling a magnified raster of the current page,
//! without changing the tab's zoom state. `pdf.rs` keeps only small hooks;
//! the state machine and painting live here.

use super::PdfView;
use gpui::{
    AnyElement, App, Context, IntoElement, Pixels, Point, Task, Window, div, img, prelude::*, px,
};
use gpui_component::ActiveTheme as _;
use omni_core::presentation::{LOUPE_MAGNIFICATION, LOUPE_SIZE, loupe_sample};
use std::sync::Arc;

/// The loupe session over one PDF tab. Inactive is the default.
#[derive(Default)]
pub(crate) struct PdfLoupe {
    active: bool,
    cursor: Option<Point<Pixels>>,
    /// The page the held raster belongs to; turning the page invalidates.
    page: u32,
    source: Option<Arc<image::RgbaImage>>,
    load: Option<Task<()>>,
    /// The file-watch generation the raster belongs to; a reload
    /// invalidates it until the re-request lands.
    generation: u64,
}

impl PdfView {
    /// Toggle Loupe: the shared verb behind the backtick shortcut, the
    /// palette row and the context menu.
    pub(crate) fn toggle_loupe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        toggle(self, window, cx);
    }

    /// Escape dismissal: `true` when the lens was up and is now gone. The
    /// find bar's own Escape binding (`CloseFind`) keeps working when the
    /// lens is down, so this must run ahead of it.
    pub(crate) fn dismiss_loupe(&mut self, cx: &mut Context<Self>) -> bool {
        dismiss(self, cx)
    }

    /// Track the cursor while the lens is up; never blocks clicks. `true`
    /// when the lens moved and the surface must repaint.
    pub(crate) fn loupe_pointer(&mut self, position: Point<Pixels>) -> bool {
        if self.loupe.active {
            self.loupe.cursor = Some(position);
            true
        } else {
            false
        }
    }

    /// The lens element over the page area, or `None`.
    pub(crate) fn loupe_lens(&self, cx: &App) -> Option<AnyElement> {
        lens(self, cx)
    }
}

pub(super) fn toggle(view: &mut PdfView, _window: &mut Window, cx: &mut Context<PdfView>) {
    if dismiss(view, cx) {
        return;
    }
    if !view.probed || view.error.is_some() || view.page_sizes.is_empty() {
        return;
    }
    let page = view.current_page;
    // The lens shows the page at magnification × the tab's own zoom, so
    // the sampled raster is requested at exactly that scale (the shared
    // raster budget still caps it).
    let scale = (view.current_effective_scale() * LOUPE_MAGNIFICATION).max(0.1);
    let Some((rx, _natural)) = view.spawn_page_raster_reply(page, scale) else {
        return;
    };
    view.loupe.active = true;
    view.loupe.page = page;
    view.loupe.generation = view.shell.watch.generation();
    view.loupe.cursor = None;
    view.loupe.source = None;
    view.loupe.load = Some(request_source(view, rx, cx));
    cx.notify();
}

pub(super) fn dismiss(view: &mut PdfView, cx: &mut Context<PdfView>) -> bool {
    let was = view.loupe.active;
    if was {
        view.loupe = PdfLoupe::default();
        cx.notify();
    }
    was
}

fn request_source(
    view: &PdfView,
    rx: futures::channel::oneshot::Receiver<Result<super::RasterBitmap, String>>,
    cx: &mut Context<PdfView>,
) -> Task<()> {
    let generation = view.shell.watch.generation();
    let page = view.current_page;
    cx.spawn(async move |weak, cx| {
        let pixels = match rx.await {
            Ok(Ok(bitmap)) => bitmap.into_rgba_image().map(Arc::new),
            _ => None,
        };
        let _ = weak.update(cx, |view: &mut PdfView, cx| {
            if !view.loupe.active || view.loupe.generation != generation || view.loupe.page != page
            {
                return;
            }
            view.loupe.load = None;
            view.loupe.source = pixels;
            cx.notify();
        });
    })
}

/// The lens element, or `None` while idle, before the first cursor
/// position, before the raster lands, or off the page cards.
fn lens(view: &PdfView, cx: &App) -> Option<AnyElement> {
    if !view.loupe.active {
        return None;
    }
    let cursor = view.loupe.cursor?;
    let source = view.loupe.source.as_ref()?;
    // The cursor's normalized point inside the page card it sits on, and
    // that card's displayed size.
    let (page, rx, ry) = view.pdf_page_point(cursor, false)?;
    let scale = view.current_effective_scale();
    let (pw, ph) = view.page_sizes.get(page)?;
    let sample = loupe_sample(
        (f64::from(rx), f64::from(ry)),
        (pw * scale, ph * scale),
        source.dimensions(),
    )?;
    let local = (
        f64::from(cursor.x - view.viewport_bounds.origin.x),
        f64::from(cursor.y - view.viewport_bounds.origin.y),
    );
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
            .id("pdf-loupe")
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
                            .id("pdf-loupe-sample")
                            .object_fit(gpui::ObjectFit::Fill)
                            .w(px(dwidth as f32))
                            .h(px(dheight as f32)),
                    ),
            )
            .into_any_element(),
    )
}
