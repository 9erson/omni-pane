use std::io::Read as _;

use super::*;
use crate::convert::Secret;
use crate::jobs::{Job, JobItemOutcome, JobQueue};
use crate::presets::{self, PresetLibrary};

fn recipe(steps: Vec<PipelineStep>) -> PipelineRecipe {
    PipelineRecipe {
        name: "Bundle".into(),
        steps,
        ..PipelineRecipe::default()
    }
}

fn convert(target: &str) -> PipelineStep {
    PipelineStep::Convert {
        target: target.into(),
        options: BTreeMap::new(),
    }
}

fn resize(side: u32) -> PipelineStep {
    PipelineStep::Resize {
        width: side,
        height: side,
    }
}

fn png(path: &Path) -> PathBuf {
    image::RgbaImage::from_pixel(200, 100, image::Rgba([10, 20, 30, 255]))
        .save(path)
        .unwrap();
    path.to_path_buf()
}

fn sources(paths: &[PathBuf]) -> Vec<BatchSource> {
    paths.iter().map(|p| BatchSource::probe(p)).collect()
}

fn plan(steps: Vec<PipelineStep>, paths: &[PathBuf]) -> Result<PipelinePlan, String> {
    validate_pipeline(
        &recipe(steps),
        &sources(paths),
        &ToolCapabilities::default(),
    )
}

fn run(job: Job) -> Vec<JobItemOutcome> {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    for run in queue.start_ready(0) {
        let report = run.run();
        queue.finish(id, report, 0);
    }
    queue.get(id).unwrap().outcomes().to_vec()
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn preflight_rejects_bad_chains_before_anything_runs() {
    let dir = tempfile::tempdir().unwrap();
    let image = png(&dir.path().join("a.png"));
    let text = dir.path().join("a.md");
    std::fs::write(&text, "# Title\n").unwrap();
    let one = std::slice::from_ref(&image);

    assert!(plan(vec![], one).unwrap_err().contains("at least one step"));
    // Only PDF steps may follow a merge.
    let error = plan(vec![PipelineStep::MergePdf, resize(10)], one).unwrap_err();
    assert!(error.contains("Step 2: PDF cannot be resized"), "{error}");
    let error = plan(
        vec![PipelineStep::Zip { encrypt: false }, PipelineStep::MergePdf],
        one,
    )
    .unwrap_err();
    assert!(error.contains("must be the last step"), "{error}");
    let error = plan(
        vec![convert("html"), resize(10)],
        std::slice::from_ref(&text),
    )
    .unwrap_err();
    assert!(error.contains("Step 2 cannot follow step 1"), "{error}");
    let error = plan(vec![resize(10)], std::slice::from_ref(&text)).unwrap_err();
    assert!(error.contains("cannot be resized"), "{error}");

    // A file the first step cannot take is left out, not an invalid chain.
    let mixed = plan(vec![resize(10)], &[image, text]).unwrap();
    assert_eq!((mixed.runnable(), mixed.skipped().count()), (1, 1));
    assert_eq!(listing(dir.path()), ["a.md", "a.png"]);
}

#[test]
fn preflight_names_the_missing_tier_three_engine() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("a.mkv");
    std::fs::write(&clip, b"x").unwrap();
    let error = plan(vec![convert("mp4")], &[clip]).unwrap_err();
    assert!(error.contains("FFmpeg"), "{error}");
}

