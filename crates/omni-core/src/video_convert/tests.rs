use super::*;
use crate::convert::{
    self, BatchRequest, BatchSource, ItemPlan, OutputPolicy, resolve_route_with_platform,
};
use crate::tools::ToolCapabilities;
use std::path::PathBuf;

/// 160×120, 10 fps, 3 s, H.264 + AAC.
fn fixture(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, include_bytes!("testdata/clip.mp4")).unwrap();
    path
}

fn trim(start_ms: u64, end_ms: u64) -> OptionValues {
    OptionValues::from([("trim".into(), OptionValue::TimeRange { start_ms, end_ms })])
}

#[test]
fn trim_ranges_are_checked_before_dispatch() {
    assert_eq!(validate_trim(0, 0, Some(3000)), Ok(None));
    assert_eq!(validate_trim(0, 3000, Some(3000)), Ok(None));
    assert_eq!(validate_trim(500, 0, Some(3000)), Ok(Some((500, 3000))));
    assert_eq!(validate_trim(500, 2000, None), Ok(Some((500, 2000))));
    for (start, end) in [(2000, 1000), (1000, 1000), (3000, 0), (0, 9000)] {
        assert!(
            validate_trim(start, end, Some(3000)).is_err(),
            "{start}-{end}"
        );
    }
    assert!(plan(FormatId::Mp4, &trim(2000, 1000), Some(3000)).is_err());
    let at = OptionValues::from([("timestamp_ms".into(), OptionValue::Int(9000))]);
    assert!(plan(FormatId::Png, &at, Some(3000)).is_err());
}

#[test]
fn source_info_and_sheet_validation_know_the_duration() {
    let dir = tempfile::tempdir().unwrap();
    let info = SourceInfo::from_path(&fixture(dir.path(), "a.mp4")).unwrap();
    assert_eq!(info.format, FormatId::Mp4);
    assert_eq!(info.duration_ms, Some(3000));
    let route = resolve_route_with_platform(
        &info,
        OperationKind::Trim,
        FormatId::Mp4,
        None,
        &ToolCapabilities::default(),
        true,
    )
    .unwrap()
    .route;
    let mut values = route.schema.defaults(&info);
    assert_eq!(
        values["trim"],
        OptionValue::TimeRange {
            start_ms: 0,
            end_ms: 3000
        }
    );
    assert!(convert::validate_options_for(&route.schema, &info, &values).is_ok());
    values.extend(trim(0, 8000));
    assert!(convert::validate_options_for(&route.schema, &info, &values).is_err());
}

#[test]
fn routes_cover_the_native_matrix_and_say_so_off_macos() {
    let info = SourceInfo::new(FormatId::Mp4);
    let caps = ToolCapabilities::default();
    let targets = |operation, native| {
        convert::available_targets_for_source_with_platform(&info, operation, &caps, native)
    };
    // FFmpeg's containers are listed too, but unavailable without it.
    let convert_to: Vec<_> = targets(OperationKind::Convert, true)
        .iter()
        .filter(|t| t.is_available())
        .map(|t| t.target)
        .collect();
    assert_eq!(
        convert_to,
        [FormatId::Mp4, FormatId::Mov, FormatId::M4v, FormatId::M4a]
    );
    assert_eq!(targets(OperationKind::Optimize, true).len(), 1);
    assert_eq!(targets(OperationKind::Trim, true).len(), 1);
    assert_eq!(targets(OperationKind::Thumbnail, true).len(), 2);
    let off = targets(OperationKind::Trim, false);
    assert_eq!(off[0].availability.reason(), Some(UNAVAILABLE));
    assert_eq!(
        convert::base_output_name(Path::new("a.mp4"), OperationKind::Trim, FormatId::Mp4),
        "a-trim.mp4"
    );
}

#[test]
fn prores_is_mov_only_and_batch_skips_out_of_range_items() {
    let prores = OptionValues::from([("codec".into(), OptionValue::Choice("prores".into()))]);
    assert!(plan(FormatId::Mov, &prores, None).is_ok());
    assert!(plan(FormatId::Mp4, &prores, None).is_err());

    let dir = tempfile::tempdir().unwrap();
    let sources = [BatchSource::probe(&fixture(dir.path(), "a.mp4"))];
    let request = BatchRequest {
        operation: OperationKind::Optimize,
        target: None,
        values: trim(0, 9000),
        output: OutputPolicy::Sibling,
    };
    let planned = convert::plan_batch(&sources, &request, &ToolCapabilities::default());
    assert!(matches!(planned.items[0].plan, ItemPlan::Skip(_)));
    let request = BatchRequest {
        values: OptionValues::new(),
        ..request
    };
    let planned = convert::plan_batch(&sources, &request, &ToolCapabilities::default());
    assert_eq!(
        planned.runnable(),
        usize::from(convert::native_macos_available())
    );
    let info = SourceInfo::new(FormatId::PlainText);
    let mut values = planned.schema.defaults(&info);
    values.extend(request.values.clone());
    assert!(crate::convert::validate_options_for(&planned.schema, &info, &values).is_ok());
}

#[cfg(target_os = "macos")]
mod native {
    use super::*;

    fn run(source: &Path, out: &Path, target: FormatId, values: &OptionValues) {
        execute(source, out, target, values, &|| false, &|_| {}).unwrap();
    }

    #[test]
    fn trim_transcode_extract_and_capture_leave_the_source_alone() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path(), "a.mp4");
        let original = std::fs::read(&source).unwrap();

        for (name, target, codec) in [
            ("copy.mp4", FormatId::Mp4, "copy"),
            ("h264.m4v", FormatId::M4v, "h264"),
            ("hevc.mp4", FormatId::Mp4, "hevc"),
            ("prores.mov", FormatId::Mov, "prores"),
        ] {
            let out = dir.path().join(name);
            let mut values = trim(1000, 2000);
            values.insert("codec".into(), OptionValue::Choice(codec.into()));
            run(&source, &out, target, &values);
            let length = duration_ms(&out).unwrap();
            assert!((900..=1100).contains(&length), "{name}: {length}");
        }

        let audio = dir.path().join("a.m4a");
        run(&source, &audio, FormatId::M4a, &OptionValues::new());
        assert!(std::fs::metadata(&audio).unwrap().len() > 1000);

        for (name, target) in [("f.png", FormatId::Png), ("f.jpg", FormatId::Jpeg)] {
            let out = dir.path().join(name);
            let at = OptionValues::from([("timestamp_ms".into(), OptionValue::Int(1500))]);
            run(&source, &out, target, &at);
            assert_eq!(image::image_dimensions(&out).unwrap(), (160, 120), "{name}");
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    #[test]
    fn cancellation_and_broken_input_fail_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path(), "a.mp4");
        let out = dir.path().join("out.mp4");
        let none = OptionValues::new();
        assert_eq!(
            execute(&source, &out, FormatId::Mp4, &none, &|| true, &|_| {}),
            Err("Cancelled".into())
        );
        // Cancel once the export session is already running.
        let polls = std::cell::Cell::new(0);
        let cancel = || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        };
        assert!(execute(&source, &out, FormatId::Mp4, &none, &cancel, &|_| {}).is_err());
        let broken = dir.path().join("broken.mp4");
        std::fs::write(&broken, b"\0\0\0\x18ftypmp42").unwrap();
        assert!(execute(&broken, &out, FormatId::Mp4, &none, &|| false, &|_| {}).is_err());
    }
}
