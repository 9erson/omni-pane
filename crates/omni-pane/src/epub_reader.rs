//! Reader state for the EPUB reading surface (#383): the resolved chapter
//! list from omni-core's seam, the per-tab current-chapter index, and the
//! degraded-content marker. Deliberately GPUI-free so navigation
//! transitions are unit-testable; the toolbar rendering lives in
//! [`crate::large_file`].

use omni_core::pager::{EpubBook, ResolvedChapter, next_chapter, previous_chapter};

/// Content state for the current chapter. `Loading` covers the in-flight
/// background read; `Unavailable` marks a chapter whose file is missing or
/// unextractable and renders an inline notice instead of a blank surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReaderContent {
    Loading,
    Available(String),
    Unavailable,
}

/// Per-tab reader state owned by the reading surface. Navigation moves
/// through the picker's list order and clamps at both ends via the
/// omni-core seam's helpers; a book with no navigable chapters keeps every
/// control disabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReaderState {
    pub(crate) chapters: Vec<ResolvedChapter>,
    members: Vec<String>,
    pub(crate) current: usize,
    pub(crate) content: ReaderContent,
    /// #395: opt-in focused reading mode. Runtime-only and per-tab — never
    /// persisted — so every fresh open lands in the chapter-picker surface.
    pub(crate) focused: bool,
    /// #396: per-book reader preferences (font family, bounded size,
    /// Light/Dark/Sepia reader appearance), validated by the omni-core
    /// model and applied to the chapter body in both modes. Restored from
    /// the book's sidecar on open; changed values save back debounced.
    pub(crate) prefs: omni_core::epub_prefs::ReaderPreferences,
}

impl ReaderState {
    /// Build the reader from a parsed book: the resolved (navigation-backed,
    /// spine-order fallback) chapter list with each entry's archive member
    /// path, starting at the first chapter.
    pub(crate) fn from_book(book: &EpubBook) -> Self {
        let resolved = book.resolved_chapters();
        let members = resolved
            .iter()
            .map(|entry| {
                book.chapters
                    .get(entry.spine_index)
                    .map(|ch| ch.path.clone())
                    .unwrap_or_default()
            })
            .collect();
        Self {
            chapters: resolved,
            members,
            current: 0,
            content: ReaderContent::Loading,
            focused: false,
            prefs: Default::default(),
        }
    }

    /// Hand-built state for tests and degraded books.
    #[cfg(test)]
    pub(crate) fn new(chapters: Vec<ResolvedChapter>, members: Vec<String>) -> Self {
        Self {
            chapters,
            members,
            current: 0,
            content: ReaderContent::Loading,
            focused: false,
            prefs: Default::default(),
        }
    }

    /// #395: flip the focused reading mode. Deliberately touches nothing
    /// else: the current chapter, its content state and any live selection
    /// survive every transition.
    pub(crate) fn toggle_focused(&mut self) {
        self.focused = !self.focused;
    }

    /// False when the book exposes no navigable chapters: the picker and
    /// prev/next disable and the surface shows a notice.
    pub(crate) fn navigable(&self) -> bool {
        !self.chapters.is_empty()
    }

    /// The whole-book export plan (#384): `(title, member)` pairs in the
    /// picker's reading order. `None` when the book has no chapters at all,
    /// which refuses the export before any file is written; chapters whose
    /// member is missing or unextractable stay in the plan and surface as
    /// skipped counts in the completion summary.
    pub(crate) fn export_plan(&self) -> Option<Vec<(String, String)>> {
        if self.chapters.is_empty() {
            return None;
        }
        Some(
            self.chapters
                .iter()
                .enumerate()
                .map(|(index, chapter)| {
                    (
                        chapter.title.clone(),
                        self.members.get(index).cloned().unwrap_or_default(),
                    )
                })
                .collect(),
        )
    }

    pub(crate) fn can_previous(&self) -> bool {
        self.current > 0
    }

    pub(crate) fn can_next(&self) -> bool {
        self.current + 1 < self.chapters.len()
    }

    /// The archive member the current chapter renders from, or `None` when
    /// there is nothing to navigate.
    pub(crate) fn current_member(&self) -> Option<&str> {
        self.members.get(self.current).map(String::as_str)
    }

    /// Jump to a picker entry. Out-of-range picks are ignored.
    pub(crate) fn select(&mut self, index: usize) {
        if index < self.chapters.len() {
            self.current = index;
            self.content = ReaderContent::Loading;
        }
    }

    /// Previous chapter, clamped at the start (no-op already there).
    pub(crate) fn go_previous(&mut self) {
        let target = previous_chapter(self.current, &self.chapters);
        if target != self.current {
            self.select(target);
        }
    }

    /// Next chapter, clamped at the end (no-op already there).
    pub(crate) fn go_next(&mut self) {
        let target = next_chapter(self.current, &self.chapters);
        if target != self.current {
            self.select(target);
        }
    }

    /// Adopt a finished background read for the chapter that was current
    /// when it started. Stale results (the user moved on mid-read) are
    /// dropped so a slow chapter never overwrites the displayed one.
    pub(crate) fn apply_content(&mut self, generation: usize, plain: String) {
        if generation == self.current {
            self.content = ReaderContent::Available(plain);
        }
    }

    /// Mark the current chapter's read as failed (missing or unextractable)
    /// unless a newer selection superseded it.
    pub(crate) fn apply_unavailable(&mut self, generation: usize) {
        if generation == self.current {
            self.content = ReaderContent::Unavailable;
        }
    }

    /// Adopt a finished background read resolved through the omni-core
    /// seam's [`omni_core::pager::chapter_content`] classification.
    pub(crate) fn apply_seam(
        &mut self,
        generation: usize,
        content: omni_core::pager::ChapterContent,
    ) {
        match content {
            omni_core::pager::ChapterContent::Available { plain, .. } => {
                self.apply_content(generation, plain)
            }
            omni_core::pager::ChapterContent::Unavailable => self.apply_unavailable(generation),
        }
    }
}
