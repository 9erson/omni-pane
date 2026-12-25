//! Reading the pixels an export writes: upright, straight alpha, sRGB, with
//! the session's edits applied.

use super::encode::{Frame, Sequence, Tag};
use crate::image_edit::ImageEdits;
use crate::image_reps::ImageRepSlot;
use image::RgbaImage;
use std::path::Path;

/// Which of the source's images to read.
#[derive(Clone, Debug)]
pub enum FrameRequest {
    /// The shown still, or the shown container representation.
    Still(Option<ImageRepSlot>),
    /// One animation frame.
    Frame(usize),
    /// Every page, in document order.
    Pages(Vec<ImageRepSlot>),
    /// Every animation frame, with its delay.
    Animation,
}

/// What the edit session adds to the written file.
pub fn tag_for(edits: &ImageEdits) -> Tag {
    Tag {
        profile: edits.session_profile().map(|(_, data)| data.to_vec()),
        dpi: edits.dpi_override(),
        ..Tag::default()
    }
}

/// Undo the premultiplication of the ImageIO seam's buffers.
fn straight_alpha(mut pixels: RgbaImage) -> RgbaImage {
    for pixel in pixels.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for c in 0..3 {
                pixel[c] = ((u32::from(pixel[c]) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    pixels
}

fn decode_still(path: &Path, slot: Option<ImageRepSlot>) -> Result<RgbaImage, String> {
    use crate::media_transforms::{
        decode_native_image_auxiliary, decode_native_image_frame, decode_upright,
    };
    let seam = match slot {
        Some(ImageRepSlot::Auxiliary(kind)) => decode_native_image_auxiliary(path, kind, None)?,
        Some(ImageRepSlot::Frame(index) | ImageRepSlot::TiffPage { index, .. }) => {
            decode_native_image_frame(path, index, None)?
        }
        Some(ImageRepSlot::Primary) => decode_native_image_frame(path, 0, None)?,
        Some(ImageRepSlot::ComicPage(index)) => {
            return crate::comics::decode_page(path, index, None)
                .map(|page| page.into_rgba8())
                .map_err(|e| format!("{e:#}"));
        }
        // PNG and JPEG decode color-managed with straight alpha already;
        // ImageIO color-matches everything else.
        None => match crate::viewer::detect_image_format(path) {
            Some("PNG" | "JPEG") => return decode_upright(path),
            _ if crate::image_decoder::image_decoder().is_some() => {
                decode_native_image_frame(path, 0, None)?
            }
            _ => return decode_upright(path),
        },
    };
    Ok(straight_alpha(seam.into_rgba8()))
}

/// The requested frames of `path` as the canvas shows them.
pub fn load(path: &Path, request: &FrameRequest, edits: &ImageEdits) -> Result<Sequence, String> {
    let edited = |pixels| edits.apply_to_pixels(pixels, 1.0);
    Ok(match request {
        FrameRequest::Still(slot) => Sequence::still(edited(decode_still(path, *slot)?)),
        FrameRequest::Frame(index) => {
            let pixels = crate::animation::decode_animation_frame(path, *index)?;
            let streamed = matches!(
                crate::viewer::detect_image_format(path),
                Some("GIF" | "WebP" | "PNG")
            );
            Sequence::still(edited(if streamed {
                pixels
            } else {
                straight_alpha(pixels)
            }))
        }
        FrameRequest::Pages(slots) => {
            let mut budget = ByteBudget::default();
            let mut frames = Vec::with_capacity(slots.len());
            for slot in slots {
                let pixels = edited(decode_still(path, Some(*slot))?);
                budget.charge(&pixels)?;
                frames.push(Frame::still(pixels));
            }
            Sequence {
                frames,
                loop_plays: 0,
            }
        }
        FrameRequest::Animation => {
            let mut budget = ByteBudget::default();
            let mut frames = Vec::new();
            crate::animation::for_each_full_frame(path, |pixels, delay_ms, premultiplied| {
                let pixels = edited(if premultiplied {
                    straight_alpha(pixels)
                } else {
                    pixels
                });
                budget.charge(&pixels)?;
                frames.push(Frame { pixels, delay_ms });
                Ok(())
            })?;
            Sequence {
                frames,
                loop_plays: super::encode::loop_plays(path),
            }
        }
    })
}

/// The most decoded pixel data one multi-frame export holds.
const MULTI_FRAME_BYTE_BUDGET: usize = 1024 * 1024 * 1024;

#[derive(Default)]
struct ByteBudget(usize);

impl ByteBudget {
    fn charge(&mut self, pixels: &RgbaImage) -> Result<(), String> {
        self.0 += pixels.as_raw().len();
        if self.0 > MULTI_FRAME_BYTE_BUDGET {
            return Err("Too many pixels to export every frame; export one at a time".into());
        }
        Ok(())
    }
}
