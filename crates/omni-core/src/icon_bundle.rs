//! Multi-resolution `.ico` and `.icns` assembly (#629). Every slot is a square
//! PNG; non-square sources are centred on transparency.

use std::io::Cursor;

use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, ImageFormat, RgbaImage, imageops};

use crate::image_encode::{FitMode, fit_plan};
use crate::media_transforms::resize_rgba;

/// Standard Windows icon slots. The format tops out at 256 px.
pub const ICO_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];
/// Standard macOS icon slots with their ICNS element types.
const ICNS_SLOTS: [(u32, &[u8; 4]); 7] = [
    (16, b"icp4"),
    (32, b"icp5"),
    (64, b"ic12"),
    (128, b"ic07"),
    (256, b"ic08"),
    (512, b"ic09"),
    (1024, b"ic10"),
];
pub const ICNS_SIZES: [u32; 7] = [16, 32, 64, 128, 256, 512, 1024];

/// `source` scaled (up or down) to sit inside a transparent `size` square.
fn square(source: &RgbaImage, size: u32) -> Result<RgbaImage, String> {
    let plan = fit_plan(
        source.dimensions(),
        (size, size),
        FitMode::Pad { color: [0; 3] },
    )?;
    let scaled = if plan.scaled == source.dimensions() {
        source.clone()
    } else {
        resize_rgba(source.clone(), plan.scaled.0, plan.scaled.1)
    };
    if plan.scaled == plan.canvas {
        return Ok(scaled);
    }
    let mut canvas = RgbaImage::new(size, size);
    imageops::replace(
        &mut canvas,
        &scaled,
        plan.offset.0.into(),
        plan.offset.1.into(),
    );
    Ok(canvas)
}

fn check(sizes: &[u32]) -> Result<(), String> {
    if sizes.is_empty() {
        return Err("Choose at least one icon size".into());
    }
    Ok(())
}

pub fn encode_ico(source: &RgbaImage, sizes: &[u32]) -> Result<Vec<u8>, String> {
    check(sizes)?;
    let frames = sizes
        .iter()
        .map(|&size| {
            IcoFrame::as_png(
                square(source, size)?.as_raw(),
                size,
                size,
                ExtendedColorType::Rgba8,
            )
            .map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut bytes = Vec::new();
    IcoEncoder::new(&mut bytes)
        .encode_images(&frames)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

pub fn encode_icns(source: &RgbaImage, sizes: &[u32]) -> Result<Vec<u8>, String> {
    check(sizes)?;
    let mut body = Vec::new();
    for &size in sizes {
        let (_, kind) = ICNS_SLOTS
            .iter()
            .find(|(slot, _)| *slot == size)
            .ok_or_else(|| format!("ICNS has no {size} px slot"))?;
        let mut png = Cursor::new(Vec::new());
        square(source, size)?
            .write_to(&mut png, ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let png = png.into_inner();
        let length = u32::try_from(png.len() + 8).map_err(|e| e.to_string())?;
        body.extend_from_slice(*kind);
        body.extend_from_slice(&length.to_be_bytes());
        body.extend_from_slice(&png);
    }
    let total = u32::try_from(body.len() + 8).map_err(|e| e.to_string())?;
    let mut bytes = b"icns".to_vec();
    bytes.extend_from_slice(&total.to_be_bytes());
    bytes.append(&mut body);
    Ok(bytes)
}
