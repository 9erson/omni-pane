use super::*;
use crate::convert::{self, SourceInfo};
use crate::tools::{Tool, ToolCapabilities};
use crate::video_convert::probe::{self, Stream};

fn stream(index: u32, kind: StreamKind, codec: &str) -> Stream {
    Stream {
        index,
        kind,
        codec: codec.into(),
        width: 640,
        height: 360,
        fps: Some(30.0),
        pix_fmt: None,
        bit_rate: None,
        channels: 2,
        sample_rate: None,
        language: None,
        attached_pic: false,
    }
}

fn info(video: &str, audio: Option<&str>) -> MediaInfo {
    let mut streams = vec![stream(0, StreamKind::Video, video)];
    streams.extend(audio.map(|codec| stream(1, StreamKind::Audio, codec)));
    MediaInfo {
        duration_ms: Some(10_000),
        bit_rate: None,
        streams,
    }
}

const VIDEO: &[&str] = &[
    "libx264",
    "libx265",
    "h264_videotoolbox",
    "hevc_videotoolbox",
    "libvpx-vp9",
    "libsvtav1",
    "prores_ks",
    "mpeg4",
    "flv",
    "wmv2",
    "mpeg2video",
];
const AUDIO: &[&str] = &["aac", "libmp3lame", "libopus", "mp2", "wmav2"];

fn values(pairs: &[(&str, OptionValue)]) -> OptionValues {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn choose(v: &str) -> OptionValue {
    OptionValue::Choice(v.into())
}

fn args(
    target: FormatId,
    given: &[(&str, OptionValue)],
    info: &MediaInfo,
) -> Result<String, String> {
    let plan = plan(
        Path::new("/tmp/in file; $(x).mkv"),
        Path::new("/tmp/out.mp4"),
        Path::new("/tmp/out.progress"),
        target,
        &values(given),
        info,
        &Encoders::from_names(VIDEO),
        &Encoders::from_names(AUDIO),
    )?;
    Ok(plan
        .args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" "))
}

#[test]
fn auto_remuxes_compatible_streams_and_keeps_paths_whole() {
    let line = args(FormatId::Mp4, &[], &info("h264", Some("aac"))).unwrap();
    assert!(line.starts_with("-nostdin "), "{line}");
    assert!(
        line.contains("-protocol_whitelist file -i /tmp/in file; $(x).mkv "),
        "{line}"
    );
    assert!(
        line.contains("-map 0:0 -c:v copy -map 0:a -c:a copy"),
        "{line}"
    );
    assert!(
        line.ends_with("-movflags +faststart -f mp4 /tmp/out.mp4"),
        "{line}"
    );
}

#[test]
fn auto_reencodes_only_what_the_target_cannot_play() {
    let line = args(FormatId::Mp4, &[], &info("vp9", Some("opus"))).unwrap();
    assert!(
        line.contains("-c:v libx264 -preset medium -crf 23"),
        "{line}"
    );
    assert!(line.contains("-c:a aac -b:a 192k"), "{line}");
    let line = args(FormatId::Mp4, &[], &info("hevc", Some("opus"))).unwrap();
    assert!(line.contains("-c:v copy -tag:v hvc1"), "{line}");
    assert!(line.contains("-c:a aac"), "{line}");
}

#[test]
fn incompatible_container_codec_pairs_are_rejected() {
    let h264 = info("h264", Some("aac"));
    let copy = [("codec", choose("copy"))];
    assert!(
        args(FormatId::Webm, &copy, &h264)
            .unwrap_err()
            .contains("h264")
    );
    assert!(args(FormatId::Webm, &[("codec", choose("h264"))], &h264).is_err());
    assert!(args(FormatId::Mov, &[("codec", choose("vp9"))], &h264).is_err());
    assert!(args(FormatId::Mp4, &[("codec", choose("-vf"))], &h264).is_err());
    let audio = [("audio", choose("copy"))];
    assert!(args(FormatId::Webm, &audio, &info("vp9", Some("aac"))).is_err());
}

#[test]
fn every_container_plans_from_a_common_source() {
    for &target in CONTAINERS {
        let line = args(target, &[], &info("h264", Some("aac"))).unwrap();
        assert!(line.ends_with("/tmp/out.mp4"), "{line}");
    }
}

