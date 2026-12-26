//! Tier 2 video operations (#627): pure planning and validation for trim,
//! compress/transcode, audio extraction and frame capture over MP4, MOV and
//! M4V, plus the registry routes. Execution is native AVFoundation on macOS
//! and an honest refusal elsewhere. Sources are only ever read; callers pass a
//! staged output path.

pub mod animate;
#[cfg(target_os = "macos")]
mod avfoundation;
pub mod ffmpeg;
pub mod overlay;
pub mod probe;

use std::path::Path;

use crate::convert::{
    ConversionRoute, EngineTier, FormatId, OperationKind, OptionField, OptionKind, OptionSchema,
    OptionValue, OptionValues, RouteProvider, SourceInfo, ValidationError, VisibilityCondition,
};

pub const SOURCES: &[FormatId] = &[FormatId::Mp4, FormatId::Mov, FormatId::M4v];

/// The message every route and executor reports off macOS.
pub const UNAVAILABLE: &str = "Requires macOS AVFoundation (unavailable on this platform)";

/// Slack between a container header's duration and AVFoundation's.
const SLACK_MS: u64 = 50;

/// What one AVFoundation run produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoPlan {
    Export {
        /// `AVAssetExportSession` preset name.
        preset: &'static str,
        /// Output UTI.
        file_type: &'static str,
        /// `None` exports the whole source.
        range_ms: Option<(u64, u64)>,
    },
    Frame {
        at_ms: u64,
        jpeg: bool,
    },
}

/// Check an In/Out pair against the source duration. `end_ms == 0` means "to
/// the end"; a range covering the whole source is `None`.
pub fn validate_trim(
    start_ms: u64,
    end_ms: u64,
    duration_ms: Option<u64>,
) -> Result<Option<(u64, u64)>, String> {
    let end = match (end_ms, duration_ms) {
        (0, _) if start_ms == 0 => return Ok(None),
        (0, Some(duration)) => duration,
        (0, None) => return Err("Trim end is required".into()),
        (end, _) => end,
    };
    if start_ms >= end {
        return Err("Trim end must be after trim start".into());
    }
    let Some(duration) = duration_ms else {
        return Ok(Some((start_ms, end)));
    };
    if start_ms >= duration || end > duration + SLACK_MS {
        return Err(format!(
            "Trim range is outside the video ({duration} ms long)"
        ));
    }
    let end = end.min(duration);
    Ok((start_ms > 0 || end < duration).then_some((start_ms, end)))
}

fn check_timestamp(at_ms: i64, duration_ms: Option<u64>) -> Result<u64, String> {
    let at = u64::try_from(at_ms).map_err(|_| "Timestamp cannot be negative".to_owned())?;
    match duration_ms {
        Some(duration) if at > duration + SLACK_MS => Err(format!(
            "Timestamp is outside the video ({duration} ms long)"
        )),
        _ => Ok(at),
    }
}

