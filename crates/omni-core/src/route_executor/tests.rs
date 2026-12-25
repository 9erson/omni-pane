use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;
use crate::convert::{OptionValue, SourceInfo, resolve_route};
use crate::jobs::{JobItemOutcome, JobQueue, JobState, SchedulerPolicy};
use crate::tools::{ToolCapabilities, ToolRegistry};

fn tools() -> &'static ToolRegistry {
    crate::tools::registry()
}

fn png(path: &Path) {
    image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

/// A small real input file for `name`, by its extension.
fn fixture(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
    {
        "png" => png(&path),
        "json" => std::fs::write(&path, "{\"a\":1}").unwrap(),
        "csv" => std::fs::write(&path, "a,b\n1,2\n").unwrap(),
        "ttf" => std::fs::write(&path, crate::fonts::fixtures::minimal_ttf("Sample")).unwrap(),
        "zip" => {
            let member = dir.join("member.txt");
            std::fs::write(&member, "hello").unwrap();
            let entries =
                [crate::archive_create::Entry::file(&member, "member.txt".into()).unwrap()];
            let packed = dir.join("packed.zip");
            let source = member.clone();
            finish(Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                "Zip",
                vec![source],
                move |ctx, _| crate::archive_create::pack_zip(ctx, &entries, &packed, None),
            ));
            std::fs::rename(dir.join("packed.zip"), &path).unwrap();
        }
        "pdf" => {
            let image = dir.join("page.png");
            png(&image);
            let layout = crate::images_to_pdf::Layout::from_values(&OptionValues::new());
            let bytes = crate::images_to_pdf::write(&[&image], &layout, &|| false).unwrap();
            std::fs::write(&path, bytes).unwrap();
        }
        other => panic!("no fixture for {other}"),
    }
    path
}

/// The registry's route and default options for `source`, as a caller resolves them.
fn route(source: &Path, operation: OperationKind, target: FormatId) -> (Route, OptionValues) {
    let info = SourceInfo::from_path(source).unwrap();
    let found = resolve_route(&info, operation, target, None, &ToolCapabilities::default())
        .unwrap()
        .route;
    (Route::from(&found), found.schema.defaults(&info))
}

/// What one finished job did.
#[derive(Debug)]
struct Done {
    state: JobState,
    names: Vec<String>,
    message: Option<String>,
    outcomes: Vec<JobItemOutcome>,
}

/// Run `job` to the end.
fn finish(job: Job) -> Done {
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = queue.enqueue(job, 0);
    let run = queue.start_ready(0).remove(0);
    let report = run.run();
    queue.finish(id, report, 1);
    let record = queue.get(id).unwrap();
    Done {
        state: record.state(),
        names: record
            .outputs()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect(),
        message: record.message().map(str::to_owned),
        outcomes: record.outcomes().to_vec(),
    }
}

fn file_job(source: &Path, route: Route, values: OptionValues, wanted: &Path) -> FileJob {
    FileJob {
        title: "Convert".into(),
        route,
        source: source.to_path_buf(),
        format: None,
        draft: None,
        wanted: wanted.to_path_buf(),
        values,
    }
}

struct Case {
    source: &'static str,
    operation: OperationKind,
    target: FormatId,
    set: &'static [(&'static str, &'static str)],
    /// The wanted name, which a single output must take.
    wanted: &'static str,
    starts_with: &'static [u8],
}

const CASES: &[Case] = &[
    Case {
        source: "a.png",
        operation: OperationKind::Convert,
        target: FormatId::Jpeg,
        set: &[],
        wanted: "picked.jpg",
        starts_with: &[0xff, 0xd8],
    },
    Case {
        source: "a.png",
        operation: OperationKind::MergeToPdf,
        target: FormatId::Pdf,
        set: &[],
        wanted: "picked.pdf",
        starts_with: b"%PDF",
    },
    Case {
        source: "a.json",
        operation: OperationKind::Convert,
        target: FormatId::Yaml,
        set: &[],
        wanted: "picked.yaml",
        starts_with: b"a: 1",
    },
    Case {
        source: "a.csv",
        operation: OperationKind::Convert,
        target: FormatId::Tsv,
        set: &[],
        wanted: "picked.tsv",
        starts_with: b"a\tb",
    },
    Case {
        source: "a.zip",
        operation: OperationKind::Convert,
        target: FormatId::Tar,
        set: &[],
        wanted: "picked.tar",
        starts_with: b"member.txt",
    },
    Case {
        source: "a.ttf",
        operation: OperationKind::Convert,
        target: FormatId::Woff,
        set: &[],
        wanted: "picked.woff",
        starts_with: b"wOFF",
    },
    Case {
        source: "a.pdf",
        operation: OperationKind::Optimize,
        target: FormatId::Pdf,
        set: &[],
        wanted: "picked.pdf",
        starts_with: b"%PDF",
    },
    Case {
        source: "a.pdf",
        operation: OperationKind::Watermark,
        target: FormatId::Pdf,
        set: &[("wm_text", "Draft")],
        wanted: "picked.pdf",
        starts_with: b"%PDF",
    },
];

#[test]
fn every_route_writes_its_output_under_the_wanted_name() {
    for case in CASES {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path(), case.source);
        let (route, mut values) = route(&source, case.operation, case.target);
        for (key, value) in case.set {
            values.insert((*key).to_owned(), OptionValue::Text((*value).to_owned()));
        }
        let wanted = dir.path().join(case.wanted);

        let record = finish(job(tools(), file_job(&source, route, values, &wanted)));

        let label = format!("{} to {}", case.source, case.wanted);
        assert_eq!(
            record.state,
            JobState::Succeeded,
            "{label}: {:?}",
            record.outcomes
        );
        assert_eq!(record.names, [case.wanted], "{label}");
        let bytes = std::fs::read(&wanted).unwrap();
        assert!(bytes.starts_with(case.starts_with), "{label}: {bytes:?}");
    }
}

