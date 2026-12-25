//! Pure, GPUI-free display formatting for pane tab titles of every
//! tab kind (#230, generalized to all types by #287).
//!
//! Truncation is a display-layer derivation only: the full title stays
//! authoritative for rename, the Inspector, and session persistence.

/// Character cap for pane tab titles in the strip: at most 28 Unicode
/// scalar characters are shown (27 content + one ellipsis), for every
/// tab kind — editors, Markdown, spreadsheets, Word, audio, images,
/// PDFs, directories, terminals, browsers.
pub const TAB_TITLE_LIMIT: usize = 28;

/// Pixel cap for the truncated title span in the tab strip: wide glyphs
/// (CJK, capitals) and scaled displays can exceed the 28-scalar budget,
/// so the label span is additionally width-guarded during rendering.
pub const TAB_TITLE_MAX_W_PX: f32 = 180.0;

/// A formatted tab display title: the (possibly ellipsized) label plus
/// whether truncation was applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabTitle {
    pub display: String,
    pub truncated: bool,
}

/// Bound a tab title to [`TAB_TITLE_LIMIT`] Unicode scalar characters:
/// longer titles keep their first 27 scalars (trailing whitespace
/// trimmed) and end in a single `…`. Titles at or under the limit pass
/// through unchanged. Slicing is strictly on scalar boundaries, so
/// multi-byte scripts never split or panic.
pub fn format_tab_title(title: &str) -> TabTitle {
    if title.chars().count() <= TAB_TITLE_LIMIT {
        return TabTitle {
            display: title.to_string(),
            truncated: false,
        };
    }
    let mut prefix: String = title.chars().take(TAB_TITLE_LIMIT - 1).collect();
    let trimmed_len = prefix.trim_end().len();
    prefix.truncate(trimmed_len);
    prefix.push('…');
    TabTitle {
        display: prefix,
        truncated: true,
    }
}

/// Titles longer than this many Unicode scalar characters are tooltip
/// eligible even when not truncated: medium-length names with wide glyphs
/// (CJK, uppercase `W`/`M`) can hit the pixel cap before 28 scalars (#231).
pub const TAB_TITLE_TOOLTIP_MIN: usize = 16;

/// Tooltip eligibility for a tab title (#231's rule, generalized):
/// hovering a truncated title — or any title above
/// [`TAB_TITLE_TOOLTIP_MIN`] scalars, a safety net for wide glyphs —
/// shows the complete untruncated filename; short names get no tooltip.
/// Returns the full title when a tooltip should be shown.
pub fn tab_title_tooltip(title: &str) -> Option<&str> {
    if format_tab_title(title).truncated || title.chars().count() > TAB_TITLE_TOOLTIP_MIN {
        Some(title)
    } else {
        None
    }
}

