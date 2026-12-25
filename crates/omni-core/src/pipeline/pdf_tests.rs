//! The PDF steps (#605).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lopdf::{Document, Object, Stream, dictionary};

use super::*;
use crate::convert::Secret;
use crate::jobs::{Job, JobItemOutcome, JobQueue};
use crate::presets::{self, PresetLibrary};

fn pdf(path: &Path, pages: usize) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let kids: Vec<Object> = (1..=pages)
        .map(|n| {
            let body = format!("BT /F1 12 Tf 40 700 Td (Body {n}) Tj ET");
            let content = doc.add_object(Stream::new(dictionary! {}, body.into_bytes()));
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
                "Contents" => content,
            })
            .into()
        })
        .collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Count" => pages as i64, "Kids" => kids },
        ),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    let info = doc.add_object(dictionary! { "Author" => Object::string_literal("Secret Author") });
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    doc.save(path).unwrap();
    path.to_path_buf()
}

fn recipe(steps: Vec<PipelineStep>) -> PipelineRecipe {
    PipelineRecipe {
        name: "Deliver".into(),
        steps,
        ..PipelineRecipe::default()
    }
}

fn plan(steps: Vec<PipelineStep>, paths: &[PathBuf]) -> Result<PipelinePlan, String> {
    let sources: Vec<_> = paths.iter().map(|p| BatchSource::probe(p)).collect();
    validate_pipeline(&recipe(steps), &sources, &ToolCapabilities::default())
}

fn job(plan: PipelinePlan, password: Option<&str>, flatten: Option<PdfFlattener>) -> Job {
    plan.into_job_with(
        crate::tools::registry(),
        password.map(Secret::from),
        flatten,
    )
    .unwrap()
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

fn watermark() -> PipelineStep {
    PipelineStep::Watermark {
        text: "DRAFT".into(),
        corner: Corner::TopRight,
    }
}

fn numbers(text: &str, bates: bool) -> PipelineStep {
    PipelineStep::PageNumbers {
        text: text.into(),
        at: NumberAt::default(),
        start: 1,
        bates,
    }
}

fn protect() -> PipelineStep {
    PipelineStep::Protect {
        printing: true,
        copying: true,
        annotating: true,
        assembly: true,
        forms: true,
    }
}

fn optimize() -> PipelineStep {
    PipelineStep::Optimize {
        options: BTreeMap::new(),
    }
}

fn split(every: usize) -> PipelineStep {
    PipelineStep::Split {
        ranges: String::new(),
        every,
    }
}

fn page_text(path: &Path, page: u32) -> String {
    Document::load(path).unwrap().extract_text(&[page]).unwrap()
}

#[test]
fn a_chain_publishes_one_document_showing_every_step() {
    let dir = tempfile::tempdir().unwrap();
    let source = pdf(&dir.path().join("deck.pdf"), 2);
    let original = std::fs::read(&source).unwrap();
    let flattened = Arc::new(AtomicUsize::new(0));
    let count = flattened.clone();
    // PDFium belongs to the app; this stands in for it.
    let flatten: PdfFlattener = Arc::new(move |bytes, _| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(bytes.to_vec())
    });
    let steps = vec![
        watermark(),
        numbers("Page {n} of {total}", false),
        PipelineStep::Flatten { print: false },
        PipelineStep::StripMetadata,
        optimize(),
    ];
    let plan = plan(steps, std::slice::from_ref(&source)).unwrap();
    assert!(plan.needs_flattener() && !plan.needs_password());
    let refused = plan.clone().into_job(crate::tools::registry(), None);
    assert!(refused.err().is_some_and(|e| e.contains("Flatten")));
    let outcomes = run(job(plan, None, Some(flatten)));
    assert_eq!(flattened.load(Ordering::Relaxed), 1);
    assert_eq!(
        listing(dir.path()),
        ["deck-processed.pdf", "deck.pdf"],
        "{outcomes:?}"
    );
    assert_eq!(std::fs::read(&source).unwrap(), original);
    let output = dir.path().join("deck-processed.pdf");
    let text = page_text(&output, 2);
    assert!(
        text.contains("Body 2") && text.contains("DRAFT") && text.contains("Page 2 of 2"),
        "{text:?}"
    );
    let written = std::fs::read(&output).unwrap();
    assert!(!written.windows(13).any(|w| w == b"Secret Author"));
}

