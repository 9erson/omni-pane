use super::*;
use crate::tools::{Encoders, Tool, ToolCapabilities, ToolId, ToolProbe};
use std::path::{Path, PathBuf};

fn ffmpeg_with(audio_encoders: &[&str]) -> ToolCapabilities {
    ToolCapabilities::with([(
        ToolId::Ffmpeg,
        Tool {
            path: "/opt/homebrew/bin/ffmpeg".into(),
            version: Some("7.1".into()),
            audio_encoders: Encoders::from_names(audio_encoders),
            ..Tool::default()
        },
    )])
}

#[test]
fn resolve_route_prefers_tier_1_over_tier_3_and_respects_explicit_preference() {
    let source = SourceInfo::new(FormatId::Png).with_alpha(true);
    let caps = ffmpeg_with(&["libmp3lame"]);

    // Both BuiltIn (Tier 1) and FFmpeg (Tier 3) exist for PNG -> JPEG; Tier 1 wins.
    let resolved =
        resolve_route(&source, OperationKind::Convert, FormatId::Jpeg, None, &caps).unwrap();
    assert_eq!(resolved.route.engine, EngineTier::BuiltIn);
    assert_eq!(resolved.availability, EngineAvailability::Available);
    assert!(resolved.alternates.iter().any(|(tier, avail)| *tier
        == EngineTier::OptionalCli(ToolId::Ffmpeg)
        && avail.is_available()));

    // Explicit Tier 3 request selects FFmpeg.
    let explicit = resolve_route(
        &source,
        OperationKind::Convert,
        FormatId::Jpeg,
        Some(EngineTier::OptionalCli(ToolId::Ffmpeg)),
        &caps,
    )
    .unwrap();
    assert_eq!(
        explicit.route.engine,
        EngineTier::OptionalCli(ToolId::Ffmpeg)
    );
}

#[test]
fn resolve_route_prefers_tier_2_macos_and_falls_back_to_tier_3_off_macos() {
    let source = SourceInfo::new(FormatId::Heic);
    let caps = ffmpeg_with(&[]);

    // On macOS, Tier 2 NativeMacOS wins over Tier 3 FFmpeg.
    let on_mac = resolve_route_with_platform(
        &source,
        OperationKind::Convert,
        FormatId::Png,
        None,
        &caps,
        true,
    )
    .unwrap();
    assert_eq!(on_mac.route.engine, EngineTier::NativeMacOS);
    assert!(on_mac.availability.is_available());

    // Off macOS, Tier 2 is unavailable so available Tier 3 FFmpeg wins.
    let off_mac = resolve_route_with_platform(
        &source,
        OperationKind::Convert,
        FormatId::Png,
        None,
        &caps,
        false,
    )
    .unwrap();
    assert_eq!(
        off_mac.route.engine,
        EngineTier::OptionalCli(ToolId::Ffmpeg)
    );
    assert!(off_mac.availability.is_available());
}

#[test]
fn missing_and_broken_optional_tools_are_named_honestly() {
    struct BrokenLibreOfficeAndMissingPandoc;
    impl ToolProbe for BrokenLibreOfficeAndMissingPandoc {
        fn locate(&self, binary: &str) -> Option<PathBuf> {
            (binary == "soffice").then(|| PathBuf::from("/opt/homebrew/bin/soffice"))
        }
        fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
            None
        }
    }

    let empty_caps = ToolCapabilities::default();
    let md = SourceInfo::new(FormatId::Markdown);
    let docx = resolve_route(
        &md,
        OperationKind::Convert,
        FormatId::Docx,
        None,
        &empty_caps,
    )
    .unwrap();
    assert!(!docx.availability.is_available());
    assert_eq!(
        docx.availability.reason(),
        Some("Requires Pandoc (not installed)")
    );

    let svg = SourceInfo::new(FormatId::Svg);
    let svg_targets = available_targets_for(&[svg], &empty_caps);
    let pdf = svg_targets
        .iter()
        .find(|t| t.target == FormatId::Pdf)
        .unwrap();
    assert!(pdf.is_available(), "SVG to vector PDF is built in");

    // Audio encoder missing reports the exact encoder name.
    let wav = SourceInfo::new(FormatId::Wav);
    let partial = ffmpeg_with(&["flac"]);
    let mp3 = resolve_route(&wav, OperationKind::Convert, FormatId::Mp3, None, &partial).unwrap();
    assert_eq!(
        mp3.availability.reason(),
        Some("FFmpeg is missing required encoder 'libmp3lame'")
    );
    let flac = resolve_route(&wav, OperationKind::Convert, FormatId::Flac, None, &partial).unwrap();
    assert!(flac.availability.is_available());
    let ogg = resolve_route(
        &wav,
        OperationKind::Convert,
        FormatId::Ogg,
        None,
        &ffmpeg_with(&["vorbis"]),
    )
    .unwrap();
    assert!(ogg.availability.is_available());
    let _ = ToolCapabilities::discover(&BrokenLibreOfficeAndMissingPandoc);
}

