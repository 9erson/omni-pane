//! Where pages sit in the Score tab's scroll track, without GPUI. Pages lie
//! in rows of equal height, as in the PDF viewer.

use crate::pdf::{PAGE_GAP_PX, PAGE_SIDE_PAD_PX};
use omni_core::score::MeasureBox;

/// Room kept above a measure that was jumped to.
const REVEAL_MARGIN: f64 = 48.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Track {
    /// The viewport's width and height.
    pub(super) view: (f64, f64),
    /// One page's displayed width and height.
    pub(super) page: (f64, f64),
    pub(super) pages: usize,
    pub(super) columns: usize,
    /// Single Page: the track holds this page alone.
    pub(super) only: Option<usize>,
}

impl Track {
    pub(super) fn rows(&self) -> usize {
        match self.only {
            Some(_) => 1,
            None => self.pages.div_ceil(self.columns),
        }
    }

    /// The pages in `row`.
    pub(super) fn row(&self, row: usize) -> std::ops::Range<usize> {
        let first = self.only.unwrap_or(row * self.columns);
        first..(first + self.columns).min(self.pages)
    }

    pub(super) fn slot_height(&self) -> f64 {
        // A page that fits is centered in a row as tall as the viewport.
        (self.page.1.round().max(24.) + PAGE_GAP_PX).max(self.view.1)
    }

    pub(super) fn column_width(&self) -> f64 {
        (self.view.0 / self.columns as f64).max(self.page.0.round() + PAGE_SIDE_PAD_PX)
    }

    fn page_top(&self, page: usize) -> f64 {
        let row = self.only.map_or(page / self.columns, |_| 0);
        row as f64 * self.slot_height() + (self.slot_height() - self.page.1) / 2.
    }

    /// Where the left top corner of `page` is in the track.
    pub(super) fn page_origin(&self, page: usize) -> (f64, f64) {
        let column = (page % self.columns) as f64;
        let left = column * self.column_width() + (self.column_width() - self.page.0) / 2.;
        (left, self.page_top(page))
    }

    /// Whether a measure is in the viewport scrolled to `(x, y)`: all of it,
    /// or some when it is larger.
    pub(super) fn shows(&self, page: usize, at: &MeasureBox, (x, y): (f64, f64)) -> bool {
        if self.only.is_some_and(|only| only != page) {
            return false;
        }
        let (left, top) = self.page_origin(page);
        let within = |start: f64, length: f64, from: f64, view: f64| {
            let (start, end) = (start - from, start - from + length);
            if length > view {
                start < view && end > 0.
            } else {
                start >= -1. && end <= view + 1.
            }
        };
        let (width, height) = self.page;
        within(left + at.x * width, at.width * width, x, self.view.0)
            && within(top + at.y * height, at.height * height, y, self.view.1)
    }

    /// Keep a scroll position inside the track.
    pub(super) fn clamp(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let width = self.column_width() * self.columns as f64;
        let height = self.slot_height() * self.rows() as f64;
        (
            x.clamp(0., (width - self.view.0).max(0.)),
            y.clamp(0., (height - self.view.1).max(0.)),
        )
    }

    /// The scroll position that shows the top of `page`.
    pub(super) fn reveal_page(&self, page: usize) -> (f64, f64) {
        let column = (page % self.columns) as f64;
        let x = (column + 0.5) * self.column_width() - self.view.0 / 2.;
        let row = self.only.map_or(page / self.columns, |_| 0);
        self.clamp((x, row as f64 * self.slot_height()))
    }

    /// The scroll position that shows a measure near the top, or its whole
    /// page when that fits.
    pub(super) fn reveal_measure(&self, page: usize, at: &MeasureBox) -> (f64, f64) {
        let (x, y) = self.reveal_page(page);
        if self.slot_height() <= self.view.1 && self.column_width() <= self.view.0 {
            return (x, y);
        }
        let (left, top) = self.page_origin(page);
        let center = left + (at.x + at.width / 2.) * self.page.0;
        let top = top + at.y * self.page.1;
        let margin = REVEAL_MARGIN.min(self.view.1 / 4.);
        // The page's own top margin stays in view for its first system.
        let top = if top - margin - y < self.view.1 / 3. {
            y
        } else {
            top - margin
        };
        self.clamp((center - self.view.0 / 2., top))
    }

    /// The page in view when scrolled to `y`, and the height on it, as a
    /// fraction, where the viewport starts.
    pub(super) fn at(&self, y: f64) -> (usize, f64) {
        let page = self.only.unwrap_or_else(|| {
            let slot = self.slot_height();
            // A page counts once it reaches the upper third.
            let probe = y + slot.min(self.view.1.max(1.)) * 0.35;
            let row = ((probe / slot) as usize).min(self.rows().saturating_sub(1));
            row * self.columns
        });
        let top = (y - self.page_top(page)) / self.page.1.max(1.);
        (page, top.max(0.))
    }

