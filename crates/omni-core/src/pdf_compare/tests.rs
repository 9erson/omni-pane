use super::*;
use crate::pdf_selection::CharBox;

/// One line per `\n`, ten points of width per byte.
fn page(text: &str) -> PageTextLayout {
    let (mut line, mut column) = (0, 0);
    let chars = text
        .char_indices()
        .map(|(index, c)| {
            let rect = SelectionRect::new(column as f32 * 0.01, line as f32 * 0.1, 0.01, 0.05);
            let this = CharBox { index, rect, line };
            column += 1;
            if c == '\n' {
                (line, column) = (line + 1, 0);
            }
            this
        })
        .collect();
    PageTextLayout {
        text: text.to_owned(),
        chars,
    }
}

const INTRO: &str = "This agreement is made between the buyer and the seller";
const PRICE: &str = "The price is ten thousand dollars payable on delivery";
const TERM: &str = "Either party may end the term with thirty days notice";
const EXTRA: &str = "Confidential schedule listing every licensed patent number";

#[test]
fn an_inserted_page_does_not_cascade() {
    let a = [page(INTRO), page(PRICE), page(TERM)];
    let b = [page(INTRO), page(EXTRA), page(PRICE), page(TERM)];
    let found = compare_text(&a, &b);
    assert_eq!(found.changes.len(), 1);
    let change = &found.changes[0];
    assert!(change.whole_page);
    assert_eq!(
        (change.kind, change.page_a, change.page_b),
        (ChangeKind::Added, None, Some(1))
    );
    assert_eq!(change.after, EXTRA);
    assert_eq!(
        found.pairs[2],
        PagePair {
            a: Some(1),
            b: Some(2)
        }
    );
}

#[test]
fn a_removed_page_is_reported_once() {
    let a = [page(INTRO), page(PRICE), page(TERM)];
    let b = [page(INTRO), page(TERM)];
    let found = compare_text(&a, &b);
    assert_eq!(found.counts(), (0, 1, 0));
    assert_eq!(found.changes[0].page_a, Some(1));
}

#[test]
fn word_edits_carry_rects_on_both_sides() {
    let a = [page("The price is ten dollars\ndue today")];
    let b = [page("The price is twelve dollars\ndue today at noon")];
    let found = compare_text(&a, &b);
    assert_eq!(found.counts(), (1, 0, 1));
    let replaced = &found.changes[0];
    assert_eq!(
        (replaced.before.as_str(), replaced.after.as_str()),
        ("ten", "twelve")
    );
    assert_eq!(replaced.rects_a.len(), 1);
    assert!((replaced.rects_a[0].x - 0.13).abs() < 1e-4);
    assert!((replaced.rects_b[0].w - 0.06).abs() < 1e-4);
    let added = &found.changes[1];
    assert_eq!(added.after, "at noon");
    assert!(added.rects_a.is_empty());
    assert!((added.rects_b[0].y - 0.1).abs() < 1e-4);
}

#[test]
fn a_rewritten_page_is_changed_not_swapped() {
    let a = [page(INTRO), page(PRICE), page(TERM)];
    let b = [page(INTRO), page(EXTRA), page(TERM)];
    let found = compare_text(&a, &b);
    assert!(found.changes.iter().all(|c| !c.whole_page && c.pair == 1));
}

#[test]
fn identical_and_textless_documents_report_nothing() {
    let a = [page(INTRO), page("")];
    assert_eq!(compare_text(&a, &a).changes, Vec::new());
    assert_eq!(
        align_pages(&[page(""), page("")], &[page(""), page(""), page("")]).len(),
        3
    );
}

#[test]
fn reports_list_changes_by_page() {
    let a = [page("alpha *beta* gamma delta")];
    let b = [page("alpha *zeta* gamma delta")];
    let found = compare_text(&a, &b);
    let markdown = report("a.pdf", "b_v2.pdf", &found, ReportFormat::Markdown);
    assert!(markdown.starts_with("# Comparison report\n\n- A: a.pdf\n- B: b\\_v2.pdf\n"));
    assert!(markdown.contains("- 0 added, 0 removed, 1 changed"));
    assert!(markdown.contains("### A page 1 / B page 1\n\n- Changed: \\*beta\\* → \\*zeta\\*\n"));
    let plain = report("a.pdf", "b.pdf", &found, ReportFormat::Text);
    assert!(!plain.contains('#') && plain.contains("- Changed: *beta* → *zeta*"));
    assert!(
        report("a", "b", &TextComparison::default(), ReportFormat::Text)
            .contains("No text differences.")
    );
}
