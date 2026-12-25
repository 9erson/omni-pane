use super::*;

/// A span whose width follows its length, as a monospaced face would.
pub(crate) fn span(text: &str, x: f32, y: f32, size: f32) -> TextSpan {
    let width = text.chars().count() as f32 * size * 0.5;
    TextSpan {
        text: text.into(),
        rect: Rect::new(x, y, x + width, y + size),
        size,
        ..TextSpan::default()
    }
}

fn page(spans: Vec<TextSpan>) -> PageGeometry {
    PageGeometry {
        width: 612.0,
        height: 792.0,
        spans,
        ..PageGeometry::default()
    }
}

fn markdown(page: PageGeometry) -> String {
    to_markdown(&analyze(&[page]).unwrap())
}

const PROSE: &str = "body text that fills most of a column";

#[test]
fn columns_read_left_then_right_under_a_full_width_title() {
    let mut spans = vec![span(
        "A title that runs across the whole width of the page",
        72.0,
        40.0,
        18.0,
    )];
    for i in 0..4 {
        let y = 100.0 + i as f32 * 12.0;
        spans.push(span(&format!("right {i} {PROSE}"), 322.0, y, 10.0));
        spans.push(span(&format!("left {i} {PROSE}"), 60.0, y, 10.0));
    }
    let text = markdown(page(spans));
    assert!(text.starts_with("# A title"), "{text}");
    assert!(
        text.find("left 3").unwrap() < text.find("right 0").unwrap(),
        "{text}"
    );
}

#[test]
fn headings_paragraphs_lists_code_and_links() {
    let mut bold = span("Scope", 72.0, 160.0, 10.0);
    bold.bold = true;
    let mut code = span("fn main() {}", 72.0, 300.0, 10.0);
    code.mono = true;
    let mut spans = vec![
        span("Report", 72.0, 40.0, 24.0),
        span("Summary", 72.0, 80.0, 16.0),
        span("This paragraph wraps onto a sec-", 72.0, 110.0, 10.0),
        span("ond line of body text.", 72.0, 122.0, 10.0),
        bold,
        span("•", 72.0, 190.0, 10.0),
        span("first item", 90.0, 190.0, 10.0),
        span("- nested item", 100.0, 204.0, 10.0),
        span("1. numbered", 72.0, 240.0, 10.0),
        span("See the site", 72.0, 270.0, 10.0),
        code,
    ];
    spans.push(span("# not a heading *or* bold", 72.0, 330.0, 10.0));
    let mut geometry = page(spans);
    geometry.links = vec![(
        Rect::new(70.0, 268.0, 200.0, 282.0),
        "https://example.com/a b".into(),
    )];
    assert_eq!(
        markdown(geometry),
        "# Report\n\n## Summary\n\nThis paragraph wraps onto a second line of body text.\n\n\
         ### Scope\n\n- first item\n    - nested item\n\n1. numbered\n\n\
         [See the site](<https://example.com/a b>)\n\n```\nfn main() {}\n```\n\n\
         \\# not a heading \\*or\\* bold\n"
    );
}

#[test]
fn ruled_and_aligned_tables_become_pipe_tables() {
    let mut spans = Vec::new();
    for (row, cells) in [["Item", "Qty"], ["Nut", "007"]].iter().enumerate() {
        for (col, cell) in cells.iter().enumerate() {
            spans.push(span(
                cell,
                80.0 + col as f32 * 100.0,
                105.0 + row as f32 * 20.0,
                10.0,
            ));
        }
    }
    for (row, cells) in [["Name", "Total"], ["Ann", "12"], ["Bo", "3.50"]]
        .iter()
        .enumerate()
    {
        for (col, cell) in cells.iter().enumerate() {
            spans.push(span(
                cell,
                80.0 + col as f32 * 150.0,
                300.0 + row as f32 * 14.0,
                10.0,
            ));
        }
    }
    let mut geometry = page(spans);
    for y in [100.0, 120.0, 140.0] {
        geometry.rules.push(Rect::new(72.0, y, 272.0, y + 0.5));
    }
    for x in [72.0, 172.0, 272.0] {
        geometry.rules.push(Rect::new(x, 100.0, x + 0.5, 140.0));
    }
    let document = analyze(&[geometry]).unwrap();
    let tables: Vec<_> = document.tables().collect();
    assert_eq!(tables.len(), 2, "{document:?}");
    assert_eq!(tables[0][1], ["Nut", "007"]);
    assert_eq!(tables[1][2], ["Bo", "3.50"]);
    assert!(to_markdown(&document).contains("| Item | Qty |\n| --- | --- |\n| Nut | 007 |"));
}

#[test]
fn a_page_without_text_is_refused() {
    let mut scan = page(Vec::new());
    scan.images.push(Rect::new(0.0, 0.0, 612.0, 792.0));
    assert_eq!(analyze(&[scan]).unwrap_err(), NO_TEXT);
}

#[test]
fn numbers_keep_identifiers_and_csv_defuses_formulas() {
    assert_eq!(as_number("12"), Some(12.0));
    assert_eq!(as_number("-3.5"), Some(-3.5));
    for text in [
        "007",
        "1,200",
        "3.50",
        "1e3",
        "1234567890123456789",
        "NaN",
        "",
    ] {
        assert_eq!(as_number(text), None, "{text}");
    }
    let rows = vec![vec!["007".to_owned(), "=1+1".into(), "-2".into()]];
    assert_eq!(to_csv(&[&rows, &rows]), "007,'=1+1,-2\n\n007,'=1+1,-2\n");
}