    /// Carry a scroll position over from `old`, holding still what was
    /// `anchor` below the viewport's top.
    pub(super) fn carry(&self, old: &Track, (x, y): (f64, f64), anchor: f64) -> (f64, f64) {
        let tall = self.slot_height() / old.slot_height();
        let wide = self.column_width() / old.column_width();
        let middle = old.view.0 / 2.;
        self.clamp((
            (x + middle) * wide - self.view.0 / 2.,
            (y + anchor) * tall - anchor,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn track(columns: usize, page: (f64, f64)) -> Track {
        Track {
            view: (1000., 700.),
            page,
            pages: 5,
            columns,
            only: None,
        }
    }

    fn measure(x: f64, y: f64) -> MeasureBox {
        MeasureBox {
            measure: 0,
            x,
            y,
            width: 0.2,
            height: 0.1,
        }
    }

    #[test]
    fn a_measure_shows_when_it_is_whole_in_the_viewport() {
        let tall = track(1, (1200., 1700.));
        let place = measure(0.4, 0.5);
        let shown = tall.reveal_measure(2, &place);
        assert!(tall.shows(2, &place, shown));
        assert!(!tall.shows(2, &place, (shown.0, shown.1 + 200.)));
        assert!(!tall.shows(1, &place, shown));
        // One wider than the viewport only has to reach into it.
        let wide = MeasureBox {
            width: 0.95,
            ..measure(0., 0.5)
        };
        assert!(tall.shows(2, &wide, shown));
        let single = Track {
            only: Some(2),
            ..track(1, (400., 600.))
        };
        assert!(single.shows(2, &place, (0., 0.)));
        assert!(!single.shows(1, &place, (0., 0.)));
    }

    #[test]
    fn rows_hold_the_pages_of_each_layout() {
        let continuous = track(1, (600., 800.));
        assert_eq!((continuous.rows(), continuous.row(4)), (5, 4..5));
        let spread = track(2, (400., 600.));
        assert_eq!(
            (spread.rows(), spread.row(1), spread.row(2)),
            (3, 2..4, 4..5)
        );
        let single = Track {
            only: Some(3),
            ..continuous
        };
        assert_eq!((single.rows(), single.row(0)), (1, 3..4));
        assert_eq!(single.at(0.).0, 3);
        assert_eq!(single.reveal_page(3), (0., 0.));
    }

    #[test]
    fn a_revealed_page_is_the_page_in_view() {
        for columns in [1, 2] {
            for page in [(600., 800.), (300., 400.), (1500., 2000.)] {
                let track = track(columns, page);
                for page in 0..5 {
                    let (_, y) = track.reveal_page(page);
                    let first = page - page % columns;
                    assert_eq!(track.at(y).0, first, "{columns} {page:?}");
                }
            }
        }
    }

    #[test]
    fn a_revealed_measure_is_inside_the_viewport() {
        for columns in [1, 2] {
            let track = track(columns, (1500., 2000.));
            for page in 0..5 {
                for at in [measure(0.05, 0.05), measure(0.4, 0.5), measure(0.75, 0.85)] {
                    let (x, y) = track.reveal_measure(page, &at);
                    let top = track.page_top(page) + at.y * 2000.;
                    assert!(top >= y && top + 200. <= y + 700., "{page} {at:?}");
                    let column = (page % columns) as f64 * track.column_width();
                    let left = column + (track.column_width() - 1500.) / 2. + at.x * 1500.;
                    assert!(left >= x && left + 300. <= x + 1000., "{page} {at:?}");
                }
            }
        }
        // A page that fits is shown whole.
        let fits = track(1, (400., 600.));
        assert_eq!(
            fits.reveal_measure(2, &measure(0.5, 0.9)),
            fits.reveal_page(2)
        );
    }

    #[test]
    fn scrolling_reports_how_much_of_the_page_is_above() {
        let track = track(1, (600., 1984.));
        assert_eq!(track.slot_height(), 2000.);
        assert_eq!(track.at(0.), (0, 0.));
        let (page, top) = track.at(2008. + 992.);
        assert_eq!((page, top), (1, 0.5));
        assert_eq!(
            track.at(1900.),
            (1, 0.),
            "the next page has the upper third"
        );
    }

    #[test]
    fn zooming_holds_the_anchor() {
        let old = track(1, (984., 1984.));
        let new = Track {
            page: (1968., 3984.),
            ..old
        };
        let (_, y) = new.carry(&old, (0., 3000.), 350.);
        assert_eq!(y, 3350. * 2. - 350.);
        let (x, _) = old.carry(&new, (496., 0.), 0.);
        assert!(x.abs() < 10., "{x}");
    }
}
