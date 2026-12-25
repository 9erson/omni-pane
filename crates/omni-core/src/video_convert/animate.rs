//! Video to animated GIF (two-pass palette) and animated WebP (#648). FFmpeg
//! samples and scales; WebP frames go through the built-in encoder, so no
//! libwebp build of FFmpeg is needed.

use std::ffi::OsString;
use std::path::Path;

use super::ffmpeg::{Run, seconds};
use super::probe::MediaInfo;
use super::validate_trim;
use crate::animation::{MAX_ANIMATION_FRAMES, MAX_COMPOSITE_PIXELS};
use crate::animation_convert::{AnimationOptions, encode_animated_webp};
use crate::convert::{FormatId, OptionValue, OptionValues};

pub const DEFAULT_FPS: i64 = 12;
pub const MAX_FPS: i64 = 50;
pub const DEFAULT_WIDTH: i64 = 480;
/// Longest output edge.
pub const MAX_EDGE: i64 = 1920;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Animated {
    pub fps: u32,
    pub max_width: u32,
    /// Total plays, `0` for forever.
    pub plays: u32,
    pub range_ms: Option<(u64, u64)>,
    pub duration_ms: u64,
    pub lossless: bool,
    pub quality: u8,
}

/// Check the form against the source's duration and picture size.
pub fn settings(values: &OptionValues, info: &MediaInfo) -> Result<Animated, String> {
    let int = |key, default| {
        values
            .get(key)
            .and_then(OptionValue::as_int)
            .unwrap_or(default)
    };
    let video = info.video().ok_or("This file has no video stream")?;
    let fps = int("fps", DEFAULT_FPS);
    if !(1..=MAX_FPS).contains(&fps) {
        return Err(format!("Frame rate must be between 1 and {MAX_FPS}"));
    }
    let max_width = int("max_width", DEFAULT_WIDTH);
    if !(16..=MAX_EDGE).contains(&max_width) {
        return Err(format!("Max width must be between 16 and {MAX_EDGE}"));
    }
    let range_ms = match values.get("trim") {
        Some(OptionValue::TimeRange { start_ms, end_ms }) => {
            validate_trim(*start_ms, *end_ms, info.duration_ms)?
        }
        _ => None,
    };
    let duration_ms = range_ms
        .map(|(start, end)| end - start)
        .or(info.duration_ms)
        .ok_or("The video's duration is unknown; set a trim range")?;
    let frames = (duration_ms.saturating_mul(fps as u64)).div_ceil(1000);
    // Rotated sources report swapped sides, so assume the taller shape.
    let (long, short) = (
        u64::from(video.width.max(video.height)).max(1),
        u64::from(video.width.min(video.height)).max(1),
    );
    let width = (max_width as u64).min(long);
    let height = (width * long / short).min(MAX_EDGE as u64);
    if frames > MAX_ANIMATION_FRAMES as u64 || frames * width * height > MAX_COMPOSITE_PIXELS {
        return Err(format!(
            "{frames} frames is too large an animation; trim the clip or lower the frame rate or width"
        ));
    }
    Ok(Animated {
        fps: fps as u32,
        max_width: max_width as u32,
        plays: int("loops", 0).clamp(0, 1000) as u32,
        range_ms,
        duration_ms,
        lossless: values
            .get("lossless")
            .and_then(OptionValue::as_bool)
            .unwrap_or(false),
        quality: int("quality", 80).clamp(1, 100) as u8,
    })
}

fn chain(a: &Animated) -> String {
    format!(
        "fps={},scale=w='min({},iw)':h='min({MAX_EDGE},ih)':force_original_aspect_ratio=decrease:flags=lanczos",
        a.fps, a.max_width
    )
}

fn input(a: &Animated, source: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-n", "-nostats"].map(OsString::from).into();
    if let Some((start, end)) = a.range_ms {
        args.extend(["-ss", &seconds(start), "-t", &seconds(end - start)].map(OsString::from));
    }
    args.push("-i".into());
    args.push(source.into());
    args
}