#[test]
fn available_targets_intersect_for_batches_and_include_json_sniffed_scratchpads() {
    let caps = ToolCapabilities::default();
    let png = SourceInfo::new(FormatId::Png).with_alpha(true);
    let jpg = SourceInfo::new(FormatId::Jpeg);

    let batch = available_targets_for(&[png, jpg], &caps);
    let targets: Vec<_> = batch.iter().map(|t| t.target).collect();
    // Common targets exclude PNG (source 1) and JPEG (source 2).
    assert!(!targets.contains(&FormatId::Png));
    assert!(!targets.contains(&FormatId::Jpeg));
    assert!(targets.contains(&FormatId::WebP));
    assert!(targets.contains(&FormatId::Bmp));

    // Scratchpad sniffed as JSON unlocks YAML/TOML/JSONL/CSV/TSV.
    let scratch_json = SourceInfo::for_editor(None, true);
    assert!(supports_convert(&scratch_json));
    let json_targets: Vec<_> = available_targets_for(&[scratch_json], &caps)
        .into_iter()
        .map(|t| t.target)
        .collect();
    assert!(json_targets.contains(&FormatId::Yaml));
    assert!(json_targets.contains(&FormatId::Toml));
    assert!(json_targets.contains(&FormatId::Csv));
}

#[test]
fn schema_validation_catches_invalid_values_and_respects_visibility() {
    let schema = OptionSchema::new(vec![
        OptionField {
            key: "quality",
            label: "Quality",
            description: "",
            kind: OptionKind::IntRange {
                min: 1,
                max: 100,
                step: 1,
                unit: "%",
                default: 85,
            },
            visible_when: VisibilityCondition::Always,
            required: true,
        },
        OptionField {
            key: "keep_alpha",
            label: "Keep Transparency",
            description: "",
            kind: OptionKind::Bool { default: true },
            visible_when: VisibilityCondition::SourceHasAlpha,
            required: false,
        },
        OptionField {
            key: "matte",
            label: "Matte Color",
            description: "",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: VisibilityCondition::SourceHasAlphaAndFalse { key: "keep_alpha" },
            required: true,
        },
        OptionField {
            key: "pages",
            label: "Pages",
            description: "",
            kind: OptionKind::PageRange {
                placeholder: "1-3, 5",
                default: "",
            },
            visible_when: VisibilityCondition::Always,
            required: false,
        },
        OptionField {
            key: "size",
            label: "Size",
            description: "",
            kind: OptionKind::Dimensions {
                min: 1,
                max: 10_000,
                default_width: 100,
                default_height: 100,
                default_lock_aspect: true,
            },
            visible_when: VisibilityCondition::Always,
            required: false,
        },
        OptionField {
            key: "trim",
            label: "Trim",
            description: "",
            kind: OptionKind::TimeRange {
                default_start_ms: 0,
                default_end_ms: 1000,
            },
            visible_when: VisibilityCondition::Always,
            required: false,
        },
    ]);

    let source_alpha = SourceInfo::new(FormatId::Png).with_alpha(true);
    let mut values = schema.defaults(&source_alpha);
    assert!(validate_options(&schema, &values).is_ok());

    // Conditional visibility: matte hidden while keep_alpha is true.
    let visible_keys: Vec<_> = schema
        .visible_fields(&source_alpha, &values)
        .into_iter()
        .map(|f| f.key)
        .collect();
    assert!(!visible_keys.contains(&"matte"));

    // Turning off keep_alpha exposes matte.
    values.insert("keep_alpha".into(), OptionValue::Bool(false));
    let visible_keys: Vec<_> = schema
        .visible_fields(&source_alpha, &values)
        .into_iter()
        .map(|f| f.key)
        .collect();
    assert!(visible_keys.contains(&"matte"));

    // Invalid matte only blocks when visible.
    values.insert("matte".into(), OptionValue::ColorHex("not-a-hex".into()));
    let errs = validate_options(&schema, &values).unwrap_err();
    assert!(errs.iter().any(|e| e.key == "matte"));

    values.insert("keep_alpha".into(), OptionValue::Bool(true));
    assert!(validate_options_for(&schema, &source_alpha, &values).is_ok());

    // Invalid quality, page range, dimensions, and time range all fail.
    values.insert("quality".into(), OptionValue::Int(150));
    values.insert("pages".into(), OptionValue::PageRange("5-2".into()));
    values.insert(
        "size".into(),
        OptionValue::Dimensions {
            width: 0,
            height: 200,
            lock_aspect: true,
        },
    );
    values.insert(
        "trim".into(),
        OptionValue::TimeRange {
            start_ms: 2000,
            end_ms: 500,
        },
    );
    let errs = validate_options(&schema, &values).unwrap_err();
    let keys: Vec<_> = errs.iter().map(|e| e.key).collect();
    assert!(keys.contains(&"quality"));
    assert!(keys.contains(&"pages"));
    assert!(keys.contains(&"size"));
    assert!(keys.contains(&"trim"));
}

