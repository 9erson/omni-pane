use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;
use crate::archive_create::Entry;
use crate::convert::{
    BatchRequest, BatchSource, OptionValue, OutputPolicy, SourceInfo, plan_batch, resolve_route,
};
use crate::jobs::{JobItemOutcome, JobQueue, JobState, SchedulerPolicy};
use crate::pipeline::{PipelineRecipe, PipelineStep, validate_pipeline};
use crate::tools::{ToolCapabilities, ToolId, ToolRegistry};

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
        source: "a.csv",
        operation: OperationKind::Convert,
        target: FormatId::Ods,
        set: &[],
        wanted: "picked.ods",
        starts_with: b"PK",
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

#[cfg(unix)]
#[test]
fn a_conversion_cancelled_while_its_tool_runs_stops_the_tool() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let engines = tempfile::tempdir().unwrap();
    let (tools, caps) = fake_tools(engines.path());
    let started = engines.path().join("started");
    let ffmpeg = engines.path().join("ffmpeg");
    // Writes good output, then lingers: only cancellation can make this fail.
    std::fs::write(
        &ffmpeg,
        format!(
            "#!/bin/sh\nfor last; do :; done; printf media > \"$last\"; : > '{}'; exec sleep 5\n",
            started.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    let source = dir.path().join("a.wav");
    std::fs::write(&source, "input").unwrap();
    let info = SourceInfo::from_path(&source).unwrap();
    let found = resolve_route(&info, OperationKind::Convert, FormatId::Mp3, None, &caps)
        .unwrap()
        .route;
    let wanted = dir.path().join("a.mp3");
    let ran = Arc::new(Mutex::new(None));
    let seen = ran.clone();
    let probe = source.clone();

    finish(Job::new(
        JobKind::Convert,
        ConcurrencyClass::HeavyExclusive,
        "Cancelled",
        vec![source.clone()],
        move |ctx, _| {
            let token = ctx.cancel_token().clone();
            let started = started.clone();
            let canceller = std::thread::spawn(move || {
                while !started.exists() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                token.cancel();
            });
            let outcome = convert_beside(
                ctx,
                tools,
                Route::from(&found),
                Source::file(&probe),
                &found.schema.defaults(&info),
                &wanted,
                Collision::NumberFrom(1),
            );
            *seen.lock().unwrap() = Some(outcome.map(|_| ()));
            canceller.join().unwrap();
            Ok(())
        },
    ));

    let outcome = ran.lock().unwrap().take().expect("the route ran");
    // The tool runner's own refusal, not the later one from publishing.
    let message = outcome.unwrap_err();
    assert!(message.starts_with("Audio job cancelled"), "{message}");
    assert_eq!(listing(dir.path()), ["a.wav"]);
}

/// Two staged outputs and the job context to publish them with.
fn publishing<T: Send + 'static>(
    dir: &Path,
    publish: impl Fn(&JobContext, &[Output]) -> T + Send + Sync + 'static,
) -> (Done, T) {
    let staged = tempfile::tempdir().unwrap();
    let outputs: Vec<Output> = ["one.txt", "two.txt"]
        .into_iter()
        .map(|name| {
            let path = staged.path().join(name);
            std::fs::write(&path, "new").unwrap();
            Output {
                path,
                name: name.to_owned(),
            }
        })
        .collect();
    let source = dir.join("source");
    std::fs::write(&source, "input").unwrap();
    let result = Arc::new(Mutex::new(None));
    let seen = result.clone();
    let record = finish(Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        "Publish",
        vec![source],
        move |ctx, _| {
            *seen.lock().unwrap() = Some(publish(ctx, &outputs));
            Ok(())
        },
    ));
    let result = result.lock().unwrap().take().unwrap();
    (record, result)
}

#[test]
fn cancelling_between_two_outputs_does_not_leave_only_one() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();

    let (_, published) = publishing(dir.path(), move |ctx, outputs| {
        let files = outputs.iter().enumerate().map(|(index, output)| {
            if index == 1 {
                ctx.cancel_token().cancel();
            }
            (output.path.as_path(), folder.join(&output.name))
        });
        ctx.publish_all(files, Collision::Refuse).map(|_| ())
    });

    assert_eq!(published, Ok(()));
    assert_eq!(listing(dir.path()), ["one.txt", "source", "two.txt"]);
}

#[test]
fn a_taken_second_name_leaves_none_of_the_outputs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("two.txt"), "mine").unwrap();
    let wanted = dir.path().join("one.txt");

    let (record, published) = publishing(dir.path(), move |ctx, outputs| {
        publish(ctx, outputs, &wanted, Collision::Refuse)
    });

    assert!(published.unwrap_err().ends_with("two.txt already exists"));
    assert_eq!(listing(dir.path()), ["source", "two.txt"]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("two.txt")).unwrap(),
        "mine"
    );
    assert!(record.names.is_empty(), "{:?}", record.names);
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
                    engine: EngineTier::BuiltIn,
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

    fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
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

