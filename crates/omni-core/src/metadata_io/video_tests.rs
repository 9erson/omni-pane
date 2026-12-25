//! Batch merging, video stream copy and the ExifTool adapter (#651).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::video::{self, VideoKind};
use super::*;
use crate::jobs::JobStage;
use crate::tools::{Tool, ToolCapabilities, ToolId, ToolProbe, ToolRegistry};

fn patch(fields: &[(EditField, &str)]) -> MetadataPatch {
    let mut patch = MetadataPatch::default();
    for (field, value) in fields {
        patch.set(*field, value);
    }
    patch
}

fn values(fields: &[(EditField, &str)]) -> BTreeMap<EditField, String> {
    fields.iter().map(|(f, v)| (*f, (*v).to_owned())).collect()
}

#[test]
fn a_selection_shows_what_its_files_share() {
    let audio = EditTarget::of(Path::new("a.mp3")).unwrap();
    let docx = EditTarget::of(Path::new("b.docx")).unwrap();
    let fields = merge(&[
        (
            audio,
            values(&[(EditField::Title, "One"), (EditField::Author, "Ann")]),
        ),
        (
            docx,
            values(&[(EditField::Title, "Two"), (EditField::Author, "Ann")]),
        ),
    ]);
    let get = |field| fields.iter().find(|f| f.field == field).unwrap();
    assert_eq!(get(EditField::Title).value, Shared::Mixed);
    assert_eq!(get(EditField::Author).value, Shared::Same("Ann".into()));
    assert_eq!(get(EditField::Author).files, 2);
    // Only the audio file has somewhere to put a copyright.
    assert_eq!(get(EditField::Copyright).files, 1);
    assert_eq!(get(EditField::Copyright).value, Shared::Same(String::new()));
}

#[test]
fn each_file_is_given_only_what_its_format_holds() {
    let strip_all = MetadataPatch {
        strip: Some(StripScope::AllPersonal),
        ..Default::default()
    };
    for (name, skipped) in [("a.mp3", true), ("a.cr2", true), ("a.jpg", false)] {
        let target = EditTarget::of(Path::new(name)).unwrap();
        assert_eq!(strip_skipped(target, &strip_all), skipped, "{name}");
    }
    let docx = EditTarget::of(Path::new("b.docx")).unwrap();
    let mut change = patch(&[(EditField::Copyright, "me"), (EditField::Author, "Ann")]);
    change.strip = Some(StripScope::GpsOnly);
    let own = patch_for(docx, &change);
    assert_eq!(
        own.fields.keys().copied().collect::<Vec<_>>(),
        [EditField::Author]
    );
    assert_eq!(own.strip, None);
    // A field nobody named stays absent: Keep.
    assert!(!own.fields.contains_key(&EditField::Title));
}

#[test]
fn routing_follows_the_installed_engines() {
    let none = ToolCapabilities::default();
    let ffmpeg =
        ToolCapabilities::with([ToolId::Ffmpeg, ToolId::Ffprobe].map(|id| (id, Tool::default())));
    let exiftool = ToolCapabilities::with([(ToolId::ExifTool, Tool::default())]);
    let of = |name: &str| EditTarget::of(Path::new(name)).unwrap();

    assert_eq!(of("a.mkv").route(&ffmpeg), Ok(Engine::Ffmpeg));
    assert!(of("a.mkv").route(&none).unwrap_err().contains("FFmpeg"));
    assert_eq!(of("a.cr2").route(&exiftool), Ok(Engine::ExifTool));
    assert!(of("a.cr2").route(&none).unwrap_err().contains("ExifTool"));
    for native in ["a.jpg", "a.mp3", "a.docx", "a.pdf"] {
        assert_eq!(of(native).route(&none), Ok(Engine::BuiltIn), "{native}");
    }
    assert_eq!(EditTarget::of(Path::new("a.txt")), None);
}

#[test]
fn remux_arguments_copy_streams_and_keep_values_inert() {
    let hostile = "x -y /etc/passwd\" ; rm -rf ~ -c:v libx264";
    let args = video::remux_args(
        Path::new("/in/a.mp4"),
        Path::new("/out/a.mp4"),
        VideoKind::Mp4,
        &patch(&[(EditField::Title, hostile), (EditField::Author, "")]),
        false,
    );
    let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
    let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
    assert_eq!(after("-c"), "copy");
    assert_eq!(after("-map"), "0");
    assert_eq!(after("-map_metadata"), "0");
    assert!(args.contains(&format!("title={hostile}").as_str()));
    assert!(args.contains(&"artist="));
    // One output, last; no encoder is ever named.
    assert_eq!(*args.last().unwrap(), "/out/a.mp4");
    assert!(!args.contains(&"-c:v") && !args.contains(&"libx264"));
}

