//! Pure secondary-click seam for Finder-style rows (#304).
//!
//! Classifies pointer events as secondary context clicks — the right mouse
//! button and macOS Control-left-click, guarding against plain left-click
//! fallthrough and unrelated modifier chords — and computes the selection
//! transition a secondary click implies. GPUI-free and I/O-free so the whole
//! matrix is unit-tested without a window server; the GPUI layer only
//! executes the decision.

/// Which pointer button went down, as the GPUI layer sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    /// Middle and everything else a mouse or trackpad may report.
    Other,
}

/// Modifier flags a mouse-down carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerModifiers {
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub platform: bool,
}

impl PointerModifiers {
    #[cfg(test)]
    fn none() -> Self {
        Self::default()
    }
    #[cfg(test)]
    fn control() -> Self {
        Self {
            control: true,
            ..Self::default()
        }
    }
}

/// Whether this pointer event is a secondary context click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondaryClick {
    /// Right button, or macOS Control-left-click: open the context menu.
    Yes,
    /// Plain left-click or an unrelated button/modifier chord.
    No,
}

/// Classify a pointer event. Right-button always classifies as secondary;
/// Control-left-click does too, but only as a pure chord — any additional
/// modifier (or a non-left button) falls through to `No`, so a Control-shift
/// press or a stray middle click never opens the row menu.
pub fn classify_secondary_click(button: PointerButton, mods: PointerModifiers) -> SecondaryClick {
    match button {
        PointerButton::Right => SecondaryClick::Yes,
        PointerButton::Left => {
            if mods.control && !mods.shift && !mods.alt && !mods.platform {
                SecondaryClick::Yes
            } else {
                SecondaryClick::No
            }
        }
        PointerButton::Other => SecondaryClick::No,
    }
}

/// What a secondary click on a row does to the current selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionTransition {
    /// The clicked row was not selected: replace the selection with it.
    Replace,
    /// The clicked row was already selected: preserve the existing selection
    /// (ready for future multi-selection).
    Preserve,
}

/// Compute the selection transition for a secondary click on `clicked`
/// against the current selection `current`.
pub fn selection_transition(current: Option<&str>, clicked: &str) -> SelectionTransition {
    if current == Some(clicked) {
        SelectionTransition::Preserve
    } else {
        SelectionTransition::Replace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use PointerButton::*;
    use SecondaryClick::*;

    #[test]
    fn right_button_is_always_secondary() {
        assert_eq!(
            classify_secondary_click(Right, PointerModifiers::none()),
            Yes
        );
        assert_eq!(
            classify_secondary_click(Right, PointerModifiers::control()),
            Yes
        );
    }

    #[test]
    fn pure_control_left_click_is_secondary() {
        assert_eq!(
            classify_secondary_click(Left, PointerModifiers::control()),
            Yes
        );
    }

    #[test]
    fn plain_left_click_is_not_secondary() {
        assert_eq!(classify_secondary_click(Left, PointerModifiers::none()), No);
    }

    #[test]
    fn modifier_chords_are_not_secondary() {
        // Control combined with any other modifier is a chord, not the
        // macOS context click.
        for mods in [
            PointerModifiers {
                control: true,
                shift: true,
                ..PointerModifiers::default()
            },
            PointerModifiers {
                control: true,
                alt: true,
                ..PointerModifiers::default()
            },
            PointerModifiers {
                control: true,
                platform: true,
                ..PointerModifiers::default()
            },
        ] {
            assert_eq!(classify_secondary_click(Left, mods), No);
        }
    }

    #[test]
    fn other_buttons_are_never_secondary() {
        assert_eq!(
            classify_secondary_click(Other, PointerModifiers::none()),
            No
        );
        assert_eq!(
            classify_secondary_click(Other, PointerModifiers::control()),
            No
        );
    }

    #[test]
    fn secondary_on_unselected_row_replaces_selection() {
        assert_eq!(
            selection_transition(None, "/tmp/a"),
            SelectionTransition::Replace
        );
        assert_eq!(
            selection_transition(Some("/tmp/b"), "/tmp/a"),
            SelectionTransition::Replace
        );
    }

    #[test]
    fn secondary_on_selected_row_preserves_selection() {
        assert_eq!(
            selection_transition(Some("/tmp/a"), "/tmp/a"),
            SelectionTransition::Preserve
        );
    }
}