#[test]
fn linear_chain_publishes_only_the_composed_result() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [
        png(&dir.path().join("a.png")),
        png(&dir.path().join("b.png")),
    ];
    std::fs::write(dir.path().join("a.webp"), b"mine").unwrap();
    let steps = vec![
        resize(100),
        PipelineStep::Watermark {
            text: "Omni".into(),
            corner: Corner::default(),
        },
        convert("webp"),
        PipelineStep::StripMetadata,
    ];
    let plan = plan(steps, &paths).unwrap();
    assert!(!plan.needs_password());
    let outcomes = run(plan.into_job(crate::tools::registry(), None).unwrap());
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");

    assert_eq!(
        listing(dir.path()),
        ["a-1.webp", "a.png", "a.webp", "b.png", "b.webp"]
    );
    assert_eq!(std::fs::read(dir.path().join("a.webp")).unwrap(), b"mine");
    let out = image::open(dir.path().join("b.webp")).unwrap().to_rgba8();
    assert_eq!(out.dimensions(), (100, 50));
    // The watermark sits bottom right; the opposite corner is untouched.
    assert_eq!(out.get_pixel(1, 1).0, [10, 20, 30, 255]);
    assert!(
        out.enumerate_pixels()
            .any(|(x, y, p)| { x > 50 && y > 25 && p.0 != [10, 20, 30, 255] })
    );
}

#[test]
fn zip_fan_in_keeps_order_and_reports_failures_alone() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("b.png");
    std::fs::write(&broken, b"not a png").unwrap();
    let paths = [
        png(&dir.path().join("c.png")),
        broken,
        png(&dir.path().join("a.png")),
    ];
    let plan = plan(
        vec![convert("jpg"), PipelineStep::Zip { encrypt: false }],
        &paths,
    )
    .unwrap();
    let outcomes = run(plan.into_job(crate::tools::registry(), None).unwrap());
    let failed = outcomes
        .iter()
        .filter(|o| matches!(o, JobItemOutcome::Failed { .. }))
        .count();
    assert_eq!((outcomes.len(), failed), (2, 1), "{outcomes:?}");
    assert_eq!(
        listing(dir.path()),
        ["Bundle.zip", "a.png", "b.png", "c.png"]
    );
    let zip =
        zip::ZipArchive::new(std::fs::File::open(dir.path().join("Bundle.zip")).unwrap()).unwrap();
    let names: Vec<_> = (0..zip.len())
        .map(|i| zip.name_for_index(i).unwrap())
        .collect();
    assert_eq!(names, ["c.jpg", "a.jpg"]);
}