fn ffmpeg() -> Option<&'static str> {
    ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
}

/// A two-second clip with sound, tagged with a title and a comment.
fn clip(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(name);
    let status = Command::new(ffmpeg()?)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:d=1:r=10",
        ])
        .args([
            "-f", "lavfi", "-i", "sine=d=1", "-c:v", "mpeg4", "-c:a", "aac",
        ])
        .args(["-metadata", "title=Old", "-metadata", "comment=kept"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    Some(path)
}

fn hashes(path: &Path) -> Vec<u8> {
    Command::new(ffmpeg().unwrap())
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0", "-c", "copy", "-f", "streamhash", "-"])
        .output()
        .unwrap()
        .stdout
}

fn staged(source: &Path, patch: &MetadataPatch) -> Result<(JobStage, PathBuf), String> {
    let stage = JobStage::beside(source).unwrap();
    let staged = stage_edited(source, patch, native_image_writer(), &stage)?;
    Ok((stage, staged))
}

fn read(path: &Path) -> BTreeMap<EditField, String> {
    read_editable(path, native_image_writer()).unwrap()
}

#[test]
fn every_container_is_retagged_without_touching_its_streams() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.mp4", "a.mov", "a.m4v", "a.mkv"] {
        let Some(source) = clip(dir.path(), name) else {
            eprintln!("skipped: FFmpeg is not installed");
            return;
        };
        let original = std::fs::read(&source).unwrap();
        let wanted = [
            (EditField::Title, "New"),
            (EditField::Author, "Ann"),
            (EditField::Album, "Reel"),
            (EditField::Year, "2024"),
            (EditField::Copyright, "(c) Ann"),
            (EditField::Description, "A clip"),
        ];
        let (_stage, out) =
            staged(&source, &patch(&wanted)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let held = read(&out);
        for (field, value) in wanted {
            assert_eq!(
                held.get(&field).map(String::as_str),
                Some(value),
                "{name} {field:?}"
            );
        }
        assert_eq!(held[&EditField::Comment], "kept", "{name}");
        assert_eq!(hashes(&source), hashes(&out), "{name}");
        assert_eq!(std::fs::read(&source).unwrap(), original, "{name}");

        let (_stage, bare) = staged(
            &source,
            &MetadataPatch {
                strip: Some(StripScope::AllPersonal),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read(&bare), BTreeMap::new(), "{name}");
        assert_eq!(hashes(&source), hashes(&bare), "{name}");
    }
}

#[test]
fn a_strip_drops_subtitle_tracks_and_chapters() {
    let dir = tempfile::tempdir().unwrap();
    let Some(ffmpeg) = ffmpeg() else { return };
    let subtitles = dir.path().join("s.srt");
    std::fs::write(
        &subtitles,
        "1\n00:00:00,000 --> 00:00:01,000\nGPS 10.0,-61.0\n",
    )
    .unwrap();
    let chapters = dir.path().join("c.txt");
    std::fs::write(
        &chapters,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=Home\n",
    )
    .unwrap();
    let source = dir.path().join("drone.mkv");
    let status = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:d=1:r=10",
        ])
        .arg("-i")
        .arg(&subtitles)
        .arg("-i")
        .arg(&chapters)
        .args([
            "-map",
            "0",
            "-map",
            "1",
            "-map_chapters",
            "2",
            "-c:v",
            "mpeg4",
            "-c:s",
            "srt",
        ])
        .args(["-attach"])
        .arg(&subtitles)
        .args(["-metadata:s:t", "mimetype=text/plain"])
        .arg(&source)
        .status()
        .unwrap();
    assert!(status.success());
    let strip = MetadataPatch {
        strip: Some(StripScope::AllPersonal),
        ..Default::default()
    };
    let (_stage, out) = staged(&source, &strip).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    for gone in ["GPS 10.0", "Home"] {
        assert!(
            memchr::memmem::find(&bytes, gone.as_bytes()).is_none(),
            "{gone}"
        );
    }
}

