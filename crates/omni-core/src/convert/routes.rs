//! Declarative conversion routes: images (Tier 1 built-in + Tier 2 native
//! macOS + Tier 3 alternates), text/config formats (Tier 1 built-in
//! `export` + Tier 3 Pandoc), audio (Tier 3 FFmpeg via
//! `audio_edit::convert`), CAD, fonts, books, slides, PDF and tables.

use super::schema::{OptionField, OptionKind, OptionSchema, VisibilityCondition};
use super::{ConversionRoute, EngineTier, FormatId, OperationKind, RouteProvider};
use crate::audio_edit::convert::Target as AudioTarget;
use crate::audio_edit::options::{GAIN_RANGE, LOUDNESS_RANGE};
use crate::export::Export;
use crate::raster_optimize::DEFAULT_PNG_LEVEL;
use crate::tools::ToolId;
use crate::vector_convert::VectorOp;

/// What `Combine Selected Images to PDF…` takes.
const COMBINE_IMAGE_SOURCES: &[FormatId] = &[
    FormatId::Jpeg,
    FormatId::Png,
    FormatId::WebP,
    FormatId::Tiff,
    FormatId::Bmp,
    FormatId::Heic,
    FormatId::Heif,
    FormatId::Avif,
    FormatId::Svg,
];

const RASTER_BUILTIN_SOURCES: &[FormatId] = &[
    FormatId::Png,
    FormatId::Jpeg,
    FormatId::WebP,
    FormatId::Bmp,
    FormatId::Tiff,
];
const RASTER_NATIVE_SOURCES: &[FormatId] = &[FormatId::Heic, FormatId::Heif, FormatId::Avif];
const AUDIO_SOURCES: &[FormatId] = &[
    FormatId::Wav,
    FormatId::Flac,
    FormatId::Mp3,
    FormatId::M4a,
    FormatId::Aac,
    FormatId::Opus,
    FormatId::Ogg,
    FormatId::Aiff,
    FormatId::Caf,
    FormatId::M4r,
    FormatId::Wma,
    FormatId::Ac3,
    FormatId::Amr,
];
const TEXT_MARKDOWN_SOURCES: &[FormatId] = &[FormatId::Markdown];
const TEXT_HTML_SOURCES: &[FormatId] = &[FormatId::Html];
const TEXT_SUBTITLE_SOURCES: &[FormatId] = &[FormatId::Srt, FormatId::Vtt];
const TEXT_JSON_SOURCES: &[FormatId] = &[FormatId::Json];
const TEXT_JSONL_SOURCES: &[FormatId] = &[FormatId::JsonLines];
const TEXT_YAML_SOURCES: &[FormatId] = &[FormatId::Yaml];
const TEXT_TOML_SOURCES: &[FormatId] = &[FormatId::Toml];
const TEXT_PYTHON_SOURCES: &[FormatId] = &[FormatId::Python];
const TEXT_PLIST_SOURCES: &[FormatId] = &[FormatId::Plist];
const TEXT_ANY_NON_MD: &[FormatId] = &[
    FormatId::Latex,
    FormatId::Rst,
    FormatId::PlainText,
    FormatId::Json,
    FormatId::JsonLines,
    FormatId::Yaml,
    FormatId::Toml,
    FormatId::Csv,
    FormatId::Tsv,
    FormatId::Plist,
    FormatId::Srt,
    FormatId::Vtt,
    FormatId::Python,
    FormatId::Notebook,
];
const TEXT_ALL_SOURCES: &[FormatId] = &[
    FormatId::Latex,
    FormatId::Rst,
    FormatId::Markdown,
    FormatId::Html,
    FormatId::PlainText,
    FormatId::Json,
    FormatId::JsonLines,
    FormatId::Yaml,
    FormatId::Toml,
    FormatId::Csv,
    FormatId::Tsv,
    FormatId::Plist,
    FormatId::Srt,
    FormatId::Vtt,
    FormatId::Python,
];
/// Everything a code editor holds that has no richer export.
const WEB_TEXT_SOURCES: &[FormatId] = &[
    FormatId::Latex,
    FormatId::Rst,
    FormatId::PlainText,
    FormatId::Json,
    FormatId::JsonLines,
    FormatId::Yaml,
    FormatId::Toml,
    FormatId::Plist,
    FormatId::Srt,
    FormatId::Vtt,
    FormatId::Python,
];
const ARCHIVE_SOURCES: &[FormatId] = &[
    FormatId::Zip,
    FormatId::SevenZ,
    FormatId::Tar,
    FormatId::TarGz,
    FormatId::TarBz2,
    FormatId::TarXz,
    FormatId::TarZst,
    FormatId::Rar,
    FormatId::Gzip,
    FormatId::Bzip2,
    FormatId::Xz,
    FormatId::Zstd,
];
const SVG_SOURCES: &[FormatId] = &[FormatId::Svg];

const POSTSCRIPT_SOURCES: &[FormatId] = &[FormatId::Eps, FormatId::Ps, FormatId::Ai];
const METAFILE_SOURCES: &[FormatId] = &[FormatId::Wmf, FormatId::Emf];
const SVG_SIZE_MODES: &[(&str, &str)] = &[
    ("natural", "Own Size"),
    ("scale", "Scale"),
    ("size", "Pixels"),
    ("dpi", "DPI"),
];
const TRACE_MODES: &[(&str, &str)] = &[("color", "Color"), ("mono", "Monochrome")];
const TRACE_DETAILS: &[(&str, &str)] = &[("medium", "Medium"), ("low", "Low"), ("high", "High")];

const MESH_ENCODINGS: &[(&str, &str)] = &[("binary", "Binary"), ("ascii", "ASCII")];

const LINE_ENDINGS: &[(&str, &str)] = &[
    ("preserve", "Preserve"),
    ("lf", "LF (\\n)"),
    ("crlf", "CRLF (\\r\\n)"),
];
const TEXT_ENCODINGS: &[(&str, &str)] = &[("utf8", "UTF-8"), ("utf16le", "UTF-16 LE")];
const WAV_DEPTHS: &[(&str, &str)] = &[
    ("16", "16-bit PCM"),
    ("24", "24-bit PCM"),
    ("32f", "32-bit float"),
];
const AUDIO_BITRATES: &[(&str, &str)] = &[
    ("64", "64 kbps"),
    ("96", "96 kbps"),
    ("128", "128 kbps"),
    ("192", "192 kbps"),
    ("256", "256 kbps"),
    ("320", "320 kbps"),
];
const RATE_MODES: &[(&str, &str)] = &[("cbr", "Constant bitrate"), ("vbr", "Variable (VBR)")];
const VBR_QUALITIES: &[(&str, &str)] = &[("high", "High"), ("medium", "Medium"), ("low", "Low")];
const CHANNEL_LAYOUTS: &[(&str, &str)] = &[
    ("original", "Original"),
    ("mono", "Mono"),
    ("stereo", "Stereo"),
];
const ALL_RATES: &[(&str, &str)] = &[
    ("original", "Original"),
    ("22050", "22.05 kHz"),
    ("44100", "44.1 kHz"),
    ("48000", "48 kHz"),
    ("96000", "96 kHz"),
];

const FIT_MODES: &[(&str, &str)] = &[
    ("none", "Off"),
    ("max", "Max"),
    ("crop", "Crop"),
    ("scale", "Scale"),
    ("pad", "Pad"),
];
const COLOR_SPACES: &[(&str, &str)] = &[
    ("srgb", "sRGB"),
    ("p3", "Display P3"),
    ("gray", "Grayscale"),
];
const TIFF_COMPRESSIONS: &[(&str, &str)] =
    &[("none", "None"), ("lzw", "LZW"), ("deflate", "Deflate")];

fn choice(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    choices: &'static [(&'static str, &'static str)],
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::EnumChoice {
            choices,
            default: choices[0].0,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    }
}

/// Fit geometry, available for every image target.
fn fit_fields() -> [OptionField; 3] {
    [
        choice(
            "fit",
            "Fit",
            "How the image is fitted into the width and height below.",
            FIT_MODES,
        ),
        OptionField {
            key: "fit_size",
            label: "Width × Height",
            description: "Target box in pixels.",
            kind: OptionKind::Dimensions {
                min: 1,
                max: 100_000,
                default_width: 1920,
                default_height: 1080,
                default_lock_aspect: false,
            },
            visible_when: VisibilityCondition::NotEquals {
                key: "fit",
                value: "none",
            },
            required: true,
        },
        OptionField {
            key: "pad_color",
            label: "Pad Color",
            description: "Color of the bars added around the image.",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: VisibilityCondition::Equals {
                key: "fit",
                value: "pad",
            },
            required: true,
        },
    ]
}

