use std::path::{Path, PathBuf};

use super::*;
use crate::convert::OptionValue;
use crate::jobs::{JobItemOutcome, JobQueue, JobState, SchedulerPolicy};

fn png(path: &Path) {
    image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

/// Whether the requested values pass the plan's own schema.
fn valid(plan: &BatchPlan, request: &BatchRequest) -> bool {
    let info = SourceInfo::new(FormatId::PlainText);
    let mut values = plan.schema.defaults(&info);
    values.extend(request.values.clone());
    crate::convert::validate_options_for(&plan.schema, &info, &values).is_ok()
}

fn request(operation: OperationKind, target: Option<FormatId>) -> BatchRequest {
    BatchRequest {
        operation,
        target,
        values: OptionValues::new(),
        output: OutputPolicy::Sibling,
    }
}

/// a.png, b.json, c.jpg (corrupt), a folder and a missing file.
fn fixtures(dir: &Path) -> Vec<BatchSource> {
    png(&dir.join("a.png"));
    std::fs::write(dir.join("b.json"), "{}").unwrap();
    std::fs::write(dir.join("c.jpg"), "not a jpeg").unwrap();
    std::fs::create_dir(dir.join("folder")).unwrap();
    ["a.png", "b.json", "c.jpg", "folder", "gone.png"]
        .iter()
        .map(|name| BatchSource::probe(&dir.join(name)))
        .collect()
}

fn run(queue: &mut JobQueue, job: Job) -> crate::jobs::JobId {
    let id = queue.enqueue(job, 0);
    let run = queue.start_ready(0).remove(0);
    let report = run.run();
    queue.finish(id, report, 1);
    id
}

#[test]
fn mixed_selection_plans_each_member_with_a_reason_for_every_skip() {
    let dir = tempfile::tempdir().unwrap();
    let sources = fixtures(dir.path());
    let caps = ToolCapabilities::default();
    let targets: Vec<FormatId> = batch_targets(&sources, OperationKind::Convert, &caps)
        .iter()
        .map(|t| t.target)
        .collect();
    assert!(targets.contains(&FormatId::WebP) && targets.contains(&FormatId::Yaml));

    let plan = plan_batch(
        &sources,
        &request(OperationKind::Convert, Some(FormatId::Jpeg)),
        &caps,
    );
    assert_eq!(plan.runnable(), 1);
    let skipped: Vec<(String, &str)> = plan
        .skipped()
        .map(|(p, why)| (p.file_name().unwrap().to_string_lossy().into_owned(), why))
        .collect();
    assert_eq!(
        skipped,
        [
            ("b.json".into(), "JSON cannot be converted to JPEG"),
            ("c.jpg".into(), "Already JPEG"),
            ("folder".into(), "Folders are not converted"),
            ("gone.png".into(), "File not found"),
        ]
    );
}

#[test]
fn optimize_keeps_each_format_and_merges_the_option_fields() {
    let dir = tempfile::tempdir().unwrap();
    let sources = fixtures(dir.path());
    let plan = plan_batch(
        &sources,
        &request(OperationKind::Optimize, None),
        &ToolCapabilities::default(),
    );
    assert_eq!(plan.runnable(), 3);
    let keys: Vec<_> = plan.schema.fields.iter().map(|f| f.key).collect();
    assert!(keys.contains(&"resize_percent") && keys.contains(&"line_endings"));
    assert!(valid(&plan, &request(OperationKind::Optimize, None)));
    let mut bad = request(OperationKind::Optimize, None);
    bad.values.insert("quality".into(), OptionValue::Int(0));
    let bad_plan = plan_batch(&sources, &bad, &ToolCapabilities::default());
    assert!(!valid(&bad_plan, &bad));
}

#[test]
fn audio_without_ffmpeg_is_skipped_naming_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("song.wav");
    std::fs::write(&song, "RIFF").unwrap();
    let plan = plan_batch(
        &[BatchSource::probe(&song)],
        &request(OperationKind::Convert, Some(FormatId::Mp3)),
        &ToolCapabilities::default(),
    );
    let why: Vec<_> = plan.skipped().map(|(_, why)| why).collect();
    assert_eq!(why, ["Requires FFmpeg (not installed)"]);
}