/// First pass: one palette for the whole clip.
pub fn palette_args(a: &Animated, source: &Path, stream: u32, palette: &Path) -> Vec<OsString> {
    let mut args = input(a, source);
    let filter = format!("{},palettegen=stats_mode=diff", chain(a));
    args.extend(
        [
            "-map",
            &format!("0:{stream}"),
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-update",
            "1",
        ]
        .map(OsString::from),
    );
    args.push(palette.into());
    args
}

/// Second pass: dither against the palette.
pub fn gif_args(
    a: &Animated,
    source: &Path,
    stream: u32,
    palette: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut args = input(a, source);
    args.push("-i".into());
    args.push(palette.into());
    let filter = format!(
        "[0:{stream}]{}[x];[x][1:v]paletteuse=dither=sierra2_4a",
        chain(a)
    );
    // FFmpeg counts repeats after the first play; -1 means none.
    let repeat = match a.plays {
        0 => 0,
        1 => -1,
        n => i64::from(n) - 1,
    };
    args.extend(
        [
            "-filter_complex",
            &filter,
            "-loop",
            &repeat.to_string(),
            "-f",
            "gif",
        ]
        .map(OsString::from),
    );
    args.push(output.into());
    args
}

/// Run the passes into the not-yet-existing `staged` path.
pub(super) fn execute(
    run: &Run,
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    info: &MediaInfo,
) -> Result<(), String> {
    let a = settings(values, info)?;
    let stream = info.video().ok_or("This file has no video stream")?.index;
    let folder = staged.parent().ok_or("Invalid staging path")?;
    if target == FormatId::Gif {
        let palette = folder.join("palette.png");
        let args = palette_args(&a, source, stream, &palette);
        run.ffmpeg(&args, &palette, Some(a.duration_ms), (0.0, 0.35))?;
        let args = gif_args(&a, source, stream, &palette, staged);
        let result = run.ffmpeg(&args, staged, Some(a.duration_ms), (0.35, 1.0));
        let _ = std::fs::remove_file(&palette);
        return result;
    }
    let frames = folder.join("frames");
    std::fs::create_dir(&frames).map_err(|e| e.to_string())?;
    // The image muxer reads `%` in the folder name as a pattern.
    let pattern = format!(
        "{}/%05d.png",
        frames
            .to_str()
            .ok_or("The folder name is not valid text")?
            .replace('%', "%%")
    );
    let mut args = input(&a, source);
    args.extend(
        [
            "-map",
            &format!("0:{stream}"),
            "-vf",
            &chain(&a),
            "-frames:v",
            &MAX_ANIMATION_FRAMES.to_string(),
            "-f",
            "image2",
            &pattern,
        ]
        .map(OsString::from),
    );
    run.ffmpeg(&args, &frames, Some(a.duration_ms), (0.0, 0.5))?;
    let count = (1..=MAX_ANIMATION_FRAMES)
        .take_while(|i| frames.join(format!("{i:05}.png")).is_file())
        .count();
    let fps = u64::from(a.fps);
    let bytes = encode_animated_webp(
        &|visit| {
            for index in 0..count {
                if (run.cancelled)() {
                    return Err("Cancelled".into());
                }
                let path = frames.join(format!("{:05}.png", index + 1));
                let pixels = image::open(&path).map_err(|e| e.to_string())?.into_rgba8();
                // Rounded running time, so delays do not drift.
                let at = |i: u64| (i * 1000 + fps / 2) / fps;
                let delay = at(index as u64 + 1) - at(index as u64);
                visit(pixels, delay as u32)?;
                (run.progress)(0.5 + 0.5 * (index + 1) as f32 / count as f32);
            }
            Ok(())
        },
        a.plays,
        AnimationOptions {
            lossless: a.lossless,
            quality: a.quality,
            ..Default::default()
        },
    )?;
    let _ = std::fs::remove_dir_all(&frames);
    std::fs::write(staged, bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
