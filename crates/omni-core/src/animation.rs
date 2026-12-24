//! Frame decoding and extraction for animated images: GIF, animated WebP and
//! APNG through the `image` crate, HEIF/AVIF sequences through the
//! [`crate::image_decoder`] seam. Playback frames share one byte budget, so a
//! long or large animation is downscaled rather than held at full size; export
//! decodes the one wanted frame at full resolution.

use crate::image_decoder::image_decoder;
use crate::image_edit::ImageEdits;
use crate::media_transforms::{exceeds_pixel_cap, exif_orientation, oriented_rgba};
use image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder, RgbaImage};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

/// Decoded playback bytes one tab may hold.
pub const ANIMATION_BYTE_BUDGET: usize = 256 * 1024 * 1024;
/// Most frames one tab plays; the rest are reported as truncated.
pub const MAX_ANIMATION_FRAMES: usize = 1000;
/// Worst-case composite work one load may spend before an honest refusal:
/// canvas area × declared frames, in pixels. The per-frame 50-megapixel cap
/// (`MAX_INPUT_PIXELS`) bounds one frame; this bounds the whole sequence at
/// eight times that, so a header claiming a huge canvas plus many frames
/// (once 4.2 s of blank compositing on a 480-byte GIF) never starts
/// decoding (#422 review).
pub const MAX_COMPOSITE_PIXELS: u64 = 8 * crate::media_transforms::MAX_INPUT_PIXELS;

/// Per-frame delays and loop count (0 = forever) of an image sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceTiming {
    pub delays_ms: Vec<u32>,
    pub loop_count: u32,
}

pub struct AnimationFrame {
    pub pixels: RgbaImage,
    pub delay_ms: u32,
}

pub struct Animation {
    pub frames: Vec<AnimationFrame>,
    /// Full-resolution size; `frames` may be smaller to fit the budget.
    pub canvas: (u32, u32),
    pub truncated: bool,
}

/// Browsers play near-zero GIF delays at 100 ms; so do we.
pub fn effective_delay_ms(delay_ms: u32) -> u32 {
    if delay_ms < 20 { 100 } else { delay_ms }
}

/// Metadata of a HEIF/AVIF image sequence, or `None` for stills and bursts,
/// which carry no frame delays.
pub(crate) fn inspect_sequence(path: &Path) -> Option<crate::viewer::AnimationMetadata> {
    let timing = image_decoder()?.sequence_timing(path)?;
    let frame_count = timing.delays_ms.len();
    (frame_count > 1).then(|| crate::viewer::AnimationMetadata {
        frame_count,
        frame_count_capped: false,
        duration_ms: Some(timing.delays_ms.iter().map(|&d| u64::from(d)).sum()),
        loop_mode: Some(match timing.loop_count {
            0 => crate::viewer::AnimationLoop::Infinite,
            n => crate::viewer::AnimationLoop::Finite(n),
        }),
        palette_colors: None,
        lossless: None,
        has_alpha: None,
        has_icc: false,
    })
}