/// A tab's name for assistive technology: its title, then each state the
/// strip otherwise shows only by icon, slot or styling.
pub fn accessible_tab_name(
    title: &str,
    unsaved: bool,
    pinned: bool,
    preview: bool,
    playing: bool,
) -> String {
    let states = [
        (unsaved, "unsaved"),
        (pinned, "pinned"),
        (preview, "preview"),
        (playing, "playing audio"),
    ];
    states
        .into_iter()
        .filter(|(on, _)| *on)
        .fold(title.to_owned(), |name, (_, word)| {
            format!("{name}, {word}")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Short names pass through unchanged, for every tab kind.
    #[test]
    fn a_tab_name_says_each_state_in_words() {
        assert_eq!(
            accessible_tab_name("a.txt", false, false, false, false),
            "a.txt"
        );
        assert_eq!(
            accessible_tab_name("song.mp3", true, true, true, true),
            "song.mp3, unsaved, pinned, preview, playing audio"
        );
    }

    #[test]
    fn short_titles_are_unchanged_across_tab_kinds() {
        for title in [
            "notes.md",        // Markdown
            "main.rs",         // code editor
            "sheet.xlsx",      // spreadsheet
            "report.docx",     // Word
            "voice memo.flac", // audio
            "photo.heic",      // image
            "paper.pdf",       // PDF
            "assets",          // directory
            "zsh — ~/dev",     // terminal
        ] {
            let out = format_tab_title(title);
            assert_eq!(out.display, title);
            assert!(!out.truncated);
            assert_eq!(tab_title_tooltip(title), None);
        }
        // 17 scalars: unchanged, but tooltip-eligible under #231's
        // >16-scalar safety net for wide glyphs.
        assert_eq!(
            tab_title_tooltip("Example — Firefox"),
            Some("Example — Firefox")
        );
    }

    #[test]
    fn boundary_28_chars_is_unchanged() {
        let title = "a".repeat(28);
        let out = format_tab_title(&title);
        assert_eq!(out.display, title);
        assert!(!out.truncated);
    }

    #[test]
    fn over_boundary_29_chars_is_truncated_to_28_with_ellipsis() {
        let title = "a".repeat(29);
        let out = format_tab_title(&title);
        assert_eq!(out.display, format!("{}…", "a".repeat(27)));
        assert!(out.truncated);
    }

    #[test]
    fn long_80_char_title_is_truncated() {
        let title = "b".repeat(80);
        let out = format_tab_title(&title);
        assert_eq!(out.display.chars().count(), 28);
        assert!(out.display.ends_with('…'));
        assert!(out.truncated);
    }

    #[test]
    fn trailing_whitespace_before_cut_is_trimmed() {
        let title = format!("{}   ", "x".repeat(29));
        let out = format_tab_title(&title);
        assert_eq!(out.display, format!("{}…", "x".repeat(27)));
        assert!(out.truncated);
    }

    #[test]
    fn cjk_titles_truncate_on_scalar_boundaries() {
        let title = "漢字テスト".repeat(8); // 40 scalars
        let out = format_tab_title(&title);
        assert_eq!(out.display.chars().count(), 28);
        assert!(out.display.ends_with('…'));
        assert!(out.truncated);
    }

    #[test]
    fn accented_and_emoji_titles_do_not_split() {
        let title = "é".repeat(26) + "📄📄📄📄";
        let out = format_tab_title(&title);
        assert!(out.display.chars().count() <= 28);
        assert!(out.display.ends_with('…'));
        assert!(out.truncated);
    }

    // Tooltip eligibility: only truncated titles are eligible, and the
    // tooltip carries the complete untruncated name including extension.
    #[test]
    fn truncated_titles_are_tooltip_eligible_with_full_name() {
        let title = "quarterly-financial-projections-2026-final.xlsx";
        assert_eq!(tab_title_tooltip(title), Some(title));
    }

    #[test]
    fn tooltip_is_none_for_short_titles() {
        assert_eq!(tab_title_tooltip("notes.md"), None);
    }

    #[test]
    fn tooltip_is_none_for_empty_title() {
        assert_eq!(tab_title_tooltip(""), None);
    }

    // #231: medium-length names (17–28 scalars, not truncated) are
    // eligible — wide glyphs can clip at the 180 px cap first.
    #[test]
    fn mid_length_titles_are_tooltip_eligible() {
        let title = "a".repeat(17);
        assert_eq!(tab_title_tooltip(&title), Some(title.as_str()));
        let title = "a".repeat(28);
        assert_eq!(tab_title_tooltip(&title), Some(title.as_str()));
    }

    // The exact 16-scalar boundary stays tooltip-suppressed.
    #[test]
    fn boundary_16_char_title_has_no_tooltip() {
        let title = "a".repeat(16);
        assert_eq!(tab_title_tooltip(&title), None);
    }

    // Wide-glyph names become eligible before the 28-scalar cut.
    #[test]
    fn wide_cjk_mid_length_title_is_tooltip_eligible() {
        let title = "財務四半期レポート".repeat(2); // 18 scalars
        assert_eq!(tab_title_tooltip(&title), Some(title.as_str()));
    }
}
