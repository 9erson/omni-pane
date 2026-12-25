//! Visual Content Overlay (#601): each aligned pair rendered at one scale and
//! composited by `omni_core::pdf_compare::overlay`. Only the pairs on screen
//! keep their rasters.

use super::*;
use omni_core::pdf_compare::{overlay, percent};
use std::future::Future;

/// Pixels across the wider page of a pair. Fixed, so the percentage on screen
/// is the one the report records.
const SHEET_PIXELS: f64 = 1200.;

type Pages = Arc<(RgbaImage, RgbaImage)>;

#[derive(Default)]
pub(super) struct OverlayPage {
    pair: Option<(Option<usize>, Option<usize>)>,
    pages: Option<Pages>,
    /// The composite, the style it was drawn with and its changed ratio.
    drawn: Option<(OverlayStyle, Arc<RenderImage>, f32)>,
    error: Option<String>,
    task: Option<Task<()>>,
    /// The style `task` is drawing.
    drawing: Option<OverlayStyle>,
}

impl OverlayPage {
    #[cfg(test)]
    pub(super) fn ratio(&self) -> Option<f32> {
        self.drawn.as_ref().map(|d| d.2)
    }
}

impl CompareView {
    /// Both pages of `pair` at the same pixels per point; a missing side is
    /// blank.
    pub(super) fn pair_rasters(
        &self,
        pair: PagePair,
    ) -> impl Future<Output = Result<(RgbaImage, RgbaImage), String>> + use<> {
        let size = |side: usize, page: Option<usize>| {
            page.and_then(|p| self.loaded(side)?.sizes.get(p).copied())
        };
        let sizes = [size(0, pair.a), size(1, pair.b)];
        let widest = sizes.iter().flatten().fold(1.0_f64, |w, s| w.max(s.0));
        let scale = SHEET_PIXELS / widest;
        let requests = [(0, pair.a), (1, pair.b)].map(|(side, page)| {
            let (w, h) = sizes[side]?;
            let pixels = |v: f64| (v * scale).round().clamp(1., 4000.) as u32;
            Some(self.request_raster(side, page?, pixels(w), pixels(h)))
        });
        async move {
            let failed = || "A page could not be rendered".to_owned();
            let mut pages = Vec::with_capacity(2);
            for request in requests {
                pages.push(match request {
                    None => RgbaImage::new(0, 0),
                    Some(answer) => answer
                        .ok_or_else(failed)?
                        .await
                        .map_err(|_| failed())??
                        .into_rgba_image()
                        .ok_or_else(failed)?,
                });
            }
            let b = pages.pop().ok_or_else(failed)?;
            let a = pages.pop().ok_or_else(failed)?;
            Ok((a, b))
        }
    }

    /// Render and composite row `index` unless it is current or under way.
    pub(super) fn want_overlay(&mut self, index: usize, pair: PagePair, cx: &mut Context<Self>) {
        let style = self.style;
        let page = self.overlays.entry(index).or_default();
        if page.pair != Some((pair.a, pair.b)) {
            *page = OverlayPage {
                pair: Some((pair.a, pair.b)),
                drawn: page.drawn.take(),
                ..Default::default()
            };
        } else if page.drawing.is_some()
            || page.error.is_some()
            || page.drawn.as_ref().is_some_and(|d| d.0 == style)
        {
            return;
        }
        page.drawing = Some(style);
        let cached = page.pages.clone();
        let render = cached.is_none().then(|| self.pair_rasters(pair));
        let task = cx.spawn(async move |this, cx| {
            let pages = match (cached, render) {
                (Some(pages), _) => Ok(pages),
                (None, Some(render)) => render.await.map(Arc::new),
                (None, None) => return,
            };
            let drawn = match pages {
                Ok(pages) => {
                    let input = pages.clone();
                    let (image, ratio) = cx
                        .background_executor()
                        .spawn(async move {
                            let drawn = overlay(&input.0, &input.1, style);
                            let mut image = drawn.image;
                            for pixel in image.pixels_mut() {
                                pixel.0.swap(0, 2);
                            }
                            (image, drawn.changed)
                        })
                        .await;
                    let image = Arc::new(RenderImage::new([Frame::new(image)]));
                    Ok((pages, image, ratio))
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                let Some(page) = this.overlays.get_mut(&index) else {
                    return;
                };
                page.drawing = None;
                match drawn {
                    Ok((pages, image, ratio)) => {
                        page.pages = Some(pages);
                        if let Some((_, old, _)) = page.drawn.replace((style, image, ratio)) {
                            cx.drop_image(old, None);
                        }
                    }
                    Err(error) => page.error = Some(error),
                }
                cx.notify();
            });
        });
        if let Some(page) = self.overlays.get_mut(&index) {
            page.task = Some(task);
        }
    }

    /// Drop every composite, or those not in `keep`.
    pub(super) fn clear_overlays(
        &mut self,
        keep: Option<(&HashSet<usize>, &mut Window)>,
        cx: &mut App,
    ) {
        let (keep, mut window) = keep.map_or((None, None), |(k, w)| (Some(k), Some(w)));
        self.overlays.retain(|index, page| {
            let kept = keep.is_some_and(|k| k.contains(index));
            if !kept && let Some((_, image, _)) = page.drawn.take() {
                cx.drop_image(image, window.as_deref_mut());
            }
            kept
        });
    }

    pub(super) fn overlay_card(
        &self,
        index: usize,
        (w, h): (f32, f32),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let page = self.overlays.get(&index);
        let caption = page.and_then(|p| {
            p.error
                .clone()
                .or_else(|| Some(format!("{} differs", percent(p.drawn.as_ref()?.2))))
        });
        let image = page.and_then(|p| Some(p.drawn.as_ref()?.1.clone()));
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
                    .border_1()
                    .border_color(cx.theme().border)
                    .children(image.map(|image| img(image).size_full()))
                    .children(caption.map(|caption| {
                        div()
                            .absolute()
                            .top_1()
                            .right_1()
                            .px_1()
                            .rounded_sm()
                            .bg(cx.theme().muted)
                            .text_color(cx.theme().foreground)
                            .child(caption)
                    })),
            )
            .into_any_element()
    }
}
