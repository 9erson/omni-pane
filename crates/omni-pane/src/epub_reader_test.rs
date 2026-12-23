//! Reader state transitions for the EPUB reading surface (#383): prev/next
//! move through the picker's list order and clamp at both ends, a book with
//! no navigable chapters disables everything, picker picks flag a reload,
//! and stale background results never overwrite the displayed chapter.

use crate::epub_reader::{ReaderContent, ReaderState};
use omni_core::pager::{ResolvedChapter, chapter_content, next_chapter, previous_chapter};

fn resolved(titles: &[&str]) -> Vec<ResolvedChapter> {
    titles
        .iter()
        .enumerate()
        .map(|(spine_index, title)| ResolvedChapter {
            title: (*title).to_owned(),
            spine_index,
        })
        .collect()
}

fn members(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("OEBPS/ch{i}.xhtml")).collect()
}

fn state(titles: &[&str]) -> ReaderState {
    ReaderState::new(resolved(titles), members(titles.len()))
}

#[test]
fn prev_and_next_move_through_picker_order_and_clamp_at_both_ends() {
    let mut reader = state(&["One", "Two", "Three"]);
    assert_eq!(reader.current, 0);
    assert!(reader.can_previous() == false);
    reader.go_previous();
    assert_eq!(reader.current, 0, "previous clamps at the start");
    reader.go_next();
    assert_eq!(reader.current, 1);
    reader.go_next();
    assert_eq!(reader.current, 2);
    assert!(!reader.can_next(), "next disables at the end");
    reader.go_next();
    assert_eq!(reader.current, 2, "next clamps at the end");
    reader.go_previous();
    assert_eq!(reader.current, 1);
}

#[test]
fn transitions_match_the_omni_core_navigation_seam() {
    let resolved = resolved(&["One", "Two", "Three"]);
    for current in 0..resolved.len() {
        let mut reader = ReaderState::new(resolved.clone(), members(resolved.len()));
        reader.current = current;
        reader.go_previous();
        assert_eq!(reader.current, previous_chapter(current, &resolved));
        reader.current = current;
        reader.go_next();
        assert_eq!(reader.current, next_chapter(current, &resolved));
    }
}

#[test]
fn a_book_with_no_navigable_chapters_disables_every_control() {
    let mut reader = ReaderState::new(Vec::new(), Vec::new());
    assert!(!reader.navigable());
    assert!(!reader.can_previous());
    assert!(!reader.can_next());
    assert_eq!(reader.current_member(), None);
    reader.go_previous();
    reader.go_next();
    assert_eq!(reader.current, 0);
    reader.select(3);
    assert_eq!(reader.current, 0);
}

#[test]
fn picker_selection_jumps_and_flags_a_reload() {
    let mut reader = state(&["One", "Two", "Three"]);
    reader.content = ReaderContent::Available("body".to_owned());
    reader.select(2);
    assert_eq!(reader.current, 2);
    assert_eq!(reader.content, ReaderContent::Loading);
    assert_eq!(reader.current_member(), Some("OEBPS/ch2.xhtml"));
    // Out-of-range picks are ignored and never blank the surface.
    reader.content = ReaderContent::Available("body".to_owned());
    reader.select(9);
    assert_eq!(reader.current, 2);
    assert_eq!(reader.content, ReaderContent::Available("body".to_owned()));
}

#[test]
fn stale_chapter_results_never_overwrite_the_displayed_chapter() {
    let mut reader = state(&["One", "Two"]);
    reader.select(1);
    reader.apply_content(1, "second body".to_owned());
    assert_eq!(
        reader.content,
        ReaderContent::Available("second body".to_owned())
    );
    // A result for the chapter the user left is dropped.
    reader.apply_unavailable(0);
    assert_eq!(
        reader.content,
        ReaderContent::Available("second body".to_owned())
    );
    // A failed read for the current chapter degrades explicitly.
    reader.select(0);
    reader.apply_unavailable(0);
    assert_eq!(reader.content, ReaderContent::Unavailable);
}

#[test]
fn seam_classified_unavailable_content_is_adopted_explicitly() {
    let mut reader = state(&["One"]);
    reader.apply_seam(0, chapter_content(None));
    assert_eq!(reader.content, ReaderContent::Unavailable);
    reader.apply_seam(
        0,
        chapter_content(Some(b"<html><body><p>Text</p></body></html>")),
    );
    assert_eq!(
        reader.content,
        ReaderContent::Available("Text\n".to_owned())
    );
}