#[test]
fn applicability_needs_one_runnable_member() {
    let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
    let convert = |names: &[&str]| batch_applicable(&paths(names), OperationKind::Convert);
    assert!(convert(&["/x/a.png", "/x/b.bin"]));
    assert!(!convert(&["/x/a.bin", "/x/b.pdf", "/x/c.icns"]));
    let optimize = |names: &[&str]| batch_applicable(&paths(names), OperationKind::Optimize);
    assert!(optimize(&["/x/a.pdf"]));
    assert!(!optimize(&["/x/a.bin", "/x/b.docx"]));
}

#[test]
fn job_converts_valid_members_isolates_failures_and_retries_only_them() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("good.png"));
    std::fs::write(dir.path().join("broken.png"), "not a png").unwrap();
    png(&dir.path().join("locked.png"));
    let locked = dir.path().join("locked.png");
    let mut perms = std::fs::metadata(&locked).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&locked, perms).unwrap();
    std::fs::write(dir.path().join("good.jpg"), "keep me").unwrap();
    std::fs::write(dir.path().join("note.pdf"), "%PDF").unwrap();
    let sources: Vec<_> = ["good.png", "broken.png", "locked.png", "note.pdf"]
        .iter()
        .map(|n| BatchSource::probe(&dir.path().join(n)))
        .collect();
    let plan = plan_batch(
        &sources,
        &request(OperationKind::Convert, Some(FormatId::Jpeg)),
        &ToolCapabilities::default(),
    );
    let previews: Vec<_> = plan
        .preview_outputs(5)
        .into_iter()
        .map(|(_, out)| out.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(previews, ["good-1.jpg", "broken.jpg", "locked.jpg"]);

    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(1));
    let id = run(&mut queue, plan.into_job(crate::tools::registry()));
    let record = queue.get(id).unwrap();
    assert_eq!(record.state(), JobState::CompletedWithErrors);
    let summary = record.summary();
    assert_eq!(
        (summary.written, summary.skipped, summary.failed),
        (2, 1, 1)
    );
    assert!(dir.path().join("good-1.jpg").exists());
    assert!(dir.path().join("locked.jpg").exists());
    assert_eq!(
        std::fs::read(dir.path().join("good.jpg")).unwrap(),
        b"keep me"
    );

    png(&dir.path().join("broken.png"));
    let retry = queue.retry_failed(id).unwrap();
    let id = run(&mut queue, retry);
    let outcomes = queue.get(id).unwrap().outcomes();
    assert!(
        matches!(outcomes, [JobItemOutcome::Written { output, .. }] if output.ends_with("broken.jpg"))
    );
}

#[test]
fn a_chosen_folder_receives_every_output() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    png(&dir.path().join("a.png"));
    std::fs::write(dir.path().join("b.json"), "{\"a\":1}").unwrap();
    let sources = [
        BatchSource::probe(&dir.path().join("a.png")),
        BatchSource::probe(&dir.path().join("b.json")),
    ];
    let mut optimize = request(OperationKind::Optimize, None);
    optimize.output = OutputPolicy::Folder(out.clone());
    let job = plan_batch(&sources, &optimize, &ToolCapabilities::default())
        .into_job(crate::tools::registry());
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(1));
    let id = run(&mut queue, job);
    assert_eq!(queue.get(id).unwrap().state(), JobState::Succeeded);
    assert!(out.join("a-compressed.png").exists());
    assert!(out.join("b-compressed.json").exists());
}