#[test]
fn protect_asks_for_a_password_and_never_saves_one() {
    let dir = tempfile::tempdir().unwrap();
    let source = pdf(&dir.path().join("a.pdf"), 1);
    let planned = plan(vec![protect()], std::slice::from_ref(&source)).unwrap();
    assert!(planned.needs_password());
    assert!(
        planned
            .clone()
            .into_job(crate::tools::registry(), None)
            .is_err()
    );
    run(job(planned, Some("s3cret-pw"), None));
    let locked = std::fs::read(dir.path().join("a-processed.pdf")).unwrap();
    let opened = crate::pdf_permissions::PermissionPlan::unlock()
        .apply(&locked, Some("s3cret-pw"))
        .unwrap();
    assert_eq!(Document::load_mem(&opened).unwrap().get_pages().len(), 1);

    let file = dir.path().join("presets.toml");
    let mut saved = recipe(vec![protect()]);
    let id = presets::save_recipe(&file, saved.clone()).unwrap();
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(
        written.contains("protect") && !written.contains("password"),
        "{written}"
    );
    // A hand-added credential is not a field any step accepts.
    let tampered = written.replace("step = \"protect\"", "step = \"protect\"\npassword = \"x\"");
    std::fs::write(&file, tampered).unwrap();
    assert!(PresetLibrary::load(&file).error.is_some());
    std::fs::write(&file, written).unwrap();

    // Saving the same id again edits the recipe in place.
    saved.id = id.clone();
    saved.steps = vec![split(2)];
    assert_eq!(presets::save_recipe(&file, saved).unwrap(), id);
    let mine: Vec<_> = PresetLibrary::load(&file)
        .recipes
        .into_iter()
        .filter(|r| !r.builtin)
        .collect();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].steps, vec![split(2)]);
    presets::delete(&file, &id).unwrap();
    assert!(PresetLibrary::load(&file).recipes.iter().all(|r| r.builtin));
}

#[test]
fn preflight_rejects_steps_after_split_or_protect() {
    let dir = tempfile::tempdir().unwrap();
    let source = pdf(&dir.path().join("a.pdf"), 2);
    let one = std::slice::from_ref(&source);
    let error = |steps| plan(steps, one).unwrap_err();
    assert!(error(vec![]).contains("at least one step"));
    assert!(error(vec![split(1), watermark()]).contains("must be the last step"));
    assert!(error(vec![protect(), optimize()]).contains("locks the PDF"));
    assert!(error(vec![protect(), protect()]).contains("only once"));
    assert!(error(vec![PipelineStep::MergePdf, PipelineStep::MergePdf]).contains("only once"));
    let resize = PipelineStep::Resize {
        width: 9,
        height: 9,
    };
    assert!(error(vec![PipelineStep::MergePdf, resize]).contains("Step 2"));
    let text = dir.path().join("a.md");
    std::fs::write(&text, "# T\n").unwrap();
    assert!(
        plan(vec![protect()], &[text])
            .unwrap_err()
            .contains("takes PDFs")
    );
}

#[test]
fn split_writes_every_part_and_merge_can_lead() {
    let dir = tempfile::tempdir().unwrap();
    let a = pdf(&dir.path().join("a.pdf"), 3);
    let outcomes = run(job(
        plan(vec![split(2)], std::slice::from_ref(&a)).unwrap(),
        None,
        None,
    ));
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert_eq!(listing(dir.path()).len(), 3, "{:?}", listing(dir.path()));

    let dir = tempfile::tempdir().unwrap();
    let a = pdf(&dir.path().join("a.pdf"), 1);
    let b = pdf(&dir.path().join("b.pdf"), 2);
    let steps = vec![PipelineStep::MergePdf, numbers("P{n}", false)];
    run(job(plan(steps, &[a, b]).unwrap(), None, None));
    assert_eq!(listing(dir.path()), ["Deliver.pdf", "a.pdf", "b.pdf"]);
    assert!(page_text(&dir.path().join("Deliver.pdf"), 3).contains("P3"));
}

