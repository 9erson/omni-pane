//! #648 end to end: planning with a second input, and real FFmpeg runs for
//! GIF, animated WebP, subtitles and watermarks.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use super::*;
use crate::convert::{self, OperationKind, SourceInfo};
use crate::tools::{Encoders, Tool, ToolId};
use crate::video_convert::ffmpeg::{self, Extra};
use crate::video_convert::probe::{self, Stream, StreamKind};

fn info(duration_ms: u64) -> MediaInfo {
    let stream = |index, kind, codec: &str| Stream {
        index,
        kind,
        codec: codec.into(),
        width: 1920,
        height: 1080,
        fps: Some(30.0),
        pix_fmt: None,
        bit_rate: None,
        channels: 2,
        sample_rate: None,
        language: None,
        attached_pic: false,
    };
    MediaInfo {
        duration_ms: Some(duration_ms),
        bit_rate: None,
        streams: vec![
            stream(0, StreamKind::Video, "h264"),
            stream(1, StreamKind::Audio, "aac"),
        ],
    }
}

fn values(pairs: &[(&str, OptionValue)]) -> OptionValues {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn text(v: &str) -> OptionValue {
    OptionValue::Text(v.into())
}

fn choose(v: &str) -> OptionValue {
    OptionValue::Choice(v.into())
}

fn joined(args: &[std::ffi::OsString]) -> String {
    args.iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn animations_are_bounded_before_dispatch() {
    let ok = settings(&OptionValues::new(), &info(10_000)).unwrap();
    assert_eq!((ok.fps, ok.max_width, ok.plays), (12, 480, 0));
    for bad in [
        values(&[("fps", OptionValue::Int(0))]),
        values(&[("fps", OptionValue::Int(120))]),
        values(&[("max_width", OptionValue::Int(9000))]),
    ] {
        assert!(settings(&bad, &info(10_000)).is_err(), "{bad:?}");
    }
    // Ten minutes is far past the frame budget until it is trimmed.
    assert!(settings(&OptionValues::new(), &info(600_000)).is_err());
    let trim = values(&[(
        "trim",
        OptionValue::TimeRange {
            start_ms: 1000,
            end_ms: 3000,
        },
    )]);
    let a = settings(&trim, &info(600_000)).unwrap();
    assert_eq!(a.duration_ms, 2000);

    let source = Path::new("/tmp/a \"b\"; $(x).mp4");
    let palette = Path::new("/tmp/p.png");
    assert!(joined(&palette_args(&a, source, 0, palette)).contains("palettegen"));
    let gif = gif_args(&Animated { plays: 3, ..a }, source, 0, palette, palette);
    let gif_line = joined(&gif);
    assert!(gif_line.contains("paletteuse") && gif_line.contains("-loop 2"));
    assert!(gif_line.contains("-ss 1.000 -t 2.000"));
    assert!(gif.iter().any(|arg| arg == source.as_os_str()));
}

#[test]
fn a_second_input_is_composited_or_muxed_without_filter_text() {
    let encoders = Encoders::from_names(&["libx264", "aac"]);
    let plan = |target, extra: &Extra| {
        ffmpeg::plan_with(
            Path::new("/tmp/in.mp4"),
            Path::new("/tmp/out.mp4"),
            Path::new("/tmp/out.progress"),
            target,
            &OptionValues::new(),
            &info(5000),
            &encoders,
            &encoders,
            extra,
        )
        .map(|p| joined(&p.args))
    };
    let burned = plan(
        FormatId::Mp4,
        &Extra {
            input: vec!["-i".into(), "/tmp/mark.png".into()],
            overlay: Some("0:0"),
            subtitle: None,
        },
    )
    .unwrap();
    assert!(burned.contains("overlay=0:0[v]") && burned.contains("-map [v]"));
    assert!(burned.contains("-c:v libx264") && !burned.contains("-vf"));
    let soft = plan(
        FormatId::Mp4,
        &Extra {
            input: vec!["-i".into(), "/tmp/track.srt".into()],
            overlay: None,
            subtitle: Some("mov_text"),
        },
    )
    .unwrap();
    assert!(soft.contains("-c:v copy") && soft.contains("-map 1:0 -c:s mov_text"));
    assert!(!soft.contains("-sn"));
}

#[test]
fn registry_offers_the_video_operations_behind_ffmpeg() {
    let source = SourceInfo::new(FormatId::Mkv);
    let none = crate::tools::ToolCapabilities::default();
    for (operation, targets) in [
        (OperationKind::Watermark, vec![FormatId::Mkv]),
        (OperationKind::Subtitles, vec![FormatId::Mkv]),
    ] {
        let offered = convert::available_targets_for_source(&source, operation, &none);
        assert_eq!(
            offered.iter().map(|t| t.target).collect::<Vec<_>>(),
            targets
        );
        assert!(offered.iter().all(|t| !t.is_available()));
    }
    let convert_to = convert::available_targets_for_source(&source, OperationKind::Convert, &none);
    for target in [FormatId::Gif, FormatId::WebP] {
        assert!(convert_to.iter().any(|t| t.target == target));
    }
    assert!(!convert::supports_watermark(&source));
    assert_eq!(
        convert::base_output_name(Path::new("a.mkv"), OperationKind::Subtitles, FormatId::Mkv),
        "a-subtitles.mkv"
    );
}

struct Clip {
    dir: tempfile::TempDir,
    source: PathBuf,
    original: Vec<u8>,
}

impl Clip {
    /// A blue 320×240 clip with tone, in a folder with awkward characters.
    fn new() -> Option<(Self, &'static crate::tools::ToolRegistry, Tool)> {
        let registry = crate::tools::registry();
        let (Some(tool), Some(_)) = (
            registry.tool(ToolId::Ffmpeg),
            registry.tool(ToolId::Ffprobe),
        ) else {
            eprintln!("skipped: no FFmpeg");
            return None;
        };
        if !tool.video_encoders.has("libx264") {
            eprintln!("skipped: encoders missing");
            return None;
        }
        let dir = tempfile::Builder::new()
            .prefix("omni 100%d 'q' ")
            .tempdir()
            .unwrap();
        let source = dir.path().join("it's a \"clip\" [1];.mp4");
        let made = std::process::Command::new(&tool.path)
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("color=c=blue:size=320x240:rate=10:duration=2")
            .args(["-f", "lavfi", "-i", "sine=duration=2", "-shortest"])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(made.success());
        let original = std::fs::read(&source).unwrap();
        Some((
            Self {
                dir,
                source,
                original,
            },
            registry,
            tool,
        ))
    }

    fn run(
        &self,
        registry: &crate::tools::ToolRegistry,
        name: &str,
        target: FormatId,
        given: &[(&str, OptionValue)],
    ) -> Result<PathBuf, String> {
        // Like a job: each run gets its own stage folder.
        let stage = self.dir.path().join(format!("stage {name}"));
        std::fs::create_dir(&stage).unwrap();
        let out = stage.join(name);
        let last = Cell::new(0.0f32);
        ffmpeg::execute(
            registry,
            &self.source,
            &out,
            target,
            &values(given),
            &|| false,
            &|f| {
                assert!(f >= last.get() - 0.001, "progress went back");
                last.set(f);
            },
        )?;
        assert_eq!(last.get(), 1.0);
        assert_eq!(std::fs::read(&self.source).unwrap(), self.original);
        Ok(out)
    }

    fn frame(&self, tool: &Tool, video: &Path, at: &str) -> image::RgbImage {
        let out = self.dir.path().join("grab.png");
        let made = std::process::Command::new(&tool.path)
            .args(["-v", "error", "-y", "-ss", at, "-i"])
            .arg(video)
            .args(["-frames:v", "1", "-update", "1"])
            .arg(&out)
            .status()
            .unwrap();
        assert!(made.success());
        image::open(&out).unwrap().into_rgb8()
    }
}

/// Pixels that are clearly not the clip's blue.
fn marked(frame: &image::RgbImage, rows: std::ops::Range<u32>) -> usize {
    rows.flat_map(|y| (0..frame.width()).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = frame.get_pixel(x, y);
            p[0] > 150 && p[1] > 150
        })
        .count()
}

#[test]
fn gif_and_webp_are_scaled_sampled_and_looped() {
    let Some((clip, registry, _)) = Clip::new() else {
        return;
    };
    let options = [
        ("fps", OptionValue::Int(5)),
        ("max_width", OptionValue::Int(160)),
        ("loops", OptionValue::Int(3)),
    ];
    for (name, target) in [("a.gif", FormatId::Gif), ("a.webp", FormatId::WebP)] {
        let out = clip.run(registry, name, target, &options).unwrap();
        let animation = crate::animation::decode_animation(&out).unwrap();
        assert_eq!(animation.canvas, (160, 120), "{name}");
        assert_eq!(animation.frames.len(), 10, "{name}");
        assert_eq!(crate::animation_convert::source_plays(&out), 3, "{name}");
        // Only the output is left in the stage.
        assert_eq!(std::fs::read_dir(out.parent().unwrap()).unwrap().count(), 1);
    }
    let stage = clip.dir.path().join("cancel");
    std::fs::create_dir(&stage).unwrap();
    let cancelled = ffmpeg::execute(
        registry,
        &clip.source,
        &stage.join("a.gif"),
        FormatId::Gif,
        &OptionValues::new(),
        &|| true,
        &|_| {},
    );
    assert!(cancelled.is_err());
    assert!(!stage.join("a.gif").exists());
}

#[test]
fn subtitles_mux_softly_or_burn_in() {
    let Some((clip, registry, tool)) = Clip::new() else {
        return;
    };
    let srt = clip.dir.path().join("sub's [x]; %d.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:01,800\nHELLO WORLD\n").unwrap();
    let file = ("subtitle_file", text(srt.to_str().unwrap()));

    for target in [FormatId::Mp4, FormatId::Mkv, FormatId::Webm] {
        if target == FormatId::Webm && !tool.video_encoders.has("libvpx-vp9") {
            continue;
        }
        let name = format!("soft.{}", target.extension());
        let out = clip
            .run(registry, &name, target, std::slice::from_ref(&file))
            .unwrap();
        let info = probe::probe(registry, &out, &|| false).unwrap();
        assert_eq!(info.of_kind(StreamKind::Subtitle).count(), 1, "{name}");
    }

    let burn = [file, ("subtitle_mode", choose("burn"))];
    let out = clip
        .run(registry, "burn.mp4", FormatId::Mp4, &burn)
        .unwrap();
    let info = probe::probe(registry, &out, &|| false).unwrap();
    assert_eq!(info.of_kind(StreamKind::Subtitle).count(), 0);
    let length = info.duration_ms.unwrap();
    assert!((1900..=2200).contains(&length), "{length}");
    // Only while the cue is showing, and only along the bottom.
    assert_eq!(marked(&clip.frame(&tool, &out, "0.5"), 0..240), 0);
    let shown = clip.frame(&tool, &out, "1.3");
    assert!(marked(&shown, 180..240) > 30);
    assert_eq!(marked(&shown, 0..120), 0);
    assert_eq!(marked(&clip.frame(&tool, &out, "1.9"), 0..240), 0);

    std::fs::write(&srt, "garbage\n").unwrap();
    let error = clip
        .run(registry, "bad.mp4", FormatId::Mp4, &burn)
        .unwrap_err();
    assert!(error.contains("Malformed"), "{error}");
}

#[test]
fn watermarks_are_drawn_from_staged_images() {
    let Some((clip, registry, tool)) = Clip::new() else {
        return;
    };
    let logo = clip.dir.path().join("lo'go: [a];,%d.png");
    image::RgbaImage::from_pixel(20, 20, image::Rgba([255, 255, 0, 255]))
        .save(&logo)
        .unwrap();
    let base = [
        ("wm_position", choose("top-left")),
        ("wm_opacity", OptionValue::Int(100)),
        ("wm_margin", OptionValue::Int(0)),
    ];
    let mut image_mark = base.to_vec();
    image_mark.extend([
        ("wm_type", choose("image")),
        ("wm_logo", text(logo.to_str().unwrap())),
    ]);
    let mut text_mark = base.to_vec();
    text_mark.extend([
        ("wm_type", choose("text")),
        ("wm_text", text("a':b\\c,[v];%{pts} \"DRAFT\"")),
        ("wm_font_size", OptionValue::Int(24)),
    ]);
    for (name, given) in [("logo.mp4", image_mark), ("text.mp4", text_mark)] {
        let out = clip.run(registry, name, FormatId::Mp4, &given).unwrap();
        let frame = clip.frame(&tool, &out, "1.0");
        assert_eq!(frame.dimensions(), (320, 240));
        assert!(marked(&frame, 0..64) > 50, "{name}");
        assert_eq!(marked(&frame, 120..240), 0, "{name}");
    }
}
