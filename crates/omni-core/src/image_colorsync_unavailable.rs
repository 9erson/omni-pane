//! Where there is no ColorSync: no profile can be applied, so callers keep the
//! values they have or refuse, as they do for an unusable profile on macOS.

use image::RgbaImage;

pub fn named_space_icc_data(_: &str) -> Option<Vec<u8>> {
    None
}

pub fn srgb_icc_data() -> Option<Vec<u8>> {
    None
}

pub fn convert_pixels(_: &RgbaImage, _: Option<&[u8]>, _: &[u8]) -> Option<RgbaImage> {
    None
}

pub fn to_srgb(_: &RgbaImage, _: Option<&[u8]>) -> Option<RgbaImage> {
    None
}

pub fn soft_proof(_: &RgbaImage, _: &[u8]) -> Option<RgbaImage> {
    None
}