/// Stand-in engines: small scripts that write their output file.
struct FakeTools {
    folder: PathBuf,
}

impl crate::tools::ToolProbe for FakeTools {
    fn locate(&self, binary: &str) -> Option<PathBuf> {
        Some(self.folder.join(binary)).filter(|path| path.exists())
    }

    fn query(&self, tool: ToolId, _: &Path, args: &[&str]) -> Option<String> {
        Some(match tool {
            ToolId::Ffmpeg if args.contains(&"-encoders") => concat!(
                " ------\n",
                " V....D libx264              H.264\n",
                " A....D aac                  AAC\n",
                " A....D libmp3lame           MP3\n",
            )
            .to_owned(),
            _ => format!("{} version 9.1", tool.binary()),
        })
    }
}

const PROBE_JSON: &str = r#"{"format":{"duration":"1.0"},"streams":[
{"index":0,"codec_type":"video","codec_name":"h264","width":64,"height":64,"pix_fmt":"yuv420p","avg_frame_rate":"30/1"},
{"index":1,"codec_type":"audio","codec_name":"aac","channels":2,"sample_rate":"44100"}]}"#;

fn fake_tools(folder: &Path) -> (&'static ToolRegistry, ToolCapabilities) {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    for (binary, script) in [
        (
            "ffmpeg",
            "for last; do :; done; printf media > \"$last\"".to_owned(),
        ),
        ("ffprobe", format!("printf '%s' '{PROBE_JSON}'")),
        (
            "pandoc",
            "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && printf document > \"$2\"; shift; done"
                .to_owned(),
        ),
    ] {
        let path = folder.join(binary);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let probe = FakeTools {
        folder: folder.to_path_buf(),
    };
    let caps = ToolCapabilities::discover(&probe);
    (Box::leak(Box::new(ToolRegistry::new(probe))), caps)
}

/// Audio, video and document routes, each run by the engine named.
const ENGINE_CASES: &[(&str, FormatId, &str, &[u8], JobKind)] = &[
    (
        "a.wav",
        FormatId::Mp3,
        "a.mp3",
        b"media",
        JobKind::AudioExport,
    ),
    ("a.mkv", FormatId::Mp4, "a.mp4", b"media", JobKind::Convert),
    (
        "a.md",
        FormatId::Docx,
        "a.docx",
        b"document",
        JobKind::Convert,
    ),
];

#[test]
fn engine_routes_run_the_given_tools_one_at_a_time() {
    for &(name, target, out, expected, kind) in ENGINE_CASES {
        let dir = tempfile::tempdir().unwrap();
        let engines = tempfile::tempdir().unwrap();
        let (tools, caps) = fake_tools(engines.path());
        let source = dir.path().join(name);
        std::fs::write(&source, "input").unwrap();
        let info = SourceInfo::from_path(&source).unwrap();
        let found = resolve_route(&info, OperationKind::Convert, target, None, &caps)
            .unwrap_or_else(|| panic!("no route for {name}"))
            .route;
        let route = Route::from(&found);
        let wanted = dir.path().join(out);

        assert_eq!(route.class(), ConcurrencyClass::HeavyExclusive, "{name}");
        assert_eq!(route.kind(), kind, "{name}");
        let record = finish(job(
            tools,
            file_job(&source, route, found.schema.defaults(&info), &wanted),
        ));

        assert_eq!(
            record.state,
            JobState::Succeeded,
            "{name}: {:?}",
            record.outcomes
        );
        assert_eq!(std::fs::read(&wanted).unwrap(), expected, "{name}");
    }
}

#[test]
fn the_built_in_video_engine_writes_under_the_wanted_name() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.mp4");
    std::fs::write(
        &source,
        include_bytes!("../video_convert/testdata/clip.mp4"),
    )
    .unwrap();
    let (route, values) = route(&source, OperationKind::Convert, FormatId::Mov);
    let wanted = dir.path().join("picked.mov");

    let record = finish(job(tools(), file_job(&source, route, values, &wanted)));

    assert_eq!(route.class(), ConcurrencyClass::HeavyExclusive);
    assert_eq!(record.names, ["picked.mov"], "{:?}", record.outcomes);
}