/// Options only the platform encoder honors.
fn native_fields(target: FormatId) -> Vec<OptionField> {
    let mut fields = Vec::new();
    match target {
        FormatId::Jpeg => fields.push(OptionField {
            key: "progressive",
            label: "Progressive",
            description: "Write a progressive JPEG.",
            kind: OptionKind::Bool { default: false },
            visible_when: VisibilityCondition::Always,
            required: false,
        }),
        FormatId::Tiff => fields.push(choice(
            "tiff_compression",
            "Compression",
            "Lossless TIFF compression.",
            TIFF_COMPRESSIONS,
        )),
        FormatId::Gif => {
            fields.push(choice(
                "color_space",
                "Color Space",
                "Colors of the written pixels.",
                COLOR_SPACES,
            ));
            return fields;
        }
        FormatId::Png | FormatId::Heic | FormatId::Avif | FormatId::Jpeg2000 => {}
        _ => return fields,
    }
    fields.push(OptionField {
        key: "dpi",
        label: "DPI (0 = unset)",
        description: "Pixel density written to the file.",
        kind: OptionKind::IntRange {
            min: 0,
            max: 2400,
            step: 1,
            unit: "",
            default: 0,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    });
    fields.push(choice(
        "color_space",
        "Color Space",
        "Convert the pixels and embed the matching profile.",
        COLOR_SPACES,
    ));
    fields
}

fn toggle(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    default: bool,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::Bool { default },
        visible_when: VisibilityCondition::Always,
        required: false,
    }
}

/// WebP is lossless or lossy at a chosen quality.
fn webp_fields(default_lossless: bool, default_quality: i64) -> [OptionField; 2] {
    [
        toggle(
            "lossless",
            "Lossless",
            "Keep every pixel exactly. Turn off for much smaller files.",
            default_lossless,
        ),
        OptionField {
            key: "quality",
            label: "Quality",
            description: "Lossy compression quality (1–100).",
            kind: OptionKind::IntRange {
                min: 1,
                max: 100,
                step: 1,
                unit: "%",
                default: default_quality,
            },
            visible_when: VisibilityCondition::Equals {
                key: "lossless",
                value: "false",
            },
            required: true,
        },
    ]
}

fn png_optimize_fields() -> [OptionField; 3] {
    [
        OptionField {
            key: "optimize_level",
            label: "Optimization Level",
            description: "Higher is smaller and slower (0–6).",
            kind: OptionKind::IntRange {
                min: 0,
                max: 6,
                step: 1,
                unit: "",
                default: DEFAULT_PNG_LEVEL as i64,
            },
            visible_when: VisibilityCondition::Always,
            required: true,
        },
        toggle(
            "quantize",
            "Reduce Colors (lossy)",
            "Quantize to a palette for much smaller web images.",
            false,
        ),
        OptionField {
            key: "colors",
            label: "Colors",
            description: "Palette size.",
            kind: OptionKind::IntRange {
                min: 2,
                max: 256,
                step: 2,
                unit: "",
                default: 256,
            },
            visible_when: VisibilityCondition::Equals {
                key: "quantize",
                value: "true",
            },
            required: true,
        },
    ]
}

/// One switch per icon slot.
fn icon_schema(target: FormatId) -> OptionSchema {
    let slots: &[(&str, &str)] = if target == FormatId::Ico {
        &[
            ("size_16", "16 px"),
            ("size_32", "32 px"),
            ("size_48", "48 px"),
            ("size_64", "64 px"),
            ("size_128", "128 px"),
            ("size_256", "256 px"),
        ]
    } else {
        &[
            ("size_16", "16 px"),
            ("size_32", "32 px"),
            ("size_64", "64 px"),
            ("size_128", "128 px"),
            ("size_256", "256 px"),
            ("size_512", "512 px"),
            ("size_1024", "1024 px"),
        ]
    };
    OptionSchema::new(
        slots
            .iter()
            .map(|&(key, label)| toggle(key, label, "Include this size in the icon.", true))
            .collect(),
    )
}

