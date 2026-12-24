//! The floating Loupe / Magnifier (#462) over PDF pages: a
//! cursor-following lens sampling a magnified raster of the hovered page,
//! without changing the tab's zoom state. `pdf.rs` keeps only small hooks;
//! the state machine and painting live here.

use super::PdfView;
use gpui::{
    AnyElement, App, Context, IntoElement, Pixels, Point, Task, Window, div, img, prelude::*, px,
};
use gpui_component::ActiveTheme as _;
use omni_core::presentation::{LOUPE_MAGNIFICATION, LOUPE_SIZE, loupe_sample};
use std::sync::Arc;

type CropRectKey = (u32, u32, u32, u32);

/// The loupe session over one PDF tab. Inactive is the default.
#[derive(Default)]
pub(crate) struct PdfLoupe {
    active: bool,
    cursor: Option<Point<Pixels>>,
    /// The page the held raster belongs to; hovering another page invalidates
    /// and re-requests a raster for that page.
    page: u32,
    source: Option<Arc<image::RgbaImage>>,
    /// Cached BGRA lens texture and the crop rectangle it was built from.
    rendered: Option<(u32, CropRectKey, Arc<gpui::RenderImage>)>,
    load: Option<Task<()>>,
    /// True after a raster request failed so render never retries in a loop
    /// until page change, reload, or toggle.
    failed: bool,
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
    pub(crate) fn dismiss_loupe(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        dismiss(self, window, cx)
    }

    /// Track the cursor while the lens is up; never blocks clicks. `true`
    /// when the lens moved and the surface must repaint.
    pub(crate) fn loupe_pointer(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.loupe.active {
            return false;
        }
        self.loupe.cursor = Some(position);
        if let Some((page, _, _)) = self.pdf_page_point(position, false)
            && page as u32 != self.loupe.page
        {
            request_page(self, page as u32, Some(window), cx);
        }
        true
    }

    /// The lens element over the page area, or `None`.
    pub(crate) fn loupe_lens(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        lens(self, window, cx)
    }
}

pub(super) fn toggle(view: &mut PdfView, window: &mut Window, cx: &mut Context<PdfView>) {
    if dismiss(view, Some(window), cx) {
        return;
    }
    if !view.probed || view.error.is_some() || view.page_sizes.is_empty() {
        return;
    }
    let page = view.current_page;
    view.loupe.active = true;
    view.loupe.cursor = None;
    request_page(view, page, Some(window), cx);
    cx.notify();
}

pub(super) fn dismiss(
    view: &mut PdfView,
    window: Option<&mut Window>,
    cx: &mut Context<PdfView>,
) -> bool {
    let was = view.loupe.active;
    if was {
        drop_rendered(&mut view.loupe, window, cx);
        view.loupe = PdfLoupe::default();
        cx.notify();
    }
    was
}

pub(super) fn invalidate(
    view: &mut PdfView,
    window: Option<&mut Window>,
    cx: &mut Context<PdfView>,
) {
    drop_rendered(&mut view.loupe, window, cx);
    view.loupe.source = None;
    view.loupe.load = None;
    view.loupe.failed = false;
}

fn drop_rendered(loupe: &mut PdfLoupe, window: Option<&mut Window>, cx: &mut App) {
    if let Some((_, _, old)) = loupe.rendered.take() {
        cx.drop_image(old, window);
    }
}

fn request_page(
    view: &mut PdfView,
    page: u32,
    window: Option<&mut Window>,
    cx: &mut Context<PdfView>,
) {
    drop_rendered(&mut view.loupe, window, cx);
    view.loupe.page = page;
    view.loupe.generation = view.shell.watch.generation();
    view.loupe.source = None;
    view.loupe.load = None;
    view.loupe.failed = false;
    // The lens shows the page at magnification × the tab's own zoom, so
    // the sampled raster is requested at exactly that scale (the shared
    // raster budget still caps it).
    let scale = (view.current_effective_scale() * LOUPE_MAGNIFICATION).max(0.1);
    let Some((rx, _natural)) = view.spawn_page_raster_reply(page, scale) else {
        return;
    };
    view.loupe.load = Some(request_source(view, page, rx, cx));
}

fn request_source(
    view: &PdfView,
    page: u32,
    rx: futures::channel::oneshot::Receiver<Result<super::RasterBitmap, String>>,
    cx: &mut Context<PdfView>,
) -> Task<()> {
    let generation = view.shell.watch.generation();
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
            view.loupe.failed = pixels.is_none();
            view.loupe.source = pixels;
            drop_rendered(&mut view.loupe, None, cx);
            cx.notify();
        });
    })
}

fn texture_for(
    loupe: &mut PdfLoupe,
    page: u32,
    source: &image::RgbaImage,
    rect: CropRectKey,
    window: &mut Window,
    cx: &mut App,
) -> Arc<gpui::RenderImage> {
    if let Some((cached_page, key, texture)) = &loupe.rendered
        && *cached_page == page
        && *key == rect
    {
        return texture.clone();
    }
    let crop = image::imageops::crop_imm(source, rect.0, rect.1, rect.2, rect.3).to_image();
    let next = crate::viewer::rgba_to_render_image(crop);
    if let Some((_, _, old)) = loupe.rendered.replace((page, rect, next.clone())) {
        cx.drop_image(old, Some(window));
    }
    next
}

/// The lens element, or `None` while idle, before the first cursor
/// position, before the raster lands, or off the page cards.
fn lens(view: &mut PdfView, window: &mut Window, cx: &mut Context<PdfView>) -> Option<AnyElement> {
    if !view.loupe.active {
        return None;
    }
    let cursor = view.loupe.cursor?;
    // The cursor's normalized point inside the page card it sits on, and
    // that card's displayed size.
    let Some((page, rx, ry)) = view.pdf_page_point(cursor, false) else {
        drop_rendered(&mut view.loupe, Some(window), cx);
        return None;
    };
    let page_index = page as u32;
    if page_index != view.loupe.page {
        request_page(view, page_index, Some(window), cx);
        return None;
    }
    if view.loupe.source.is_none()
        && view.loupe.load.is_none()
        && !view.loupe.failed
        && view.probed
        && view.error.is_none()
        && !view.page_sizes.is_empty()
    {
        let clamped = page_index.min((view.page_sizes.len() - 1) as u32);
        request_page(view, clamped, Some(window), cx);
        return None;
    }
    let source = view.loupe.source.clone()?;
    let scale = view.current_effective_scale();
    let &(pw, ph) = view.page_sizes.get(page)?;
    let Some(sample) = loupe_sample(
        (f64::from(rx), f64::from(ry)),
        (pw * scale, ph * scale),
        source.dimensions(),
    ) else {
        drop_rendered(&mut view.loupe, Some(window), cx);
        return None;
    };
    let local = (
        f64::from(cursor.x - view.viewport_bounds.origin.x),
        f64::from(cursor.y - view.viewport_bounds.origin.y),
    );
    let texture = texture_for(
        &mut view.loupe,
        page_index,
        source.as_ref(),
        sample.source,
        window,
        cx,
    );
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