#[test]
fn fidelity_notes_update_dynamically_with_source_and_options() {
    let caps = ffmpeg_with(&["flac", "libmp3lame"]);
    let png = SourceInfo::new(FormatId::Png)
        .with_alpha(true)
        .with_animated(true);

    let jpg = resolve_route(&png, OperationKind::Convert, FormatId::Jpeg, None, &caps).unwrap();
    // Image routes re-encode from pixels and must not advertise a no-op strip_metadata toggle.
    assert!(
        !jpg.route
            .schema
            .fields
            .iter()
            .any(|f| f.key == "strip_metadata")
    );
    let mut vals = jpg.route.schema.defaults(&png);
    vals.insert("matte".into(), OptionValue::ColorHex("#000000".into()));
    vals.insert("quality".into(), OptionValue::Int(60));
    let notes = fidelity_notes(&jpg.route, &png, &vals);
    assert!(
        notes
            .iter()
            .any(|n| n.title.contains("Transparency") && n.detail.contains("#000000"))
    );
    assert!(notes.iter().any(|n| n.title.contains("Animation")));
    assert!(
        notes
            .iter()
            .any(|n| n.title.contains("Lossy") && n.detail.contains("60%"))
    );
    assert!(notes.iter().any(|n| n.title.contains("Metadata stripped")));

    // Audio routes still expose strip_metadata because FFmpeg honors it.
    let mp3 = SourceInfo::new(FormatId::Mp3);
    let flac = resolve_route(&mp3, OperationKind::Convert, FormatId::Flac, None, &caps).unwrap();
    assert!(
        flac.route
            .schema
            .fields
            .iter()
            .any(|f| f.key == "strip_metadata")
    );

    // WebP built-in discloses lossless output.
    let webp = resolve_route(&png, OperationKind::Convert, FormatId::WebP, None, &caps).unwrap();
    let notes = fidelity_notes(&webp.route, &png, &webp.route.schema.defaults(&png));
    assert!(notes.iter().any(|n| n.title.contains("Lossless WebP")));

    // Lossy MP3 -> lossless FLAC warns honesty.
    let notes = fidelity_notes(&flac.route, &mp3, &flac.route.schema.defaults(&mp3));
    assert!(notes.iter().any(|n| n.title.contains("Lossy source")));

    // JSON -> CSV warns flat table requirement.
    let json = SourceInfo::new(FormatId::Json);
    let csv = resolve_route(&json, OperationKind::Convert, FormatId::Csv, None, &caps).unwrap();
    let notes = fidelity_notes(&csv.route, &json, &csv.route.schema.defaults(&json));
    assert!(notes.iter().any(|n| n.title.contains("Flat table")));
}

