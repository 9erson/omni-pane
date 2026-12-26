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
    let markdown = report("a.pdf", "b_v2.pdf", &found, None, ReportFormat::Markdown);
    assert!(markdown.starts_with("# Comparison report\n\n- A: a.pdf\n- B: b\\_v2.pdf\n"));
    assert!(markdown.contains("- 0 added, 0 removed, 1 changed"));
    assert!(markdown.contains("### A page 1 / B page 1\n\n- Changed: \\*beta\\* → \\*zeta\\*\n"));
    let plain = report("a.pdf", "b.pdf", &found, None, ReportFormat::Text);
    assert!(!plain.contains('#') && plain.contains("- Changed: *beta* → *zeta*"));
    assert!(
        report(
            "a",
            "b",
            &TextComparison::default(),
            None,
            ReportFormat::Text
        )
        .contains("No text differences.")
    );
}

/// A white page with a black square at `at`.
fn raster(width: u32, at: Option<(u32, u32)>) -> RgbaImage {
    RgbaImage::from_fn(width, 40, |x, y| {
        let inked =
            at.is_some_and(|(sx, sy)| (sx..sx + 10).contains(&x) && (sy..sy + 10).contains(&y));
        let v = if inked { 0 } else { 255 };
        Rgba([v, v, v, 255])
    })
}

#[test]
fn identical_pages_and_antialiasing_noise_report_no_difference() {
    let a = raster(40, Some((5, 5)));
    let mut b = a.clone();
    assert_eq!(overlay(&a, &b, OverlayStyle::default()).changed, 0.);
    for pixel in b.pixels_mut() {
        pixel.0[0] = pixel.0[0].saturating_sub(20).max(10);
    }
    assert_eq!(overlay(&a, &b, OverlayStyle::default()).changed, 0.);
}

#[test]
fn a_two_pixel_shift_shows_both_sides_in_their_own_colour() {
    let a = raster(40, Some((5, 5)));
    let b = raster(40, Some((7, 5)));
    let drawn = overlay(&a, &b, OverlayStyle::default());
    assert!((drawn.changed - 40. / 1600.).abs() < 1e-6);
    assert_eq!(drawn.image.get_pixel(5, 8).0, [0, 255, 255, 255]);
    assert_eq!(drawn.image.get_pixel(16, 8).0, [255, 0, 0, 255]);
    let shared = drawn.image.get_pixel(10, 8).0;
    assert_eq!((shared[0], shared[1]), (shared[1], shared[2]));
    let faded = overlay(
        &a,
        &b,
        OverlayStyle {
            diffs_only: true,
            ..Default::default()
        },
    );
    assert!(faded.image.get_pixel(10, 8).0[0] > shared[0]);
    let only_a = overlay(
        &a,
        &b,
        OverlayStyle {
            blend: 0.,
            ..Default::default()
        },
    );
    assert_eq!(only_a.image.get_pixel(16, 8).0, [255, 255, 255, 255]);
}

#[test]
fn mismatched_sizes_compare_against_blank_paper() {
    let a = raster(40, None);
    let b = raster(60, Some((45, 5)));
    let drawn = overlay(&a, &b, OverlayStyle::default());
    assert_eq!(drawn.image.dimensions(), (60, 40));
    assert!((drawn.changed - 100. / 2400.).abs() < 1e-6);
}

#[test]
fn reports_summarise_visual_differences_by_page() {
    let same = compare_text(&[page(INTRO), page("")], &[page(INTRO), page("")]);
    let text = report("a", "b", &same, Some(&[0., 0.0312]), ReportFormat::Markdown);
    assert!(text.contains("No text differences."));
    assert!(
        text.contains("## Visual differences\n\n- A page 2 / B page 2: 3.12% of pixels differ\n"),
        "{text}"
    );
    assert!(!text.contains("A page 1"));
    assert!(
        report("a", "b", &same, Some(&[0., 0.]), ReportFormat::Text)
            .contains("No visual differences.")
    );
    assert_eq!(percent(0.000001), "<0.01%");
}

/// A deterministic pseudo-random lowercase word.
fn random_word(state: &mut u64) -> String {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let len = 3 + (*state >> 33) as usize % 7;
    (0..len)
        .map(|i| (b'a' + ((*state >> (i * 5)) % 26) as u8) as char)
        .collect()
}

/// `count` pseudo-random pages of 30 words each.
fn random_pages(seed: u64, count: usize) -> Vec<PageTextLayout> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            let mut text = String::new();
            for _ in 0..30 {
                text.push_str(&random_word(&mut state));
                text.push(' ');
            }
            page(text.trim_end())
        })
        .collect()
}

#[test]
fn a_page_matches_only_its_copy_among_many_lookalikes() {
    // With hundreds of below-threshold pairs, every page must still pair with
    // its own copy, both here and in the perf fixture's shape.
    let a = random_pages(0x5EED_2026_000B, 60);
    let b = random_pages(0x5EED_2026_000B, 60);
    let found = align_pages(&a, &b);
    assert_eq!(found.len(), 60);
    for (index, pair) in found.iter().enumerate() {
        assert_eq!(pair.a, Some(index), "pair {index}");
        assert_eq!(pair.b, Some(index), "pair {index}");
    }
}

#[test]
fn fingerprint_overlap_matches_a_string_set_reference() {
    // The hashed fingerprints must agree with the original word-set overlap:
    // above the threshold they are equal; below it, the summary bound still
    // holds (it never under-reports a page pair's similarity).
    let pages = random_pages(0x5EED_2026_000F, 60);
    let reference = |page: &PageTextLayout| -> std::collections::HashSet<String> {
        let lower: Vec<String> = words(&page.text)
            .iter()
            .map(|w| w.text.to_lowercase())
            .collect();
        lower
            .windows(2)
            .map(|w| w.join(" "))
            .chain(lower.iter().cloned())
            .collect()
    };
    for first in pages.iter().step_by(7) {
        let fa = Fingerprints::of(first);
        let ra = reference(first);
        for second in pages.iter().step_by(5) {
            let fb = Fingerprints::of(second);
            let rb = reference(second);
            let exact = 2.0 * ra.intersection(&rb).count() as f32 / (ra.len() + rb.len()) as f32;
            let hashed = similarity(&fa, &fb);
            if ra.is_empty() && rb.is_empty() {
                assert_eq!(hashed, SAME_PAGE);
            } else if exact >= SAME_PAGE {
                assert!((hashed - exact).abs() < 1e-6, "{hashed} vs {exact}");
            } else {
                assert!(hashed < SAME_PAGE, "{hashed} vs {exact}");
            }
        }
    }
}

#[test]
fn word_hashes_ignore_case_and_split_on_whitespace() {
    assert_eq!(word_hash("Alpha"), word_hash("alpha"));
    assert_ne!(word_hash("alpha"), word_hash("beta"));
    assert_ne!(word_hash("a"), word_hash("a b"));
}

#[test]
fn wide_comparisons_fill_their_score_matrix_across_threads() {
    // 512 x 512 crosses the parallel-fill threshold; the walk must land on
    // the same diagonal the single-threaded path produces.
    let a = random_pages(0x5EED_2026_0011, 512);
    let b = random_pages(0x5EED_2026_0011, 512);
    let found = align_pages(&a, &b);
    assert_eq!(found.len(), 512);
    for (index, pair) in found.iter().enumerate() {
        assert_eq!((pair.a, pair.b), (Some(index), Some(index)), "pair {index}");
    }
}