#[test]
fn a_bad_file_fails_alone_and_bates_numbers_run_on() {
    let dir = tempfile::tempdir().unwrap();
    let a = pdf(&dir.path().join("a.pdf"), 2);
    let corrupt = dir.path().join("b.pdf");
    std::fs::write(&corrupt, b"%PDF-1.7 broken").unwrap();
    let locked = dir.path().join("c.pdf");
    let plain = std::fs::read(pdf(&locked, 1)).unwrap();
    let sealed = crate::pdf_permissions::PermissionPlan::new("o".into(), "p".into(), [true; 5])
        .unwrap()
        .apply(&plain, None)
        .unwrap();
    std::fs::write(&locked, sealed).unwrap();
    let d = pdf(&dir.path().join("d.pdf"), 1);
    let planned = plan(vec![numbers("INV-{n:04}", true)], &[a, corrupt, locked, d]).unwrap();
    let outcomes = run(job(planned, None, None));
    let failed = outcomes
        .iter()
        .filter(|o| matches!(o, JobItemOutcome::Failed { .. }))
        .count();
    assert_eq!(failed, 2, "{outcomes:?}");
    assert!(page_text(&dir.path().join("a-processed.pdf"), 2).contains("INV-0002"));
    assert!(page_text(&dir.path().join("d-processed.pdf"), 1).contains("INV-0003"));
}

#[test]
fn cancelling_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let a = pdf(&dir.path().join("a.pdf"), 2);
    let b = pdf(&dir.path().join("b.pdf"), 2);
    let planned = plan(vec![watermark(), split(1)], &[a, b]).unwrap();
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job(planned, None, None), 0);
    let runs = queue.start_ready(0);
    queue.cancel(id, 0);
    for run in runs {
        let report = run.run();
        queue.finish(id, report, 0);
    }
    assert_eq!(listing(dir.path()), ["a.pdf", "b.pdf"]);
}

/// `pdf` with a layer hidden by default, a form and page labels.
fn layered(path: &Path) -> PathBuf {
    pdf(path, 1);
    let mut doc = Document::load(path).unwrap();
    let layer = doc.add_object(dictionary! {
        "Type" => "OCG", "Name" => Object::string_literal("secret"),
    });
    let layers = dictionary! {
        "OCGs" => vec![layer.into()],
        "D" => dictionary! { "OFF" => vec![Object::from(layer)] },
    };
    let catalog = doc.catalog_mut().unwrap();
    catalog.set("OCProperties", layers);
    catalog.set("AcroForm", dictionary! { "Fields" => Vec::<Object>::new() });
    catalog.set("PageLabels", dictionary! {});
    doc.save(path).unwrap();
    path.to_path_buf()
}

fn finished(job: Job) -> String {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    for run in queue.start_ready(0) {
        let report = run.run();
        queue.finish(id, report, 0);
    }
    queue.get(id).unwrap().message().unwrap_or_default().into()
}

#[test]
fn merge_keeps_hidden_layers_hidden_and_names_what_it_drops() {
    let dir = tempfile::tempdir().unwrap();
    let a = layered(&dir.path().join("a.pdf"));
    let b = pdf(&dir.path().join("b.pdf"), 1);
    let planned = plan(vec![PipelineStep::MergePdf], &[a, b]).unwrap();
    let message = finished(job(planned, None, None));
    let merged = Document::load(dir.path().join("Deliver.pdf")).unwrap();
    let layers = merged.catalog().unwrap().get(b"OCProperties").unwrap();
    let config = layers
        .as_dict()
        .unwrap()
        .get(b"D")
        .unwrap()
        .as_dict()
        .unwrap();
    assert_eq!(config.get(b"OFF").unwrap().as_array().unwrap().len(), 1);
    assert!(
        message.contains("not carried over: form fields, page labels"),
        "{message}"
    );
}

#[test]
fn split_reports_what_its_parts_drop() {
    let dir = tempfile::tempdir().unwrap();
    let a = layered(&dir.path().join("a.pdf"));
    let planned = plan(vec![split(1)], std::slice::from_ref(&a)).unwrap();
    let message = finished(job(planned, None, None));
    assert!(
        message.contains("not carried over: form fields, page labels"),
        "{message}"
    );
}
