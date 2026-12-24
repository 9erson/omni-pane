//! The non-destructive view orientation: rotated copies of the decoded
//! frames, derived off the main thread and painted in place of the originals.

use super::ImageView;
use gpui::{Context, RenderImage, Window};
use image::{Frame, RgbaImage};
use omni_core::image_view::ViewOrientation;
use std::sync::Arc;

/// Decoded frames turned for display, keyed by what they were made from.
pub(crate) struct Turned {
    source: gpui::ImageId,
    orientation: ViewOrientation,
    /// `None` while the background turn runs.
    pub(crate) image: Option<Arc<RenderImage>>,
}

/// Every frame of `source` turned by `orientation`. Channel order does not
/// matter to geometry, so the BGRA buffers are turned as they are.
fn turn_frames(source: &RenderImage, orientation: ViewOrientation) -> Option<Arc<RenderImage>> {
    let mut frames = Vec::with_capacity(source.frame_count());
    for index in 0..source.frame_count() {
        let size = source.size(index);
        let pixels = RgbaImage::from_raw(
            size.width.0 as u32,
            size.height.0 as u32,
            source.as_bytes(index)?.to_vec(),
        )?;
        frames.push(Frame::from_parts(
            orientation.apply(pixels),
            0,
            0,
            source.delay(index),
        ));
    }
    Some(Arc::new(RenderImage::new(frames)))
}

impl ImageView {
    pub(crate) fn with_orientation(mut self, orientation: ViewOrientation) -> Self {
        self.orientation = orientation;
        // The restored view is the session's on-disk baseline: display state
        // from a previous visit, never an unsaved edit of this one.
        self.edits = omni_core::image_edit::ImageEdits::new(orientation);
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

    /// The size the image has on screen, which zoom and pan are relative to.
    pub(super) fn display_dimensions(&self) -> Option<(u32, u32)> {
        self.dimensions
            .map(|size| self.orientation.display_size(size))
    }

    pub(super) fn set_orientation(&mut self, orientation: ViewOrientation) {
        self.orientation = orientation;
        // A selection drawn on the previous view no longer lines up.
        if self.crop.is_some() {
            self.crop = Some(Default::default());
        }
        self.clamp_current_pan();
    }

    pub(super) fn drop_turned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(image) = self.turned.take().and_then(|turned| turned.image) {
            cx.drop_image(image, Some(window));
        }
    }

    /// The turned copy of `source`, starting the background turn when the
    /// source or orientation changed.
    pub(super) fn turned_image(
        &mut self,
        source: Arc<RenderImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        let orientation = self.orientation;
        if let Some(turned) = &self.turned
            && turned.source == source.id
            && turned.orientation == orientation
        {
            return turned.image.clone();
        }
        self.drop_turned(window, cx);
        let id = source.id;
        self.turned = Some(Turned {
            source: id,
            orientation,
            image: None,
        });
        let work = cx
            .background_executor()
            .spawn(async move { turn_frames(&source, orientation) });
        cx.spawn(async move |this, cx| {
            let image = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(turned) = &mut this.turned
                    && turned.source == id
                    && turned.orientation == orientation
                {
                    turned.image = image;
                    cx.notify();
                }
            });
        })
        .detach();
        None
    }
}