#[test]
fn a_batch_runs_the_engines_it_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let engines = tempfile::tempdir().unwrap();
    let (tools, caps) = fake_tools(engines.path());
    let source = dir.path().join("a.wav");
    std::fs::write(&source, "input").unwrap();
    let plan = plan_batch(
        &[BatchSource::probe(&source)],
        &BatchRequest {
            operation: OperationKind::Convert,
            target: Some(FormatId::Mp3),
            values: OptionValues::new(),
            output: OutputPolicy::Sibling,
        },
        &caps,
    );
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = queue.enqueue(plan.into_job(tools), 0);
    assert_eq!(
        queue.get(id).unwrap().class(),
        ConcurrencyClass::HeavyExclusive
    );

    let run = queue.start_ready(0).remove(0);
    let report = run.run();
    queue.finish(id, report, 1);

    assert_eq!(std::fs::read(dir.path().join("a.mp3")).unwrap(), b"media");
}

#[test]
fn a_missing_engine_is_named_for_audio_video_and_documents() {
    for (name, target, tool) in [
        ("a.wav", FormatId::Mp3, "ffmpeg"),
        ("a.mkv", FormatId::Mp4, "FFmpeg"),
        ("a.md", FormatId::Docx, "Pandoc"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let engines = tempfile::tempdir().unwrap();
        // Resolved where the engines exist, run where they no longer do.
        let (_, caps) = fake_tools(engines.path());
        let source = dir.path().join(name);
        std::fs::write(&source, "input").unwrap();
        let info = SourceInfo::from_path(&source).unwrap();
        let found = resolve_route(&info, OperationKind::Convert, target, None, &caps)
            .unwrap()
            .route;
        let wanted = dir.path().join("out");

        let record = finish(job(
            no_tools(),
            file_job(
                &source,
                Route::from(&found),
                found.schema.defaults(&info),
                &wanted,
            ),
        ));

        let outcomes = format!("{:?}", record.outcomes);
        assert_eq!(record.state, JobState::Failed, "{name}");
        assert!(
            outcomes.to_lowercase().contains(&tool.to_lowercase()),
            "{name}: {outcomes}"
        );
        assert!(!wanted.exists(), "{name}");
    }
}

/// A comic of two pages.
fn comic(dir: &Path) -> PathBuf {
    let entries: Vec<_> = ["1.png", "2.png"]
        .iter()
        .map(|name| {
            let page = dir.join(name);
            png(&page);
            Entry::file(&page, (*name).to_owned()).unwrap()
        })
        .collect();
    let path = dir.join("comic.cbz");
    let packed = path.clone();
    finish(Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        "Comic",
        vec![dir.join("1.png")],
        move |ctx, _| crate::archive_create::pack_zip(ctx, &entries, &packed, None),
    ));
    std::fs::remove_file(dir.join("1.png")).unwrap();
    std::fs::remove_file(dir.join("2.png")).unwrap();
    path
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn zipped(path: &Path) -> Vec<String> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut names: Vec<_> = (0..archive.len())
        .map(|index| archive.by_index(index).unwrap().name().to_owned())
        .collect();
    names.sort();
    names
}

/// The files the sheet, a batch and a packed batch make from `source`.
fn made_everywhere(
    tools: &'static ToolRegistry,
    caps: &ToolCapabilities,
    source: &Path,
    target: FormatId,
    wanted_name: &str,
) -> [Vec<String>; 3] {
    let info = SourceInfo::from_path(source).unwrap();
    let found = resolve_route(&info, OperationKind::Convert, target, None, caps)
        .unwrap()
        .route;
    let sheet = tempfile::tempdir().unwrap();
    let record = finish(job(
        tools,
        file_job(
            source,
            Route::from(&found),
            found.schema.defaults(&info),
            &sheet.path().join(wanted_name),
        ),
    ));
    assert_eq!(record.state, JobState::Succeeded, "{:?}", record.outcomes);

    let request = |folder: &Path| BatchRequest {
        operation: OperationKind::Convert,
        target: Some(target),
        values: OptionValues::new(),
        output: OutputPolicy::Folder(folder.to_path_buf()),
    };
    let sources = [BatchSource::probe(source)];
    let batch = tempfile::tempdir().unwrap();
    finish(plan_batch(&sources, &request(batch.path()), caps).into_job(tools));
    let packed = tempfile::tempdir().unwrap();
    finish(
        plan_batch(&sources, &request(packed.path()), caps)
            .into_packed_job(tools)
            .unwrap(),
    );
    [
        listing(sheet.path()),
        listing(batch.path()),
        zipped(&packed.path().join("Converted.zip")),
    ]
}

#[test]
fn several_outputs_keep_their_format_names_from_every_caller() {
    let dir = tempfile::tempdir().unwrap();
    let source = comic(dir.path());

    let made = made_everywhere(
        tools(),
        &ToolCapabilities::default(),
        &source,
        FormatId::Png,
        "comic.png",
    );

    for names in made {
        assert_eq!(names, ["comic-001.png", "comic-002.png"]);
    }
}