// #395: the focused reading mode is a runtime-only per-tab flag. Toggling
// in and out never moves the current chapter, never resets content state,
// and navigation inside the mode behaves exactly as in the picker surface.
#[test]
fn focused_mode_toggles_in_and_out_without_losing_place() {
    let mut reader = state(&["One", "Two", "Three"]);
    assert!(!reader.focused, "the picker surface is the default view");
    reader.content = ReaderContent::Available("body".to_owned());

    reader.toggle_focused();
    assert!(reader.focused);
    // Toggling in alone never resets the chapter content.
    assert_eq!(reader.content, ReaderContent::Available("body".to_owned()));

    // Navigation inside the mode: same clamped transitions as ever.
    reader.go_next();
    reader.go_next();
    assert_eq!(reader.current, 2);

    // Toggling back out keeps the place; the flag flip itself touches
    // nothing but the mode (a chapter switch reloads on its own).
    reader.toggle_focused();
    assert!(!reader.focused);
    assert_eq!(reader.current, 2, "toggling out never changes the chapter");
}

#[test]
fn focused_mode_starts_off_and_never_survives_a_rebuild() {
    let mut reader = state(&["One"]);
    reader.toggle_focused();
    assert!(reader.focused);
    // A rebuilt reader state (a fresh open of the same book) always
    // lands in the default chapter-picker surface.
    let fresh = ReaderState::new(resolved(&["One"]), members(1));
    assert!(!fresh.focused);
    let from_book = ReaderState::from_book(&omni_core::pager::EpubBook::default());
    assert!(!from_book.focused);
}

#[test]
fn from_book_uses_resolved_titles_with_spine_member_paths() {
    let mut book = omni_core::pager::EpubBook::default();
    book.chapters = vec![
        omni_core::pager::EpubChapter {
            number: 1,
            path: "OEBPS/ch1.xhtml".to_owned(),
            title: "Spine One".to_owned(),
        },
        omni_core::pager::EpubChapter {
            number: 2,
            path: "OEBPS/ch2.xhtml".to_owned(),
            title: "Spine Two".to_owned(),
        },
    ];
    book.toc = vec![
        omni_core::pager::TocEntry {
            depth: 0,
            title: "Nav Two".to_owned(),
            path: Some("OEBPS/ch2.xhtml".to_owned()),
        },
        omni_core::pager::TocEntry {
            depth: 0,
            title: "Nav One".to_owned(),
            path: Some("OEBPS/ch1.xhtml".to_owned()),
        },
    ];
    let reader = ReaderState::from_book(&book);
    assert_eq!(
        reader.chapters,
        vec![
            ResolvedChapter {
                title: "Nav One".to_owned(),
                spine_index: 0
            },
            ResolvedChapter {
                title: "Nav Two".to_owned(),
                spine_index: 1
            },
        ]
    );
    assert_eq!(
        reader.current_member(),
        Some("OEBPS/ch1.xhtml"),
        "picker order is resolved order, not navigation order"
    );
}

#[test]
fn export_plan_lists_chapters_in_reading_order_or_refuses() {
    let chapters = vec![
        ResolvedChapter {
            title: "Nav One".to_owned(),
            spine_index: 0,
        },
        ResolvedChapter {
            title: "Nav Two".to_owned(),
            spine_index: 1,
        },
    ];
    let members = vec!["OEBPS/ch1.xhtml".to_owned(), "OEBPS/ch2.xhtml".to_owned()];
    let reader = ReaderState::new(chapters, members);
    assert_eq!(
        reader.export_plan(),
        Some(vec![
            ("Nav One".to_owned(), "OEBPS/ch1.xhtml".to_owned()),
            ("Nav Two".to_owned(), "OEBPS/ch2.xhtml".to_owned()),
        ])
    );

    // A book with no chapters at all refuses the export before a file path
    // is ever chosen.
    let empty = ReaderState::new(Vec::new(), Vec::new());
    assert_eq!(empty.export_plan(), None);
}

// --- Reading-position restore (#397) ---

