//! Pure, GPUI-free Explorer row-selection classification and theme-aware
//! styling (#357). Both the Explorer sidebar tree and directory tabs consult
//! this module as the single deterministic source of truth for row visual
//! states and contrast-verified colors across Light and Dark themes.

use crate::favorites::RowSection;

/// An opaque sRGB color with components in `[0.0..=1.0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Rgb {
    pub const fn new(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b }
    }

    /// Linear interpolation from `self` toward `other` by `t` in opaque sRGB
    /// space. `t = 0.0` returns `self`, `t = 1.0` returns `other`.
    pub fn blend(self, other: Self, t: f32) -> Self {
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
        }
    }
}

/// The visual selection state of one Explorer row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowSelectionState {
    /// No highlight; row uses ambient colors.
    Unselected,
    /// The primary selected row (single selection anchor or multi-select
    /// primary).
    Primary,
    /// A selected-but-not-primary row in a multi-selection.
    MultiSecondary,
}

/// Everything the classifier needs about one row and the current selection.
#[derive(Clone, Copy, Debug)]
pub struct RowSelectionInput<'a> {
    /// The row's path.
    pub path: &'a str,
    /// Which sidebar band the row belongs to.
    pub section: RowSection,
    /// Whether the row is an `Empty` placeholder (empty-state row).
    pub is_empty_placeholder: bool,
    /// The single-selection mirror: the selected path, if any.
    pub selected_path: Option<&'a str>,
    /// The single-selection mirror: the selected row's section.
    pub selected_section: Option<RowSection>,
    /// Number of selected rows. `> 1` means multi-selection.
    pub selection_len: usize,
    /// Whether this row's path is a member of the multi-selection.
    pub is_selected_member: bool,
    /// The multi-selection's primary path, if any.
    pub primary_path: Option<&'a str>,
}

/// Classifies one row into its visual selection state.
///
/// Section headers and `Empty` placeholders always classify as
/// [`RowSelectionState::Unselected`], even if their path appears in the
/// selection state. Multi-selections (length > 1) classify the primary row as
/// [`RowSelectionState::Primary`], other members as
/// [`RowSelectionState::MultiSecondary`], and non-members as unselected.
/// Single selections (length <= 1) require both the path *and* the section to
/// match the mirror, so a favorited item does not light up its duplicate band
/// in Workspace.
pub fn classify_row_selection(row: &RowSelectionInput<'_>) -> RowSelectionState {
    if row.section.is_header() || row.is_empty_placeholder {
        return RowSelectionState::Unselected;
    }
    if row.selection_len > 1 {
        if row.primary_path == Some(row.path) {
            RowSelectionState::Primary
        } else if row.is_selected_member {
            RowSelectionState::MultiSecondary
        } else {
            RowSelectionState::Unselected
        }
    } else if row.selected_path == Some(row.path) && row.selected_section == Some(row.section) {
        RowSelectionState::Primary
    } else {
        RowSelectionState::Unselected
    }
}

/// The theme-derived palette inputs the style resolver needs, as pure sRGB
/// values in `[0.0..=1.0]`.
#[derive(Clone, Copy, Debug)]
pub struct ThemePaletteInput {
    pub is_dark: bool,
    pub bg: Rgb,
    pub fg: Rgb,
    pub muted_fg: Rgb,
    pub primary: Rgb,
    pub list_hover: Rgb,
}

/// What a row is besides its selection state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowEmphasis {
    /// The row shows the item in the window's active pane.
    pub current: bool,
    /// The row is a workspace root.
    pub root: bool,
}

/// The weight of a row's label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelWeight {
    Regular,
    Medium,
    Semibold,
}

/// The resolved visual style for one row state.
#[derive(Clone, Copy, Debug)]
pub struct ResolvedRowStyle {
    /// Resting row fill; `None` leaves the ambient background.
    pub bg: Option<Rgb>,
    /// Fill while hovered.
    pub hover_bg: Rgb,
    /// Primary label color.
    pub fg: Rgb,
    /// Secondary (muted) label color.
    pub secondary_fg: Rgb,
    /// Fill color for a selected favorite star, if any.
    pub star_fg: Option<Rgb>,
    /// Primary label weight.
    pub weight: LabelWeight,
    /// Whether assistive technology is told the row's item is open. A
    /// selected row speaks for itself.
    pub said_open: bool,
}

