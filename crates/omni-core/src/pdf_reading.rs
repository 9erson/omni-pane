//! Pure PDF reading-ergonomics model (#437): layout modes, logical page
//! labels, personal bookmarks, metrics units and the dark-appearance pixel
//! transform. GPUI-free and pdfium-free; labels and boxes are produced by the
//! omni-pane pdfium worker (same split as [`crate::pdf_links`]).

use crate::pdf_selection::SelectionRect;

/// Page-layout mode over the continuous scroll default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum PdfLayoutMode {
    /// All pages stacked in one scroll track (default).
    #[default]
    Continuous,
    /// Non-continuous: exactly one page in the viewport, paging via scroll.
    SinglePage,
    /// Facing-pages spread, two slots per row.
    TwoPages,
    /// Multi-page overview grid.
    ContactSheet,
}

impl PdfLayoutMode {
    /// Page slots per row for this mode. A lone page renders in one slot.
    pub fn columns(self, page_count: usize) -> usize {
        match self {
            PdfLayoutMode::Continuous | PdfLayoutMode::SinglePage => 1,
            PdfLayoutMode::TwoPages => {
                if page_count > 1 {
                    2
                } else {
                    1
                }
            }
            PdfLayoutMode::ContactSheet => 4,
        }
    }

    /// Human-facing mode name for palette rows and HUD tooltips.
    pub fn label(self) -> &'static str {
        match self {
            PdfLayoutMode::Continuous => "Continuous Scroll",
            PdfLayoutMode::SinglePage => "Single Page",
            PdfLayoutMode::TwoPages => "Two Pages",
            PdfLayoutMode::ContactSheet => "Contact Sheet",
        }
    }
}

/// Logical page labels (#437): one label per page as reported by the pdfium
/// worker (`PdfPage::label()`). An all-decimal sequence equal to the 1-based
/// page number means the document carries no meaningful `/PageLabels` tree,
/// and logical numbering stays off.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PageLabels {
    labels: Vec<String>,
    /// Label (lowercased) -> first page index carrying it. Built once; ties
    /// keep the earliest page, matching how readers resolve duplicate labels.
    by_label: std::collections::HashMap<String, usize>,
}

impl PageLabels {
    /// Build from one worker-supplied label per page. Missing or empty labels
    /// fall back to the decimal page number so `label_for` is always defined.
    pub fn from_labels(labels: Vec<String>) -> Self {
        let mut by_label = std::collections::HashMap::new();
        for (page, label) in labels.iter().enumerate() {
            let key = label.trim().to_ascii_lowercase();
            if !key.is_empty() {
                by_label.entry(key).or_insert(page);
            }
        }
        Self { labels, by_label }
    }

    /// True when at least one label deviates from the decimal page number.
    pub fn is_logical(&self) -> bool {
        self.labels
            .iter()
            .enumerate()
            .any(|(page, label)| label.trim() != (page + 1).to_string())
    }

    /// Display label for a zero-based page; decimal fallback out of range.
    pub fn label_for(&self, page: usize) -> String {
        self.labels
            .get(page)
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| (page + 1).to_string())
    }

    /// Resolve a Go-to-Page entry. A token matching a label
    /// (case-insensitively) goes to the first page carrying it; other digits
    /// are physical page numbers clamped to the ends. `None` means invalid
    /// input (revert the draft).
    pub fn parse_input(&self, text: &str, total_pages: usize) -> Option<usize> {
        if total_pages == 0 {
            return None;
        }
        let token = text.split_whitespace().next()?;
        let labelled = self
            .by_label
            .get(&token.to_ascii_lowercase())
            .copied()
            .filter(|&page| page < total_pages);
        labelled.or_else(|| {
            let page = token.parse::<u64>().ok()?;
            Some((page.max(1) as usize).min(total_pages) - 1)
        })
    }
}

/// One personal bookmark: a page and the user's optional name for it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PdfBookmark {
    pub page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The longest personal bookmark name, in characters.
pub const MAX_BOOKMARK_NAME: usize = 120;

/// Personal bookmarks (#437): the user's own page marks, kept in insertion
/// order and entirely separate from the document's read-only Table of
/// Contents outline.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PdfBookmarks {
    entries: Vec<PdfBookmark>,
}

impl PdfBookmarks {
    /// Restore persisted entries; a page listed twice keeps its first entry.
    pub fn from_entries(entries: Vec<PdfBookmark>) -> Self {
        let mut marks = Self::default();
        for entry in entries {
            if !marks.contains(entry.page) {
                marks.entries.push(entry);
            }
        }
        marks
    }