#[test]
fn a_taken_name_is_numbered_and_the_old_file_kept() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.json");
    let wanted = dir.path().join("a.yaml");
    std::fs::write(&wanted, "mine").unwrap();
    let (route, values) = route(&source, OperationKind::Convert, FormatId::Yaml);

    let record = finish(job(tools(), file_job(&source, route, values, &wanted)));

    assert_eq!(record.names, ["a-1.yaml"]);
    assert_eq!(std::fs::read_to_string(wanted).unwrap(), "mine");
}

#[test]
fn unsaved_text_is_converted_instead_of_the_file() {
    for (name, target, unsaved, expected) in [
        ("a.json", FormatId::Yaml, "{\"b\":2}", "b: 2"),
        ("a.csv", FormatId::Tsv, "c,d\n", "c\td"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path(), name);
        let (route, values) = route(&source, OperationKind::Convert, target);
        let wanted = dir.path().join("out");
        let mut request = file_job(&source, route, values, &wanted);
        request.draft = Some((
            source.extension().unwrap().to_string_lossy().into_owned(),
            unsaved.to_owned(),
        ));

        finish(job(tools(), request));

        let written = std::fs::read_to_string(wanted).unwrap();
        assert!(written.starts_with(expected), "{name}: {written}");
    }
}

#[test]
fn optimizing_reports_the_size_change() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.png");
    let (route, values) = route(&source, OperationKind::Optimize, FormatId::Png);
    let wanted = dir.path().join("small.png");

    let record = finish(job(tools(), file_job(&source, route, values, &wanted)));

    let message = record.message.unwrap();
    assert!(message.starts_with("Wrote small.png ("), "{message}");
}

#[test]
fn a_cancelled_conversion_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.png");
    let (route, values) = route(&source, OperationKind::Convert, FormatId::Jpeg);
    let wanted = dir.path().join("a.jpg");
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = queue.enqueue(job(tools(), file_job(&source, route, values, &wanted)), 0);
    let run = queue.start_ready(0).remove(0);
    queue.cancel(id, 0);
    let report = run.run();
    queue.finish(id, report, 1);

    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["a.png"]);
}

#[test]
fn a_route_that_needs_the_app_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.png");
    let refused = Arc::new(Mutex::new(Vec::new()));
    let seen = refused.clone();
    let probe = source.clone();
    let stage_in = dir.path().to_path_buf();
    finish(Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        "Refused",
        vec![source],
        move |ctx, _| {
            let stage = JobStage::new_in(&stage_in).map_err(|e| e.to_string())?;
            for provider in [
                RouteProvider::WebPdf,
                RouteProvider::Capture,
                RouteProvider::Website,
                RouteProvider::Viewer {
                    target: FormatId::Pdf,
                },
            ] {
                let route = Route {
                    provider,
                    target: FormatId::Pdf,
                    operation: OperationKind::Convert,
                };
                let outcome = execute(
                    ctx,
                    tools(),
                    route,
                    Source::file(&probe),
                    &OptionValues::new(),
                    &stage,
                    &stage.path().join("out.pdf"),
                );
                seen.lock().unwrap().push(outcome.err().unwrap());
            }
            Ok(())
        },
    ));

    assert_eq!(
        *refused.lock().unwrap(),
        [
            "Export to PDF one file at a time",
            "Capture one page at a time",
            "Capture one page at a time",
            "Export one file at a time",
        ]
    );
}

/// A machine with no engine installed.
struct NoTools;

impl crate::tools::ToolProbe for NoTools {
    fn locate(&self, _: &str) -> Option<PathBuf> {
        None
    }

    fn query(&self, _: crate::tools::ToolId, _: &Path, _: &[&str]) -> Option<String> {
        None
    }
}

fn no_tools() -> &'static ToolRegistry {
    Box::leak(Box::new(ToolRegistry::new(NoTools)))
}

#[test]
fn compressing_a_small_pdf_says_it_was_already_optimized() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.pdf");
    let (route, values) = route(&source, OperationKind::Optimize, FormatId::Pdf);
    let wanted = dir.path().join("small.pdf");
    // Compress once so that the second pass has nothing left to do.
    finish(job(
        tools(),
        file_job(&source, route, values.clone(), &wanted),
    ));

    let again = dir.path().join("again.pdf");
    let record = finish(job(tools(), file_job(&wanted, route, values, &again)));

    let message = record.message.unwrap();
    assert!(message.starts_with("Wrote again.pdf ("), "{message}");
    assert!(
        message.ends_with(" · already optimized, no further reduction"),
        "{message}"
    );
}

#[test]
fn a_missing_tool_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(dir.path(), "a.ttf");
    let (route, mut values) = route(&source, OperationKind::Convert, FormatId::Woff);
    values.insert(
        "unicodes".to_owned(),
        OptionValue::Text("U+0041".to_owned()),
    );
    values.insert(
        "subset".to_owned(),
        OptionValue::Choice("custom".to_owned()),
    );
    let wanted = dir.path().join("a.woff");

    let record = finish(job(no_tools(), file_job(&source, route, values, &wanted)));

    assert_eq!(record.state, JobState::Failed);
    let outcomes = format!("{:?}", record.outcomes);
    assert!(outcomes.contains("fontTools"), "{outcomes}");
    assert!(!wanted.exists());
}