#[test]
fn every_offered_codec_and_audio_choice_plans() {
    for &target in CONTAINERS {
        let c = container(target).unwrap();
        for &(codec, _) in c.video_choices.iter().filter(|(id, _)| *id != "copy") {
            args(target, &[("codec", choose(codec))], &info("vp8", None))
                .unwrap_or_else(|e| panic!("{target:?} {codec}: {e}"));
        }
        for &(audio, _) in c.audio_choices.iter().filter(|(id, _)| *id != "copy") {
            args(
                target,
                &[("audio", choose(audio))],
                &info("h264", Some("flac")),
            )
            .unwrap_or_else(|e| panic!("{target:?} {audio}: {e}"));
        }
    }
}

#[test]
fn resize_fit_fps_trim_and_rate_control_shape_the_run() {
    let given = [
        ("width", OptionValue::Int(1280)),
        ("height", OptionValue::Int(720)),
        ("fit", choose("pad")),
        ("pad_color", OptionValue::ColorHex("#102030".into())),
        ("fps", OptionValue::Int(24)),
        ("rate_control", choose("bitrate")),
        ("video_bitrate", OptionValue::Int(2500)),
        ("preset", choose("slow")),
        ("h264_profile", choose("main")),
        (
            "trim",
            OptionValue::TimeRange {
                start_ms: 1500,
                end_ms: 4000,
            },
        ),
        ("audio", choose("strip")),
    ];
    let source = info("h264", Some("aac"));
    let line = args(FormatId::Mp4, &given, &source).unwrap();
    assert!(
        line.contains("-ss 1.500 -t 2.500 -protocol_whitelist"),
        "{line}"
    );
    assert!(
        line.contains("-preset slow -b:v 2500k -profile:v main -pix_fmt yuv420p"),
        "{line}"
    );
    assert!(
        line.contains("pad=1280:720:(ow-iw)/2:(oh-ih)/2:color=0x102030,fps=24"),
        "{line}"
    );
    assert!(line.contains(" -an "), "{line}");
    for (fit, filter) in [
        ("crop", "force_original_aspect_ratio=increase,crop=1280:720"),
        ("scale", "scale=w=1280:h=720 "),
        ("max", "min(1280,iw)"),
    ] {
        let mut given = given.to_vec();
        given[2] = ("fit", choose(fit));
        given[4] = ("fps", OptionValue::Int(0));
        let line = args(FormatId::Mp4, &given, &source).unwrap();
        assert!(line.contains(filter), "{fit}: {line}");
    }
    let odd = [("width", OptionValue::Int(641))];
    assert!(args(FormatId::Mp4, &odd, &source).is_err());
    let sized_copy = [("codec", choose("copy")), ("fps", OptionValue::Int(10))];
    assert!(args(FormatId::Mp4, &sized_copy, &source).is_err());
}

#[test]
fn audio_extraction_needs_a_track() {
    let line = args(FormatId::M4a, &[], &info("vp9", Some("opus"))).unwrap();
    assert!(line.contains("-map 0:a:0 -vn -c:a aac"), "{line}");
    assert!(args(FormatId::M4a, &[], &info("vp9", None)).is_err());
}

#[test]
fn progress_is_read_from_complete_lines_and_clamped() {
    let block = "frame=40\nfps=0.0\nbitrate=  12.3kbits/s\ntotal_size=4096\n\
                 out_time_us=2500000\nout_time_ms=2500000\nout_time=00:00:02.500000\n\
                 speed=5x\nprogress=continue\n";
    assert_eq!(parse_progress(block, Some(10_000)), Some(0.25));
    assert_eq!(
        parse_progress(&format!("{block}out_time_us=90000000\n"), Some(10_000)),
        Some(1.0)
    );
    // FFmpeg writes a negative start and `N/A` before the first frame.
    assert_eq!(
        parse_progress("out_time_us=-23000\n", Some(10_000)),
        Some(0.0)
    );
    assert_eq!(parse_progress("out_time_us=N/A\n", Some(10_000)), None);
    assert_eq!(parse_progress("out_time_us=5000000", Some(10_000)), None);
    assert_eq!(parse_progress(block, None), None);
    assert_eq!(parse_progress("progress=end\n", None), Some(1.0));
}