#[test]
fn preview_output_name_avoids_existing_files_and_dangling_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("photo.png");
    std::fs::write(&source, b"orig").unwrap();

    assert_eq!(
        preview_output_name(&source, OperationKind::Convert, FormatId::Jpeg),
        "photo.jpg"
    );
    std::fs::write(dir.path().join("photo.jpg"), b"existing").unwrap();
    assert_eq!(
        preview_output_name(&source, OperationKind::Convert, FormatId::Jpeg),
        "photo-1.jpg"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join("photo-1.jpg"))
            .unwrap();
        assert_eq!(
            preview_output_name(&source, OperationKind::Convert, FormatId::Jpeg),
            "photo-2.jpg"
        );
    }
    let stage = crate::jobs::JobStage::beside(&source).unwrap();
    let staged = stage.file("out.jpg");
    std::fs::write(&staged, b"new").unwrap();
    let preview = preview_output_path(&source, OperationKind::Convert, FormatId::Jpeg);
    let wanted = wanted_output_path(&source, OperationKind::Convert, FormatId::Jpeg);
    let published =
        crate::jobs::publish_no_clobber(&staged, &wanted, crate::jobs::Collision::NumberFrom(1))
            .unwrap();
    assert_eq!(published, preview);
}

#[test]
fn execute_image_and_text_preserve_source_and_apply_options() {
    let dir = tempfile::tempdir().unwrap();
    let src_png = dir.path().join("sample.png");
    let img = image::RgbaImage::from_pixel(16, 8, image::Rgba([255, 0, 0, 0]));
    img.save(&src_png).unwrap();
    let original_bytes = std::fs::read(&src_png).unwrap();

    let out_jpg = dir.path().join("sample-out.jpg");
    let mut vals = OptionValues::new();
    vals.insert("quality".into(), OptionValue::Int(80));
    vals.insert("matte".into(), OptionValue::ColorHex("#00FF00".into()));
    vals.insert("resize_percent".into(), OptionValue::Int(50));
    exec::execute_image(&src_png, &out_jpg, FormatId::Jpeg, &vals).unwrap();
    assert_eq!(std::fs::read(&src_png).unwrap(), original_bytes);
    let decoded = image::open(&out_jpg).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (8, 4));
    // Transparent red composited onto #00FF00 should be predominantly green.
    let px = decoded.get_pixel(0, 0);
    assert!(px[1] > 200 && px[0] < 40, "unexpected pixel {px:?}");

    let mut text_vals = OptionValues::new();
    text_vals.insert("line_endings".into(), OptionValue::Choice("crlf".into()));
    let html = exec::execute_text(Export::Html, "md", "# Hi\n\nBody\n", &text_vals).unwrap();
    let html_str = String::from_utf8(html).unwrap();
    assert!(html_str.contains("<h1>Hi</h1>"));
    assert!(html_str.contains("\r\n"));
}

#[test]
fn validators_reject_plus_prefixed_hex_colors_and_page_ranges() {
    assert_eq!(parse_color_hex("#00ffaa"), Some([0x00, 0xff, 0xaa]));
    assert_eq!(parse_color_hex("AABBCC"), Some([0xaa, 0xbb, 0xcc]));
    assert_eq!(parse_color_hex("#+1+2+3"), None);
    assert_eq!(parse_color_hex("+12345"), None);
    assert_eq!(parse_color_hex("# 12345"), None);

    assert_eq!(parse_page_range("1-3, 5").unwrap(), vec![(1, 3), (5, 5)]);
    assert!(parse_page_range("+1").is_err());
    assert!(parse_page_range("+1-3").is_err());
    assert!(parse_page_range("1-+3").is_err());
}