enum Source {
    /// GIF, WebP and APNG: frames arrive composited, in order.
    Stream(Frames<'static>, (u32, u32)),
    /// HEIF/AVIF sequences: frames are addressed by index.
    Sequence(Vec<u32>, (u32, u32)),
}

fn limited<D: ImageDecoder>(mut decoder: D) -> Result<(D, (u32, u32)), String> {
    let size = decoder.dimensions();
    if exceeds_pixel_cap(size.0.into(), size.1.into()) {
        return Err("Animation exceeds the 50-megapixel limit".into());
    }
    decoder
        .set_limits(image::Limits::default())
        .map_err(|e| e.to_string())?;
    Ok((decoder, size))
}

fn open(path: &Path) -> Result<Source, String> {
    let text = |e: image::ImageError| e.to_string();
    let reader = || -> Result<BufReader<File>, String> {
        File::open(path)
            .map(BufReader::new)
            .map_err(|e| e.to_string())
    };
    match crate::viewer::detect_image_format(path) {
        Some("GIF") => {
            let (decoder, size) =
                limited(image::codecs::gif::GifDecoder::new(reader()?).map_err(text)?)?;
            Ok(Source::Stream(decoder.into_frames(), size))
        }
        Some("WebP") => {
            let (mut decoder, size) =
                limited(image::codecs::webp::WebPDecoder::new(reader()?).map_err(text)?)?;
            let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
            Ok(Source::Stream(decoder.into_frames(), size))
        }
        Some("PNG") => {
            let (decoder, size) =
                limited(image::codecs::png::PngDecoder::new(reader()?).map_err(text)?)?;
            Ok(Source::Stream(
                decoder.apng().map_err(text)?.into_frames(),
                size,
            ))
        }
        _ => {
            let decoder = image_decoder().ok_or("Animation decoding is unavailable")?;
            let timing = decoder
                .sequence_timing(path)
                .ok_or("Not an animated image")?;
            let info = decoder.probe(path).ok_or("Unable to read the sequence")?;
            if exceeds_pixel_cap(info.width.into(), info.height.into()) {
                return Err("Animation exceeds the 50-megapixel limit".into());
            }
            Ok(Source::Sequence(
                timing.delays_ms,
                (info.width, info.height),
            ))
        }
    }
}

/// Upright, color-managed pixels of one streamed frame.
struct Finish {
    orientation: u8,
    /// PNG bytes, kept only to read an embedded ICC profile.
    profile: Option<Vec<u8>>,
}

impl Finish {
    fn new(path: &Path) -> Self {
        let profile = (crate::viewer::detect_image_format(path) == Some("PNG"))
            .then(|| std::fs::read(path).ok())
            .flatten();
        Self {
            orientation: exif_orientation(path),
            profile,
        }
    }