#[cfg(unix)]
#[test]
fn slide_pictures_are_numbered_after_the_wanted_name() {
    use crate::slides::{fixtures, tests};
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("three.pdf");
    std::fs::write(&pdf, fixtures::pdf_of(3)).unwrap();
    let source = dir.path().join("deck.pptx");
    std::fs::write(&source, fixtures::pptx()).unwrap();
    let tools: &'static ToolRegistry = Box::leak(Box::new(tests::fake_office(&dir, &pdf)));
    crate::thumbnail::set_pdf_pages(&tests::FakePages);
    let caps = tools.rescan();

    let made = made_everywhere(tools, &caps, &source, FormatId::Png, "deck.png");

    for names in made {
        assert_eq!(
            names,
            ["deck-slide1.png", "deck-slide2.png", "deck-slide3.png"]
        );
    }
}

#[test]
fn a_book_takes_unsaved_text_and_the_wanted_name() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.md");
    std::fs::write(&source, "# Saved\n").unwrap();
    let (route, values) = route(&source, OperationKind::Convert, FormatId::Epub);
    let wanted = dir.path().join("picked.epub");
    let mut request = file_job(&source, route, values, &wanted);
    request.draft = Some(("md".into(), "# Unsaved\n".into()));

    let record = finish(job(tools(), request));

    assert_eq!(record.names, ["picked.epub"], "{:?}", record.outcomes);
    let mut book = zip::ZipArchive::new(std::fs::File::open(wanted).unwrap()).unwrap();
    let text: String = (0..book.len())
        .map(|index| {
            let mut member = Vec::new();
            book.by_index(index)
                .unwrap()
                .read_to_end(&mut member)
                .unwrap();
            String::from_utf8_lossy(&member).into_owned()
        })
        .collect();
    assert!(
        text.contains("Unsaved") && !text.contains("Saved"),
        "{text}"
    );
}

#[test]
fn an_unsaved_drawing_is_optimized_from_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.svg");
    std::fs::write(&source, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
    let (route, values) = route(&source, OperationKind::Optimize, FormatId::Svg);
    let wanted = dir.path().join("small.svg");
    let mut request = file_job(&source, route, values, &wanted);
    request.draft = Some((
        "svg".into(),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"7\"/>".into(),
    ));

    let record = finish(job(tools(), request));

    assert!(
        std::fs::read_to_string(wanted)
            .unwrap()
            .contains("width=\"7\""),
        "{:?}",
        record.outcomes
    );
}

#[test]
fn an_e_book_made_by_an_outside_tool_makes_a_batch_heavy() {
    let dir = tempfile::tempdir().unwrap();
    let engines = tempfile::tempdir().unwrap();
    std::fs::write(engines.path().join("ebook-convert"), "").unwrap();
    let (_, caps) = fake_tools(engines.path());
    let class = |name: &str| {
        let source = dir.path().join(name);
        std::fs::write(&source, "# x\n").unwrap();
        let plan = plan_batch(
            &[BatchSource::probe(&source)],
            &BatchRequest {
                operation: OperationKind::Convert,
                target: Some(FormatId::Epub),
                values: OptionValues::new(),
                output: OutputPolicy::Sibling,
            },
            &caps,
        );
        assert_eq!(
            plan.runnable(),
            1,
            "{:?}",
            plan.skipped().collect::<Vec<_>>()
        );
        let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
        let id = queue.enqueue(plan.into_job(tools()), 0);
        queue.get(id).unwrap().class()
    };

    assert_eq!(class("a.mobi"), ConcurrencyClass::HeavyExclusive);
    assert_eq!(class("a.md"), ConcurrencyClass::CpuBounded);
}

#[test]
fn a_pipeline_step_that_would_make_several_files_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let source = comic(dir.path());
    let recipe = PipelineRecipe {
        name: "Pages".into(),
        steps: vec![PipelineStep::Convert {
            target: "png".into(),
            options: Default::default(),
        }],
        ..PipelineRecipe::default()
    };
    let plan = validate_pipeline(
        &recipe,
        &[BatchSource::probe(&source)],
        &ToolCapabilities::default(),
    )
    .unwrap();

    let record = finish(plan.into_job(tools(), None).unwrap());

    let outcomes = format!("{:?}", record.outcomes);
    assert!(
        outcomes.contains("A multi-page result cannot feed a pipeline step"),
        "{outcomes}"
    );
    assert_eq!(listing(dir.path()), ["comic.cbz"]);
}