#[test]
fn routes_gate_on_the_injected_engine() {
    let source = SourceInfo::new(FormatId::Mkv);
    let none = ToolCapabilities::default();
    let targets = convert::available_targets_for_source(&source, OperationKind::Convert, &none);
    let mp4 = targets.iter().find(|t| t.target == FormatId::Mp4).unwrap();
    assert_eq!(
        mp4.availability.reason(),
        Some("Requires FFmpeg (not installed)")
    );

    let ffmpeg = ToolCapabilities::with([(
        ToolId::Ffmpeg,
        Tool {
            video_encoders: Encoders::from_names(["libx264"]),
            audio_encoders: Encoders::from_names(["aac"]),
            ..Tool::default()
        },
    )]);
    let targets = convert::available_targets_for_source(&source, OperationKind::Convert, &ffmpeg);
    for &target in CONTAINERS {
        let option = targets.iter().find(|t| t.target == target).unwrap();
        // This build has no VP9 or AV1 encoder.
        assert_eq!(
            option.is_available(),
            target != FormatId::Webm,
            "{target:?}"
        );
    }

    // AVFoundation keeps priority where it can do the job.
    let native = convert::resolve_route_with_platform(
        &SourceInfo::new(FormatId::Mov),
        OperationKind::Convert,
        FormatId::Mp4,
        None,
        &ffmpeg,
        true,
    )
    .unwrap();
    assert_eq!(native.route.engine, EngineTier::NativeMacOS);
}

#[test]
fn typescript_is_not_a_transport_stream() {
    assert_eq!(FormatId::from_extension("ts"), None);
    assert_eq!(FormatId::from_extension("m2ts"), Some(FormatId::Ts));
}

const PROBE: &str = r#"{"streams":[
 {"index":0,"codec_name":"h264","codec_type":"video","width":1920,"height":1080,
  "pix_fmt":"yuv420p","avg_frame_rate":"30000/1001","bit_rate":"4000000","disposition":{"attached_pic":0}},
 {"index":1,"codec_name":"aac","codec_type":"audio","channels":2,"sample_rate":"48000",
  "avg_frame_rate":"0/0","tags":{"language":"eng"}},
 {"index":2,"codec_name":"subrip","codec_type":"subtitle","tags":{"language":"spa"}}],
 "format":{"duration":"12.480000","bit_rate":"4200000"}}"#;

#[test]
fn probe_output_becomes_inspector_rows() {
    let info = probe::parse(PROBE.as_bytes()).unwrap();
    assert_eq!(info.duration_ms, Some(12_480));
    let rows = info.rows();
    let row = |key: &str| rows.iter().find(|(k, _)| k == key).unwrap().1.clone();
    assert_eq!(
        row("Video 1"),
        "h264 · 1920×1080 · 29.97 fps · yuv420p · 4000 kbps"
    );
    assert_eq!(row("Audio 1"), "aac · 2 ch · 48000 Hz · eng");
    assert_eq!(row("Subtitle 1"), "subrip · spa");
    assert_eq!(row("Overall bitrate"), "4200 kbps");
    assert!(probe::parse(b"nonsense").is_err());
}

