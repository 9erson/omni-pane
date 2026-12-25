use super::*;
use crate::animation::{decode_animation, export_animation_frames};
use std::path::PathBuf;

const COLORS: [[u8; 4]; 3] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];

fn gif_fixture(dir: &Path, repeat: Option<gif::Repeat>) -> PathBuf {
    let path = dir.join("clip.gif");
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 8, 6, &[]).unwrap();
        if let Some(repeat) = repeat {
            encoder.set_repeat(repeat).unwrap();
        }
        for (color, delay) in COLORS.into_iter().zip([10, 20, 30]) {
            let mut pixels = RgbaImage::from_pixel(8, 6, image::Rgba(color));
            pixels.put_pixel(0, 0, image::Rgba([0; 4]));
            let mut frame = gif::Frame::from_rgba(8, 6, pixels.as_mut());
            frame.delay = delay;
            frame.dispose = gif::DisposalMethod::Background;
            encoder.write_frame(&frame).unwrap();
        }
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

fn check(path: &Path) {
    let animation = decode_animation(path).unwrap();
    assert_eq!(animation.canvas, (8, 6));
    let frames: Vec<_> = animation
        .frames
        .iter()
        .map(|f| (f.pixels.get_pixel(4, 3).0, f.delay_ms))
        .collect();
    assert_eq!(
        frames,
        [(COLORS[0], 100), (COLORS[1], 200), (COLORS[2], 300)]
    );
    for frame in &animation.frames {
        assert_eq!(frame.pixels.get_pixel(0, 0).0[3], 0);
    }
}

fn convert(source: &Path, target: FormatId, name: &str) -> PathBuf {
    let bytes = convert_animation(source, target, AnimationOptions::default(), Ok).unwrap();
    let path = source.with_file_name(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn gif_and_webp_round_trip_frames_delays_transparency_and_loops() {
    let dir = tempfile::tempdir().unwrap();
    for (repeat, plays) in [
        (Some(gif::Repeat::Infinite), 0),
        (Some(gif::Repeat::Finite(2)), 3),
        (None, 1),
    ] {
        let source = gif_fixture(dir.path(), repeat);
        let before = std::fs::read(&source).unwrap();
        assert_eq!(source_plays(&source), plays);
        let webp = convert(&source, FormatId::WebP, "out.webp");
        check(&webp);
        assert_eq!(source_plays(&webp), plays);
        let back = convert(&webp, FormatId::Gif, "back.gif");
        check(&back);
        assert_eq!(source_plays(&back), plays);
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }
}

#[test]
fn a_chosen_loop_count_and_palette_apply() {
    let dir = tempfile::tempdir().unwrap();
    let source = gif_fixture(dir.path(), Some(gif::Repeat::Infinite));
    let options = AnimationOptions {
        plays: Some(5),
        colors: 2,
        ..AnimationOptions::default()
    };
    let bytes = convert_animation(&source, FormatId::Gif, options, Ok).unwrap();
    let out = dir.path().join("small.gif");
    std::fs::write(&out, bytes).unwrap();
    assert_eq!(source_plays(&out), 5);
    assert_eq!(decode_animation(&out).unwrap().frames.len(), 3);
}

#[test]
fn exporting_all_frames_stops_at_the_cap_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let source = gif_fixture(dir.path(), None);
    let existing = dir.path().join("clip-frame-1.png");
    std::fs::write(&existing, b"keep").unwrap();
    let edits = Default::default();
    let export = export_animation_frames(&source, &edits, 2, &|| Ok(())).unwrap();
    assert!(export.truncated);
    assert_eq!(export.outputs.len(), 2);
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    assert_ne!(export.outputs[0], existing);
    assert_eq!(
        image::open(&export.outputs[1])
            .unwrap()
            .to_rgba8()
            .get_pixel(4, 3)
            .0,
        COLORS[1]
    );
    let all = export_animation_frames(&source, &edits, 3, &|| Ok(())).unwrap();
    assert!(!all.truncated);
    assert_eq!(all.outputs.len(), 3);
    let cancelled = export_animation_frames(&source, &edits, 3, &|| Err("Cancelled".into()));
    assert!(cancelled.is_err());
}