#[test]
fn path_hints_avoid_disk_io_and_image_exec_strips_jpeg_comment() {
    let fake_png = Path::new("/nonexistent/dir/photo.png");
    let info = SourceInfo::from_path_hint(fake_png).unwrap();
    assert_eq!(info.format, FormatId::Png);
    assert!(supports_convert(&info));
    assert!(supports_optimize(&info));

    let editor = SourceInfo::for_editor_hint(Some(Path::new("/nonexistent/notes.md")), false);
    assert_eq!(editor.format, FormatId::Markdown);
    assert!(supports_convert(&editor));

    // Inject a JPEG COM comment segment (0xFF 0xFE) and verify execute_image drops it.
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.jpg");
    image::RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]))
        .save(&plain)
        .unwrap();
    let mut raw = std::fs::read(&plain).unwrap();
    let comment = b"SECRET_META";
    let mut seg = vec![0xFF, 0xFE, 0x00, (comment.len() + 2) as u8];
    seg.extend_from_slice(comment);
    raw.splice(2..2, seg);
    let tagged = dir.path().join("tagged.jpg");
    std::fs::write(&tagged, &raw).unwrap();
    assert!(
        std::fs::read(&tagged)
            .unwrap()
            .windows(comment.len())
            .any(|w| w == comment)
    );

    let out = dir.path().join("out.jpg");
    exec::execute_image(&tagged, &out, FormatId::Jpeg, &OptionValues::new()).unwrap();
    assert!(
        !std::fs::read(&out)
            .unwrap()
            .windows(comment.len())
            .any(|w| w == comment)
    );
}

#[test]
fn document_cross_conversion_gates_on_the_installed_engine() {
    use crate::tools::{Tool, ToolCapabilities, ToolId};
    let odt = SourceInfo::new(FormatId::Odt);
    let engine = |caps: &ToolCapabilities, target| {
        let found = resolve_route(&odt, OperationKind::Convert, target, None, caps).unwrap();
        (found.route.engine, found.availability.is_available())
    };
    let none = ToolCapabilities::default();
    assert!(!engine(&none, FormatId::Docx).1);
    let office = ToolCapabilities::with([(ToolId::LibreOffice, Tool::default())]);
    assert_eq!(
        engine(&office, FormatId::Docx),
        (EngineTier::OptionalCli(ToolId::LibreOffice), true)
    );
    assert!(!engine(&office, FormatId::Latex).1);
    let both = ToolCapabilities::with([
        (ToolId::Pandoc, Tool::default()),
        (ToolId::LibreOffice, Tool::default()),
    ]);
    assert_eq!(
        engine(&both, FormatId::Rtf),
        (EngineTier::OptionalCli(ToolId::Pandoc), true)
    );
}

#[test]
fn a_csv_batch_rewrites_its_own_format_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.csv");
    std::fs::write(&source, "a;b\n007;2\n").unwrap();
    let plan = plan_batch(
        &[BatchSource::probe(&source)],
        &BatchRequest {
            operation: OperationKind::Convert,
            target: Some(FormatId::Csv),
            values: OptionValues::new(),
            output: OutputPolicy::Sibling,
        },
        &crate::tools::ToolCapabilities::default(),
    );
    assert_eq!(plan.runnable(), 1);
    assert_eq!(
        plan.preview_outputs(1)[0].1,
        dir.path().join("a-converted.csv")
    );
}

