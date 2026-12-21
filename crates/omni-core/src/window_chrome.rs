//! Pure decision logic for window-chrome gestures (issue #214), testable
//! without GPUI. The UI layer forwards gesture inputs (click count, window
//! state, platform) here and performs only the returned action on the real
//! window.

/// What to do when the user double-clicks empty title-strip space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitlebarDoubleClick {
    /// Ignore the gesture (not a double-click, or the window is fullscreen).
    None,
    /// Invoke the platform titlebar double-click action. macOS honors the
    /// user's System Settings preference (Zoom, Minimize or Do Nothing);
    /// second double-click restores the exact prior frame for Zoom.
    NativeTitlebarAction,
    /// Toggle the window between maximized and restored states.
    ToggleMaximize,
}

/// Decide the action for a title-strip click. `click_count` comes from the
/// platform click event, `fullscreen` from the window state, `macos` from
/// the compile target.
pub fn titlebar_double_click(
    click_count: usize,
    fullscreen: bool,
    macos: bool,
) -> TitlebarDoubleClick {
    if fullscreen || click_count < 2 {
        return TitlebarDoubleClick::None;
    }
    if macos {
        TitlebarDoubleClick::NativeTitlebarAction
    } else {
        TitlebarDoubleClick::ToggleMaximize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_click_is_a_no_op() {
        assert_eq!(
            titlebar_double_click(1, false, true),
            TitlebarDoubleClick::None
        );
        assert_eq!(
            titlebar_double_click(1, false, false),
            TitlebarDoubleClick::None
        );
    }

    #[test]
    fn fullscreen_ignores_the_double_click() {
        assert_eq!(
            titlebar_double_click(2, true, true),
            TitlebarDoubleClick::None
        );
        assert_eq!(
            titlebar_double_click(2, true, false),
            TitlebarDoubleClick::None
        );
    }

    #[test]
    fn macos_invokes_the_native_titlebar_action() {
        assert_eq!(
            titlebar_double_click(2, false, true),
            TitlebarDoubleClick::NativeTitlebarAction
        );
    }

    #[test]
    fn other_platforms_toggle_maximize() {
        assert_eq!(
            titlebar_double_click(2, false, false),
            TitlebarDoubleClick::ToggleMaximize
        );
    }
}