/// Resolves the theme-aware row style for a selection state.
///
/// All fills are opaque sRGB blends of the ambient background with the
/// primary accent; there is no accent-edge marker or border.
pub fn resolve_row_style(
    state: RowSelectionState,
    emphasis: RowEmphasis,
    palette: &ThemePaletteInput,
) -> ResolvedRowStyle {
    let said_open = emphasis.current && state == RowSelectionState::Unselected;
    let weight = if state == RowSelectionState::Primary || said_open {
        LabelWeight::Semibold
    } else if emphasis.root {
        LabelWeight::Medium
    } else {
        LabelWeight::Regular
    };
    let white = Rgb::new(1.0, 1.0, 1.0);
    let (rest_t, hover_t) = match state {
        RowSelectionState::Unselected => {
            return ResolvedRowStyle {
                bg: None,
                hover_bg: palette.list_hover,
                fg: palette.fg,
                secondary_fg: palette.muted_fg,
                star_fg: None,
                weight,
                said_open,
            };
        }
        RowSelectionState::Primary => {
            if palette.is_dark {
                (0.34, 0.39)
            } else {
                (0.26, 0.31)
            }
        }
        RowSelectionState::MultiSecondary => {
            if palette.is_dark {
                (0.22, 0.27)
            } else {
                (0.16, 0.21)
            }
        }
    };
    let row_bg = palette.bg.blend(palette.primary, rest_t);
    let hover_bg = palette.bg.blend(palette.primary, hover_t);
    let selected_fg = if palette.is_dark {
        palette.fg.blend(white, 0.50)
    } else {
        palette.fg
    };
    ResolvedRowStyle {
        bg: Some(row_bg),
        hover_bg,
        fg: selected_fg,
        secondary_fg: row_bg.blend(selected_fg, 0.78),
        star_fg: Some(palette.primary),
        weight,
        said_open,
    }
}

/// A row's name for assistive technology: its label, its kind where no
/// column says it, then each state the row otherwise shows only by icon,
/// colour or dimming.
pub fn accessible_row_name(label: &str, kind: Option<&str>, states: &[(bool, &str)]) -> String {
    kind.filter(|kind| !kind.is_empty())
        .into_iter()
        .chain(states.iter().filter(|(on, _)| *on).map(|(_, word)| *word))
        .fold(label.to_owned(), |name, part| format!("{name}, {part}"))
}

/// Where row `index` sits among its siblings, counted from 1, and how many
/// there are. `levels` is the whole listing's nesting depth in row order, so
/// rows scrolled out of view are counted.
pub fn position_in_set(levels: &[usize], index: usize) -> (usize, usize) {
    let level = levels[index];
    let siblings = |rows: &mut dyn Iterator<Item = &usize>| {
        rows.take_while(|&&other| other >= level)
            .filter(|&&other| other == level)
            .count()
    };
    let before = siblings(&mut levels[..index].iter().rev());
    let after = siblings(&mut levels[index + 1..].iter());
    (before + 1, before + 1 + after)
}

#[cfg(test)]
mod accessibility_tests {
    use super::*;

    #[test]
    fn a_row_name_says_its_kind_and_states() {
        assert_eq!(
            accessible_row_name(
                "src",
                Some("Folder"),
                &[(true, "favorite"), (false, "modified")]
            ),
            "src, Folder, favorite"
        );
        assert_eq!(accessible_row_name("a.txt", None, &[]), "a.txt");
    }

