//! Animated GIF <-> animated WebP re-encoding (#639). Frames arrive fully
//! composited from [`crate::animation`], so every output frame replaces the
//! whole canvas.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use image::RgbaImage;

use crate::animation::{MAX_ANIMATION_FRAMES, MAX_COMPOSITE_PIXELS, for_each_full_frame};
use crate::convert::FormatId;
use crate::raster_optimize::{encode_webp, quantize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimationOptions {
    /// Total plays, `0` for forever; `None` keeps the source's.
    pub plays: Option<u32>,
    /// GIF palette size per frame, 2-256.
    pub colors: u16,
    /// WebP only.
    pub lossless: bool,
    /// WebP only, when lossy.
    pub quality: u8,
}

impl Default for AnimationOptions {
    fn default() -> Self {
        Self {
            plays: None,
            colors: 256,
            lossless: true,
            quality: 75,
        }
    }
}

/// Whether `source` is an animated GIF or WebP that can be re-encoded as
/// `target` without losing its frames.
pub fn keeps_animation(source: &Path, target: FormatId) -> bool {
    matches!(target, FormatId::Gif | FormatId::WebP)
        && matches!(
            crate::viewer::detect_image_format(source),
            Some("GIF" | "WebP")
        )
        && crate::viewer::inspect_image_animation(source).is_some_and(|a| a.is_animated())
}

/// Total plays declared by an animated GIF or WebP, `0` for forever.
pub fn source_plays(path: &Path) -> u32 {
    if crate::viewer::detect_image_format(path) == Some("GIF") {
        let repeat = File::open(path).ok().and_then(|file| {
            let mut decoder = gif::DecodeOptions::new()
                .read_info(BufReader::new(file))
                .ok()?;
            // The loop extension precedes the first frame.
            decoder.next_frame_info().ok()?;
            Some(decoder.repeat())
        });
        return match repeat {
            Some(gif::Repeat::Infinite) => 0,
            Some(gif::Repeat::Finite(n)) => u32::from(n) + 1,
            None => 1,
        };
    }
    match crate::viewer::inspect_image_animation(path).and_then(|a| a.loop_mode) {
        Some(crate::viewer::AnimationLoop::Finite(n)) => n,
        _ => 0,
    }
}

/// The bytes of `source` re-encoded as `target`, each frame passed through
/// `transform` first.
pub fn convert_animation(
    source: &Path,
    target: FormatId,
    options: AnimationOptions,
    transform: impl Fn(RgbaImage) -> Result<RgbaImage, String>,
) -> Result<Vec<u8>, String> {
    let declared = crate::viewer::inspect_image_animation(source).map_or(1, |a| a.frame_count);
    let (width, height) = image::image_dimensions(source).map_err(|e| e.to_string())?;
    let composite = u64::from(width) * u64::from(height) * declared as u64;
    if declared > MAX_ANIMATION_FRAMES || composite > MAX_COMPOSITE_PIXELS {
        return Err(format!(
            "Animation is too large to convert ({width} × {height} across {declared} frames)"
        ));
    }
    let plays = options.plays.unwrap_or_else(|| source_plays(source));
    let frames: &Frames = &|visit| {
        for_each_full_frame(source, |pixels, delay_ms, _| {
            visit(transform(pixels)?, delay_ms)
        })
    };
    match target {
        FormatId::Gif => encode_gif(frames, plays, options.colors),
        FormatId::WebP => encode_animated_webp(frames, plays, options),
        other => Err(format!("{} cannot hold an animation here", other.label())),
    }
}

/// Calls the visitor with every frame and its delay in milliseconds.
type Frames<'a> =
    dyn Fn(&mut dyn FnMut(RgbaImage, u32) -> Result<(), String>) -> Result<(), String> + 'a;

fn encode_gif(frames: &Frames, plays: u32, colors: u16) -> Result<Vec<u8>, String> {
    let failed = |e: gif::EncodingError| format!("GIF encoding failed: {e}");
    let mut bytes = Vec::new();
    let mut encoder: Option<gif::Encoder<&mut Vec<u8>>> = None;
    let mut out = Some(&mut bytes);
    frames(&mut |mut pixels, delay_ms| {
        let side = |v: u32| u16::try_from(v).map_err(|_| "GIF is limited to 65535 px".to_owned());
        let (w, h) = (side(pixels.width())?, side(pixels.height())?);
        // GIF transparency is on or off.
        for pixel in pixels.pixels_mut() {
            if pixel[3] < 128 {
                pixel.0 = [0; 4];
            } else {
                pixel[3] = 255;
            }
        }
        if colors < 256 {
            pixels = quantize(pixels, usize::from(colors));
        }
        if encoder.is_none() {
            let sink = out.take().ok_or("GIF encoder unavailable")?;
            let mut made = gif::Encoder::new(sink, w, h, &[]).map_err(failed)?;
            // No extension at all means "play once".
            match plays {
                0 => made.set_repeat(gif::Repeat::Infinite).map_err(failed)?,
                1 => {}
                n => made
                    .set_repeat(gif::Repeat::Finite((n - 1).min(65_535) as u16))
                    .map_err(failed)?,
            }
            encoder = Some(made);
        }
        let mut frame = gif::Frame::from_rgba_speed(w, h, pixels.as_mut(), 10);
        frame.delay = ((delay_ms + 5) / 10).min(65_535) as u16;
        frame.dispose = gif::DisposalMethod::Background;
        match &mut encoder {
            Some(encoder) => encoder.write_frame(&frame).map_err(failed),
            None => Err("GIF encoder unavailable".into()),
        }
    })?;
    let empty = encoder.is_none();
    // Dropping the encoder writes the trailer and releases `bytes`.
    drop(encoder);
    if empty {
        return Err("The animation has no frames".into());
    }
    Ok(bytes)
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(name);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

fn u24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.min(0x00FF_FFFF).to_le_bytes();
    [a, b, c]
}

/// The bitstream chunks of a still WebP, headers included.
fn image_chunks(still: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "WebP encoding produced an unreadable frame".to_owned();
    let mut rest = still.get(12..).ok_or_else(bad)?;
    let mut out = Vec::new();
    while rest.len() >= 8 {
        let name: [u8; 4] = rest[..4].try_into().map_err(|_| bad())?;
        let len = u32::from_le_bytes(rest[4..8].try_into().map_err(|_| bad())?) as usize;
        let data = rest.get(8..8 + len).ok_or_else(bad)?;
        if matches!(&name, b"ALPH" | b"VP8 " | b"VP8L") {
            chunk(&mut out, &name, data);
        }
        rest = rest.get(8 + len + len % 2..).unwrap_or_default();
    }
    if out.is_empty() {
        return Err(bad());
    }
    Ok(out)
}

/// The container is assembled here because the `webp` crate's animation
/// encoder cannot set the last frame's duration.
pub(crate) fn encode_animated_webp(
    frames: &Frames,
    plays: u32,
    options: AnimationOptions,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let (mut canvas, mut alpha) = (None, false);
    frames(&mut |pixels, delay_ms| {
        let (w, h) = pixels.dimensions();
        canvas = Some((w, h));
        alpha |= pixels.pixels().any(|p| p[3] < 255);
        let still = encode_webp(&pixels, options.lossless, options.quality)?;
        let mut frame = Vec::new();
        frame.extend_from_slice(&[0; 6]); // x and y offset
        frame.extend_from_slice(&u24(w - 1));
        frame.extend_from_slice(&u24(h - 1));
        frame.extend_from_slice(&u24(delay_ms));
        frame.push(0b10); // overwrite, do not blend
        frame.extend(image_chunks(&still)?);
        chunk(&mut body, b"ANMF", &frame);
        Ok(())
    })?;
    let (w, h) = canvas.ok_or("The animation has no frames")?;
    let mut riff = b"WEBP".to_vec();
    let mut header = vec![if alpha { 0x12 } else { 0x02 }, 0, 0, 0];
    header.extend_from_slice(&u24(w - 1));
    header.extend_from_slice(&u24(h - 1));
    chunk(&mut riff, b"VP8X", &header);
    let mut animation = vec![0; 4]; // background colour
    animation.extend_from_slice(&(plays.min(65_535) as u16).to_le_bytes());
    chunk(&mut riff, b"ANIM", &animation);
    riff.extend(body);
    let len = u32::try_from(riff.len()).map_err(|_| "WebP output exceeds 4 GB")?;
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&len.to_le_bytes());
    out.extend(riff);
    Ok(out)
}

#[cfg(test)]
mod tests;