/// Resolve validated option values into one native operation.
pub fn plan(
    target: FormatId,
    values: &OptionValues,
    duration_ms: Option<u64>,
) -> Result<VideoPlan, String> {
    if matches!(target, FormatId::Png | FormatId::Jpeg) {
        let at = values
            .get("timestamp_ms")
            .and_then(OptionValue::as_int)
            .unwrap_or(0);
        return Ok(VideoPlan::Frame {
            at_ms: check_timestamp(at, duration_ms)?,
            jpeg: target == FormatId::Jpeg,
        });
    }
    let range_ms = match values.get("trim") {
        Some(OptionValue::TimeRange { start_ms, end_ms }) => {
            validate_trim(*start_ms, *end_ms, duration_ms)?
        }
        _ => None,
    };
    let choice = |key: &str| values.get(key).and_then(OptionValue::as_choice);
    let file_type = match target {
        FormatId::Mp4 => "public.mpeg-4",
        FormatId::Mov => "com.apple.quicktime-movie",
        FormatId::M4v => "com.apple.m4v-video",
        FormatId::M4a => "com.apple.m4a-audio",
        other => return Err(format!("{} output is not a video target", other.label())),
    };
    let preset = if target == FormatId::M4a {
        "AVAssetExportPresetAppleM4A"
    } else {
        match choice("codec").unwrap_or("h264") {
            "copy" => "AVAssetExportPresetPassthrough",
            "prores" if target == FormatId::Mov => "AVAssetExportPresetAppleProRes422LPCM",
            "hevc" => match choice("hevc_resolution").unwrap_or("source") {
                "1080p" => "AVAssetExportPresetHEVC1920x1080",
                _ => "AVAssetExportPresetHEVCHighestQuality",
            },
            "h264" => match choice("resolution").unwrap_or("source") {
                "1080p" => "AVAssetExportPreset1920x1080",
                "720p" => "AVAssetExportPreset1280x720",
                "480p" => "AVAssetExportPreset640x480",
                _ => "AVAssetExportPresetHighestQuality",
            },
            other => {
                return Err(format!(
                    "Codec '{other}' is not available in {}",
                    target.label()
                ));
            }
        }
    };
    Ok(VideoPlan::Export {
        preset,
        file_type,
        range_ms,
    })
}

/// Bounds the declarative schema cannot express, for `ConvertSheet`'s live
/// validation.
pub fn bounds_errors(
    schema: &OptionSchema,
    source: &SourceInfo,
    values: &OptionValues,
) -> Vec<ValidationError> {
    if source.format.category() != crate::convert::FormatCategory::Video {
        return Vec::new();
    }
    schema
        .fields
        .iter()
        .filter_map(|field| {
            let message = match values.get(field.key)? {
                OptionValue::TimeRange { start_ms, end_ms } => {
                    validate_trim(*start_ms, *end_ms, source.duration_ms).err()?
                }
                OptionValue::Int(at) if field.key == "timestamp_ms" => {
                    check_timestamp(*at, source.duration_ms).err()?
                }
                _ => return None,
            };
            Some(ValidationError {
                key: field.key,
                message,
            })
        })
        .chain(ffmpeg::bounds_errors(schema, values))
        .collect()
}

/// Duration from the bounded container header probe.
pub fn duration_ms(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let format = crate::viewer::detect_video_format_from_bytes(path, None)?;
    crate::pager::video::parse_reader_bounded(
        format,
        &mut file,
        size,
        crate::pager::video::MAX_META_BYTES,
        &Default::default(),
    )
    .duration_ms
}

/// Run `target` over `source` into the not-yet-existing `staged` path.
pub fn execute(
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        avfoundation::execute(source, staged, target, values, cancelled, progress)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (source, staged, target, values, cancelled, progress);
        Err(UNAVAILABLE.into())
    }
}

const RESOLUTIONS: &[(&str, &str)] = &[
    ("source", "Highest quality"),
    ("1080p", "1080p"),
    ("720p", "720p"),
    ("480p", "480p"),
];
const HEVC_RESOLUTIONS: &[(&str, &str)] = &[("source", "Highest quality"), ("1080p", "1080p")];

fn codec_field(
    choices: &'static [(&'static str, &'static str)],
    default: &'static str,
) -> OptionField {
    OptionField {
        key: "codec",
        label: "Codec",
        description: "Video codec of the new copy.",
        kind: OptionKind::EnumChoice { choices, default },
        visible_when: VisibilityCondition::Always,
        required: true,
    }
}

fn resolution_fields(default: &'static str) -> [OptionField; 2] {
    let field = |key, codec, choices| OptionField {
        key,
        label: "Resolution",
        description: "Largest output frame size; the aspect ratio is kept.",
        kind: OptionKind::EnumChoice {
            choices,
            default: if key == "resolution" {
                default
            } else {
                "source"
            },
        },
        visible_when: VisibilityCondition::Equals {
            key: "codec",
            value: codec,
        },
        required: true,
    };
    [
        field("resolution", "h264", RESOLUTIONS),
        field("hevc_resolution", "hevc", HEVC_RESOLUTIONS),
    ]
}