/// Two compressible PDFs, one locked and one corrupt.
fn pdfs(dir: &Path) -> Vec<BatchSource> {
    use crate::pdf_compress::tests::{document, image_stream, photo};
    let pdf = |side| document(vec![image_stream(side, side, "", photo(side, side))], 144);
    std::fs::write(dir.join("a.pdf"), pdf(600)).unwrap();
    std::fs::write(dir.join("b.pdf"), pdf(1600)).unwrap();
    let locked =
        crate::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&pdf(8), None)
            .unwrap();
    std::fs::write(dir.join("locked.pdf"), locked).unwrap();
    std::fs::write(dir.join("corrupt.pdf"), "%PDF nonsense").unwrap();
    ["a.pdf", "locked.pdf", "corrupt.pdf", "b.pdf"]
        .iter()
        .map(|name| BatchSource::probe(&dir.join(name)))
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn compressing_pdfs_isolates_failures_and_reports_the_savings() {
    let dir = tempfile::tempdir().unwrap();
    let sources = pdfs(dir.path());
    let original = std::fs::read(dir.path().join("a.pdf")).unwrap();
    let job = plan_batch(
        &sources,
        &request(OperationKind::Optimize, None),
        &ToolCapabilities::default(),
    )
    .into_job(crate::tools::registry());
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(1));
    let id = run(&mut queue, job);
    let record = queue.get(id).unwrap();
    assert_eq!(record.title(), "Compress PDFs");
    assert_eq!(record.state(), JobState::CompletedWithErrors);
    let summary = record.summary();
    assert_eq!((summary.written, summary.failed), (2, 2));
    let message = record.message().unwrap();
    assert!(
        message.starts_with("Optimized 2 of 4 files (") && message.contains("% smaller"),
        "{message}"
    );
    // The total survives the failures that sit beside it.
    let headline = record.headline();
    assert!(
        headline.contains("· saved ") && headline.contains("2 failed"),
        "{headline}"
    );
    assert!(dir.path().join("a-compressed.pdf").exists());
    assert!(dir.path().join("b-compressed.pdf").exists());
    assert_eq!(std::fs::read(dir.path().join("a.pdf")).unwrap(), original);
}

#[test]
fn cancelling_a_pdf_batch_publishes_no_partial_output() {
    let dir = tempfile::tempdir().unwrap();
    let sources = pdfs(dir.path());
    let original = std::fs::read(dir.path().join("b.pdf")).unwrap();
    let job = plan_batch(
        &sources,
        &request(OperationKind::Optimize, None),
        &ToolCapabilities::default(),
    )
    .into_job(crate::tools::registry());
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(1));
    let id = queue.enqueue(job, 0);
    let running = queue.start_ready(0).remove(0);
    let first = dir.path().join("a-compressed.pdf");
    let report = std::thread::scope(|scope| {
        let worker = scope.spawn(|| running.run());
        while !first.exists() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        queue.cancel(id, 1);
        worker.join().unwrap()
    });
    queue.finish(id, report, 1);
    assert_eq!(queue.get(id).unwrap().state(), JobState::Cancelled);
    assert_eq!(
        names(dir.path()),
        [
            "a-compressed.pdf",
            "a.pdf",
            "b.pdf",
            "corrupt.pdf",
            "locked.pdf"
        ]
    );
    assert_eq!(std::fs::read(dir.path().join("b.pdf")).unwrap(), original);
}

#[test]
fn a_compression_batch_counts_the_files_that_were_already_optimized() {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("page.png");
    png(&image);
    let layout = crate::images_to_pdf::Layout::from_values(&OptionValues::new());
    let pdf = crate::images_to_pdf::write(&[&image], &layout, &|| false).unwrap();
    // Two files that one pass already shrank as far as it goes.
    let small = crate::pdf_compress::compress(
        &pdf,
        &crate::pdf_compress::Settings::from_values(&OptionValues::new()),
        &mut |_| Ok(()),
    )
    .unwrap()
    .bytes;
    let sources: Vec<BatchSource> = ["a.pdf", "b.pdf"]
        .iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, &small).unwrap();
            BatchSource::probe(&path)
        })
        .collect();
    let plan = plan_batch(
        &sources,
        &request(OperationKind::Optimize, None),
        &ToolCapabilities::default(),
    );

    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = run(&mut queue, plan.into_job(crate::tools::registry()));

    let message = queue.get(id).unwrap().message().unwrap();
    assert!(message.starts_with("Optimized 2 of 2 files ("), "{message}");
    assert!(message.ends_with(" · 2 already optimized"), "{message}");
}
