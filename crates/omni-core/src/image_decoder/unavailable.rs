//! Where there is no ImageIO: nothing is probed, and a decode names the reason.

use super::ImageIODecoder;
use crate::image_reps::{ImageAuxKind, ImageRepresentation};
use crate::media_transforms::NativeImageInfo;
use std::path::Path;

const NEEDS_MACOS: &str = "Opening this image format needs macOS";

impl ImageIODecoder {
    pub fn probe(&self, _: &Path) -> Option<NativeImageInfo> {
        None
    }

    pub fn decode(&self, _: &Path, _: Option<u32>) -> Result<image::DynamicImage, String> {
        Err(NEEDS_MACOS.into())
    }

    pub fn sequence_timing(&self, _: &Path) -> Option<crate::animation::SequenceTiming> {
        None
    }

    pub fn frame_representations(&self, _: &Path, _: &str) -> Vec<ImageRepresentation> {
        Vec::new()
    }

    pub fn decode_frame(
        &self,
        _: &Path,
        _: usize,
        _: Option<u32>,
    ) -> Result<image::DynamicImage, String> {
        Err(NEEDS_MACOS.into())
    }

    pub fn decode_auxiliary(
        &self,
        _: &Path,
        _: ImageAuxKind,
        _: Option<u32>,
    ) -> Result<image::DynamicImage, String> {
        Err(NEEDS_MACOS.into())
    }
}
