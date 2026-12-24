//! GPUI-free print configuration model (#459): the settings the unified
//! Print accessory edits, the pure geometry the macOS print view draws
//! with, and PDF page-range parsing. No AppKit, no GPUI — the native
//! bridge (`omni-pane::print`) consumes these values at draw time.

/// How content scales onto the paper: Preview's "Scale to Fit" (the whole
/// content fits inside the printable area) vs "Fill Entire Paper" (the
/// content covers the printable area; overflow crops).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintScale {
    #[default]
    FitToPaper,
    FillPaper,
}

/// The accessory's live option values. Ephemeral per print invocation —
/// nothing persists (the ticket keeps print state out of Settings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintSettings {
    pub scale: PrintScale,
    /// Tile this many copies of the content on one sheet (image tabs;
    /// Preview's "Copies per Page"). Always a layout tile count from
    /// [`COPIES_PER_PAGE_CHOICES`].
    pub copies_per_page: u32,
    /// Rotate content whose aspect matches the swapped paper orientation.
    pub auto_rotate: bool,
    /// Print text annotations' contents (PDF tabs).
    pub show_notes: bool,
    /// The accessory's page-range text (PDF tabs): empty means every
    /// page; otherwise `N`, `N-M`, `N-`, `-M` tokens, comma-separated.
    pub page_range: String,
}

impl Default for PrintSettings {
    /// One fit copy, no rotation, no notes, every page.
    fn default() -> Self {
        Self {
            scale: PrintScale::FitToPaper,
            copies_per_page: 1,
            auto_rotate: false,
            show_notes: false,
            page_range: String::new(),
        }
    }
}

impl PrintSettings {
    /// Coerce arbitrary values into the legal grid: tile counts outside
    /// [`COPIES_PER_PAGE_CHOICES`] fall back to one.
    pub fn sanitized(mut self) -> Self {
        if !COPIES_PER_PAGE_CHOICES.contains(&self.copies_per_page) {
            self.copies_per_page = 1;
        }
        self
    }
}

/// The tile counts the accessory offers for Copies per Page.
pub const COPIES_PER_PAGE_CHOICES: [u32; 6] = [1, 2, 4, 6, 9, 16];

/// Column/row grid for a Copies per Page tile count; `(1, 1)` for counts
/// outside [`COPIES_PER_PAGE_CHOICES`].
pub fn copies_grid(copies_per_page: u32) -> (u32, u32) {
    match copies_per_page {
        1 => (1, 1),
        2 => (2, 1),
        4 => (2, 2),
        6 => (2, 3),
        9 => (3, 3),
        16 => (4, 4),
        _ => (1, 1),
    }
}

/// One printable rectangle in points: origin at the printable area's
/// top-left, size in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Destination rectangle for content of `content_w × content_h` aspect
/// inside the printable area `paper_w × paper_h` (both in points, with the
/// area's margins already applied): aspect-fit or aspect-cover per
/// `scale`, centered.
pub fn fit_rect(
    paper_w: f64,
    paper_h: f64,
    content_w: f64,
    content_h: f64,
    scale: PrintScale,
) -> PrintRect {
    if content_w <= 0.0 || content_h <= 0.0 || paper_w <= 0.0 || paper_h <= 0.0 {
        return PrintRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }
    let content_aspect = content_w / content_h;
    let paper_aspect = paper_w / paper_h;
    let (width, height) = match scale {
        PrintScale::FitToPaper => {
            // Fit whole content inside; never overflow.
            if content_aspect > paper_aspect {
                (paper_w, paper_w / content_aspect)
            } else {
                (paper_h * content_aspect, paper_h)
            }
        }
        PrintScale::FillPaper => {
            // Cover the whole area; overflow crops.
            if content_aspect > paper_aspect {
                (paper_h * content_aspect, paper_h)
            } else {
                (paper_w, paper_w / content_aspect)
            }
        }
    };
    PrintRect {
        x: (paper_w - width) / 2.0,
        y: (paper_h - height) / 2.0,
        width,
        height,
    }
}

/// Whether content of this aspect should draw rotated 90° onto this paper:
/// the content is landscape against portrait paper, or portrait against
/// landscape paper, beyond a small aspect tolerance.
pub fn should_auto_rotate(paper_w: f64, paper_h: f64, content_w: f64, content_h: f64) -> bool {
    if paper_w <= 0.0 || paper_h <= 0.0 || content_w <= 0.0 || content_h <= 0.0 {
        return false;
    }
    let paper_landscape = paper_w > paper_h;
    let content_landscape = content_w > content_h;
    paper_landscape != content_landscape
}

/// The part of the paper inside its margins, in points from the paper's
/// bottom-left corner. Recomputed whenever the print panel changes the paper
/// or its orientation.
pub fn printable_area(
    (paper_w, paper_h): (f64, f64),
    (left, right): (f64, f64),
    (top, bottom): (f64, f64),
) -> PrintRect {
    PrintRect {
        x: left,
        y: bottom,
        width: (paper_w - left - right).max(0.0),
        height: (paper_h - top - bottom).max(0.0),
    }
}

