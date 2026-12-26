use super::*;
use crate::pdf_assembly::Bookmark;
use crate::pdf_assembly::tests::{document, markers};
use std::fs;

fn input(dir: &Path, name: &str, bytes: &[u8], range: &str) -> MergeInput {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    MergeInput {
        range: range.into(),
        ..MergeInput::new(path)
    }
}

fn targets(entries: &[Bookmark]) -> Vec<(&str, usize)> {
    entries
        .iter()
        .map(|b| (b.title.as_str(), b.page.unwrap()))
        .collect()
}

#[test]
fn merges_ranges_in_order_past_the_old_cap_and_remaps_bookmarks() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = vec![
        input(dir.path(), "a.pdf", &document(3, 0, &[("A2", 1)]), "3, 2"),
        input(dir.path(), "b.pdf", &document(120, 0, &[("B1", 0)]), ""),
        input(dir.path(), "c.pdf", &document(2, 0, &[("C2", 1)]), "1-2"),
    ];
    let plan = MergePlan {
        inputs,
        wrap: false,
        size: None,
    };
    let (bytes, count) = merge(&plan, &|_| Ok(()), &mut Vec::new()).unwrap();
    assert_eq!(count, 124);
    let got = markers(&bytes);
    assert_eq!(got[..3], ["P3", "P2", "P1"]);
    assert_eq!(got[121..], ["P120", "P1", "P2"]);
    let outline = Source::load(&bytes).unwrap().outline();
    assert_eq!(targets(&outline), [("A2", 1), ("B1", 2), ("C2", 123)]);

    let wrapped = MergePlan { wrap: true, ..plan };
    let (bytes, _) = merge(&wrapped, &|_| Ok(()), &mut Vec::new()).unwrap();
    let outline = Source::load(&bytes).unwrap().outline();
    assert_eq!(targets(&outline), [("a", 0), ("b", 2), ("c", 122)]);
    assert_eq!(targets(&outline[2].children), [("C2", 123)]);
}

#[test]
fn refuses_bad_or_changed_inputs_and_normalizes_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let good = input(dir.path(), "a.pdf", &document(2, 0, &[]), "");
    let plan = |other: MergeInput, size| MergePlan {
        inputs: vec![good.clone(), other],
        wrap: false,
        size,
    };
    let corrupt = input(dir.path(), "bad.pdf", b"not a pdf", "");
    let empty = input(dir.path(), "empty.pdf", b"", "");
    let range = input(dir.path(), "r.pdf", &document(1, 0, &[]), "5");
    for bad in [corrupt, empty, range] {
        assert!(merge(&plan(bad, None), &|_| Ok(()), &mut Vec::new()).is_err());
    }
    let stale = input(dir.path(), "s.pdf", &document(1, 0, &[]), "");
    fs::write(&stale.path, document(2, 0, &[])).unwrap();
    let error = merge(&plan(stale, None), &|_| Ok(()), &mut Vec::new()).unwrap_err();
    assert!(error.contains("changed on disk"), "{error}");

    let other = input(dir.path(), "b.pdf", &document(1, 0, &[]), "");
    let (bytes, _) = merge(
        &plan(other, Some(PageSize::A4)),
        &|_| Ok(()),
        &mut Vec::new(),
    )
    .unwrap();
    let doc = lopdf::Document::load_mem(&bytes).unwrap();
    for id in doc.get_pages().into_values() {
        let media = doc.get_dictionary(id).unwrap().get(b"MediaBox").unwrap();
        let height = media.as_array().unwrap()[3].as_float().unwrap();
        assert!((height - 841.89).abs() < 0.01);
    }
}
