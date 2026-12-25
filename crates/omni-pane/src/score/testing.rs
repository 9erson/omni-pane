//! What tests read from a [`ScoreView`].

use super::*;

/// The reading state of an engraved score.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shown {
    /// The page in view, from zero, and how many there are.
    pub(crate) page: (usize, usize),
    pub(crate) measure: Option<usize>,
    pub(crate) marked: Option<usize>,
    pub(crate) scroll: f64,
    pub(crate) scale: f64,
    pub(crate) bitmaps: usize,
    pub(crate) indexed: bool,
    pub(crate) problems_open: bool,
    pub(crate) go_to_error: Option<String>,
    pub(crate) stale: bool,
}

impl ScoreView {
    pub(crate) fn score_for_test(&self) -> Option<&Score> {
        self.score.as_deref()
    }

    pub(crate) fn reload_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload(window, cx);
    }

    pub(crate) fn shown_for_test(&self) -> Shown {
        Shown {
            page: (self.page, self.pages()),
            measure: self.measure,
            marked: self.marked,
            scroll: -f64::from(f32::from(self.scroll.0.borrow().base_handle.offset().y)),
            scale: self.scale(),
            bitmaps: self.rasters.len(),
            indexed: self.pages() > 0 && self.map.is_complete(),
            problems_open: self.problems_open,
            go_to_error: self.go_to_error.clone(),
            stale: self.stale.is_some(),
        }
    }

    /// The rows of the problem list and the measures they lead to.
    pub(crate) fn problems_for_test(&self) -> Vec<(String, Option<usize>)> {
        let rows = self.problems.iter();
        rows.map(|p| (p.label.clone(), p.measure)).collect()
    }

    /// What a click on each row of the problem list runs.
    pub(crate) fn problem_targets_for_test(&self) -> Vec<Option<Command>> {
        let rows = self.problems.iter();
        rows.map(|p| self.problem_target(p)).collect()
    }

    pub(crate) fn menu_for_test(&self) -> Vec<ViewerMenuEntry> {
        self.menu_rows()
    }
}