fn image_convert_schema(target: FormatId, default_quality: i64) -> OptionSchema {
    let mut fields = Vec::new();
    if matches!(
        target,
        FormatId::Jpeg | FormatId::Heic | FormatId::Avif | FormatId::Jpeg2000
    ) {
        fields.push(OptionField {
            key: "quality",
            label: "Quality",
            description: "Lossy compression quality (1–100).",
            kind: OptionKind::IntRange {
                min: 1,
                max: 100,
                step: 1,
                unit: "%",
                default: default_quality,
            },
            visible_when: VisibilityCondition::Always,
            required: true,
        });
    }
    if target.supports_alpha() {
        fields.push(OptionField {
            key: "keep_alpha",
            label: "Keep Transparency",
            description: "Preserve the source alpha channel when present.",
            kind: OptionKind::Bool { default: true },
            visible_when: VisibilityCondition::SourceHasAlpha,
            required: false,
        });
        fields.push(OptionField {
            key: "matte",
            label: "Matte Color",
            description: "Background color used when flattening transparency.",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: VisibilityCondition::SourceHasAlphaAndFalse { key: "keep_alpha" },
            required: true,
        });
    } else {
        fields.push(OptionField {
            key: "matte",
            label: "Matte Color",
            description: "Background color used to flatten transparency.",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: VisibilityCondition::SourceHasAlpha,
            required: true,
        });
    }
    fields.push(OptionField {
        key: "resize_percent",
        label: "Scale",
        description: "Output dimensions as a percentage of the source.",
        kind: OptionKind::IntRange {
            min: 10,
            max: 100,
            step: 5,
            unit: "%",
            default: 100,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    });
    fields.extend(fit_fields());
    if target == FormatId::WebP {
        fields.extend(webp_fields(true, default_quality));
    }
    if super::native_macos_available() {
        fields.extend(native_fields(target));
    }
    if matches!(target, FormatId::Gif | FormatId::WebP) {
        fields.extend(animation_fields(target));
    }
    OptionSchema::new(fields)
}

/// Offered only for animated sources, whose frames are all kept.
fn animation_fields(target: FormatId) -> Vec<OptionField> {
    const LOOPS: &[(&str, &str)] = &[
        ("source", "Same as source"),
        ("forever", "Forever"),
        ("custom", "A number of times"),
    ];
    let mut loops = choice("loop", "Loop", "How often the animation plays.", LOOPS);
    loops.visible_when = VisibilityCondition::SourceIsAnimated;
    loops.required = false;
    let count = int_field(
        "loop_count",
        "Plays",
        "Total times the animation plays.",
        (1, 65_535, 1),
        VisibilityCondition::Equals {
            key: "loop",
            value: "custom",
        },
    );
    let mut fields = vec![loops, count];
    if target == FormatId::Gif {
        let mut colors = int_field(
            "colors",
            "Colors",
            "Palette size per frame.",
            (2, 256, 256),
            VisibilityCondition::SourceIsAnimated,
        );
        colors.required = false;
        fields.push(colors);
    }
    fields
}

fn optimize_schema(target: FormatId) -> OptionSchema {
    let mut schema = image_convert_schema(target, 75);
    for field in &mut schema.fields {
        if field.key == "lossless" {
            field.kind = OptionKind::Bool { default: false };
        }
    }
    if target == FormatId::Png {
        schema.fields.extend(png_optimize_fields());
    }
    schema
}

pub(crate) fn watermark_schema() -> OptionSchema {
    const TYPES: &[(&str, &str)] = &[("text", "Text"), ("image", "Logo image")];
    const POSITIONS: &[(&str, &str)] = &[
        ("bottom-right", "Bottom right"),
        ("bottom", "Bottom"),
        ("bottom-left", "Bottom left"),
        ("right", "Right"),
        ("center", "Center"),
        ("left", "Left"),
        ("top-right", "Top right"),
        ("top", "Top"),
        ("top-left", "Top left"),
        ("tile", "Diagonal tile"),
    ];
    let text = VisibilityCondition::Equals {
        key: "wm_type",
        value: "text",
    };
    let image = VisibilityCondition::Equals {
        key: "wm_type",
        value: "image",
    };
    let tiled = VisibilityCondition::Equals {
        key: "wm_position",
        value: "tile",
    };
    let anchored = VisibilityCondition::NotEquals {
        key: "wm_position",
        value: "tile",
    };
    let string = |key, label, description, placeholder, max_len, visible_when| OptionField {
        key,
        label,
        description,
        kind: OptionKind::Text {
            placeholder,
            default: "",
            max_len,
        },
        visible_when,
        required: false,
    };
    OptionSchema::new(vec![
        choice("wm_type", "Watermark", "Text or a logo image.", TYPES),
        string(
            "wm_text",
            "Text",
            "Up to 120 characters.",
            "© Your name",
            480,
            text,
        ),
        string(
            "wm_logo",
            "Logo File",
            "Path of an image; transparency is kept.",
            "/path/to/logo.png",
            4096,
            image,
        ),
        int_field(
            "wm_logo_width",
            "Logo Width %",
            "Share of the image width.",
            (1, 100, 20),
            image,
        ),
        int_field(
            "wm_font_size",
            "Font Size",
            "Line height in pixels; 0 follows the image.",
            (0, 2000, 0),
            text,
        ),
        OptionField {
            key: "wm_color",
            label: "Color",
            description: "Text color.",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: text,
            required: false,
        },
        choice("wm_position", "Position", "Where it goes.", POSITIONS),
        int_field(
            "wm_margin",
            "Margin px",
            "Distance from the edges.",
            (0, 4000, 16),
            anchored,
        ),
        int_field(
            "wm_spacing",
            "Tile Spacing px",
            "Gap between repeats.",
            (0, 4000, 80),
            tiled,
        ),
        int_field(
            "wm_rotation",
            "Rotation",
            "Degrees clockwise.",
            (-180, 180, 0),
            anchored,
        ),
        int_field(
            "wm_tile_angle",
            "Rotation",
            "Degrees clockwise.",
            (-180, 180, -30),
            tiled,
        ),
        int_field(
            "wm_opacity",
            "Opacity %",
            "100 is solid.",
            (1, 100, 50),
            VisibilityCondition::Always,
        ),
    ])
}

fn text_export_schema(allow_encoding: bool) -> OptionSchema {
    let mut fields = vec![choice(
        "line_endings",
        "Line Endings",
        "Normalize line breaks in the output text.",
        LINE_ENDINGS,
    )];
    if allow_encoding {
        fields.push(choice(
            "encoding",
            "Encoding",
            "Character encoding for the written copy.",
            TEXT_ENCODINGS,
        ));
    }
    OptionSchema::new(fields)
}

fn audio_schema(target: FormatId) -> OptionSchema {
    let choice = |key, label, description, choices, default| OptionField {
        key,
        label,
        description,
        kind: OptionKind::EnumChoice { choices, default },
        visible_when: VisibilityCondition::Always,
        required: true,
    };
    let number = |key, label, description, (min, max), unit, default| OptionField {
        key,
        label,
        description,
        kind: OptionKind::FloatRange {
            min,
            max,
            step: 1.0,
            unit,
            default,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    };
    let mut fields = Vec::new();
    let quality = matches!(
        target,
        FormatId::Mp3 | FormatId::M4a | FormatId::M4r | FormatId::Ogg
    );
    if quality {
        fields.push(choice(
            "rate_mode",
            "Bitrate Mode",
            "Constant bitrate, or variable at a chosen quality.",
            RATE_MODES,
            "cbr",
        ));
        let mut vbr = choice(
            "vbr_quality",
            "VBR Quality",
            "Encoder quality level.",
            VBR_QUALITIES,
            "high",
        );
        vbr.visible_when = VisibilityCondition::Equals {
            key: "rate_mode",
            value: "vbr",
        };
        fields.push(vbr);
    }
    if quality || matches!(target, FormatId::Opus | FormatId::Wma | FormatId::Ac3) {
        let mut bitrate = choice(
            "bitrate",
            "Bitrate",
            "Target lossy audio bitrate.",
            AUDIO_BITRATES,
            "192",
        );
        if quality {
            bitrate.visible_when = VisibilityCondition::Equals {
                key: "rate_mode",
                value: "cbr",
            };
        }
        fields.push(bitrate);
    }
    if target == FormatId::Wav {
        fields.push(choice(
            "bit_depth",
            "Bit Depth",
            "Linear PCM sample depth for WAV output.",
            WAV_DEPTHS,
            "16",
        ));
    }
    // Only the rates each codec can write; AMR is fixed at 8 kHz mono.
    let rates: Option<&'static [(&str, &str)]> = match target {
        FormatId::Amr => None,
        FormatId::Opus => Some(&[("original", "Original"), ("48000", "48 kHz")]),
        FormatId::Mp3 | FormatId::Wma => Some(&[
            ("original", "Original"),
            ("22050", "22.05 kHz"),
            ("44100", "44.1 kHz"),
            ("48000", "48 kHz"),
        ]),
        FormatId::Ac3 => Some(&[
            ("original", "Original"),
            ("44100", "44.1 kHz"),
            ("48000", "48 kHz"),
        ]),
        _ => Some(ALL_RATES),
    };
    if let Some(rates) = rates {
        fields.push(choice(
            "sample_rate",
            "Sample Rate",
            "Output sample rate.",
            rates,
            "original",
        ));
        fields.push(choice(
            "channels",
            "Channels",
            "Keep the layout or mix to mono or stereo.",
            CHANNEL_LAYOUTS,
            "original",
        ));
    }
    fields.push(toggle(
        "loudness",
        "Normalize Loudness",
        "EBU R128 loudness normalization.",
        false,
    ));
    let mut lufs = number(
        "lufs",
        "Target Loudness",
        "Integrated loudness; -16 suits stereo podcasts, -19 mono.",
        LOUDNESS_RANGE,
        " LUFS",
        -16.0,
    );
    lufs.visible_when = VisibilityCondition::Equals {
        key: "loudness",
        value: "true",
    };
    fields.push(lufs);
    fields.push(number(
        "gain_db",
        "Gain",
        "Volume change applied after normalization.",
        GAIN_RANGE,
        " dB",
        0.0,
    ));
    fields.push(OptionField {
        key: "trim",
        label: "Trim Range",
        description: "Start and end in milliseconds.",
        kind: OptionKind::TimeRange {
            default_start_ms: 0,
            default_end_ms: 0,
        },
        visible_when: VisibilityCondition::Always,
        required: false,
    });
    fields.push(toggle(
        "strip_metadata",
        "Strip Metadata",
        "Remove embedded tags and chapters in the output copy.",
        true,
    ));
    OptionSchema::new(fields)
}

/// How large to draw an SVG, on top of the raster options of `target`.
fn svg_raster_schema(target: FormatId) -> OptionSchema {
    let when = |value| VisibilityCondition::Equals {
        key: "svg_size_by",
        value,
    };
    let int = |key, label, description, min, max, unit, default, mode| OptionField {
        key,
        label,
        description,
        kind: OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit,
            default,
        },
        visible_when: when(mode),
        required: true,
    };
    let mut fields = vec![
        choice(
            "svg_size_by",
            "Draw At",
            "How large the vector drawing is rendered.",
            SVG_SIZE_MODES,
        ),
        int(
            "svg_scale",
            "Factor",
            "Multiple of the drawing's own size.",
            1,
            4,
            "×",
            2,
            "scale",
        ),
        OptionField {
            key: "svg_box",
            label: "Pixel Size",
            description: "Canvas in pixels; the drawing is fitted and centred.",
            kind: OptionKind::Dimensions {
                min: 1,
                max: 16_384,
                default_width: 1024,
                default_height: 1024,
                default_lock_aspect: false,
            },
            visible_when: when("size"),
            required: true,
        },
        int(
            "svg_dpi",
            "Render DPI",
            "Pixels per inch, where one inch is 96 SVG units.",
            36,
            1200,
            "",
            192,
            "dpi",
        ),
    ];
    fields.extend(image_convert_schema(target, 85).fields);
    OptionSchema::new(fields)
}

fn int_field(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    (min, max, default): (i64, i64, i64),
    visible_when: VisibilityCondition,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit: "",
            default,
        },
        visible_when,
        required: true,
    }
}