const TRIM_FIELD: OptionField = OptionField {
    key: "trim",
    label: "Trim Range",
    description: "Start and end in milliseconds.",
    kind: OptionKind::TimeRange {
        default_start_ms: 0,
        default_end_ms: 0,
    },
    visible_when: VisibilityCondition::Always,
    required: false,
};

fn schema(operation: OperationKind, target: FormatId) -> OptionSchema {
    let prores = target == FormatId::Mov;
    let mut fields = Vec::new();
    match operation {
        OperationKind::Thumbnail => fields.push(OptionField {
            key: "timestamp_ms",
            label: "Timestamp",
            description: "Frame to capture, in milliseconds from the start.",
            kind: OptionKind::IntRange {
                min: 0,
                max: i64::MAX,
                step: 1000,
                unit: " ms",
                default: 0,
            },
            visible_when: VisibilityCondition::Always,
            required: true,
        }),
        _ if target == FormatId::M4a => fields.push(TRIM_FIELD),
        _ => {
            fields.push(TRIM_FIELD);
            let (choices, default): (&[(&str, &str)], _) = match operation {
                OperationKind::Trim if prores => (
                    &[
                        ("copy", "Keep original"),
                        ("h264", "H.264"),
                        ("hevc", "HEVC"),
                        ("prores", "ProRes 422"),
                    ],
                    "copy",
                ),
                OperationKind::Trim => (
                    &[
                        ("copy", "Keep original"),
                        ("h264", "H.264"),
                        ("hevc", "HEVC"),
                    ],
                    "copy",
                ),
                OperationKind::Convert if prores => (
                    &[
                        ("h264", "H.264"),
                        ("hevc", "HEVC"),
                        ("prores", "ProRes 422"),
                    ],
                    "h264",
                ),
                _ => (&[("h264", "H.264"), ("hevc", "HEVC")], "h264"),
            };
            fields.push(codec_field(choices, default));
            fields.extend(resolution_fields(if operation == OperationKind::Optimize {
                "720p"
            } else {
                "source"
            }));
        }
    }
    OptionSchema::new(fields)
}

pub(crate) fn routes() -> Vec<ConversionRoute> {
    let route = |id, sources, operation, target, summary| ConversionRoute {
        id,
        sources,
        operation,
        target,
        engine: EngineTier::NativeMacOS,
        required_encoders: &[],
        schema: schema(operation, target),
        summary,
        provider: RouteProvider::Video { target },
    };
    let mut routes = Vec::new();
    for (target, only) in [
        (FormatId::Mp4, &[FormatId::Mp4][..]),
        (FormatId::Mov, &[FormatId::Mov][..]),
        (FormatId::M4v, &[FormatId::M4v][..]),
    ] {
        routes.push(route(
            "video.macos.convert",
            SOURCES,
            OperationKind::Convert,
            target,
            "Transcode with macOS AVFoundation",
        ));
        routes.push(route(
            "video.macos.optimize",
            only,
            OperationKind::Optimize,
            target,
            "Compress with macOS AVFoundation",
        ));
        routes.push(route(
            "video.macos.trim",
            only,
            OperationKind::Trim,
            target,
            "Cut the chosen range into a new copy",
        ));
    }
    routes.push(route(
        "video.macos.audio",
        SOURCES,
        OperationKind::Convert,
        FormatId::M4a,
        "Extract the audio track as AAC",
    ));
    for target in [FormatId::Png, FormatId::Jpeg] {
        routes.push(route(
            "video.macos.frame",
            SOURCES,
            OperationKind::Thumbnail,
            target,
            "Capture the frame at an exact timestamp",
        ));
    }
    routes.extend(ffmpeg::routes());
    routes
}

#[cfg(test)]
mod tests;
