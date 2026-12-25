use super::*;
use crate::jobs::JobQueue;
use crate::score::{ScoreFormat, detect};

const SCORE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<score-partwise version=\"4.0\">\
<part-list><score-part id=\"P1\"><part-name>Ténor</part-name></score-part></part-list>\
<part id=\"P1\"><measure number=\"1\"/></part></score-partwise>";

#[test]
fn a_package_holds_the_score_it_was_made_from() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hymn.mxl");
    std::fs::write(&path, mxl_package(SCORE).unwrap()).unwrap();
    assert_eq!(detect(&path), Some(ScoreFormat::Mxl));
    assert_eq!(source_of(&path).unwrap(), SCORE);

    let mut zip = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
    let first = zip.by_index(0).unwrap();
    assert_eq!(first.name(), "mimetype");
    assert_eq!(first.compression(), zip::CompressionMethod::Stored);
    drop(first);
    assert!(zip.by_name("META-INF/container.xml").is_ok());
}

fn run(job: crate::jobs::Job) {
    let mut queue = JobQueue::default();
    queue.enqueue(job, 0);
    for started in queue.start_ready(0) {
        started.run();
    }
}

#[test]
fn exports_are_numbered_siblings_of_the_score_or_its_draft() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("hymn.musicxml");
    std::fs::write(&source, SCORE).unwrap();
    std::fs::write(dir.path().join("hymn.mid"), "mine").unwrap();
    let job = |draft| {
        export_job(source.clone(), "mid", "Export", draft, |_, text| {
            Ok(text.as_bytes().to_vec())
        })
    };
    run(job(None));
    run(job(Some("draft".into())));
    let read = |name| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("hymn.mid"), "mine");
    assert_eq!(read("hymn-1.mid"), SCORE);
    assert_eq!(read("hymn-2.mid"), "draft");
    assert_eq!(read("hymn.musicxml"), SCORE);
}

#[test]
fn a_failed_conversion_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("hymn.musicxml");
    std::fs::write(&source, SCORE).unwrap();
    run(export_job(source, "pdf", "Export", None, |_, _| {
        Err("no".into())
    }));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
