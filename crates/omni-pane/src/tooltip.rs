//! Shared GPUI-free tooltip formatter: every workspace-chrome tooltip reads
//! `"Action (shortcut)"` when a shortcut is bound and plain `"Action"` when
//! it is not. State-dependent buttons (show vs. hide, play vs. pause) pick
//! their action label for the current state and hand it to the same
//! formatter, so the format can never drift between surfaces.

/// Format a tooltip as `"Action (shortcut)"`, or `"Action"` when the
/// shortcut is missing, empty, or whitespace. This is the single formatting
/// seam for all workspace tooltips.
pub fn format_tooltip(action: &str, shortcut: Option<&str>) -> String {
    match shortcut {
        Some(shortcut) if !shortcut.trim().is_empty() => format!("{action} ({shortcut})"),
        _ => action.to_owned(),
    }
}

/// Pick a state-dependent action label: a toggle shows the action its click
/// performs, so a hidden surface offers `show` and a visible one offers
/// `hide`.
pub fn toggle_action(active: bool, show: &'static str, hide: &'static str) -> &'static str {
    if active { hide } else { show }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_shortcut_is_parenthesized() {
        assert_eq!(
            format_tooltip("Toggle Explorer", Some("⌘B")),
            "Toggle Explorer (⌘B)"
        );
    }

    #[test]
    fn unbound_shortcut_omits_parenthesis() {
        assert_eq!(format_tooltip("Pane Actions", None), "Pane Actions");
    }

    #[test]
    fn empty_or_whitespace_shortcut_omits_parenthesis() {
        assert_eq!(format_tooltip("Rename", Some("")), "Rename");
        assert_eq!(format_tooltip("Rename", Some("   ")), "Rename");
    }

    #[test]
    fn multi_keystroke_shortcut_keeps_inner_spacing() {
        assert_eq!(format_tooltip("Zoom In", Some("⌘ =")), "Zoom In (⌘ =)");
    }

    #[test]
    fn state_dependent_label_is_chosen_before_formatting() {
        let action = toggle_action(false, "Play", "Pause");
        assert_eq!(format_tooltip(action, Some("Space")), "Play (Space)");
        let action = toggle_action(true, "Play", "Pause");
        assert_eq!(format_tooltip(action, None), "Pause");
    }

    #[test]
    fn settings_override_flows_through_the_same_format() {
        // A Settings remap only changes the resolved shortcut string; the
        // formatter output shape stays identical.
        assert_eq!(format_tooltip("Close Tab", Some("⌘W")), "Close Tab (⌘W)");
        assert_eq!(format_tooltip("Close Tab", Some("⌥⌘X")), "Close Tab (⌥⌘X)");
    }
}
