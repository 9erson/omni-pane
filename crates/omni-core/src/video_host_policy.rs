//! Pure, GPUI-free rules deciding what the native AVKit host should do with
//! a video tab's player right now, from the three host inputs the GPUI
//! shell observes: whether the tab is its pane's active tab, whether the
//! pane is visible, and whether the window is active. Native playback
//! behavior itself is exercised manually on macOS; this function is the
//! automated seam (mirrors the `browser_visible` decision-matrix precedent).

/// What the native host should do for a video tab right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoPlaybackAction {
    /// The tab is the pane's active tab in a visible, active window: the
    /// native surface must be attached. Attaching never resumes playback —
    /// resuming is a user action on the native controls.
    Attach,
    /// A deactivation edge (pane hidden, window deactivated or minimized)
    /// while the tab stays active: pause playback but stay attached, so
    /// returning to the surface does not rebuild the player.
    Pause,
    /// The tab is no longer its pane's active tab: detach the native
    /// surface and destroy the player, so two video tabs in one pane never
    /// stack hidden players and reopening always starts at the beginning.
    Detach,
}

/// Decide the native host action from the three boolean host inputs.
///
/// The never-attach-when-hidden rule: attachment requires all three inputs
/// true — a video is never attached while its pane is hidden or its window
/// is inactive. With the tab still active, any deactivation edge pauses
/// (stays attached); with the tab inactive, the player is torn down.
pub fn video_playback_policy(
    tab_active: bool,
    pane_visible: bool,
    window_active: bool,
) -> VideoPlaybackAction {
    if !tab_active {
        return VideoPlaybackAction::Detach;
    }
    if pane_visible && window_active {
        VideoPlaybackAction::Attach
    } else {
        VideoPlaybackAction::Pause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The full decision matrix over the three boolean inputs. The spec's
    /// rows: attach only when tab-active + pane-visible + window-active;
    /// every deactivation edge pauses while the tab stays active; an
    /// inactive tab detaches (a hidden player never plays).
    #[test]
    fn full_host_policy_matrix() {
        use VideoPlaybackAction::*;
        let rows = [
            // (tab_active, pane_visible, window_active, action)
            (true, true, true, Attach),
            // Deactivation edges while the tab stays active: pause, stay
            // attached — never attach-when-hidden, never detached by them.
            (true, true, false, Pause),
            (true, false, true, Pause),
            (true, false, false, Pause),
            // Tab switched away: the player is torn down, never stacked.
            (false, true, true, Detach),
            (false, true, false, Detach),
            (false, false, true, Detach),
            (false, false, false, Detach),
        ];
        for &(tab_active, pane_visible, window_active, expected) in &rows {
            assert_eq!(
                video_playback_policy(tab_active, pane_visible, window_active),
                expected,
                "tab_active={tab_active} pane_visible={pane_visible} window_active={window_active}"
            );
        }
    }

    #[test]
    fn never_attaches_when_hidden() {
        // The attach row is unique: flipping any input away from the
        // all-true row drops out of Attach.
        for row in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
            (false, false, false),
        ] {
            assert_ne!(
                video_playback_policy(row.0, row.1, row.2),
                VideoPlaybackAction::Attach,
                "attach leaked for {row:?}"
            );
        }
    }

    #[test]
    fn a_hidden_video_never_plays() {
        // Every hidden/inactive row either pauses or detaches — no row
        // leaves an unattached or hidden player running.
        for tab_active in [true, false] {
            for pane_visible in [true, false] {
                for window_active in [true, false] {
                    if !(tab_active && pane_visible && window_active) {
                        assert_ne!(
                            video_playback_policy(tab_active, pane_visible, window_active),
                            VideoPlaybackAction::Attach
                        );
                    }
                }
            }
        }
    }
}