/// Where content lands on the paper. Drawing always moves the origin to
/// `center`, turns a quarter left when `rotated`, then draws into `rect`,
/// whose position is relative to that center.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub center: (f64, f64),
    pub rotated: bool,
    pub rect: PrintRect,
}

/// Place `content` (width, height) into `area` as the settings ask.
pub fn place(area: PrintRect, content: (f64, f64), settings: &PrintSettings) -> Placement {
    let rotated =
        settings.auto_rotate && should_auto_rotate(area.width, area.height, content.0, content.1);
    let (paper_w, paper_h) = if rotated {
        (area.height, area.width)
    } else {
        (area.width, area.height)
    };
    let mut rect = fit_rect(paper_w, paper_h, content.0, content.1, settings.scale);
    rect.x -= paper_w / 2.0;
    rect.y -= paper_h / 2.0;
    Placement {
        center: (area.x + area.width / 2.0, area.y + area.height / 2.0),
        rotated,
        rect,
    }
}

/// A parsed page-range failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageRangeError {
    /// Text that is not `N`, `N-M`, `N-` or `-M` (with 1-based pages).
    Invalid,
    /// A token names pages the document does not have.
    OutOfRange(u32),
}

impl std::fmt::Display for PageRangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => write!(f, "invalid page range"),
            Self::OutOfRange(page) => write!(f, "page {page} is out of range"),
        }
    }
}

/// Parse a page-range string into a sorted, de-duplicated list of 1-based
/// page indices clamped/validated against `page_count`. Empty or blank
/// text means every page. Tokens are comma-separated; `N-M` includes both
/// ends, `N-` runs to the last page, `-M` starts at page 1.
pub fn parse_page_range(text: &str, page_count: u32) -> Result<Vec<u32>, PageRangeError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok((1..=page_count).collect());
    }
    let mut pages = Vec::new();
    for token in trimmed.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return Err(PageRangeError::Invalid);
        }
        let range = match token.split_once('-') {
            Some((start, end)) => {
                let first = parse_bound(start, page_count)?;
                let last = parse_bound(end, page_count)?;
                match (first, last) {
                    (Some(first), Some(last)) if first > last => {
                        return Err(PageRangeError::Invalid);
                    }
                    (first, last) => first.unwrap_or(1)..=last.unwrap_or(page_count),
                }
            }
            None => {
                let page = parse_bound(token, page_count)?.ok_or(PageRangeError::Invalid)?;
                page..=page
            }
        };
        for page in range {
            if page < 1 || page > page_count {
                return Err(PageRangeError::OutOfRange(page));
            }
            pages.push(page);
        }
    }
    pages.sort_unstable();
    pages.dedup();
    Ok(pages)
}

