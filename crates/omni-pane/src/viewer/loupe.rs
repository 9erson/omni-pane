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

type CropRectKey = (u32, u32, u32, u32);

/// The loupe session over one image tab. Inactive is the default.
#[derive(Default)]
pub(crate) struct Loupe {
    active: bool,
    cursor: Option<Point<Pixels>>,
    /// The shown image's real pixels (edit session applied), decoded once
    /// while the loupe is up, under the viewer's existing pixel budget.
    source: Option<Arc<image::RgbaImage>>,
    /// Cached BGRA lens texture and the crop rectangle it was built from.
    rendered: Option<(CropRectKey, Arc<gpui::RenderImage>)>,
    load: Option<Task<()>>,
    /// True after a decode failure so render never retries in a loop until
    /// invalidated by a reload, edit, or toggle.
    failed: bool,
    /// The file-watch generation the source pixels belong to; a reload
    /// invalidates them until the re-decode lands.
    generation: u64,
    /// Incremented on every edit-history change so in-flight decodes for older
    /// edits are discarded.
    edit_revision: u64,
}

impl ImageView {
    /// Toggle Loupe: the shared verb behind the backtick shortcut, the
    /// palette row and the context menu.
    pub(crate) fn toggle_loupe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loupe.dismiss(Some(window), cx) {
            return;
        }
        if self.error.is_some() || !self.probed {
            return;
        }
        self.loupe
            .arm(self.shell.watch.generation(), Some(window), cx);
        self.loupe.load = Some(decode_source(self, cx));
        cx.notify();
    }

    /// Track the cursor while the lens is up; never blocks clicks or pans.
    pub(crate) fn loupe_pointer(&mut self, position: Point<Pixels>) {
        if self.loupe.active() {
            self.loupe.pointer(position);
        }
    }

    #[cfg(test)]
    pub(crate) fn loupe_source_for_test(&self) -> Option<Arc<image::RgbaImage>> {
        self.loupe.source_for_test()
    }

    #[cfg(test)]
    pub(crate) fn loupe_rendered_for_test(&self) -> Option<Arc<gpui::RenderImage>> {
        self.loupe.rendered_for_test()
    }

    #[cfg(test)]
    pub(crate) fn loupe_sample_texture_for_test(
        &mut self,
        rect: (u32, u32, u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Arc<gpui::RenderImage> {
        let source = self.loupe.source.clone().expect("loupe source decoded");
        self.loupe
            .texture_for(source.as_ref(), rect, Some(window), cx)
    }

    /// The lens element for the image surface, or `None`.
    pub(crate) fn loupe_lens(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.loupe.active {
            return None;
        }
        if self.loupe.source.is_none()
            && self.loupe.load.is_none()
            && !self.loupe.failed
            && self.probed
            && self.error.is_none()
        {
            self.loupe.generation = self.shell.watch.generation();
            self.loupe.load = Some(decode_source(self, cx));
            return None;
        }
        let cursor = self.loupe.cursor?;
        let source = self.loupe.source.clone()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let local = (
            f64::from(cursor.x - self.viewport_bounds.origin.x),
            f64::from(cursor.y - self.viewport_bounds.origin.y),
        );
        if !(dw > 0.0 && dh > 0.0) {
            self.loupe.drop_rendered(Some(window), cx);
            return None;
        }
        let Some(sample) = loupe_sample(
            ((local.0 - x) / dw, (local.1 - y) / dh),
            (dw, dh),
            source.dimensions(),
        ) else {
            self.loupe.drop_rendered(Some(window), cx);
            return None;
        };
        let texture = self
            .loupe
            .texture_for(source.as_ref(), sample.source, Some(window), cx);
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

impl Loupe {
    fn arm(&mut self, generation: u64, window: Option<&mut Window>, cx: &mut App) {
        self.drop_rendered(window, cx);
        self.active = true;
        self.generation = generation;
        self.cursor = None;
        self.source = None;
        self.load = None;
        self.failed = false;
    }

    fn drop_rendered(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if let Some((_, old)) = self.rendered.take() {
            cx.drop_image(old, window);
        }
    }

    fn texture_for(
        &mut self,
        source: &image::RgbaImage,
        rect: CropRectKey,
        window: Option<&mut Window>,
        cx: &mut App,
    ) -> Arc<gpui::RenderImage> {
        if let Some((key, texture)) = &self.rendered
            && *key == rect
        {
            return texture.clone();
        }
        let crop = image::imageops::crop_imm(source, rect.0, rect.1, rect.2, rect.3).to_image();
        let next = crate::viewer::rgba_to_render_image(crop);
        if let Some((_, old)) = self.rendered.replace((rect, next.clone())) {
            cx.drop_image(old, window);
        }
        next
    }

    /// Drop the lens. `true` when it was showing.
    pub(crate) fn dismiss(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<ImageView>,
    ) -> bool {
        let was = self.active;
        if was {
            self.active = false;
            self.cursor = None;
            self.source = None;
            self.load = None;
            self.failed = false;
            self.drop_rendered(window, cx);
            cx.notify();
        }
        was
    }

    /// A reload (file change, folder step, committed edit) invalidates the
    /// held pixels and drops any cached GPU texture; the next render while
    /// active triggers a fresh decode.
    pub(crate) fn invalidate(&mut self, window: Option<&mut Window>, cx: &mut App) {
        self.source = None;
        self.load = None;
        self.failed = false;
        self.drop_rendered(window, cx);
    }

    /// Mark the source stale after an edit-history change without requiring a
    /// `Window` handle. The cached texture is replaced/dropped on the next
    /// render or dismiss.
    pub(crate) fn mark_stale(&mut self) {
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.source = None;
        self.load = None;
        self.failed = false;
    }

    pub(crate) fn active(&self) -> bool {
        self.active
    }

    #[cfg(test)]
    pub(crate) fn source_for_test(&self) -> Option<Arc<image::RgbaImage>> {
        self.source.clone()
    }

    #[cfg(test)]
    pub(crate) fn rendered_for_test(&self) -> Option<Arc<gpui::RenderImage>> {
        self.rendered.as_ref().map(|(_, tex)| tex.clone())
    }

    fn pointer(&mut self, position: Point<Pixels>) {
        self.cursor = Some(position);
    }
}

/// Decode the shown image's real pixels on the background executor: the
/// same decode the canvas and the clipboard use, with the edit session
/// (rotate/flip/crop/resize/etc.) applied.
fn decode_source(view: &ImageView, cx: &mut Context<ImageView>) -> Task<()> {
    let Some(job) = view.pixel_job() else {
        return Task::ready(());
    };
    let generation = view.shell.watch.generation();
    let edit_revision = view.loupe.edit_revision;
    let edits = view.edits.clone();
    cx.spawn(async move |weak, cx| {
        let work = cx.background_executor().spawn(async move {
            (job.decode)().map(|pixels| {
                if edits.is_untouched() {
                    pixels
                } else {
                    edits.apply_to_pixels(pixels, 1.0)
                }
            })
        });
        let pixels = work.await.ok();
        let _ = weak.update(cx, |view: &mut ImageView, cx| {
            if !view.loupe.active
                || view.loupe.generation != generation
                || view.loupe.edit_revision != edit_revision
            {
                return;
            }
            view.loupe.load = None;
            view.loupe.failed = pixels.is_none();
            view.loupe.source = pixels.map(Arc::new);
            view.loupe.drop_rendered(None, cx);
            cx.notify();
        });
    })
}