    /// Add `page` if missing, remove it if present. Returns `true` when the
    /// page is now bookmarked.
    pub fn toggle(&mut self, page: u32) -> bool {
        if self.remove(page) {
            false
        } else {
            self.entries.push(PdfBookmark { page, name: None });
            true
        }
    }

    /// Name the bookmark on `page`. A blank name clears it, so the row
    /// shows the page label again. Returns whether anything changed.
    pub fn rename(&mut self, page: u32, name: &str) -> bool {
        let name = name.trim();
        let name: Option<String> =
            (!name.is_empty()).then(|| name.chars().take(MAX_BOOKMARK_NAME).collect());
        match self.entries.iter_mut().find(|entry| entry.page == page) {
            Some(entry) if entry.name != name => {
                entry.name = name;
                true
            }
            _ => false,
        }
    }

    pub fn name(&self, page: u32) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.page == page)
            .and_then(|entry| entry.name.as_deref())
    }

    pub fn contains(&self, page: u32) -> bool {
        self.entries.iter().any(|entry| entry.page == page)
    }

    pub fn remove(&mut self, page: u32) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.page != page);
        self.entries.len() != before
    }

    /// Remap bookmark page indices through `map` (returning `None` drops the
    /// bookmark) and clamp any surviving index past `page_count` into range.
    /// When two entries would land on the same page, the first entry wins.
    pub fn remap(&mut self, page_count: usize, map: impl Fn(u32) -> Option<u32>) {
        if page_count == 0 {
            self.entries.clear();
            return;
        }
        let max_page = (page_count - 1) as u32;
        let mut next = Vec::with_capacity(self.entries.len());
        for mut entry in self.entries.drain(..) {
            let Some(mapped) = map(entry.page) else {
                continue;
            };
            let page = mapped.min(max_page);
            if next
                .iter()
                .any(|existing: &PdfBookmark| existing.page == page)
            {
                continue;
            }
            entry.page = page;
            next.push(entry);
        }
        self.entries = next;
    }

    /// Clamp any out-of-range bookmark into `0..page_count` (dropping all
    /// entries when `page_count == 0`), keeping the first entry on collision.
    pub fn retain_len(&mut self, page_count: usize) {
        self.remap(page_count, Some);
    }

    /// Bookmarks in insertion order (the order the user created them).
    pub fn entries(&self) -> &[PdfBookmark] {
        &self.entries
    }
}

/// PDF Metrics Inspector unit (#437). PDF user space is points (1/72 inch);
/// inches and centimeters are pure display conversions — the underlying file
/// and selection coordinates are never rewritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum MetricsUnit {
    #[default]
    Points,
    Inches,
    Centimeters,
}

impl MetricsUnit {
    /// Next unit in the cycle Points -> Inches -> Centimeters -> Points.
    pub fn cycle(self) -> Self {
        match self {
            MetricsUnit::Points => MetricsUnit::Inches,
            MetricsUnit::Inches => MetricsUnit::Centimeters,
            MetricsUnit::Centimeters => MetricsUnit::Points,
        }
    }

    /// Convert a points measurement into this unit.
    pub fn convert(self, points: f64) -> f64 {
        match self {
            MetricsUnit::Points => points,
            MetricsUnit::Inches => points / 72.0,
            MetricsUnit::Centimeters => points * 2.54 / 72.0,
        }
    }

    /// Unit suffix: `pt`, `in`, `cm`.
    pub fn suffix(self) -> &'static str {
        match self {
            MetricsUnit::Points => "pt",
            MetricsUnit::Inches => "in",
            MetricsUnit::Centimeters => "cm",
        }
    }

    /// One length, e.g. `612 pt` or `8.50 in`.
    pub fn format_length(self, points: f64) -> String {
        match self {
            MetricsUnit::Points => format!("{} {}", round(points, 1), self.suffix()),
            MetricsUnit::Inches => format!("{:.2} {}", self.convert(points), self.suffix()),
            MetricsUnit::Centimeters => format!("{:.2} {}", self.convert(points), self.suffix()),
        }
    }

    /// Width × height pair, e.g. `612 × 792 pt`.
    pub fn format_size(self, w_points: f64, h_points: f64) -> String {
        match self {
            MetricsUnit::Points => format!(
                "{} × {} {}",
                round(w_points, 1),
                round(h_points, 1),
                self.suffix()
            ),
            MetricsUnit::Inches => format!(
                "{:.2} × {:.2} {}",
                self.convert(w_points),
                self.convert(h_points),
                self.suffix()
            ),
            MetricsUnit::Centimeters => format!(
                "{:.2} × {:.2} {}",
                self.convert(w_points),
                self.convert(h_points),
                self.suffix()
            ),
        }
    }

    /// An `[l b r t]` page box, e.g. `18 × 18 → 594 × 774 pt`.
    pub fn format_box(self, l: f64, b: f64, r: f64, t: f64) -> String {
        match self {
            MetricsUnit::Points => format!(
                "{} × {} → {} × {} {}",
                round(l, 1),
                round(b, 1),
                round(r, 1),
                round(t, 1),
                self.suffix()
            ),
            _ => format!(
                "{:.2} × {:.2} → {:.2} × {:.2} {}",
                self.convert(l),
                self.convert(b),
                self.convert(r),
                self.convert(t),
                self.suffix()
            ),
        }
    }

    /// Active-selection measurements from a normalized page-relative rect
    /// plus the page's point dimensions: origin (top-left) and size.
    pub fn format_selection(
        self,
        rect: &SelectionRect,
        page_w_points: f64,
        page_h_points: f64,
    ) -> String {
        let x = f64::from(rect.x) * page_w_points;
        let y = f64::from(rect.y) * page_h_points;
        let w = f64::from(rect.w) * page_w_points;
        let h = f64::from(rect.h) * page_h_points;
        format!(
            "at {}, {} · {}",
            self.format_length(x),
            self.format_length(y),
            self.format_size(w, h)
        )
    }
}