/// Optimize, trace, vector PDF and the optional PostScript / metafile
/// engines (#630).
fn vector_routes(routes: &mut Vec<ConversionRoute>) {
    let mut push = |id, sources, operation, target, engine, op, schema: OptionSchema, summary| {
        routes.push(ConversionRoute {
            id,
            sources,
            operation,
            target,
            engine,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Vector { op, target },
        });
    };
    push(
        "vector.svg.pdf",
        SVG_SOURCES,
        OperationKind::Convert,
        FormatId::Pdf,
        EngineTier::BuiltIn,
        VectorOp::SvgPdf,
        OptionSchema::empty(),
        "Vector PDF with crisp paths",
    );
    push(
        "vector.svg.optimize",
        SVG_SOURCES,
        OperationKind::Optimize,
        FormatId::Svg,
        EngineTier::BuiltIn,
        VectorOp::SvgOptimize,
        OptionSchema::new(vec![
            toggle(
                "round",
                "Round Coordinates",
                "Drop extra decimal places.",
                false,
            ),
            int_field(
                "precision",
                "Decimals",
                "Decimal places kept.",
                (0, 8, 3),
                VisibilityCondition::Equals {
                    key: "round",
                    value: "true",
                },
            ),
        ]),
        "Remove comments, editor data and empty groups",
    );
    push(
        "vector.trace",
        RASTER_BUILTIN_SOURCES,
        OperationKind::Convert,
        FormatId::Svg,
        EngineTier::BuiltIn,
        VectorOp::Trace,
        OptionSchema::new(vec![
            choice(
                "trace_mode",
                "Colors",
                "Color or black and white.",
                TRACE_MODES,
            ),
            choice(
                "trace_detail",
                "Detail",
                "Lower detail gives smoother, smaller drawings.",
                TRACE_DETAILS,
            ),
        ]),
        "Trace a logo or diagram into vector paths",
    );

    let dpi = |target| match target {
        FormatId::Png => OptionSchema::new(vec![int_field(
            "vector_dpi",
            "DPI",
            "Resolution of the raster output.",
            (36, 600, 150),
            VisibilityCondition::Always,
        )]),
        _ => OptionSchema::empty(),
    };
    let ghostscript = EngineTier::OptionalCli(ToolId::Ghostscript);
    let inkscape = EngineTier::OptionalCli(ToolId::Inkscape);
    for (id, target, engine) in [
        ("vector.postscript.pdf", FormatId::Pdf, ghostscript),
        ("vector.postscript.png", FormatId::Png, ghostscript),
        ("vector.postscript.svg", FormatId::Svg, inkscape),
    ] {
        push(
            id,
            POSTSCRIPT_SOURCES,
            OperationKind::Convert,
            target,
            engine,
            VectorOp::PostScript,
            dpi(target),
            "Convert PostScript artwork with a local engine",
        );
    }
    for (id, target) in [
        ("vector.metafile.svg", FormatId::Svg),
        ("vector.metafile.pdf", FormatId::Pdf),
        ("vector.metafile.png", FormatId::Png),
    ] {
        push(
            id,
            METAFILE_SOURCES,
            OperationKind::Convert,
            target,
            inkscape,
            VectorOp::Metafile,
            dpi(target),
            "Convert a Windows metafile with Inkscape",
        );
    }
}

/// DXF / DWG exports and 3D mesh transcoding (#646).
fn cad_routes(routes: &mut Vec<ConversionRoute>) {
    let mut push = |id, sources, target, engine, op, schema: OptionSchema, summary| {
        routes.push(ConversionRoute {
            id,
            sources,
            operation: OperationKind::Convert,
            target,
            engine,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Vector { op, target },
        });
    };
    let size = |target| match target {
        FormatId::Png | FormatId::Jpeg => OptionSchema::new(vec![int_field(
            "cad_size",
            "Longest Side",
            "Pixels along the longer side.",
            (256, 8192, 2048),
            VisibilityCondition::Always,
        )]),
        _ => OptionSchema::empty(),
    };
    let dwg = EngineTier::OptionalCli(ToolId::LibreDwg);
    for (dxf_id, dwg_id, target) in [
        ("cad.dxf.svg", "cad.dwg.svg", FormatId::Svg),
        ("cad.dxf.pdf", "cad.dwg.pdf", FormatId::Pdf),
        ("cad.dxf.png", "cad.dwg.png", FormatId::Png),
        ("cad.dxf.jpeg", "cad.dwg.jpeg", FormatId::Jpeg),
    ] {
        push(
            dxf_id,
            &[FormatId::Dxf],
            target,
            EngineTier::BuiltIn,
            VectorOp::Cad,
            size(target),
            "Export the 2D drawing",
        );
        push(
            dwg_id,
            &[FormatId::Dwg],
            target,
            dwg,
            VectorOp::Cad,
            size(target),
            "Read DWG with LibreDWG, then export",
        );
    }
    push(
        "cad.dwg.dxf",
        &[FormatId::Dwg],
        FormatId::Dxf,
        dwg,
        VectorOp::Cad,
        OptionSchema::empty(),
        "Convert DWG to DXF with LibreDWG",
    );

    use crate::mesh_convert::SOURCES;
    let encoding = || {
        OptionSchema::new(vec![choice(
            "encoding",
            "Encoding",
            "Binary files are smaller; text files are readable.",
            MESH_ENCODINGS,
        )])
    };
    // A same-format route would only re-encode, so each list skips itself.
    for (id, target, skip) in [
        ("mesh.obj", FormatId::Obj, FormatId::Obj),
        ("mesh.stl", FormatId::Stl, FormatId::Stl),
        ("mesh.ply", FormatId::Ply, FormatId::Ply),
        ("mesh.glb", FormatId::Glb, FormatId::Glb),
        ("mesh.gltf", FormatId::Gltf, FormatId::Gltf),
    ] {
        let sources: Vec<_> = SOURCES.iter().copied().filter(|&f| f != skip).collect();
        let schema = match target {
            FormatId::Stl | FormatId::Ply => encoding(),
            _ => OptionSchema::empty(),
        };
        push(
            id,
            sources.leak(),
            target,
            EngineTier::BuiltIn,
            VectorOp::Mesh,
            schema,
            "Convert the mesh geometry",
        );
    }
    push(
        "mesh.usdz",
        SOURCES,
        FormatId::Usdz,
        EngineTier::NativeMacOS,
        VectorOp::Mesh,
        OptionSchema::empty(),
        "Package as USDZ with macOS ModelIO",
    );
    for (id, target) in [
        ("mesh.usdz.obj", FormatId::Obj),
        ("mesh.usdz.stl", FormatId::Stl),
        ("mesh.usdz.ply", FormatId::Ply),
        ("mesh.usdz.glb", FormatId::Glb),
    ] {
        push(
            id,
            &[FormatId::Usdz],
            target,
            EngineTier::NativeMacOS,
            VectorOp::Mesh,
            match target {
                FormatId::Stl | FormatId::Ply => encoding(),
                _ => OptionSchema::empty(),
            },
            "Read USDZ with macOS ModelIO",
        );
    }
}

/// Web-font wrapping is built in; outlines, EOT and subsetting need local
/// engines (#636).
fn font_routes(routes: &mut Vec<ConversionRoute>) {
    use FormatId::{Eot, Otf, Ttf, Woff, Woff2};
    let forge = EngineTier::OptionalCli(ToolId::FontForge);
    let mut push = |id, sources, operation, target, engine, schema, summary| {
        routes.push(ConversionRoute {
            id,
            sources,
            operation,
            target,
            engine,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Font { target },
        });
    };
    const WRAP: &str = "Repackage the same font tables";
    const OUTLINES: &str = "Convert the outlines with FontForge";
    let convert = OperationKind::Convert;
    for (id, sources, target, engine, summary) in [
        (
            "font.woff",
            &[Ttf, Otf, Woff2][..],
            Woff,
            EngineTier::BuiltIn,
            WRAP,
        ),
        (
            "font.woff2",
            &[Ttf, Otf, Woff],
            Woff2,
            EngineTier::BuiltIn,
            WRAP,
        ),
        ("font.ttf", &[Woff, Woff2], Ttf, EngineTier::BuiltIn, WRAP),
        ("font.otf", &[Woff, Woff2], Otf, EngineTier::BuiltIn, WRAP),
        ("font.otf.ttf", &[Otf], Ttf, forge, OUTLINES),
        ("font.ttf.otf", &[Ttf], Otf, forge, OUTLINES),
        (
            "font.eot",
            &[Ttf, Otf, Woff, Woff2],
            Eot,
            forge,
            "Embedded OpenType for legacy Internet Explorer",
        ),
    ] {
        push(
            id,
            sources,
            convert,
            target,
            engine,
            OptionSchema::empty(),
            summary,
        );
    }
    let subset = || {
        OptionSchema::new(vec![
            choice(
                "subset",
                "Characters",
                "Only these characters are kept.",
                crate::fonts::SUBSET_CHOICES,
            ),
            OptionField {
                key: "unicodes",
                label: "Unicode Ranges",
                description: "Comma-separated, such as U+0020-007E, U+20AC.",
                kind: OptionKind::Text {
                    placeholder: "U+0020-007E",
                    default: "U+0020-007E",
                    max_len: 500,
                },
                visible_when: VisibilityCondition::Equals {
                    key: "subset",
                    value: "custom",
                },
                required: true,
            },
        ])
    };
    for (id, sources, target) in [
        ("font.subset.woff2", &[Ttf, Otf, Woff, Woff2][..], Woff2),
        ("font.subset.woff", &[Ttf, Otf, Woff, Woff2], Woff),
        ("font.subset.ttf", &[Ttf], Ttf),
        ("font.subset.otf", &[Otf], Otf),
    ] {
        push(
            id,
            sources,
            OperationKind::Optimize,
            target,
            EngineTier::OptionalCli(ToolId::PyFtSubset),
            subset(),
            "Subset with pyftsubset",
        );
    }
}