/// Real engines, when this Mac has them.
#[test]
fn a_real_mkv_remuxes_and_transcodes_with_progress() {
    let registry = crate::tools::registry();
    let (Some(tool), Some(_)) = (
        registry.tool(ToolId::Ffmpeg),
        registry.tool(ToolId::Ffprobe),
    ) else {
        eprintln!("skipped: no FFmpeg");
        return;
    };
    if !tool.video_encoders.has("libx264") || !tool.video_encoders.has("libvpx-vp9") {
        eprintln!("skipped: encoders missing");
        return;
    }
    let dir = std::env::temp_dir().join(format!("omni-ffmpeg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("clip.mkv");
    let made = std::process::Command::new(&tool.path)
        .args(["-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=321x241:rate=15:duration=2")
        .args(["-f", "lavfi", "-i", "sine=duration=2", "-shortest"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv444p", "-c:a", "aac"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(made.success());
    let original = std::fs::read(&source).unwrap();

    let run = |name: &str, target, given: &[(&str, OptionValue)]| {
        let out = dir.join(name);
        let last = Cell::new(0.0f32);
        execute(
            registry,
            &source,
            &out,
            target,
            &values(given),
            &|| false,
            &|f| last.set(f),
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(last.get(), 1.0);
        probe::probe(registry, &out, &|| false).unwrap()
    };
    let remux = run("remux.mp4", FormatId::Mp4, &[]);
    assert_eq!(remux.video().unwrap().codec, "h264");
    assert_eq!(remux.video().unwrap().width, 321);
    let small = run(
        "small.webm",
        FormatId::Webm,
        &[
            ("width", OptionValue::Int(160)),
            ("preset", choose("ultrafast")),
        ],
    );
    assert_eq!(small.video().unwrap().codec, "vp9");
    assert_eq!(small.video().unwrap().width, 160);
    for &target in CONTAINERS {
        let name = format!("all.{}", target.extension());
        run(&name, target, &[]);
    }
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert!(!dir.join("remux.progress").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_unchanged_subtitle_file_is_checked_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cues.srt");
    let good = "1\n00:00:00,000 --> 00:00:01,000\nHello\n";
    std::fs::write(&path, good).unwrap();
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert!(check_subtitles(&path).is_ok());

    // Same size and time: not read again.
    std::fs::write(&path, "x".repeat(good.len())).unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(stamp).unwrap();
    assert!(check_subtitles(&path).is_ok());

    file.set_modified(stamp + std::time::Duration::from_secs(2))
        .unwrap();
    assert!(check_subtitles(&path).is_err());
}

fn ffmpeg_caps() -> ToolCapabilities {
    let tool = || Tool {
        path: "/opt/homebrew/bin/ffmpeg".into(),
        version: None,
        video_encoders: Encoders::from_names(VIDEO),
        audio_encoders: Encoders::from_names(AUDIO.iter().chain(&["flac", "pcm_s16le"])),
        devices: Default::default(),
    };
    ToolCapabilities::with([(ToolId::Ffmpeg, tool()), (ToolId::Ffprobe, tool())])
}

#[test]
fn a_capable_ffmpeg_leads_for_apple_containers() {
    let caps = ffmpeg_caps();
    let source = SourceInfo::new(FormatId::Mp4);
    let route = |operation, caps: &ToolCapabilities| {
        convert::resolve_route_with_platform(&source, operation, FormatId::Mp4, None, caps, true)
            .unwrap()
            .route
    };
    for operation in [OperationKind::Optimize, OperationKind::Convert] {
        let fields = route(operation, &caps).schema.fields;
        for key in ["crf", "video_bitrate", "fit", "fps", "audio"] {
            assert!(fields.iter().any(|f| f.key == key), "{operation:?} {key}");
        }
    }
    let native = route(OperationKind::Optimize, &ToolCapabilities::default());
    assert_eq!(native.engine, convert::EngineTier::NativeMacOS);
}

#[cfg(target_os = "macos")]
#[test]
fn options_only_avfoundation_knows_keep_it() {
    let caps = ffmpeg_caps();
    let source = SourceInfo::new(FormatId::Mp4);
    let engine = |key: &str| {
        let keys = [key.to_owned()];
        convert::resolve_route_for_options(
            &source,
            OperationKind::Optimize,
            FormatId::Mp4,
            keys.iter(),
            &caps,
        )
        .unwrap()
        .route
        .engine
    };
    assert_eq!(engine("resolution"), convert::EngineTier::NativeMacOS);
    assert_eq!(
        engine("crf"),
        convert::EngineTier::OptionalCli(ToolId::Ffmpeg)
    );
}

#[test]
fn audio_is_extracted_to_every_offered_format() {
    let caps = ffmpeg_caps();
    let source = SourceInfo::new(FormatId::Mp4);
    for (target, encoder, bitrate) in [
        (FormatId::Mp3, "libmp3lame", true),
        (FormatId::Wav, "pcm_s16le", false),
        (FormatId::Flac, "flac", false),
        (FormatId::Opus, "libopus", true),
    ] {
        let resolved =
            convert::resolve_route(&source, OperationKind::Convert, target, None, &caps).unwrap();
        assert!(resolved.availability.is_available(), "{target:?}");
        let planned = plan(
            Path::new("/in.mp4"),
            Path::new("/out"),
            Path::new("/progress"),
            target,
            &resolved.route.schema.defaults(&source),
            &info("h264", Some("aac")),
            &Encoders::from_names(VIDEO),
            &Encoders::from_names([encoder]),
        )
        .unwrap();
        let args: Vec<_> = planned.args.iter().map(|a| a.to_string_lossy()).collect();
        assert!(args.windows(2).any(|w| w[0] == "-c:a" && w[1] == encoder));
        assert!(args.contains(&"-vn".into()), "{args:?}");
        assert_eq!(args.iter().any(|a| a == "-b:a"), bitrate, "{target:?}");
    }
}