fn round(points: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (points * factor).round() / factor
}

/// Bounding box over per-line selection rectangles, for the metrics
/// inspector's active-selection measurement. Empty input yields `None`.
pub fn selection_bounds(rects: &[crate::pdf_selection::LineRect]) -> Option<SelectionRect> {
    let mut bounds: Option<SelectionRect> = None;
    for line in rects {
        let r = &line.rect;
        bounds = Some(match bounds {
            None => *r,
            Some(b) => SelectionRect {
                x: b.x.min(r.x),
                y: b.y.min(r.y),
                w: (b.x + b.w).max(r.x + r.w) - b.x.min(r.x),
                h: (b.y + b.h).max(r.y + r.h) - b.y.min(r.y),
            },
        });
    }
    bounds
}

/// In-place dark-appearance transform (#437) over a BGRA raster: each color
/// channel is inverted so bright PDF pages render comfortably on dark themes.
/// Alpha is untouched. Purely a display transform — callers rasterize from the
/// unchanged file, so nothing on disk is modified.
pub fn dark_appearance_bgra(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        px[0] = 255 - px[0];
        px[1] = 255 - px[1];
        px[2] = 255 - px[2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_bounds_spans_all_line_rects() {
        use crate::pdf_selection::LineRect;
        assert_eq!(selection_bounds(&[]), None);
        let lines = vec![
            LineRect {
                line: 0,
                rect: SelectionRect::new(0.1, 0.1, 0.3, 0.05),
            },
            LineRect {
                line: 1,
                rect: SelectionRect::new(0.2, 0.2, 0.2, 0.05),
            },
        ];
        let b = selection_bounds(&lines).expect("bounds");
        assert_eq!((b.x, b.y, b.w, b.h), (0.1, 0.1, 0.3, 0.15));
    }

    #[test]
    fn dark_appearance_inverts_rgb_and_keeps_alpha() {
        // White page -> near-black; black text -> near-white.
        let mut buf = vec![255u8, 255, 255, 255, 0, 0, 0, 255];
        dark_appearance_bgra(&mut buf);
        assert_eq!(buf, vec![0, 0, 0, 255, 255, 255, 255, 255]);
        // Mid-gray (128) inverts to 127; trailing partial pixel is untouched.
        let mut tail = vec![128u8, 128, 128, 255, 9];
        dark_appearance_bgra(&mut tail);
        assert_eq!(tail, vec![127, 127, 127, 255, 9]);
        // Applying twice is the identity.
        let mut round_trip = vec![10u8, 200, 30, 255];
        dark_appearance_bgra(&mut round_trip);
        dark_appearance_bgra(&mut round_trip);
        assert_eq!(round_trip, vec![10, 200, 30, 255]);
    }

    #[test]
    fn metrics_unit_cycles_through_three_units() {
        assert_eq!(MetricsUnit::Points.cycle(), MetricsUnit::Inches);
        assert_eq!(MetricsUnit::Inches.cycle(), MetricsUnit::Centimeters);
        assert_eq!(MetricsUnit::Centimeters.cycle(), MetricsUnit::Points);
        assert_eq!(MetricsUnit::default(), MetricsUnit::Points);
    }

    #[test]
    fn metrics_conversions_match_the_worked_examples() {
        // 72 pt is exactly one inch and 2.54 cm.
        assert_eq!(MetricsUnit::Inches.convert(72.0), 1.0);
        assert!((MetricsUnit::Centimeters.convert(72.0) - 2.54).abs() < 1e-9);
        assert_eq!(MetricsUnit::Points.convert(612.0), 612.0);
        // US Letter at 8.5 × 11 inches is 612 × 792 points.
        assert_eq!(MetricsUnit::Inches.convert(612.0), 8.5);
        assert_eq!(MetricsUnit::Inches.convert(792.0), 11.0);
    }

    #[test]
    fn metrics_formatting_carries_the_right_precision_and_suffix() {
        assert_eq!(MetricsUnit::Points.format_length(612.0), "612 pt");
        assert_eq!(MetricsUnit::Points.format_length(612.4), "612.4 pt");
        assert_eq!(MetricsUnit::Inches.format_length(612.0), "8.50 in");
        assert_eq!(MetricsUnit::Centimeters.format_length(72.0), "2.54 cm");
        assert_eq!(
            MetricsUnit::Points.format_size(612.0, 792.0),
            "612 × 792 pt"
        );
        assert_eq!(
            MetricsUnit::Inches.format_size(612.0, 792.0),
            "8.50 × 11.00 in"
        );
        assert_eq!(
            MetricsUnit::Centimeters.format_size(72.0, 144.0),
            "2.54 × 5.08 cm"
        );
        assert_eq!(
            MetricsUnit::Points.format_box(18.0, 18.0, 594.0, 774.0),
            "18 × 18 → 594 × 774 pt"
        );
        assert_eq!(
            MetricsUnit::Inches.format_box(18.0, 18.0, 594.0, 774.0),
            "0.25 × 0.25 → 8.25 × 10.75 in"
        );
    }

    #[test]
    fn selection_measurements_map_normalized_rects_to_page_points() {
        // Half the page, offset a quarter in: at (153, 198), size 306 × 396.
        let rect = SelectionRect::new(0.25, 0.25, 0.5, 0.5);
        assert_eq!(
            MetricsUnit::Points.format_selection(&rect, 612.0, 792.0),
            "at 153 pt, 198 pt · 306 × 396 pt"
        );
        // A 72 × 144 pt page is exactly 2.54 × 5.08 cm.
        let whole = SelectionRect::new(0.0, 0.0, 1.0, 1.0);
        assert_eq!(
            MetricsUnit::Centimeters.format_selection(&whole, 72.0, 144.0),
            "at 0.00 cm, 0.00 cm · 2.54 × 5.08 cm"
        );
    }

    fn pages(marks: &PdfBookmarks) -> Vec<u32> {
        marks.entries().iter().map(|entry| entry.page).collect()
    }

    #[test]
    fn bookmarks_toggle_adds_and_removes_without_duplicates() {
        let mut marks = PdfBookmarks::default();
        assert!(marks.toggle(4));
        assert!(marks.toggle(1));
        assert_eq!(pages(&marks), [4, 1]);
        assert!(!marks.toggle(4));
        assert_eq!(pages(&marks), [1]);
        assert!(!marks.remove(9));
        assert!(marks.remove(1));
        assert!(marks.entries().is_empty());
    }

    #[test]
    fn bookmark_names_trim_clear_and_survive_serialization() {
        let mut marks = PdfBookmarks::default();
        marks.toggle(2);
        assert!(!marks.rename(7, "missing page"));
        assert!(marks.rename(2, "  Appendix  "));
        assert!(!marks.rename(2, "Appendix"));
        assert_eq!(marks.name(2), Some("Appendix"));
        let json = serde_json::to_string(marks.entries()).expect("serialize");
        let back = PdfBookmarks::from_entries(serde_json::from_str(&json).expect("parse"));
        assert_eq!(back, marks);
        assert!(marks.rename(2, "  "));
        assert_eq!(marks.name(2), None);
        marks.rename(2, &"x".repeat(500));
        assert_eq!(marks.name(2).map(str::len), Some(MAX_BOOKMARK_NAME));
    }

    #[test]
    fn restored_bookmarks_drop_duplicate_pages() {
        let entry = |page| PdfBookmark { page, name: None };
        let marks = PdfBookmarks::from_entries(vec![entry(3), entry(1), entry(3)]);
        assert_eq!(pages(&marks), [3, 1]);
    }

    #[test]
    fn decimal_identity_means_no_logical_labels() {
        let plain = PageLabels::from_labels((1..=4).map(|n| n.to_string()).collect());
        assert!(!plain.is_logical());
        assert_eq!(plain.label_for(2), "3");
    }

    #[test]
    fn roman_front_matter_is_logical_and_displayed() {
        // Classic book layout: two roman front-matter pages, then decimal.
        let labels = PageLabels::from_labels(vec![
            "i".into(),
            "ii".into(),
            "1".into(),
            "2".into(),
            "A-1".into(),
        ]);
        assert!(labels.is_logical());
        assert_eq!(labels.label_for(0), "i");
        assert_eq!(labels.label_for(1), "ii");
        assert_eq!(labels.label_for(4), "A-1");
        assert_eq!(
            labels.label_for(9),
            "10",
            "out-of-range falls back to decimal"
        );
    }

    #[test]
    fn parse_input_accepts_decimal_and_logical_labels() {
        let labels = PageLabels::from_labels(vec![
            "Cover".into(),
            "i".into(),
            "ii".into(),
            "1".into(),
            "2".into(),
        ]);
        // Digits name the page labelled that way, not the physical page.
        assert_eq!(labels.parse_input("1", 5), Some(3));
        assert_eq!(labels.parse_input("2 of 5", 5), Some(4));
        // Digits no page is labelled with are physical, clamped to the ends.
        assert_eq!(labels.parse_input("12 of 5", 5), Some(4));
        assert_eq!(labels.parse_input("9999", 5), Some(4));
        assert_eq!(labels.parse_input("0", 5), Some(0));
        // Logical labels match case-insensitively.
        assert_eq!(labels.parse_input("cover", 5), Some(0));
        assert_eq!(labels.parse_input("COVER", 5), Some(0));
        assert_eq!(labels.parse_input("ii", 5), Some(2));
        // "N of M" keeps the leading token, which may itself be a label.
        assert_eq!(labels.parse_input("i of 5", 5), Some(1));
        // Unknown tokens and empty input revert.
        assert_eq!(labels.parse_input("vii", 5), None);
        assert_eq!(labels.parse_input("", 5), None);
        assert_eq!(labels.parse_input("1", 0), None);
        assert_eq!(labels.parse_input("3", 5), Some(2));
    }

    #[test]
    fn empty_and_missing_labels_fall_back_to_decimal() {
        let labels = PageLabels::from_labels(vec![String::new(), " ".into(), "ix".into()]);
        assert!(labels.is_logical(), "any deviation counts");
        assert_eq!(labels.label_for(0), "1");
        assert_eq!(labels.label_for(1), "2");
        assert_eq!(labels.parse_input("2", 3), Some(1));
    }

    #[test]
    fn layout_columns_follow_mode_and_page_count() {
        assert_eq!(PdfLayoutMode::Continuous.columns(0), 1);
        assert_eq!(PdfLayoutMode::SinglePage.columns(12), 1);
        assert_eq!(PdfLayoutMode::TwoPages.columns(1), 1);
        assert_eq!(PdfLayoutMode::TwoPages.columns(2), 2);
        assert_eq!(PdfLayoutMode::ContactSheet.columns(12), 4);
        assert_eq!(PdfLayoutMode::default(), PdfLayoutMode::Continuous);
    }

    #[test]
    fn layout_labels_name_all_four_modes() {
        assert_eq!(PdfLayoutMode::Continuous.label(), "Continuous Scroll");
        assert_eq!(PdfLayoutMode::SinglePage.label(), "Single Page");
        assert_eq!(PdfLayoutMode::TwoPages.label(), "Two Pages");
        assert_eq!(PdfLayoutMode::ContactSheet.label(), "Contact Sheet");
    }

    #[test]
    fn bookmarks_remap_drops_deleted_clamps_out_of_range_and_dedups() {
        let mut marks = PdfBookmarks::from_entries(vec![
            PdfBookmark {
                page: 0,
                name: Some("Cover".into()),
            },
            PdfBookmark {
                page: 1,
                name: Some("Drop".into()),
            },
            PdfBookmark {
                page: 2,
                name: Some("Body".into()),
            },
            PdfBookmark {
                page: 9,
                name: Some("Far".into()),
            },
        ]);
        marks.remap(3, |p| match p {
            1 => None,
            2 => Some(1),
            other => Some(other),
        });
        assert_eq!(
            marks.entries(),
            &[
                PdfBookmark {
                    page: 0,
                    name: Some("Cover".into()),
                },
                PdfBookmark {
                    page: 1,
                    name: Some("Body".into()),
                },
                PdfBookmark {
                    page: 2,
                    name: Some("Far".into()),
                },
            ]
        );
        marks.retain_len(2);
        assert_eq!(marks.entries().len(), 2);
        assert_eq!(marks.name(1), Some("Body"));
        marks.retain_len(0);
        assert!(marks.entries().is_empty());
    }
}
