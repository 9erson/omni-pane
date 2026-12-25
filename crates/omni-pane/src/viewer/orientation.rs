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
    /// The active Soft Proof's name (#451), so toggling or re-choosing a
    /// proof re-derives. The bytes ride with the work, not the key.
    proof: Option<String>,
    /// `None` while the background derivation runs.
    pub(crate) image: Option<Arc<RenderImage>>,
}

/// The display rasters hold BGRA bytes (GPUI's metal layout), but every
/// model pass here — the committed-op replay, the #450 preview draft and
/// the #451 ColorSync matching passes — needs true RGBA channel order.
fn swap_rb(mut pixels: RgbaImage) -> RgbaImage {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    pixels
}

/// The #451 display passes over one derived frame: the session's profile
/// tag first (an assignment previews the reinterpretation of the values in
/// the assigned space, exactly like Preview's Assign Profile), then the
/// Soft Proof simulation when it is on. Both run through omni-core's
/// ColorSync seam and leave the file untouched.
fn apply_color_display_passes(
    mut pixels: RgbaImage,
    edits: &ImageEdits,
    proof: Option<&[u8]>,
) -> RgbaImage {
    let tag = edits.session_profile().map(|(_, data)| data);
    if let Some(tag) = tag
        && let Some(matched) = omni_core::image_colorsync::to_srgb(&pixels, Some(tag))
    {
        pixels = matched;
    }
    if let Some(proof) = proof
        && let Some(proofed) = omni_core::image_colorsync::soft_proof(&pixels, proof)
    {
        pixels = proofed;
    }
    pixels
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
    proof: Option<&[u8]>,
) -> Option<Arc<RenderImage>> {
    let mut frames = Vec::with_capacity(source.frame_count());
    for index in 0..source.frame_count() {
        let size = source.size(index);
        let pixels = RgbaImage::from_raw(
            size.width.0 as u32,
            size.height.0 as u32,
            source.as_bytes(index)?.to_vec(),
        )?;
        // The canvas raster is BGRA (see rgba_to_bgra_frame), but the
        // committed ops, the preview draft and the matching passes all
        // read true RGBA — exactly the bytes the committed save path
        // applies — so swap once in and once out, painting BGRA back.
        let mut pixels = swap_rb(pixels);
        let pixels = edits.apply_to_pixels(pixels, scale);
        let mut pixels = if preview.is_neutral() {
            pixels
        } else {
            preview.apply(pixels)
        };
        pixels = apply_color_display_passes(pixels, edits, proof);
        let pixels = swap_rb(pixels);
        frames.push(Frame::from_parts(pixels, 0, 0, source.delay(index)));
    }
    Some(Arc::new(RenderImage::new(frames)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::rgba_to_render_image;

    /// #450 regression: the preview fold once ran the draft over the
    /// canvas' BGRA bytes as if they were RGBA, so temperature and tint
    /// acted on swapped channels. The derived preview must equal the
    /// model's RGBA `apply` output — exactly what Apply commits —
    /// repainted in the canvas' BGRA order.
    #[test]
    fn preview_matches_the_committed_result_on_bgra_canvas_bytes() {
        let rgba = RgbaImage::from_fn(2, 1, |x, _| match x {
            0 => image::Rgba([200, 30, 40, 255]),
            _ => image::Rgba([30, 40, 200, 255]),
        });
        let source = rgba_to_render_image(rgba.clone());
        let edits = ImageEdits::new(ViewOrientation::default());
        let preview = ColorAdjustments::default()
            .with_temperature(1.0)
            .with_tint(0.5);
        let derived = derive_frames(&source, &edits, 1.0, &preview, None).unwrap();
        let expected = swap_rb(preview.apply(rgba));
        assert_eq!(derived.as_bytes(0).unwrap(), expected.as_raw());
    }

    /// The committed-op replay is channel-sensitive too: an already-applied
    /// Adjust Color step folds over the same canvas, so it must hit true
    /// RGBA as well, or the preview drifts from the committed pixels.
    #[test]
    fn committed_adjust_color_replays_on_true_rgba_in_the_preview() {
        let rgba = RgbaImage::from_fn(2, 1, |_, _| image::Rgba([180, 50, 60, 255]));
        let source = rgba_to_render_image(rgba.clone());
        let mut edits = ImageEdits::new(ViewOrientation::default());
        edits.apply(omni_core::image_edit::ImageEditOp::AdjustColor(
            ColorAdjustments::default().with_temperature(1.0),
        ));
        let derived =
            derive_frames(&source, &edits, 1.0, &ColorAdjustments::default(), None).unwrap();
        let expected = swap_rb(edits.apply_to_pixels(rgba, 1.0));
        assert_eq!(derived.as_bytes(0).unwrap(), expected.as_raw());
    }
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
        self.selection.cancel_gesture();
        // Markup selection and in-flight gestures are transient too: the
        // indices and the pixels they were drawn against just moved
        // (#454). The armed tool and palette color stay.
        self.markup.selected = None;
        self.markup.drag = None;
        self.markup.draft = None;
        self.markup.callout = None;
        self.callout_sub = None;
        self.markup.poly_points.clear();
        self.loupe.mark_stale();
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
        let proof = self
            .active_proof()
            .map(|(name, data)| (name.to_owned(), data.to_vec()));
        // The display raster is the file's pixels thumbnailed: one uniform
        // scale maps full-resolution crop/resize geometry onto it.
        let scale = self
            .dimensions
            .map(|dims| {
                let base_w = f64::from(edits.base_view().display_size(dims).0.max(1));
                f64::from(source.size(0).width.0.max(1)) / base_w
            })
            .unwrap_or(1.0);
        let proof_key = proof.as_ref().map(|(name, _)| name.clone());
        let work_proof_key = proof_key.clone();
        if let Some(turned) = &self.turned
            && turned.source == source.id
            && turned.edits == edits
            && turned.preview == preview
            && turned.proof == proof_key
        {
            return turned.image.clone();
        }
        self.drop_turned(window, cx);
        let id = source.id;
        self.turned = Some(Turned {
            source: id,
            edits: edits.clone(),
            preview,
            proof: proof_key,
            image: None,
        });
        let work_edits = edits.clone();
        let work_preview = preview;
        let work_proof = proof.map(|(_, data)| data);
        let work = cx.background_executor().spawn(async move {
            derive_frames(
                &source,
                &work_edits,
                scale,
                &work_preview,
                work_proof.as_deref(),
            )
        });
        cx.spawn(async move |this, cx| {
            let image = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(turned) = &mut this.turned
                    && turned.source == id
                    && turned.edits == edits
                    && turned.preview == preview
                    && turned.proof == work_proof_key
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