#[test]
fn a_location_exiftool_still_reports_refuses_the_strip() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("exiftool");
    let log = dir.path().join("log");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor a; do case $a in -json) echo '[{{\"UserData:LocationInformation\":\"home\"}}]'; exit 0;; esac; done\n\
             printf '%s\\n' \"$@\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tools = ToolRegistry::new(FakeExifTool(script));
    let engines = Engines {
        images: native_image_writer(),
        tools: &tools,
        cancelled: &|| false,
    };
    let source = dir.path().join("a.3gp");
    std::fs::write(&source, "video").unwrap();
    let change = MetadataPatch {
        strip: Some(StripScope::GpsOnly),
        ..Default::default()
    };
    let stage = JobStage::beside(&source).unwrap();
    let error = stage_edited_with(&source, &change, &engines, &stage).unwrap_err();
    assert!(error.contains("Location"), "{error}");
    let args = std::fs::read_to_string(log).unwrap();
    for tag in [
        "-UserData:GPSCoordinates=",
        "-Keys:GPSCoordinates=",
        "-UserData:LocationInformation=",
    ] {
        assert!(args.lines().any(|a| a == tag), "{tag}");
    }
}

#[test]
fn a_cameras_quicktime_keys_survive_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let Some(ffmpeg) = ffmpeg() else { return };
    let source = dir.path().join("cam.mov");
    let status = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=64x64:d=1:r=10",
        ])
        .args(["-c:v", "mpeg4", "-movflags", "use_metadata_tags"])
        .args([
            "-metadata",
            "com.apple.quicktime.location.ISO6709=+10.0-061.0/",
        ])
        .arg(&source)
        .status()
        .unwrap();
    assert!(status.success());
    let (_stage, out) = staged(&source, &patch(&[(EditField::Title, "New")])).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.windows(12).any(|w| w == b"+10.0-061.0/"));
}

#[test]
fn a_damaged_video_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("bad.mp4");
    std::fs::write(&source, b"not a video").unwrap();
    assert!(staged(&source, &patch(&[(EditField::Title, "New")])).is_err());
}

#[test]
fn audio_takes_the_shared_fields() {
    let dir = tempfile::tempdir().unwrap();
    let Some(ffmpeg) = ffmpeg() else { return };
    for name in ["a.m4a", "a.flac", "a.wav", "a.mp3"] {
        let source = dir.path().join(name);
        let status = Command::new(ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=d=1"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let wanted = [
            (EditField::Author, "Ann"),
            (EditField::Copyright, "(c) Ann"),
        ];
        let (_stage, out) =
            staged(&source, &patch(&wanted)).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (field, value) in wanted {
            assert_eq!(read(&out)[&field], value, "{name}");
        }
    }
}

/// A stand-in ExifTool: records its arguments and answers reads with `Ann`.
struct FakeExifTool(PathBuf);

impl ToolProbe for FakeExifTool {
    fn locate(&self, binary: &str) -> Option<PathBuf> {
        (binary == "exiftool").then(|| self.0.clone())
    }
    fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
        Some("13.0".into())
    }
}

#[test]
fn exiftool_only_ever_writes_the_private_copy() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("exiftool");
    let log = dir.path().join("log");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor a; do case $a in -json) echo '[{{\"XMP-dc:Creator\":\"Ann\"}}]'; exit 0;; esac; done\n\
             printf '%s\\n' \"$@\" >> '{}'\nfor a; do last=$a; done\nprintf edited >> \"$last\"\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tools = ToolRegistry::new(FakeExifTool(script));
    let engines = Engines {
        images: native_image_writer(),
        tools: &tools,
        cancelled: &|| false,
    };
    let source = dir.path().join("-rf.gif");
    std::fs::write(&source, "GIF89a").unwrap();
    assert_eq!(
        read_editable_with(&source, &engines).unwrap()[&EditField::Author],
        "Ann"
    );

    let stage = JobStage::beside(&source).unwrap();
    let change = patch(&[(EditField::Author, "Ann")]);
    let out = stage_edited_with(&source, &change, &engines, &stage).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), b"GIF89a");
    assert_eq!(std::fs::read(&out).unwrap(), b"GIF89aedited");
    let log = std::fs::read_to_string(log).unwrap();
    let args: Vec<_> = log.lines().collect();
    assert_eq!(args[..2], ["-config", ""]);
    assert!(args.contains(&"-XMP-dc:Creator=Ann"));
    assert_eq!(*args.last().unwrap(), out.to_str().unwrap());

    // A read-back that disagrees refuses the write.
    let change = patch(&[(EditField::Author, "Bea")]);
    let stage = JobStage::beside(&source).unwrap();
    assert!(stage_edited_with(&source, &change, &engines, &stage).is_err());
}