#[test]
fn encrypted_zip_needs_a_password_that_is_never_saved() {
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("note.bin");
    std::fs::write(&note, b"secret contents").unwrap();
    let steps = vec![PipelineStep::Zip { encrypt: true }];
    let planned = plan(steps.clone(), std::slice::from_ref(&note)).unwrap();
    assert!(planned.needs_password());
    assert!(
        planned
            .clone()
            .into_job(crate::tools::registry(), None)
            .is_err()
    );
    let job = planned
        .into_job(crate::tools::registry(), Some(Secret::from("hunter2")))
        .unwrap();
    run(job);

    let file = std::fs::File::open(dir.path().join("Bundle.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    assert!(zip.by_index(0).is_err());
    let mut text = String::new();
    zip.by_index_decrypt(0, b"hunter2")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "secret contents");

    let toml = dir.path().join("presets.toml");
    presets::add_recipe(&toml, recipe(steps)).unwrap();
    let saved = std::fs::read_to_string(toml).unwrap();
    assert!(saved.contains("encrypt = true") && !saved.contains("hunter2"));
}

#[test]
fn merge_fan_in_makes_one_pdf_from_images_and_pdfs() {
    let dir = tempfile::tempdir().unwrap();
    let first = png(&dir.path().join("1.png"));
    let one = plan(vec![PipelineStep::MergePdf], std::slice::from_ref(&first)).unwrap();
    run(one.into_job(crate::tools::registry(), None).unwrap());
    let pdf = dir.path().join("Bundle.pdf");
    let jpeg = dir.path().join("2.jpg");
    image::RgbImage::from_pixel(30, 40, image::Rgb([200, 0, 0]))
        .save(&jpeg)
        .unwrap();

    let all = plan(vec![PipelineStep::MergePdf], &[pdf, jpeg, first]).unwrap();
    run(all.into_job(crate::tools::registry(), None).unwrap());
    let merged = lopdf::Document::load(dir.path().join("Bundle-1.pdf")).unwrap();
    let widths: Vec<i64> = merged
        .get_pages()
        .into_values()
        .map(|page| {
            let page = merged.get_dictionary(page).unwrap();
            page.get(b"MediaBox").unwrap().as_array().unwrap()[2]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert_eq!(widths, [200, 30, 200]);
}

#[test]
fn a_cancelled_chain_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [png(&dir.path().join("a.png"))];
    let plan = plan(vec![resize(50), convert("jpg")], &paths).unwrap();
    let job = plan.into_job(crate::tools::registry(), None).unwrap();
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    let runs = queue.start_ready(0);
    queue.cancel(id, 0);
    for run in runs {
        let report = run.run();
        queue.finish(id, report, 0);
    }
    assert_eq!(listing(dir.path()), ["a.png"]);
}

#[test]
fn recipes_round_trip_beside_presets_and_can_be_managed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presets.toml");
    let mut saved = recipe(vec![
        resize(64),
        PipelineStep::Watermark {
            text: "x".into(),
            corner: Corner::TopLeft,
        },
        PipelineStep::Convert {
            target: "webp".into(),
            options: [
                ("quality".to_owned(), toml::Value::Integer(70)),
                ("password".to_owned(), toml::Value::String("nope".into())),
            ]
            .into(),
        },
        PipelineStep::Zip { encrypt: false },
    ]);
    saved.naming.suffix = Some("-web".into());
    let id = presets::add_recipe(&path, saved.clone()).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("nope"));
    assert!(presets::add_recipe(&path, saved.clone()).is_err());

    let library = PresetLibrary::load(&path);
    assert_eq!(library.error, None);
    let loaded = library.recipes.iter().find(|r| r.id == id).unwrap();
    assert_eq!(loaded.steps.len(), 4);
    assert_eq!(loaded.naming, saved.naming);

    presets::rename(&path, &id, "Renamed").unwrap();
    let copy = presets::duplicate(&path, &id).unwrap();
    presets::delete(&path, &id).unwrap();
    presets::delete(&path, "builtin-recipe-images-pdf").unwrap();
    let names: Vec<_> = PresetLibrary::load(&path)
        .recipes
        .into_iter()
        .map(|r| (r.id, r.name))
        .collect();
    assert_eq!(
        names,
        [
            (copy, "Renamed copy".to_owned()),
            (
                "builtin-recipe-web-zip".to_owned(),
                "Web Photos ZIP".to_owned()
            ),
        ]
    );
}

#[test]
fn applicability_follows_the_first_step() {
    let recipes = builtin_recipes();
    let takes = |index: usize, name: &str| recipes[index].accepts_path(Path::new(name));
    assert!(takes(0, "a.png") && takes(1, "a.jpg"));
    assert!(!takes(0, "a.md") && !takes(1, "a.pdf"));
    assert!(recipe(vec![PipelineStep::Zip { encrypt: false }]).accepts_path(Path::new("a.xyz")));
}

#[test]
fn a_target_sharing_an_extension_keeps_its_identity() {
    for format in FormatId::ALL {
        assert_eq!(target_named(&target_key(*format)), Some(*format));
    }
}

#[test]
fn animation_is_tracked_from_step_to_step() {
    let dir = tempfile::tempdir().unwrap();
    let gif = dir.path().join("a.gif");
    let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
    for shade in [0, 200] {
        encoder
            .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                8,
                8,
                image::Rgba([shade, shade, shade, 255]),
            )))
            .unwrap();
    }
    drop(encoder);
    let flattened = |steps| {
        plan(steps, std::slice::from_ref(&gif))
            .unwrap()
            .notes
            .iter()
            .any(|note| note.title == "Animation will be flattened")
    };
    let mark = || PipelineStep::Watermark {
        text: "draft".into(),
        corner: Corner::default(),
    };
    assert!(!flattened(vec![resize(4)]));
    assert!(!flattened(vec![convert("webp")]));
    assert!(flattened(vec![convert("webp"), mark()]));
    assert!(flattened(vec![resize(4), mark()]));
}