    #[test]
    fn position_counts_siblings_across_their_open_children() {
        // header, a/ (with x, y), b, header
        let levels = [1, 2, 3, 3, 2, 1];
        assert_eq!(position_in_set(&levels, 1), (1, 2));
        assert_eq!(position_in_set(&levels, 4), (2, 2));
        assert_eq!(position_in_set(&levels, 3), (2, 2));
        assert_eq!(position_in_set(&levels, 5), (2, 2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(hex: u32) -> Rgb {
        Rgb::new(
            ((hex >> 16) & 0xff) as f32 / 255.0,
            ((hex >> 8) & 0xff) as f32 / 255.0,
            (hex & 0xff) as f32 / 255.0,
        )
    }

    fn row<'a>(
        path: &'a str,
        section: RowSection,
        is_empty_placeholder: bool,
        selection: &'a Selection<'a>,
    ) -> RowSelectionInput<'a> {
        RowSelectionInput {
            path,
            section,
            is_empty_placeholder,
            selected_path: selection.selected_path,
            selected_section: selection.selected_section,
            selection_len: selection.len,
            is_selected_member: selection.members.contains(&path),
            primary_path: selection.primary,
        }
    }

    struct Selection<'a> {
        selected_path: Option<&'a str>,
        selected_section: Option<RowSection>,
        len: usize,
        members: &'a [&'a str],
        primary: Option<&'a str>,
    }

    const NONE: Selection<'static> = Selection {
        selected_path: None,
        selected_section: None,
        len: 0,
        members: &[],
        primary: None,
    };

    fn single(path: &'static str, section: RowSection) -> Selection<'static> {
        Selection {
            selected_path: Some(path),
            selected_section: Some(section),
            len: 1,
            // Membership is never consulted when len <= 1 (the mirror
            // branch decides), so the empty slice suffices.
            members: &[],
            primary: Some(path),
        }
    }

    #[test]
    fn headers_and_empty_placeholders_are_always_unselected() {
        let sel = single("/a", RowSection::Favorite);
        for section in [RowSection::FavoritesHeader, RowSection::WorkspaceHeader] {
            assert_eq!(
                classify_row_selection(&row("/a", section, false, &sel)),
                RowSelectionState::Unselected
            );
        }
        // An Empty placeholder whose path matches the selection mirror.
        assert_eq!(
            classify_row_selection(&row("/a", RowSection::Entry, true, &sel)),
            RowSelectionState::Unselected
        );
        // Same under multi-selection.
        let multi = Selection {
            selected_path: None,
            selected_section: None,
            len: 2,
            members: &["/a"],
            primary: Some("/a"),
        };
        assert_eq!(
            classify_row_selection(&row("/a", RowSection::Entry, true, &multi)),
            RowSelectionState::Unselected
        );
    }

    #[test]
    fn empty_selection_classifies_everything_unselected() {
        for section in [
            RowSection::FavoritesHeader,
            RowSection::Favorite,
            RowSection::WorkspaceHeader,
            RowSection::Entry,
        ] {
            assert_eq!(
                classify_row_selection(&row("/x", section, false, &NONE)),
                RowSelectionState::Unselected
            );
        }
    }

    #[test]
    fn single_selection_requires_path_and_section_match() {
        // Duplicate band: the same path in both Favorites and Workspace.
        let sel = single("/dup", RowSection::Favorite);
        assert_eq!(
            classify_row_selection(&row("/dup", RowSection::Favorite, false, &sel)),
            RowSelectionState::Primary
        );
        // Same path but in the Workspace band: no highlight.
        assert_eq!(
            classify_row_selection(&row("/dup", RowSection::Entry, false, &sel)),
            RowSelectionState::Unselected
        );
        // Different path: no highlight.
        assert_eq!(
            classify_row_selection(&row("/other", RowSection::Favorite, false, &sel)),
            RowSelectionState::Unselected
        );
    }

    #[test]
    fn multi_selection_distinguishes_primary_secondary_and_non_members() {
        let multi = Selection {
            selected_path: None,
            selected_section: None,
            len: 3,
            members: &["/a", "/b", "/c"],
            primary: Some("/b"),
        };
        assert_eq!(
            classify_row_selection(&row("/b", RowSection::Entry, false, &multi)),
            RowSelectionState::Primary
        );
        assert_eq!(
            classify_row_selection(&row("/a", RowSection::Favorite, false, &multi)),
            RowSelectionState::MultiSecondary
        );
        assert_eq!(
            classify_row_selection(&row("/z", RowSection::Entry, false, &multi)),
            RowSelectionState::Unselected
        );
    }

    // ---- Style resolution and contrast ----

    /// WCAG 2.x relative luminance.
    fn luminance(c: Rgb) -> f32 {
        let chan = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * chan(c.r) + 0.7152 * chan(c.g) + 0.0722 * chan(c.b)
    }

    /// WCAG contrast ratio between two colors.
    fn contrast(a: Rgb, b: Rgb) -> f32 {
        let (hi, lo) = if luminance(a) >= luminance(b) {
            (a, b)
        } else {
            (b, a)
        };
        (luminance(hi) + 0.05) / (luminance(lo) + 0.05)
    }

    const PLAIN: RowEmphasis = RowEmphasis {
        current: false,
        root: false,
    };

    struct PaletteCase {
        name: &'static str,
        palette: ThemePaletteInput,
    }

    /// The six built-in palettes, mirroring the exact values from the
    /// omni-pane theme tables (`bg`, `fg`, `muted_fg`, `accent`, and the
    /// `surface` that ships as `list.hover.background` for `list_hover`).
    fn palette_cases() -> Vec<PaletteCase> {
        let make = |name: &'static str, dark, bg, fg, muted, accent, hover| PaletteCase {
            name,
            palette: ThemePaletteInput {
                is_dark: dark,
                bg: rgb(bg),
                fg: rgb(fg),
                muted_fg: rgb(muted),
                primary: rgb(accent),
                list_hover: rgb(hover),
            },
        };
        vec![
            make(
                "GitHub Light",
                false,
                0xffffff,
                0x24292f,
                0x57606a,
                0x0969da,
                0xf6f8fa,
            ),
            make(
                "Catppuccin Latte",
                false,
                0xeff1f5,
                0x4c4f69,
                0x6c6f85,
                0x1e66f5,
                0xdce0e8,
            ),
            make(
                "Atom One Light",
                false,
                0xfafafa,
                0x383a42,
                0x696c77,
                0x4078f2,
                0xeaeaeb,
            ),
            make(
                "Tokyo Night",
                true,
                0x1a1b26,
                0xc0caf5,
                0x565f89,
                0x7aa2f7,
                0x24283b,
            ),
            make(
                "Catppuccin Mocha",
                true,
                0x1e1e2e,
                0xcdd6f4,
                0x6c7086,
                0x89b4fa,
                0x313244,
            ),
            make(
                "One Dark Pro",
                true,
                0x282c34,
                0xabb2bf,
                0x5c6370,
                0x61afef,
                0x2c313c,
            ),
        ]
    }

    #[test]
    fn selection_and_current_location_decide_weight_and_open_mark() {
        use LabelWeight::{Medium, Regular, Semibold};
        use RowSelectionState::{MultiSecondary, Primary, Unselected};
        // (state, current, root) -> (weight, said open)
        let cases = [
            (Unselected, false, false, Regular, false),
            (Unselected, false, true, Medium, false),
            (Unselected, true, false, Semibold, true),
            (Unselected, true, true, Semibold, true),
            (Primary, false, false, Semibold, false),
            (Primary, false, true, Semibold, false),
            (Primary, true, false, Semibold, false),
            (Primary, true, true, Semibold, false),
            (MultiSecondary, false, false, Regular, false),
            (MultiSecondary, false, true, Medium, false),
            (MultiSecondary, true, false, Regular, false),
            (MultiSecondary, true, true, Medium, false),
        ];
        for case in palette_cases() {
            for (state, current, root, weight, open) in cases {
                let emphasis = RowEmphasis { current, root };
                let style = resolve_row_style(state, emphasis, &case.palette);
                let at = format!("{} {state:?} {emphasis:?}", case.name);
                assert_eq!(style.weight, weight, "{at}");
                assert_eq!(style.said_open, open, "{at}");
                // Marking a row never fills it or recolours it.
                let plain = resolve_row_style(state, RowEmphasis::default(), &case.palette);
                assert_eq!((style.bg, style.fg), (plain.bg, plain.fg), "{at}");
                // An unfilled row sits on the sidebar, whose colour the
                // built-in palettes also use for list hover.
                let fill = style.bg.unwrap_or(case.palette.list_hover);
                assert!(contrast(style.fg, fill) >= 4.5, "{at}");
            }
        }
    }

    #[test]
    fn unselected_state_matches_ambient_colors() {
        for case in palette_cases() {
            let s = resolve_row_style(RowSelectionState::Unselected, PLAIN, &case.palette);
            assert_eq!(s.bg, None, "{}", case.name);
            assert_eq!(s.hover_bg, case.palette.list_hover, "{}", case.name);
            assert_eq!(s.fg, case.palette.fg, "{}", case.name);
            assert_eq!(s.secondary_fg, case.palette.muted_fg, "{}", case.name);
            assert_eq!(s.star_fg, None, "{}", case.name);
        }
    }

    #[test]
    fn primary_label_contrast_meets_wcag_aa_on_selected_fills() {
        for case in palette_cases() {
            for state in [
                RowSelectionState::Primary,
                RowSelectionState::MultiSecondary,
            ] {
                let s = resolve_row_style(state, PLAIN, &case.palette);
                let resting = s.bg.unwrap();
                assert!(
                    contrast(s.fg, resting) >= 4.5,
                    "{} {:?} resting: {}",
                    case.name,
                    state,
                    contrast(s.fg, resting)
                );
                assert!(
                    contrast(s.fg, s.hover_bg) >= 4.5,
                    "{} {:?} hover: {}",
                    case.name,
                    state,
                    contrast(s.fg, s.hover_bg)
                );
            }
        }
    }

    #[test]
    fn secondary_label_contrast_meets_3_to_1_on_selected_fills() {
        for case in palette_cases() {
            for state in [
                RowSelectionState::Primary,
                RowSelectionState::MultiSecondary,
            ] {
                let s = resolve_row_style(state, PLAIN, &case.palette);
                let resting = s.bg.unwrap();
                assert!(
                    contrast(s.secondary_fg, resting) >= 3.0,
                    "{} {:?} resting: {}",
                    case.name,
                    state,
                    contrast(s.secondary_fg, resting)
                );
                assert!(
                    contrast(s.secondary_fg, s.hover_bg) >= 3.0,
                    "{} {:?} hover: {}",
                    case.name,
                    state,
                    contrast(s.secondary_fg, s.hover_bg)
                );
            }
        }
    }

    #[test]
    fn all_six_fill_states_are_strictly_distinct_and_ordered() {
        for case in palette_cases() {
            let unselected = resolve_row_style(RowSelectionState::Unselected, PLAIN, &case.palette);
            let secondary =
                resolve_row_style(RowSelectionState::MultiSecondary, PLAIN, &case.palette);
            let primary = resolve_row_style(RowSelectionState::Primary, PLAIN, &case.palette);
            let fills = [
                ("bg", case.palette.bg),
                ("list_hover", unselected.hover_bg),
                ("secondary", secondary.bg.unwrap()),
                ("secondary_hover", secondary.hover_bg),
                ("primary", primary.bg.unwrap()),
                ("primary_hover", primary.hover_bg),
            ];
            for i in 0..fills.len() {
                for j in (i + 1)..fills.len() {
                    assert_ne!(
                        fills[i].1, fills[j].1,
                        "{}: {} vs {}",
                        case.name, fills[i].0, fills[j].0
                    );
                }
            }
            // Primary must be stronger than both MultiSecondary and hover:
            // distance from the ambient background along the blend axis.
            let dist = |a: Rgb| {
                (a.r - case.palette.bg.r).abs()
                    + (a.g - case.palette.bg.g).abs()
                    + (a.b - case.palette.bg.b).abs()
            };
            assert!(
                dist(primary.bg.unwrap()) > dist(secondary.bg.unwrap()),
                "{} primary weaker than secondary",
                case.name
            );
            assert!(
                dist(primary.hover_bg) > dist(case.palette.list_hover),
                "{} primary hover weaker than list hover",
                case.name
            );
        }
    }

    #[test]
    fn star_fg_is_some_only_on_selected_rows() {
        for case in palette_cases() {
            assert_eq!(
                resolve_row_style(RowSelectionState::Unselected, PLAIN, &case.palette).star_fg,
                None
            );
            assert_eq!(
                resolve_row_style(RowSelectionState::Primary, PLAIN, &case.palette).star_fg,
                Some(case.palette.primary)
            );
            assert_eq!(
                resolve_row_style(RowSelectionState::MultiSecondary, PLAIN, &case.palette).star_fg,
                Some(case.palette.primary)
            );
        }
    }
}
