//! The non-destructive display derivation: turned, cropped and resampled
//! copies of the decoded frames (#447, #448), derived off the main thread
//! and painted in place of the originals.

use super::ImageView;
use gpui::{Context, RenderImage, Window};
use image::{Frame, RgbaImage};
use omni_core::image_adjust::ColorAdjustments;
use omni_core::image_edit::ImageEdits;
use omni_core::image_view::ViewOrientation;
use std::sync::Arc;

/// Decoded frames derived for display, keyed by what they were made from.
pub(crate) struct Turned {
    source: gpui::ImageId,
    edits: ImageEdits,
    /// The Adjust Color panel's draft folded in as the live preview (#450);
    /// neutral while the panel is closed, so the key stays cheap to compare.
    preview: ColorAdjustments,
    /// `None` while the background derivation runs.
    pub(crate) image: Option<Arc<RenderImage>>,
}

/// Every frame of `source` derived through `edits`, with the Adjust Color
/// draft (#450) folded on top. `scale` maps the session's full-resolution
/// geometry onto a downscaled display raster, so crops and resizes land
/// where the full pixels would.
fn derive_frames(
    source: &RenderImage,
    edits: &ImageEdits,
    scale: f64,
    preview: &ColorAdjustments,
) -> Option<Arc<RenderImage>> {
    let mut frames = Vec::with_capacity(source.frame_count());
    for index in 0..source.frame_count() {
        let size = source.size(index);
        let pixels = RgbaImage::from_raw(
            size.width.0 as u32,
            size.height.0 as u32,
            source.as_bytes(index)?.to_vec(),
        )?;
        let pixels = edits.apply_to_pixels(pixels, scale);
        let pixels = if preview.is_neutral() {
            pixels
        } else {
            preview.apply(pixels)
        };
        frames.push(Frame::from_parts(pixels, 0, 0, source.delay(index)));
    }
    Some(Arc::new(RenderImage::new(frames)))
}

impl ImageView {
    pub(crate) fn with_orientation(mut self, orientation: ViewOrientation) -> Self {
        // The restored view is the session's on-disk baseline: display state
        // from a previous visit, never an unsaved edit of this one.
        self.edits = ImageEdits::new(orientation);
        self
    }

    /// Record the owning tab's id, so the first edit can promote a preview
    /// tab exactly like an edited PDF or text tab (#447).
    pub(crate) fn with_tab_id(mut self, tab: omni_core::Id) -> Self {
        self.tab_id = Some(tab);
        self
    }

    #[cfg(test)]
    pub(crate) fn shown_size(&self) -> Option<(u32, u32)> {
        self.display_dimensions()
    }

    /// The size the image has on screen, which zoom and pan are relative to:
    /// every recorded op's geometry folded over the file's dimensions.
    pub(super) fn display_dimensions(&self) -> Option<(u32, u32)> {
        self.dimensions.map(|size| self.edits.display_size(size))
    }

    /// A history change re-derived the canvas: a selection drawn on the
    /// previous pixels no longer lines up, and pan clamps to the new size.
    pub(super) fn after_history_change(&mut self) {
        if self.crop.is_some() {
            self.crop = Some(Default::default());
        }
        // The selection is transient: its pixels changed under it (#449).
        self.selection.committed = None;
        self.clamp_current_pan();
    }

    pub(super) fn drop_turned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(image) = self.turned.take().and_then(|turned| turned.image) {
            cx.drop_image(image, Some(window));
        }
    }

    /// The derived copy of `source`, starting the background derivation when
    /// the source, the edit session or the Adjust Color draft (#450) changed.
    pub(super) fn turned_image(
        &mut self,
        source: Arc<RenderImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let edits = self.edits.clone();
        let preview = self.adjust_preview().unwrap_or_default();
        // The display raster is the file's pixels thumbnailed: one uniform
        // scale maps full-resolution crop/resize geometry onto it.
        let scale = self
            .dimensions
            .map(|dims| {
                let base_w = f64::from(edits.base_view().display_size(dims).0.max(1));
                f64::from(source.size(0).width.0.max(1)) / base_w
            })
            .unwrap_or(1.0);
        if let Some(turned) = &self.turned
            && turned.source == source.id
            && turned.edits == edits
            && turned.preview == preview
        {
            return turned.image.clone();
        }
        self.drop_turned(window, cx);
        let id = source.id;
        self.turned = Some(Turned {
            source: id,
            edits: edits.clone(),
            preview,
            image: None,
        });
        let work_edits = edits.clone();
        let work_preview = preview;
        let work = cx
            .background_executor()
            .spawn(async move { derive_frames(&source, &work_edits, scale, &work_preview) });
        cx.spawn(async move |this, cx| {
            let image = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(turned) = &mut this.turned
                    && turned.source == id
                    && turned.edits == edits
                    && turned.preview == preview
                {
                    turned.image = image;
                    // A fresh previewed raster is the histogram's source
                    // (#450); the debounced rebin may have found nothing on
                    // its last tick, so it retries now that one exists.
                    if this.adjust.is_some() {
                        this.schedule_histogram(cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        None
    }
}