fn prefs_with(chapter: usize, offset: f32) -> omni_core::epub_prefs::ReaderPreferences {
    omni_core::epub_prefs::ReaderPreferences {
        last_chapter: chapter,
        last_scroll_offset: offset,
        ..Default::default()
    }
}

#[test]
fn restore_lands_on_the_stored_chapter_and_stages_the_offset() {
    let mut reader = state(&["One", "Two", "Three", "Four"]);
    reader.prefs = prefs_with(2, 384.0);
    reader.restore_position();
    assert_eq!(reader.current, 2);
    assert_eq!(reader.content, ReaderContent::Loading);
    assert_eq!(reader.pending_scroll, Some(384.0));
    assert!(!reader.focused, "focused mode stays runtime-only");
}

#[test]
fn out_of_range_stored_chapter_clamps_to_the_first() {
    let mut reader = state(&["One", "Two", "Three"]);
    reader.prefs = prefs_with(3, 1e6);
    reader.restore_position();
    assert_eq!(reader.current, 0, "past the list clamps to first");
    assert_eq!(reader.prefs.last_chapter, 0, "clamped value persists");

    // An empty book has nowhere to land.
    let mut empty = state(&[]);
    empty.prefs = prefs_with(2, 10.0);
    empty.restore_position();
    assert_eq!(empty.current, 0);
    assert_eq!(empty.pending_scroll, Some(10.0));
}

#[test]
fn chapter_navigation_marks_position_dirty_and_resets_the_offset() {
    let mut reader = state(&["One", "Two", "Three"]);
    reader.prefs = prefs_with(0, 250.0);
    reader.content = ReaderContent::Available("body".to_owned());
    assert!(reader.note_chapter_change(1));
    assert_eq!(reader.prefs.last_chapter, 1);
    assert_eq!(reader.prefs.last_scroll_offset, 0.0);
    assert_eq!(reader.pending_scroll, Some(0.0));
    assert!(reader.take_position_dirty(), "dirty after navigation");
    assert!(!reader.take_position_dirty(), "flag consumed once");

    // The navigation transition completes in select(); a re-pick of the
    // chapter already displayed is a no-op for the position.
    reader.current = 1;
    reader.select(1);
    assert!(!reader.take_position_dirty(), "same chapter is a no-op");
    // Out-of-range picks never dirty the position either.
    reader.select(9);
    assert_eq!(reader.current, 1, "out-of-range picks change nothing");
    assert!(!reader.take_position_dirty());

    // The picker path rides the same dirty marking through select().
    reader.select(2);
    assert!(reader.take_position_dirty());
    assert_eq!(reader.current, 2);
    assert_eq!(reader.pending_scroll, Some(0.0));
}

#[test]
fn scrolling_a_displayed_chapter_marks_position_dirty() {
    let mut reader = state(&["One", "Two"]);
    reader.content = ReaderContent::Available("body".to_owned());
    assert!(reader.note_scroll(120.0));
    assert_eq!(reader.prefs.last_scroll_offset, 120.0);
    assert!(reader.take_position_dirty());

    assert!(reader.note_scroll(0.0), "scrolling back up still dirties");
    assert_eq!(reader.prefs.last_scroll_offset, 0.0);
    assert!(reader.take_position_dirty());

    // A negative scroll-top is corrupt, not far up: it clamps to the top
    // and dirties. Repeating it changes nothing further.
    assert!(reader.note_scroll(300.0));
    assert!(reader.take_position_dirty());
    assert!(reader.note_scroll(-30.0));
    assert_eq!(reader.prefs.last_scroll_offset, 0.0);
    assert!(reader.take_position_dirty());
    assert!(!reader.note_scroll(-30.0), "no further change at the top");
    assert!(!reader.take_position_dirty());
    // Non-finite values are rejected outright.
    assert!(!reader.note_scroll(f32::NAN));
    assert!(!reader.take_position_dirty());

    // No scroll bookkeeping before the chapter content is displayed.
    let mut loading = state(&["One", "Two"]);
    assert!(!loading.note_scroll(90.0));
    assert!(!loading.take_position_dirty());
}

#[test]
fn pending_scroll_is_consumed_once() {
    let mut reader = state(&["One", "Two"]);
    reader.prefs = prefs_with(1, 64.0);
    reader.restore_position();
    assert_eq!(reader.take_pending_scroll(), Some(64.0));
    assert_eq!(reader.take_pending_scroll(), None);
}