    fn apply(&self, pixels: RgbaImage) -> RgbaImage {
        let upright = oriented_rgba(DynamicImage::ImageRgba8(pixels), self.orientation);
        match &self.profile {
            Some(bytes) => crate::image_color::normalize_bytes_to_srgb(bytes, upright),
            None => upright,
        }
    }
}

/// Every playable frame of `path`, within [`ANIMATION_BYTE_BUDGET`].
pub fn decode_animation(path: &Path) -> Result<Animation, String> {
    decode_with_budget(path, ANIMATION_BYTE_BUDGET)
}

fn decode_with_budget(path: &Path, budget: usize) -> Result<Animation, String> {
    let declared = crate::viewer::inspect_image_animation(path)
        .map_or(1, |info| info.frame_count)
        .clamp(1, MAX_ANIMATION_FRAMES);
    let source = open(path)?;
    let finish = Finish::new(path);
    let (width, height) = match &source {
        Source::Stream(_, size) if finish.orientation >= 5 => (size.1, size.0),
        Source::Stream(_, size) | Source::Sequence(_, size) => *size,
    };
    // Refuse before any compositing: every frame materializes the full
    // canvas, so canvas × declared frames is the time the load must spend
    // whatever the held-byte budget shrinks the results to (#422 review).
    let composite = u64::from(width) * u64::from(height) * declared as u64;
    if composite > MAX_COMPOSITE_PIXELS {
        return Err(format!(
            "Animation exceeds the {}-megapixel composite budget ({} × {} across {} frames)",
            MAX_COMPOSITE_PIXELS / 1_000_000,
            width,
            height,
            declared
        ));
    }
    let full = f64::from(width) * f64::from(height) * 4.0 * declared as f64;
    let scale = (budget as f64 / full).sqrt().min(1.0);
    let fit = |side: u32| ((f64::from(side) * scale).floor() as u32).max(1);
    let target = (fit(width), fit(height));
    let shrink = |pixels: RgbaImage| {
        if pixels.width() <= target.0 && pixels.height() <= target.1 {
            pixels
        } else {
            image::imageops::thumbnail(&pixels, target.0, target.1)
        }
    };

    let mut animation = Animation {
        frames: Vec::new(),
        canvas: (width, height),
        truncated: false,
    };
    let mut held = 0usize;
    let mut push = |animation: &mut Animation, pixels: RgbaImage, delay_ms| {
        held += pixels.as_raw().len();
        if held > budget || animation.frames.len() == MAX_ANIMATION_FRAMES {
            animation.truncated = true;
            return false;
        }
        animation.frames.push(AnimationFrame { pixels, delay_ms });
        true
    };
    match source {
        Source::Stream(frames, _) => {
            for frame in frames {
                let frame = frame.map_err(|e| e.to_string())?;
                let (numerator, denominator) = frame.delay().numer_denom_ms();
                let pixels = shrink(finish.apply(frame.into_buffer()));
                if !push(&mut animation, pixels, numerator / denominator.max(1)) {
                    break;
                }
            }
        }
        Source::Sequence(delays, _) => {
            let decoder = image_decoder().ok_or("Animation decoding is unavailable")?;
            let max_dim = (scale < 1.0).then(|| target.0.max(target.1));
            for (index, delay_ms) in delays.into_iter().enumerate() {
                let pixels = decoder.decode_frame(path, index, max_dim)?.into_rgba8();
                if !push(&mut animation, pixels, delay_ms) {
                    break;
                }
            }
        }
    }
    if animation.frames.is_empty() {
        return Err("The animation has no frames that fit in memory".into());
    }
    Ok(animation)
}

/// The full-resolution pixels of the zero-based frame `index`.
pub fn decode_animation_frame(path: &Path, index: usize) -> Result<RgbaImage, String> {
    let missing = || "That frame is no longer available. Reload the image.".to_owned();
    match open(path)? {
        Source::Stream(mut frames, _) => {
            // Frames composite onto each other, so earlier ones decode too.
            let frame = frames
                .nth(index)
                .ok_or_else(missing)?
                .map_err(|e| e.to_string())?;
            Ok(Finish::new(path).apply(frame.into_buffer()))
        }
        Source::Sequence(delays, _) => {
            if index >= delays.len() {
                return Err(missing());
            }
            let decoder = image_decoder().ok_or("Animation decoding is unavailable")?;
            Ok(decoder.decode_frame(path, index, None)?.into_rgba8())
        }
    }
}

/// Hand every frame to `visit` at full size, in order, with its own delay;
/// the flag says the pixels are premultiplied. Unlike playback this refuses
/// rather than truncating.
pub(crate) fn for_each_full_frame(
    path: &Path,
    mut visit: impl FnMut(RgbaImage, u32, bool) -> Result<(), String>,
) -> Result<(), String> {
    let too_long = || format!("Animation exceeds the {MAX_ANIMATION_FRAMES}-frame limit");
    match open(path)? {
        Source::Stream(frames, _) => {
            let finish = Finish::new(path);
            for (index, frame) in frames.enumerate() {
                if index == MAX_ANIMATION_FRAMES {
                    return Err(too_long());
                }
                let frame = frame.map_err(|e| e.to_string())?;
                let (numerator, denominator) = frame.delay().numer_denom_ms();
                let delay = numerator.checked_div(denominator).unwrap_or(0);
                visit(finish.apply(frame.into_buffer()), delay, false)?;
            }
        }
        Source::Sequence(delays, _) => {
            if delays.len() > MAX_ANIMATION_FRAMES {
                return Err(too_long());
            }
            let decoder = image_decoder().ok_or("Animation decoding is unavailable")?;
            for (index, delay) in delays.into_iter().enumerate() {
                let pixels = decoder.decode_frame(path, index, None)?.into_rgba8();
                visit(pixels, delay, true)?;
            }
        }
    }
    Ok(())
}

pub struct FrameExport {
    pub outputs: Vec<PathBuf>,
    /// The animation has more frames than the cap.
    pub truncated: bool,
}

/// Write up to `cap` frames as numbered `-frame-N.png` siblings, through the
/// view's `edits`, stopping when `check` fails. Nothing is overwritten.
pub fn export_animation_frames(
    path: &Path,
    edits: &ImageEdits,
    cap: usize,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<FrameExport, String> {
    let parent = path.parent().unwrap_or(Path::new(""));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut export = FrameExport {
        outputs: Vec::new(),
        truncated: false,
    };
    let write = |export: &mut FrameExport, pixels: RgbaImage| -> Result<(), String> {
        check()?;
        let output = crate::media_transforms::avoid_collision(
            parent,
            format!("{stem}-frame-{}.png", export.outputs.len() + 1),
            path,
        );
        let pixels = edits.apply_to_pixels(pixels, 1.0);
        crate::media_transforms::write_png_exclusive(pixels, &output)?;
        export.outputs.push(output);
        Ok(())
    };
    match open(path)? {
        Source::Stream(frames, _) => {
            let finish = Finish::new(path);
            for frame in frames {
                if export.outputs.len() == cap {
                    export.truncated = true;
                    break;
                }
                let frame = frame.map_err(|e| e.to_string())?;
                write(&mut export, finish.apply(frame.into_buffer()))?;
            }
        }
        Source::Sequence(delays, _) => {
            let decoder = image_decoder().ok_or("Animation decoding is unavailable")?;
            export.truncated = delays.len() > cap;
            for index in 0..delays.len().min(cap) {
                let pixels = decoder.decode_frame(path, index, None)?.into_rgba8();
                write(&mut export, pixels)?;
            }
        }
    }
    Ok(export)
}

/// Write frame `index`, as shown through the view's `edits`, to a new
/// `-frame-N.png` sibling; the source and any existing file are left
/// untouched.
pub fn export_animation_frame(
    path: &Path,
    index: usize,
    edits: &ImageEdits,
) -> Result<PathBuf, String> {
    let pixels = edits.apply_to_pixels(decode_animation_frame(path, index)?, 1.0);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let output = crate::media_transforms::avoid_collision(
        path.parent().unwrap_or(Path::new("")),
        format!("{stem}-frame-{}.png", index + 1),
        path,
    );
    crate::media_transforms::write_png_exclusive(pixels, &output)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const APNG: &[u8] = include_bytes!("../testdata/rgb.apng");
    const HEICS: &[u8] = include_bytes!("../testdata/rgb.heics");
    const BURST: &[u8] = include_bytes!("../testdata/burst.heic");

    fn fixture(tag: &str, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omni-433-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn colors(animation: &Animation) -> Vec<[u8; 4]> {
        animation
            .frames
            .iter()
            .map(|f| f.pixels.get_pixel(1, 1).0)
            .collect()
    }

    const RGB: [[u8; 4]; 3] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];

    #[test]
    fn apng_frames_decode_with_their_delays() {
        let path = fixture("apng", "a.png", APNG);
        let animation = decode_animation(&path).unwrap();
        assert_eq!(colors(&animation), RGB);
        let delays: Vec<u32> = animation.frames.iter().map(|f| f.delay_ms).collect();
        assert_eq!(delays, [100, 200, 300]);
        assert!(!animation.truncated);
    }

    #[test]
    fn animated_webp_frames_decode_with_their_delays() {
        let path = fixture("webp", "a.webp", include_bytes!("../testdata/rgb.webp"));
        let animation = decode_animation(&path).unwrap();
        assert_eq!(colors(&animation), RGB);
        assert_eq!(animation.frames[2].delay_ms, 300);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn avif_sequences_animate() {
        let path = fixture("avif", "a.avif", include_bytes!("../testdata/rgb.avif"));
        let animation = decode_animation(&path).unwrap();
        assert_eq!(animation.frames.len(), 3);
        assert_eq!(animation.frames[0].delay_ms, 200);
        assert_eq!(
            decode_animation_frame(&path, 2).unwrap().dimensions(),
            (64, 48)
        );
        assert!(crate::media_transforms::source_format_for(&path).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn heif_sequences_animate_and_bursts_do_not() {
        let path = fixture("heics", "a.heics", HEICS);
        let info = crate::viewer::inspect_image_animation(&path).expect("sequence");
        assert_eq!(info.frame_count, 3);
        assert_eq!(info.duration_ms, Some(500));
        let animation = decode_animation(&path).unwrap();
        assert_eq!(animation.frames.len(), 3);
        // HEVC is lossy, so compare the dominant channel.
        for (frame, channel) in animation.frames.iter().zip(0..) {
            assert!(frame.pixels.get_pixel(8, 8).0[channel] > 200, "{channel}");
        }
        let burst = fixture("burst", "b.heic", BURST);
        assert_eq!(crate::viewer::inspect_image_animation(&burst), None);
    }

    #[test]
    fn a_tight_budget_downscales_and_then_truncates() {
        let path = fixture("budget", "a.png", APNG);
        // Three 4x4 frames are 192 bytes; a quarter of that halves each side.
        let small = decode_with_budget(&path, 48).unwrap();
        assert_eq!(small.frames.len(), 3);
        assert_eq!(small.frames[0].pixels.dimensions(), (2, 2));
        assert_eq!(small.canvas, (4, 4));
        // Below one pixel per frame the tail is dropped, never the budget.
        let tiny = decode_with_budget(&path, 8).unwrap();
        assert_eq!(tiny.frames.len(), 2);
        assert!(tiny.truncated);
    }

    #[test]
    fn export_writes_numbered_siblings_and_never_overwrites() {
        let path = fixture("export", "clip.png", APNG);
        let first = export_animation_frame(&path, 1, &ImageEdits::default()).unwrap();
        assert_eq!(first, path.with_file_name("clip-frame-2.png"));
        assert_eq!(
            image::open(&first).unwrap().to_rgba8().get_pixel(0, 0).0,
            RGB[1]
        );
        let again = export_animation_frame(&path, 1, &ImageEdits::default()).unwrap();
        assert_ne!(again, first);
        assert_eq!(std::fs::read(&path).unwrap(), APNG);
        assert!(export_animation_frame(&path, 3, &ImageEdits::default()).is_err());
        // What is exported is what the view shows.
        let mut edits = ImageEdits::default();
        edits.apply(crate::image_edit::ImageEditOp::Resize {
            width: 2,
            height: 3,
            resample: true,
            dpi: 72,
        });
        let edited = export_animation_frame(&path, 0, &edits).unwrap();
        assert_eq!(image::image_dimensions(edited).unwrap(), (2, 3));
    }

    #[test]
    fn near_zero_delays_play_at_one_tenth_of_a_second() {
        assert_eq!(effective_delay_ms(0), 100);
        assert_eq!(effective_delay_ms(19), 100);
        assert_eq!(effective_delay_ms(20), 20);
    }
}

/// A 20-frame 1×1 GIF whose logical screen descriptor lies about a 7000×7000
/// canvas: the header alone must refuse the load before any compositing
/// (#422 review — this file once spent 4.2 s compositing blank frames).
#[test]
fn huge_canvas_header_with_many_frames_refuses_before_decoding() {
    let canvas: u16 = 7000;
    let mut gif = std::fs::File::create(
        std::env::temp_dir().join(format!("omni-433-gif-{}-canvas.gif", std::process::id())),
    )
    .unwrap();
    let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
    for frame in 0..20 {
        let image_frame = image::Frame::from_parts(
            image::RgbaImage::from_pixel(1, 1, image::Rgba([frame as u8, 0, 0, 255])),
            0,
            0,
            image::Delay::from_numer_denom_ms(100, 1000),
        );
        encoder.encode_frame(image_frame).unwrap();
    }
    drop(encoder);
    let path = std::env::temp_dir().join(format!("omni-433-gif-{}-canvas.gif", std::process::id()));
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[6..8].copy_from_slice(&canvas.to_le_bytes());
    bytes[8..10].copy_from_slice(&canvas.to_le_bytes());
    let hostile =
        std::env::temp_dir().join(format!("omni-433-gif-{}-hostile.gif", std::process::id()));
    std::fs::write(&hostile, &bytes).unwrap();
    let err = decode_animation(&hostile)
        .err()
        .expect("hostile canvas × frame count must refuse");
    assert!(
        err.contains("composite budget"),
        "unexpected refusal: {err}"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&hostile);
    // The same frame count on a truthful tiny canvas still decodes: the
    // budget counts composite work, not file size.
    bytes[6..8].copy_from_slice(&8u16.to_le_bytes());
    bytes[8..10].copy_from_slice(&8u16.to_le_bytes());
    let honest =
        std::env::temp_dir().join(format!("omni-433-gif-{}-honest.gif", std::process::id()));
    std::fs::write(&honest, &bytes).unwrap();
    let animation = decode_animation(&honest).expect("honest GIF must decode");
    assert_eq!(animation.frames.len(), 20);
    let _ = std::fs::remove_file(&honest);
}