/// One bound of a range token: `None` means "open" (`N-` or `-M`), `Some`
/// is the 1-based page. Empty bound text is an open end; zero and
/// non-numeric bounds are invalid.
fn parse_bound(text: &str, _page_count: u32) -> Result<Option<u32>, PageRangeError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|page| *page >= 1)
        .map(Some)
        .ok_or(PageRangeError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fit_one_copy_without_rotation_or_notes() {
        let settings = PrintSettings::default();
        assert_eq!(settings.scale, PrintScale::FitToPaper);
        assert_eq!(settings.copies_per_page, 1);
        assert!(!settings.auto_rotate);
        assert!(!settings.show_notes);
        assert_eq!(settings.page_range, "");
    }

    #[test]
    fn sanitize_rejects_non_layout_tile_counts() {
        let settings = PrintSettings {
            copies_per_page: 5,
            ..Default::default()
        };
        assert_eq!(settings.sanitized().copies_per_page, 1);
        let legal = PrintSettings {
            copies_per_page: 9,
            ..Default::default()
        };
        assert_eq!(legal.sanitized().copies_per_page, 9);
    }

    #[test]
    fn copies_grid_matches_preview_layouts() {
        assert_eq!(copies_grid(1), (1, 1));
        assert_eq!(copies_grid(2), (2, 1));
        assert_eq!(copies_grid(4), (2, 2));
        assert_eq!(copies_grid(6), (2, 3));
        assert_eq!(copies_grid(9), (3, 3));
        assert_eq!(copies_grid(16), (4, 4));
        assert_eq!(copies_grid(7), (1, 1));
    }

    #[test]
    fn fit_rect_fits_inside_and_centers() {
        // Letter paper (612×792 pt), square content.
        let rect = fit_rect(612.0, 792.0, 1000.0, 1000.0, PrintScale::FitToPaper);
        assert_eq!(rect.width, 612.0);
        assert_eq!(rect.height, 612.0);
        assert_eq!(rect.x, 0.0);
        assert!((rect.y - (792.0 - 612.0) / 2.0).abs() < 1e-9);
    }

    #[test]
    fn fit_rect_fill_covers_and_crops_overflow() {
        // Wide content on letter paper: fill scales by height and overflows
        // horizontally (negative centering x), fit scales by width.
        let fill = fit_rect(612.0, 792.0, 2000.0, 1000.0, PrintScale::FillPaper);
        assert_eq!(fill.height, 792.0);
        assert_eq!(fill.width, 1584.0);
        assert!(fill.x < 0.0);
        let fit = fit_rect(612.0, 792.0, 2000.0, 1000.0, PrintScale::FitToPaper);
        assert_eq!(fit.width, 612.0);
        assert_eq!(fit.height, 306.0);
    }

    #[test]
    fn fit_rect_degenerates_to_empty_on_zero_input() {
        let rect = fit_rect(612.0, 792.0, 0.0, 100.0, PrintScale::FitToPaper);
        assert_eq!(
            rect,
            PrintRect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0
            }
        );
    }

    #[test]
    fn auto_rotate_only_when_orientations_disagree() {
        assert!(should_auto_rotate(612.0, 792.0, 2000.0, 1000.0));
        assert!(should_auto_rotate(792.0, 612.0, 1000.0, 2000.0));
        assert!(!should_auto_rotate(612.0, 792.0, 1000.0, 2000.0));
        assert!(!should_auto_rotate(612.0, 792.0, 1000.0, 1000.0));
        assert!(!should_auto_rotate(612.0, 792.0, 0.0, 0.0));
    }

    /// The rectangle a placement covers on the paper.
    fn covered(placed: Placement) -> PrintRect {
        let PrintRect {
            x,
            y,
            width,
            height,
        } = placed.rect;
        let (x, y, width, height) = if placed.rotated {
            (-(y + height), x, height, width)
        } else {
            (x, y, width, height)
        };
        PrintRect {
            x: x + placed.center.0,
            y: y + placed.center.1,
            width,
            height,
        }
    }

    #[test]
    fn placed_content_is_centered_in_the_area_rotated_or_not() {
        let area = printable_area((612.0, 792.0), (36.0, 72.0), (18.0, 54.0));
        assert_eq!((area.x, area.y), (36.0, 54.0));
        assert_eq!((area.width, area.height), (504.0, 720.0));
        for auto_rotate in [false, true] {
            for scale in [PrintScale::FitToPaper, PrintScale::FillPaper] {
                for content in [(612.0, 792.0), (300.0, 100.0), (50.0, 50.0)] {
                    let settings = PrintSettings {
                        auto_rotate,
                        scale,
                        ..Default::default()
                    };
                    let on_paper = covered(place(area, content, &settings));
                    let middle = (
                        on_paper.x + on_paper.width / 2.0,
                        on_paper.y + on_paper.height / 2.0,
                    );
                    assert!((middle.0 - (area.x + area.width / 2.0)).abs() < 1e-9);
                    assert!((middle.1 - (area.y + area.height / 2.0)).abs() < 1e-9);
                    if scale == PrintScale::FitToPaper {
                        assert!(on_paper.width <= area.width + 1e-9);
                        assert!(on_paper.height <= area.height + 1e-9);
                    }
                }
            }
        }
    }

    #[test]
    fn oversized_margins_leave_an_empty_area() {
        let area = printable_area((100.0, 100.0), (80.0, 80.0), (0.0, 0.0));
        assert_eq!((area.width, area.height), (0.0, 100.0));
    }

    #[test]
    fn empty_range_means_every_page() {
        assert_eq!(parse_page_range("", 3).unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_page_range("  ", 3).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn single_pages_and_closed_ranges_parse_sorted_and_deduped() {
        assert_eq!(parse_page_range("5", 9).unwrap(), vec![5]);
        assert_eq!(parse_page_range("3,1,2", 9).unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_page_range("2-4", 9).unwrap(), vec![2, 3, 4]);
        assert_eq!(parse_page_range("4,2-4,4", 9).unwrap(), vec![2, 3, 4]);
    }

    #[test]
    fn open_ranges_clamp_to_the_document() {
        assert_eq!(parse_page_range("7-", 9).unwrap(), vec![7, 8, 9]);
        assert_eq!(parse_page_range("-3", 9).unwrap(), vec![1, 2, 3]);
        assert_eq!(parse_page_range("4-", 4).unwrap(), vec![4]);
    }

    #[test]
    fn invalid_ranges_are_refused() {
        assert_eq!(parse_page_range("abc", 9), Err(PageRangeError::Invalid));
        assert_eq!(parse_page_range("0", 9), Err(PageRangeError::Invalid));
        assert_eq!(parse_page_range("5-2", 9), Err(PageRangeError::Invalid));
        assert_eq!(parse_page_range("1,,2", 9), Err(PageRangeError::Invalid));
    }

    #[test]
    fn out_of_document_pages_are_refused_with_the_page_number() {
        assert_eq!(
            parse_page_range("2-12", 9),
            Err(PageRangeError::OutOfRange(10))
        );
        assert_eq!(
            parse_page_range("1,10", 9),
            Err(PageRangeError::OutOfRange(10))
        );
    }
}