/// Ebooks and comics (#635).
fn book_routes(routes: &mut Vec<ConversionRoute>) {
    let text = |key, label, placeholder, max_len| OptionField {
        key,
        label,
        description: "",
        kind: OptionKind::Text {
            placeholder,
            default: "",
            max_len,
        },
        visible_when: VisibilityCondition::Always,
        required: false,
    };
    let metadata = || {
        OptionSchema::new(vec![
            text("title", "Title", "From the document", 256),
            text("author", "Author", "Optional", 256),
            text("language", "Language", "en", 35),
            text("cover", "Cover Image", "Optional image path", 1024),
        ])
    };
    let mut push = |id, sources, target, engine, schema, summary| {
        routes.push(ConversionRoute {
            id,
            sources,
            operation: OperationKind::Convert,
            target,
            engine,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Book { target },
        });
    };
    push(
        "book.epub",
        &[
            FormatId::Markdown,
            FormatId::Html,
            FormatId::PlainText,
            FormatId::Docx,
            FormatId::Odt,
            FormatId::Fb2,
        ],
        FormatId::Epub,
        EngineTier::BuiltIn,
        metadata(),
        "EPUB 3 book with chapters split at headings",
    );
    const BOOKS: &[FormatId] = &[FormatId::Epub, FormatId::Fb2];
    for (id, target) in [
        ("book.md", FormatId::Markdown),
        ("book.txt", FormatId::PlainText),
        ("book.html", FormatId::Html),
    ] {
        push(
            id,
            BOOKS,
            target,
            EngineTier::BuiltIn,
            OptionSchema::empty(),
            "Export the whole book",
        );
    }
    const CALIBRE: &[FormatId] = &[FormatId::Mobi, FormatId::Azw3, FormatId::Pdb, FormatId::Lrf];
    for (id, target) in [
        ("calibre.epub", FormatId::Epub),
        ("calibre.pdf", FormatId::Pdf),
        ("calibre.txt", FormatId::PlainText),
        ("calibre.html", FormatId::Html),
    ] {
        push(
            id,
            CALIBRE,
            target,
            EngineTier::OptionalCli(ToolId::Calibre),
            OptionSchema::empty(),
            "Convert the e-book via Calibre",
        );
    }
    const COMICS: &[FormatId] = &[FormatId::Cbz, FormatId::Cbr];
    push(
        "comic.pdf",
        COMICS,
        FormatId::Pdf,
        EngineTier::BuiltIn,
        OptionSchema::empty(),
        "Every page in one PDF",
    );
    push(
        "comic.png",
        COMICS,
        FormatId::Png,
        EngineTier::BuiltIn,
        OptionSchema::empty(),
        "Every page as a numbered PNG",
    );
}

/// Built-in text, notes and media exports, and LibreOffice rendering (#634).
fn slide_routes(routes: &mut Vec<ConversionRoute>) {
    use FormatId::{Jpeg, Key, Markdown, Odp, Pdf, PlainText, Png, Ppsx, Ppt, Pptx, Zip};
    const PACKAGES: &[FormatId] = &[Pptx, Ppsx, Odp];
    const DECKS: &[FormatId] = &[Pptx, Odp, Ppt, Ppsx, Key];
    let office = EngineTier::OptionalCli(ToolId::LibreOffice);
    let range = || {
        OptionSchema::new(vec![OptionField {
            key: "slides",
            label: "Slides",
            description: "Such as 1-3, 5. Empty exports every slide.",
            kind: OptionKind::PageRange {
                placeholder: "All slides",
                default: "",
            },
            visible_when: VisibilityCondition::Always,
            required: false,
        }])
    };
    let mut push = |id, sources, target, engine, schema, summary| {
        routes.push(ConversionRoute {
            id,
            sources,
            operation: OperationKind::Convert,
            target,
            engine,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Slides { target },
        });
    };
    for (id, target, summary) in [
        ("slides.markdown", Markdown, "Slide text and speaker notes"),
        ("slides.text", PlainText, "Slide text and speaker notes"),
        ("slides.media", Zip, "Embedded media as a ZIP"),
    ] {
        push(
            id,
            PACKAGES,
            target,
            EngineTier::BuiltIn,
            OptionSchema::empty(),
            summary,
        );
    }
    for (id, target) in [
        ("slides.office.pdf", Pdf),
        ("slides.office.png", Png),
        ("slides.office.jpeg", Jpeg),
    ] {
        push(
            id,
            DECKS,
            target,
            office,
            range(),
            "Render slides via LibreOffice",
        );
    }
    for (id, sources, target) in [
        ("slides.office.odp", &[Pptx][..], Odp),
        ("slides.office.pptx", &[Odp][..], Pptx),
    ] {
        push(
            id,
            sources,
            target,
            office,
            OptionSchema::empty(),
            "Convert the presentation via LibreOffice",
        );
    }
}

/// Compress PDF (#582): every PDF gets the same preset form.
fn pdf_compress_route() -> ConversionRoute {
    const PRESETS: &[(&str, &str)] = &[
        ("recommended", "Recommended"),
        ("extreme", "Extreme"),
        ("less", "Less"),
        ("custom", "Custom"),
    ];
    const CUSTOM: VisibilityCondition = VisibilityCondition::Equals {
        key: "preset",
        value: "custom",
    };
    let custom_toggle = |key, label, description| OptionField {
        visible_when: CUSTOM,
        ..toggle(key, label, description, false)
    };
    ConversionRoute {
        id: "pdf.compress",
        sources: &[FormatId::Pdf],
        operation: OperationKind::Optimize,
        target: FormatId::Pdf,
        engine: EngineTier::BuiltIn,
        required_encoders: &[],
        schema: OptionSchema::new(vec![
            choice(
                "preset",
                "Compression",
                "Extreme is smallest; Less keeps the most detail.",
                PRESETS,
            ),
            int_field(
                "dpi",
                "Image DPI",
                "Images above this resolution are downsampled.",
                (36, 600, 150),
                CUSTOM,
            ),
            int_field(
                "jpeg_quality",
                "JPEG Quality",
                "Lower is smaller.",
                (20, 95, 75),
                CUSTOM,
            ),
            custom_toggle(
                "grayscale",
                "Grayscale Images",
                "Text and drawings keep their color.",
            ),
            custom_toggle(
                "strip_metadata",
                "Strip Metadata",
                "Remove title, author and XMP.",
            ),
        ]),
        summary: "Shrink images and clean up the file; text stays text",
        provider: RouteProvider::PdfCompress,
    }
}