#[test]
fn viewer_exports_cover_saved_pdf_spreadsheet_and_word_files() {
    let caps = ToolCapabilities::default();
    let targets = |info: &SourceInfo| -> Vec<FormatId> {
        available_targets_for_source_with_platform(info, OperationKind::Convert, &caps, true)
            .iter()
            .filter(|t| matches!(t.provider, RouteProvider::Viewer { .. }))
            .map(|t| {
                assert!(!t.notes.is_empty(), "{} has no fidelity note", t.route_id);
                t.target
            })
            .collect()
    };
    use FormatId::{Csv, Docx, Html, Json, JsonLines, Markdown, Ods, Pdf};
    use FormatId::{PlainText, Tsv, Xlsx, Zip};
    let file = |name: &str| SourceInfo::from_path_hint(std::path::Path::new(name)).unwrap();
    for (name, format, expected) in [
        ("a.pdf", Pdf, vec![PlainText]),
        (
            "a.xlsx",
            Xlsx,
            vec![Markdown, Json, JsonLines, Html, Csv, Tsv, Ods, Pdf],
        ),
        (
            "a.csv",
            Csv,
            vec![Markdown, Json, JsonLines, Html, Xlsx, Pdf],
        ),
        (
            "a.docx",
            Docx,
            vec![Markdown, Html, PlainText, Csv, Zip, Pdf],
        ),
    ] {
        let info = file(name);
        assert_eq!(info.format, format);
        assert_eq!(targets(&info), expected, "{name}");
        assert!(supports_convert(&info));
    }
    // An editor tab holds text, so it keeps its text routes only.
    let editor = SourceInfo::for_editor(Some(std::path::Path::new("a.csv")), false);
    assert!(targets(&editor).is_empty());
}

#[test]
fn a_picked_engine_replaces_the_default_for_one_file_and_a_batch() {
    let caps = ToolCapabilities::with([(ToolId::Pandoc, Tool::default())]);
    let docx = SourceInfo::new(FormatId::Docx);
    let pandoc = EngineTier::OptionalCli(ToolId::Pandoc);
    // The default leads; a missing LibreOffice is not offered.
    assert_eq!(
        engine_choices(&docx, OperationKind::Convert, FormatId::Html, &caps),
        [EngineTier::BuiltIn, pandoc]
    );
    // Planned-only alternates are not choices.
    let png = SourceInfo::new(FormatId::Png);
    let ffmpeg = ToolCapabilities::with([(ToolId::Ffmpeg, Tool::default())]);
    assert_eq!(
        engine_choices(&png, OperationKind::Convert, FormatId::Jpeg, &ffmpeg),
        [EngineTier::BuiltIn]
    );
    let picked = target_option(
        &docx,
        OperationKind::Convert,
        FormatId::Html,
        Some(pandoc),
        &caps,
    )
    .unwrap();
    assert_eq!(picked.engine, pandoc);

    let sources: Vec<BatchSource> = [("a.docx", FormatId::Docx), ("b.csv", FormatId::Csv)]
        .into_iter()
        .map(|(name, format)| BatchSource {
            path: PathBuf::from(name),
            info: Some(SourceInfo::new(format)),
            problem: None,
        })
        .collect();
    let request = BatchRequest {
        operation: OperationKind::Convert,
        target: Some(FormatId::Html),
        values: OptionValues::new(),
        output: OutputPolicy::Sibling,
    };
    let plan = plan_batch_with_engine(&sources, &request, Some(pandoc), &caps);
    assert!(matches!(
        plan.items[0].plan,
        ItemPlan::Run {
            provider: RouteProvider::Office {
                engine: ToolId::Pandoc,
                ..
            },
            ..
        }
    ));
    // A file the picked engine cannot convert is skipped by name, not
    // quietly sent elsewhere.
    let ItemPlan::Skip(reason) = &plan.items[1].plan else {
        panic!("the CSV has no Pandoc route: {:?}", plan.items[1].plan);
    };
    assert!(reason.contains("Pandoc"), "{reason}");
}

#[test]
fn a_batch_uses_an_unattended_engine_when_the_default_needs_an_open_tab() {
    let sources = [BatchSource {
        path: PathBuf::from("a.docx"),
        info: Some(SourceInfo::new(FormatId::Docx)),
        problem: None,
    }];
    let caps = ToolCapabilities::with([(ToolId::Pandoc, Tool::default())]);
    assert!(
        batch_targets(&sources, OperationKind::Convert, &caps)
            .iter()
            .any(|t| t.target == FormatId::Html && t.is_available())
    );
    let request = BatchRequest {
        operation: OperationKind::Convert,
        target: Some(FormatId::Html),
        values: OptionValues::new(),
        output: OutputPolicy::Sibling,
    };
    assert_eq!(plan_batch(&sources, &request, &caps).runnable(), 1);
}
