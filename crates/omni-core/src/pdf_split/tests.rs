use super::*;
use crate::jobs::JobQueue;
use crate::pdf_assembly::tests::{document, markers};

fn plan(source: &[u8], mode: SplitMode) -> (Vec<Part>, Option<String>) {
    plan_parts(&Source::load(source).unwrap(), &mode, "doc", &|| Ok(())).unwrap()
}

fn pages(parts: &[Part]) -> Vec<Vec<usize>> {
    parts.iter().map(|p| p.pages.clone()).collect()
}

fn names(parts: &[Part]) -> Vec<&str> {
    parts.iter().map(|p| p.name.as_str()).collect()
}

#[test]
fn ranges_split_or_merge_and_may_overlap() {
    let source = document(6, 0, &[]);
    let mode = |merge| SplitMode::Ranges {
        ranges: "1-2, 5, 2-3".into(),
        merge,
    };
    let (parts, _) = plan(&source, mode(false));
    assert_eq!(pages(&parts), [vec![0, 1], vec![4], vec![1, 2]]);
    assert_eq!(
        names(&parts),
        ["doc-pages-1-2.pdf", "doc-pages-5.pdf", "doc-pages-2-3.pdf"]
    );
    let (parts, _) = plan(&source, mode(true));
    assert_eq!(pages(&parts), [vec![0, 1, 4, 1, 2]]);
    for bad in ["", "0", "7", "3-2", "1,,2"] {
        assert!(parse_ranges(bad, 6).is_err(), "{bad}");
    }
}

#[test]
fn fixed_and_burst_cover_every_page_past_the_old_cap() {
    let source = document(120, 0, &[]);
    let (parts, _) = plan(&source, SplitMode::Every(50));
    assert_eq!(
        parts.iter().map(|p| p.pages.len()).collect::<Vec<_>>(),
        [50, 50, 20]
    );
    let (parts, _) = plan(&source, SplitMode::Burst);
    assert_eq!(parts.len(), 120);
    assert_eq!(parts[0].name, "doc-page-001.pdf");
}

#[test]
fn size_split_keeps_multi_page_chunks_under_budget_and_reports_oversized() {
    let bytes = document(6, 3000, &[]);
    let (parts, notice) = plan(&bytes, SplitMode::MaxBytes(8_000));
    assert!(notice.is_none());
    assert!(parts.len() > 1 && parts.iter().any(|p| p.pages.len() > 1));
    let source = Source::load(&bytes).unwrap();
    for part in &parts {
        assert!(build(&source, &part.pages).unwrap().len() <= 8_000);
    }
    assert_eq!(pages(&parts).concat(), [0, 1, 2, 3, 4, 5]);
    let (parts, notice) = plan(&bytes, SplitMode::MaxBytes(1_024));
    assert_eq!(parts.len(), 6);
    assert!(notice.unwrap().starts_with("Page 1, 2, 3, 4, 5, 6 alone"));
    assert_eq!(parse_size("2 MB"), Ok(2 * 1024 * 1024));
    assert_eq!(parse_size("500kb"), Ok(500 * 1024));
    assert!(parse_size("0").is_err());
}

#[test]
fn bookmarks_name_safe_files_and_explain_their_absence() {
    let bytes = document(5, 0, &[("Intro/One", 1), ("Intro/One", 3)]);
    let (parts, _) = plan(&bytes, SplitMode::Bookmarks);
    assert_eq!(
        names(&parts),
        ["doc-front.pdf", "Intro_One.pdf", "Intro_One.pdf"]
    );
    assert_eq!(pages(&parts), [vec![0], vec![1, 2], vec![3, 4]]);
    // Two chapters starting on one page make one file, not two copies.
    let shared = document(3, 0, &[("A", 0), ("B", 1), ("C", 1)]);
    let (parts, _) = plan(&shared, SplitMode::Bookmarks);
    assert_eq!(names(&parts), ["A.pdf", "B.pdf"]);
    assert_eq!(pages(&parts), [vec![0], vec![1, 2]]);
    let none = Source::load(&document(2, 0, &[])).unwrap();
    let error = plan_parts(&none, &SplitMode::Bookmarks, "doc", &|| Ok(())).unwrap_err();
    assert_eq!(error, NO_BOOKMARKS);
}

fn execute(job: Job, cancel: bool) -> Vec<String> {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    let run = queue.start_ready(0).pop().unwrap();
    if cancel {
        queue.cancel(id, 0);
    }
    let report = run.run();
    queue.finish(id, report, 0);
    let mut files = Vec::new();
    for outcome in queue.get(id).unwrap().outcomes() {
        if let JobItemOutcome::Written { output, .. } = outcome {
            files.push(output.to_string_lossy().into_owned());
        }
    }
    files
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn jobs_publish_into_new_folders_without_clobbering_or_partial_output() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.pdf");
    fs::write(&path, document(3, 0, &[("A", 0), ("A", 2)])).unwrap();
    fs::create_dir(dir.path().join("doc-split")).unwrap();
    let split = |mode, folder| job(path.clone(), file_stamp(&path), SplitPlan { mode, folder });

    assert_eq!(execute(split(SplitMode::Bookmarks, true), false).len(), 2);
    assert_eq!(
        listing(&dir.path().join("doc-split-1")),
        ["A-1.pdf", "A.pdf"]
    );
    assert_eq!(
        markers(&fs::read(dir.path().join("doc-split-1/A.pdf")).unwrap()),
        ["P1", "P2"]
    );
    assert!(listing(&dir.path().join("doc-split")).is_empty());

    fs::write(dir.path().join("doc-page-1.pdf"), b"mine").unwrap();
    assert_eq!(execute(split(SplitMode::Burst, false), false).len(), 3);
    assert_eq!(
        fs::read(dir.path().join("doc-page-1.pdf")).unwrap(),
        b"mine"
    );
    let before = listing(dir.path());
    assert!(before.contains(&"doc-page-1-1.pdf".to_owned()));

    assert!(execute(split(SplitMode::Burst, false), true).is_empty());
    let stale = split(SplitMode::Burst, true);
    fs::write(&path, document(4, 0, &[])).unwrap();
    assert!(execute(stale, false).is_empty());
    assert_eq!(listing(dir.path()), before);
}