pub(super) fn all_routes() -> &'static [ConversionRoute] {
    static ROUTES: std::sync::LazyLock<Vec<ConversionRoute>> = std::sync::LazyLock::new(|| {
        let mut routes = Vec::new();
        cad_routes(&mut routes);
        font_routes(&mut routes);
        slide_routes(&mut routes);
        routes.push(pdf_compress_route());

        // --- Image: Tier 1 Built-in Rust (Convert) ---
        for target in [
            FormatId::Png,
            FormatId::Jpeg,
            FormatId::WebP,
            FormatId::Bmp,
            FormatId::Tiff,
        ] {
            let id = match target {
                FormatId::Png => "image.builtin.png",
                FormatId::Jpeg => "image.builtin.jpeg",
                FormatId::WebP => "image.builtin.webp",
                FormatId::Bmp => "image.builtin.bmp",
                FormatId::Tiff => "image.builtin.tiff",
                _ => unreachable!(),
            };
            routes.push(ConversionRoute {
                id,
                sources: RASTER_BUILTIN_SOURCES,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::BuiltIn,
                required_encoders: &[],
                schema: image_convert_schema(target, 85),
                summary: match target {
                    FormatId::WebP => "Lossless or lossy WebP via built-in encoder",
                    FormatId::Jpeg => "JPEG via built-in encoder",
                    FormatId::Png => "Lossless PNG via built-in encoder",
                    FormatId::Bmp => "Uncompressed BMP via built-in encoder",
                    FormatId::Tiff => "TIFF via built-in encoder",
                    _ => "",
                },
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: Tier 2 Native macOS decode (HEIC/HEIF/AVIF -> raster) ---
        for target in [
            FormatId::Png,
            FormatId::Jpeg,
            FormatId::WebP,
            FormatId::Bmp,
            FormatId::Tiff,
        ] {
            let id = match target {
                FormatId::Png => "image.macos.png",
                FormatId::Jpeg => "image.macos.jpeg",
                FormatId::WebP => "image.macos.webp",
                FormatId::Bmp => "image.macos.bmp",
                FormatId::Tiff => "image.macos.tiff",
                _ => unreachable!(),
            };
            routes.push(ConversionRoute {
                id,
                sources: RASTER_NATIVE_SOURCES,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::NativeMacOS,
                required_encoders: &[],
                schema: image_convert_schema(target, 85),
                summary: "Decode via macOS ImageIO and re-encode locally",
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: Tier 2 macOS ImageIO encoders (#628) ---
        for (id, sources, target, summary) in [
            (
                "image.imageio.heic",
                RASTER_BUILTIN_SOURCES,
                FormatId::Heic,
                "HEIC via macOS ImageIO",
            ),
            (
                "image.imageio.avif",
                RASTER_BUILTIN_SOURCES,
                FormatId::Avif,
                "AVIF via macOS ImageIO",
            ),
            (
                "image.imageio.jp2",
                RASTER_BUILTIN_SOURCES,
                FormatId::Jpeg2000,
                "JPEG 2000 via macOS ImageIO",
            ),
            (
                "image.imageio.gif",
                RASTER_BUILTIN_SOURCES,
                FormatId::Gif,
                "GIF via macOS ImageIO",
            ),
            (
                "image.macos.heic",
                RASTER_NATIVE_SOURCES,
                FormatId::Heic,
                "HEIC via macOS ImageIO",
            ),
            (
                "image.macos.avif",
                RASTER_NATIVE_SOURCES,
                FormatId::Avif,
                "AVIF via macOS ImageIO",
            ),
            (
                "image.macos.jp2",
                RASTER_NATIVE_SOURCES,
                FormatId::Jpeg2000,
                "JPEG 2000 via macOS ImageIO",
            ),
            (
                "image.macos.gif",
                RASTER_NATIVE_SOURCES,
                FormatId::Gif,
                "GIF via macOS ImageIO",
            ),
        ] {
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::NativeMacOS,
                required_encoders: &[],
                schema: image_convert_schema(target, 85),
                summary,
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: SVG raster at a chosen size (#628, #630) ---
        for (id, target) in [
            ("image.svg.png", FormatId::Png),
            ("image.svg.jpeg", FormatId::Jpeg),
            ("image.svg.webp", FormatId::WebP),
            ("image.svg.tiff", FormatId::Tiff),
        ] {
            routes.push(ConversionRoute {
                id,
                sources: SVG_SOURCES,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::BuiltIn,
                required_encoders: &[],
                schema: svg_raster_schema(target),
                summary: "Rasterize the SVG locally",
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: multi-size icon bundles (#629) ---
        for (id, sources, target, engine) in [
            (
                "image.builtin.ico",
                RASTER_BUILTIN_SOURCES,
                FormatId::Ico,
                EngineTier::BuiltIn,
            ),
            (
                "image.builtin.icns",
                RASTER_BUILTIN_SOURCES,
                FormatId::Icns,
                EngineTier::BuiltIn,
            ),
            (
                "image.macos.ico",
                RASTER_NATIVE_SOURCES,
                FormatId::Ico,
                EngineTier::NativeMacOS,
            ),
            (
                "image.macos.icns",
                RASTER_NATIVE_SOURCES,
                FormatId::Icns,
                EngineTier::NativeMacOS,
            ),
            (
                "image.svg.ico",
                SVG_SOURCES,
                FormatId::Ico,
                EngineTier::BuiltIn,
            ),
            (
                "image.svg.icns",
                SVG_SOURCES,
                FormatId::Icns,
                EngineTier::BuiltIn,
            ),
        ] {
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Convert,
                target,
                engine,
                required_encoders: &[],
                schema: icon_schema(target),
                summary: "Multi-size icon bundle; non-square images are padded with transparency",
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: Optimize / Compress (Tier 1 Built-in) ---
        for target in [FormatId::Jpeg, FormatId::Png, FormatId::WebP] {
            let (id, summary) = match target {
                FormatId::Jpeg => (
                    "image.optimize.jpeg",
                    "Re-encode JPEG with chosen quality and optional resize (strips metadata)",
                ),
                FormatId::Png => (
                    "image.optimize.png",
                    "Optimize PNG losslessly or reduce colors (strips metadata)",
                ),
                FormatId::WebP => (
                    "image.optimize.webp",
                    "Re-encode lossy or lossless WebP with optional resize (strips metadata)",
                ),
                _ => unreachable!(),
            };
            routes.push(ConversionRoute {
                id,
                sources: match target {
                    FormatId::Jpeg => &[FormatId::Jpeg],
                    FormatId::Png => &[FormatId::Png],
                    FormatId::WebP => &[FormatId::WebP],
                    _ => &[],
                },
                operation: OperationKind::Optimize,
                target,
                engine: EngineTier::BuiltIn,
                required_encoders: &[],
                schema: optimize_schema(target),
                summary,
                provider: RouteProvider::Image { target },
            });
        }

        // --- Image: animated GIF -> WebP (#639); the reverse is the GIF route ---
        routes.push(ConversionRoute {
            id: "image.animation.webp",
            sources: &[FormatId::Gif],
            operation: OperationKind::Convert,
            target: FormatId::WebP,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema: image_convert_schema(FormatId::WebP, 85),
            summary: "WebP keeping every frame, delay and loop count",
            provider: RouteProvider::Image {
                target: FormatId::WebP,
            },
        });

        // --- Image: Watermark (#639), each file in its own format ---
        let watermarkable: [(&str, FormatId, &[FormatId]); 5] = [
            ("image.watermark.png", FormatId::Png, &[FormatId::Png]),
            ("image.watermark.jpeg", FormatId::Jpeg, &[FormatId::Jpeg]),
            ("image.watermark.webp", FormatId::WebP, &[FormatId::WebP]),
            ("image.watermark.tiff", FormatId::Tiff, &[FormatId::Tiff]),
            ("image.watermark.heic", FormatId::Heic, &[FormatId::Heic]),
        ];
        for (id, target, sources) in watermarkable {
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Watermark,
                target,
                engine: if target == FormatId::Heic {
                    EngineTier::NativeMacOS
                } else {
                    EngineTier::BuiltIn
                },
                required_encoders: &[],
                schema: watermark_schema(),
                summary: "Text or logo burned into a new copy (strips metadata)",
                provider: RouteProvider::Image { target },
            });
        }

        // --- PDF: Watermark (#583), one stamp per page ---
        routes.push(ConversionRoute {
            id: "pdf.watermark",
            sources: &[FormatId::Pdf],
            operation: OperationKind::Watermark,
            target: FormatId::Pdf,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema: watermark_schema(),
            summary: "Text or logo stamped on every page of a new copy",
            provider: RouteProvider::PdfStamp,
        });

        vector_routes(&mut routes);

        // --- Text / Config: Tier 1 Built-in via omni_core::export::Export ---
        // Ahead of the text routes so a spreadsheet file keeps its cells.
        super::viewer_routes::add(&mut routes);
        super::pdf_routes::add(&mut routes);
        let text_routes: &[(&str, &[FormatId], FormatId, Export, bool, &str)] = &[
            (
                "text.md.html",
                TEXT_MARKDOWN_SOURCES,
                FormatId::Html,
                Export::Html,
                false,
                "Render Markdown to sandboxed HTML",
            ),
            (
                "text.md.txt",
                TEXT_MARKDOWN_SOURCES,
                FormatId::PlainText,
                Export::Plain,
                true,
                "Strip Markdown syntax to plain text",
            ),
            (
                "text.html.txt",
                TEXT_HTML_SOURCES,
                FormatId::PlainText,
                Export::HtmlPlain,
                true,
                "Extract plain text from HTML",
            ),
            (
                "text.html.md",
                TEXT_HTML_SOURCES,
                FormatId::Markdown,
                Export::HtmlMarkdown,
                false,
                "Convert HTML structure to Markdown",
            ),
            (
                "text.subs.txt",
                TEXT_SUBTITLE_SOURCES,
                FormatId::PlainText,
                Export::Plain,
                true,
                "Extract plain transcript from subtitles",
            ),
            (
                "text.json.yaml",
                TEXT_JSON_SOURCES,
                FormatId::Yaml,
                Export::Yaml,
                false,
                "Convert JSON to YAML",
            ),
            (
                "text.json.toml",
                TEXT_JSON_SOURCES,
                FormatId::Toml,
                Export::Toml,
                false,
                "Convert JSON to TOML",
            ),
            (
                "text.json.jsonl",
                TEXT_JSON_SOURCES,
                FormatId::JsonLines,
                Export::JsonLines,
                false,
                "Convert JSON array to JSON Lines",
            ),
            (
                "text.json.csv",
                TEXT_JSON_SOURCES,
                FormatId::Csv,
                Export::Csv,
                false,
                "Convert flat JSON array of objects to CSV",
            ),
            (
                "text.json.tsv",
                TEXT_JSON_SOURCES,
                FormatId::Tsv,
                Export::Tsv,
                false,
                "Convert flat JSON array of objects to TSV",
            ),
            (
                "text.jsonl.json",
                TEXT_JSONL_SOURCES,
                FormatId::Json,
                Export::Json,
                false,
                "Convert JSON Lines to pretty JSON array",
            ),
            (
                "text.jsonl.csv",
                TEXT_JSONL_SOURCES,
                FormatId::Csv,
                Export::Csv,
                false,
                "Convert flat JSON Lines records to CSV",
            ),
            (
                "text.jsonl.tsv",
                TEXT_JSONL_SOURCES,
                FormatId::Tsv,
                Export::Tsv,
                false,
                "Convert flat JSON Lines records to TSV",
            ),
            (
                "text.yaml.json",
                TEXT_YAML_SOURCES,
                FormatId::Json,
                Export::Json,
                false,
                "Convert YAML to pretty JSON",
            ),
            (
                "text.toml.json",
                TEXT_TOML_SOURCES,
                FormatId::Json,
                Export::Json,
                false,
                "Convert TOML to pretty JSON",
            ),
            (
                "text.py.ipynb",
                TEXT_PYTHON_SOURCES,
                FormatId::Notebook,
                Export::Notebook,
                false,
                "Wrap Python source in a Jupyter notebook cell",
            ),
            (
                "text.plist.binary",
                TEXT_PLIST_SOURCES,
                FormatId::Plist,
                Export::BinaryPlist,
                false,
                "Convert XML property list to binary plist",
            ),
            (
                "text.any.md",
                TEXT_ANY_NON_MD,
                FormatId::Markdown,
                Export::Markdown,
                false,
                "Wrap source text in a fenced Markdown code block",
            ),
        ];
        for &(id, sources, target, export, allow_encoding, summary) in text_routes {
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::BuiltIn,
                required_encoders: &[],
                schema: text_export_schema(allow_encoding),
                summary,
                provider: RouteProvider::TextExport { export },
            });
        }

        // Text line-ending / encoding normalization as Optimize (same format).
        for &format in TEXT_ALL_SOURCES {
            let sources: &'static [FormatId] = match format {
                FormatId::Markdown => &[FormatId::Markdown],
                FormatId::Html => &[FormatId::Html],
                FormatId::PlainText => &[FormatId::PlainText],
                FormatId::Json => &[FormatId::Json],
                FormatId::JsonLines => &[FormatId::JsonLines],
                FormatId::Yaml => &[FormatId::Yaml],
                FormatId::Toml => &[FormatId::Toml],
                FormatId::Csv => &[FormatId::Csv],
                FormatId::Tsv => &[FormatId::Tsv],
                FormatId::Plist => &[FormatId::Plist],
                FormatId::Srt => &[FormatId::Srt],
                FormatId::Vtt => &[FormatId::Vtt],
                FormatId::Python => &[FormatId::Python],
                FormatId::Latex => &[FormatId::Latex],
                FormatId::Rst => &[FormatId::Rst],
                _ => continue,
            };
            let (id, export, summary) = if format == FormatId::Json {
                (
                    "text.optimize.json",
                    Export::Json,
                    "Normalize JSON formatting and line endings",
                )
            } else {
                (
                    "text.optimize.lf",
                    Export::Lf,
                    "Normalize line endings or encoding into a sibling copy",
                )
            };
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Optimize,
                target: format,
                engine: EngineTier::BuiltIn,
                required_encoders: &[],
                schema: text_export_schema(true),
                summary,
                provider: RouteProvider::TextExport { export },
            });
        }

        office_routes(&mut routes);
        table_routes(&mut routes);

        // --- Combine images to PDF (#591) ---
        routes.push(ConversionRoute {
            id: "pdf.images.combine",
            sources: COMBINE_IMAGE_SOURCES,
            operation: OperationKind::MergeToPdf,
            target: FormatId::Pdf,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema: OptionSchema::new(vec![
                choice(
                    "page_size",
                    "Page Size",
                    "",
                    &[
                        ("fit", "Fit to Image"),
                        ("letter", "US Letter"),
                        ("a4", "A4"),
                        ("a3", "A3"),
                        ("a5", "A5"),
                    ],
                ),
                choice(
                    "orientation",
                    "Orientation",
                    "",
                    &[
                        ("auto", "Auto"),
                        ("portrait", "Portrait"),
                        ("landscape", "Landscape"),
                    ],
                ),
                choice(
                    "margins",
                    "Margins",
                    "",
                    &[
                        ("none", "None"),
                        ("small", "Small"),
                        ("medium", "Medium"),
                        ("large", "Large"),
                    ],
                ),
                choice(
                    "output",
                    "Output",
                    "",
                    &[("combined", "Combined PDF"), ("each", "One PDF per Image")],
                ),
            ]),
            summary: "Combine images into one PDF, or one PDF each",
            provider: RouteProvider::ImagesToPdf,
        });

        // --- Export as PDF through WebKit (#595) ---
        for (id, sources, viewport, summary) in [
            (
                "web.html.pdf",
                TEXT_HTML_SOURCES,
                true,
                "Render the page to a PDF with selectable text, offline",
            ),
            (
                "web.md.pdf",
                TEXT_MARKDOWN_SOURCES,
                false,
                "Typeset the Markdown to a PDF with selectable text",
            ),
            (
                "web.text.pdf",
                WEB_TEXT_SOURCES,
                false,
                "Wrapped monospace PDF with selectable text",
            ),
            (
                "web.epub.pdf",
                &[FormatId::Epub],
                false,
                "Rich Formatted PDF: the book's headings, styles and pictures",
            ),
            (
                "web.fb2.pdf",
                &[FormatId::Fb2],
                false,
                "Rich Formatted PDF: the book's headings, styles and pictures",
            ),
        ] {
            let mut schema = crate::web_pdf::option_schema(viewport);
            // EPUB also has the built-in text-only paginator.
            if id == "web.epub.pdf" {
                schema.fields.push(choice(
                    "layout",
                    "Layout",
                    "",
                    &[("rich", "Rich Formatted"), ("text", "Text Only")],
                ));
            }
            routes.push(ConversionRoute {
                id,
                sources,
                operation: OperationKind::Convert,
                target: FormatId::Pdf,
                engine: EngineTier::NativeMacOS,
                required_encoders: &[],
                schema,
                summary,
                provider: RouteProvider::WebPdf,
            });
        }

        // --- Audio: Tier 3 FFmpeg routes via audio_edit::convert ---
        let audio_targets: &[(&str, FormatId, AudioTarget, &[&str], &str)] = &[
            (
                "audio.ffmpeg.wav",
                FormatId::Wav,
                AudioTarget::Wav(16),
                &[],
                "Decode to uncompressed PCM WAV via FFmpeg",
            ),
            (
                "audio.ffmpeg.flac",
                FormatId::Flac,
                AudioTarget::Flac,
                &["flac"],
                "Encode lossless FLAC via FFmpeg",
            ),
            (
                "audio.ffmpeg.mp3",
                FormatId::Mp3,
                AudioTarget::Mp3,
                &["libmp3lame"],
                "Encode MP3 via FFmpeg (libmp3lame)",
            ),
            (
                "audio.ffmpeg.m4a",
                FormatId::M4a,
                AudioTarget::Aac,
                &["aac"],
                "Encode AAC in M4A container via FFmpeg",
            ),
            (
                "audio.ffmpeg.opus",
                FormatId::Opus,
                AudioTarget::Opus,
                &["libopus"],
                "Encode Opus via FFmpeg (libopus)",
            ),
            (
                "audio.ffmpeg.ogg",
                FormatId::Ogg,
                AudioTarget::Vorbis,
                &["libvorbis", "vorbis"],
                "Encode Vorbis in OGG container via FFmpeg",
            ),
            (
                "audio.ffmpeg.aiff",
                FormatId::Aiff,
                AudioTarget::Aiff,
                &["pcm_s16be"],
                "Encode uncompressed AIFF via FFmpeg",
            ),
            (
                "audio.ffmpeg.caf",
                FormatId::Caf,
                AudioTarget::Caf,
                &["pcm_s16le"],
                "Encode Apple Core Audio Format via FFmpeg",
            ),
            (
                "audio.ffmpeg.alac",
                FormatId::Alac,
                AudioTarget::Alac,
                &["alac"],
                "Encode Apple Lossless in M4A via FFmpeg",
            ),
            (
                "audio.ffmpeg.m4r",
                FormatId::M4r,
                AudioTarget::M4r,
                &["aac"],
                "Encode an iOS ringtone (AAC) via FFmpeg",
            ),
            (
                "audio.ffmpeg.wma",
                FormatId::Wma,
                AudioTarget::Wma,
                &["wmav2"],
                "Encode Windows Media Audio via FFmpeg",
            ),
            (
                "audio.ffmpeg.ac3",
                FormatId::Ac3,
                AudioTarget::Ac3,
                &["ac3"],
                "Encode Dolby Digital (AC-3) via FFmpeg",
            ),
            (
                "audio.ffmpeg.amr",
                FormatId::Amr,
                AudioTarget::Amr,
                &["libopencore_amrnb"],
                "Encode AMR speech audio via FFmpeg (libopencore_amrnb)",
            ),
        ];
        for &(id, target, audio_target, encoders, summary) in audio_targets {
            routes.push(ConversionRoute {
                id,
                sources: AUDIO_SOURCES,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::OptionalCli(ToolId::Ffmpeg),
                required_encoders: encoders,
                schema: audio_schema(target),
                summary,
                provider: RouteProvider::Audio {
                    target: audio_target,
                },
            });
        }
        // Same-format Optimize for lossy audio targets.
        for &(id, target, audio_target, encoders, summary) in &[
            (
                "audio.optimize.mp3",
                FormatId::Mp3,
                AudioTarget::Mp3,
                &["libmp3lame"][..],
                "Re-encode MP3 with chosen bitrate via FFmpeg",
            ),
            (
                "audio.optimize.m4a",
                FormatId::M4a,
                AudioTarget::Aac,
                &["aac"][..],
                "Re-encode M4A (AAC) with chosen bitrate via FFmpeg",
            ),
            (
                "audio.optimize.opus",
                FormatId::Opus,
                AudioTarget::Opus,
                &["libopus"][..],
                "Re-encode Opus with chosen bitrate via FFmpeg",
            ),
            (
                "audio.optimize.ogg",
                FormatId::Ogg,
                AudioTarget::Vorbis,
                &["libvorbis", "vorbis"][..],
                "Re-encode OGG Vorbis with chosen bitrate via FFmpeg",
            ),
        ] {
            routes.push(ConversionRoute {
                id,
                sources: match target {
                    FormatId::Mp3 => &[FormatId::Mp3],
                    FormatId::M4a => &[FormatId::M4a],
                    FormatId::Opus => &[FormatId::Opus],
                    FormatId::Ogg => &[FormatId::Ogg],
                    _ => &[],
                },
                operation: OperationKind::Optimize,
                target,
                engine: EngineTier::OptionalCli(ToolId::Ffmpeg),
                required_encoders: encoders,
                schema: audio_schema(target),
                summary,
                provider: RouteProvider::Audio {
                    target: audio_target,
                },
            });
        }

        routes.extend(crate::video_convert::routes());

        routes.extend(archive_routes());
        // Last, so no book target becomes another format's default.
        book_routes(&mut routes);
        routes
    });
    &ROUTES
}

/// Pandoc first: at equal tier the first registered engine wins.
fn office_routes(routes: &mut Vec<ConversionRoute>) {
    const PANDOC: &[FormatId] = &[
        FormatId::Docx,
        FormatId::Odt,
        FormatId::Rtf,
        FormatId::Markdown,
        FormatId::Html,
        FormatId::Latex,
        FormatId::Rst,
    ];
    const OFFICE: &[FormatId] = &[FormatId::Docx, FormatId::Odt, FormatId::Rtf, FormatId::Html];
    for (engine, formats, summary) in [
        (ToolId::Pandoc, PANDOC, "Convert the document via Pandoc"),
        (
            ToolId::LibreOffice,
            OFFICE,
            "Convert the document via LibreOffice",
        ),
    ] {
        for &target in formats {
            let id = match (engine, target) {
                (ToolId::Pandoc, FormatId::Docx) => "doc.pandoc.docx",
                (ToolId::Pandoc, FormatId::Odt) => "doc.pandoc.odt",
                (ToolId::Pandoc, FormatId::Rtf) => "doc.pandoc.rtf",
                (ToolId::Pandoc, FormatId::Markdown) => "doc.pandoc.md",
                (ToolId::Pandoc, FormatId::Html) => "doc.pandoc.html",
                (ToolId::Pandoc, FormatId::Latex) => "doc.pandoc.latex",
                (ToolId::Pandoc, _) => "doc.pandoc.rst",
                (_, FormatId::Docx) => "doc.office.docx",
                (_, FormatId::Odt) => "doc.office.odt",
                (_, FormatId::Rtf) => "doc.office.rtf",
                _ => "doc.office.html",
            };
            routes.push(ConversionRoute {
                id,
                sources: formats,
                operation: OperationKind::Convert,
                target,
                engine: EngineTier::OptionalCli(engine),
                required_encoders: &[],
                schema: OptionSchema::empty(),
                summary,
                provider: RouteProvider::Office { engine, target },
            });
        }
    }
}

const DELIMITERS: &[(&str, &str)] = &[
    ("comma", "Comma ,"),
    ("semicolon", "Semicolon ;"),
    ("tab", "Tab"),
    ("pipe", "Pipe |"),
];

const TAB_FIRST: &[(&str, &str)] = &[
    ("tab", "Tab"),
    ("comma", "Comma ,"),
    ("semicolon", "Semicolon ;"),
    ("pipe", "Pipe |"),
];

/// CSV/TSV dialect and encoding conversion, and ODS output (#645).
fn table_routes(routes: &mut Vec<ConversionRoute>) {
    const SOURCES: &[FormatId] = &[FormatId::Csv, FormatId::Tsv];
    let pick = |key, label, choices| choice(key, label, "", choices);
    let source = || {
        pick(
            "source_delimiter",
            "Source Delimiter",
            &[
                ("auto", "Detect"),
                ("comma", "Comma ,"),
                ("semicolon", "Semicolon ;"),
                ("tab", "Tab"),
                ("pipe", "Pipe |"),
            ],
        )
    };
    let header = || toggle("header", "Keep First Row", "Off drops the header row", true);
    for (id, target, delimiters) in [
        ("sheet.dialect.csv", FormatId::Csv, DELIMITERS),
        ("sheet.dialect.tsv", FormatId::Tsv, TAB_FIRST),
    ] {
        routes.push(ConversionRoute {
            id,
            sources: SOURCES,
            operation: OperationKind::Convert,
            target,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema: OptionSchema::new(vec![
                source(),
                pick("delimiter", "Delimiter", delimiters),
                pick(
                    "quote",
                    "Quoting",
                    &[("minimal", "When Needed"), ("all", "Every Field")],
                ),
                pick(
                    "csv_line_endings",
                    "Line Endings",
                    &[("lf", "LF (\\n)"), ("crlf", "CRLF (\\r\\n)")],
                ),
                pick(
                    "csv_encoding",
                    "Encoding",
                    &[
                        ("utf8", "UTF-8"),
                        ("utf8bom", "UTF-8 with BOM"),
                        ("utf16le", "UTF-16 LE"),
                        ("windows1252", "Windows-1252"),
                    ],
                ),
                header(),
            ]),
            summary: "Rewrite with another delimiter, quoting, line ending or encoding",
            provider: RouteProvider::Table { target },
        });
    }
    routes.push(ConversionRoute {
        id: "sheet.ods",
        sources: SOURCES,
        operation: OperationKind::Convert,
        target: FormatId::Ods,
        engine: EngineTier::BuiltIn,
        required_encoders: &[],
        schema: OptionSchema::new(vec![source(), header()]),
        summary: "OpenDocument Spreadsheet, every value kept as text",
        provider: RouteProvider::Table {
            target: FormatId::Ods,
        },
    });
}

/// Archive repack (#649): every readable archive into every writable one.
fn archive_routes() -> Vec<ConversionRoute> {
    let password = |key, label, description| OptionField {
        key,
        label,
        description,
        kind: OptionKind::Secret,
        visible_when: VisibilityCondition::Always,
        required: false,
    };
    [
        (FormatId::Zip, "archive.zip", "Repack as ZIP"),
        (FormatId::SevenZ, "archive.7z", "Repack as 7Z"),
        (FormatId::Tar, "archive.tar", "Repack as TAR"),
        (FormatId::TarGz, "archive.targz", "Repack as TAR.GZ"),
        (FormatId::TarBz2, "archive.tarbz2", "Repack as TAR.BZ2"),
        (FormatId::TarXz, "archive.tarxz", "Repack as TAR.XZ"),
        (FormatId::TarZst, "archive.tarzst", "Repack as TAR.ZST"),
    ]
    .into_iter()
    .map(|(target, id, summary)| {
        let mut fields = vec![password(
            crate::archive_convert::SOURCE_PASSWORD,
            "Source password",
            "Only for an encrypted source. Never saved.",
        )];
        if crate::archive_convert::container(target).is_some_and(|f| f.takes_password()) {
            fields.push(password(
                crate::archive_convert::PASSWORD,
                "New password",
                "Optional AES-256 encryption of the new archive. Never saved.",
            ));
        }
        ConversionRoute {
            id,
            sources: ARCHIVE_SOURCES,
            operation: OperationKind::Convert,
            target,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema: OptionSchema::new(fields),
            summary,
            provider: RouteProvider::Archive { target },
        }
    })
    .collect()
}
