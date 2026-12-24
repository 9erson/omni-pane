//! The macOS bridges for screenshot, scanner and Continuity Camera
//! import (#461): run the system `screencapture` tool for the Take
//! Screenshot commands, and read the TCC Screen Recording preflight and
//! request. All the decision logic — target arguments, exit/file
//! classification, the permission gate, staging — is omni-core's
//! [`omni_core::device_import`]; this module is the thin seam the tests
//! stub out.
//!
//! Under `cfg(test)` the process and the permission calls are never
//! touched: automated runs install the [`capture_fixture`] and
//! [`permission_fixture`] stubs, so dispatch tests are deterministic and
//! no test ever prompts or captures.

use omni_core::device_import::{CaptureResult, CaptureTarget, ScreenCapturePermission};

/// What a stubbed capture run reports: the outcome `screencapture`
/// would have produced.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum CaptureFixture {
    Captured,
    Cancelled,
    Failed,
}

/// Stub the capture process. A stubbed `Captured` writes a small PNG to
/// the requested output so the staging path runs like the real one.
#[cfg(test)]
pub(crate) fn capture_fixture(fixture: CaptureFixture) {
    NEXT_CAPTURE.with_borrow_mut(|slot| *slot = Some(fixture));
}

#[cfg(test)]
pub(crate) fn capture_runs() -> u32 {
    RUNS.with_borrow(|slot| *slot)
}

#[cfg(test)]
pub(crate) fn last_capture_arguments() -> Vec<String> {
    LAST_ARGUMENTS.with_borrow(Clone::clone)
}

#[cfg(test)]
thread_local! {
    static NEXT_CAPTURE: std::cell::RefCell<Option<CaptureFixture>> =
        const { std::cell::RefCell::new(None) };
    static RUNS: std::cell::RefCell<u32> = const { std::cell::RefCell::new(0) };
    static LAST_ARGUMENTS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static PERMISSION: std::cell::RefCell<Option<(ScreenCapturePermission, ScreenCapturePermission)>> =
        const { std::cell::RefCell::new(None) };
}

/// Stub the TCC permission answers: `(preflight, request)`.
#[cfg(test)]
pub(crate) fn permission_fixture(
    preflight: ScreenCapturePermission,
    request: ScreenCapturePermission,
) {
    PERMISSION.with_borrow_mut(|slot| *slot = Some((preflight, request)));
}

/// Whether the app already holds Screen Recording permission — the
/// never-prompting preflight. Under `cfg(test)` this is the installed
/// fixture; a real run calls CoreGraphics.
pub(crate) fn preflight_screen_capture_permission() -> ScreenCapturePermission {
    #[cfg(test)]
    {
        PERMISSION
            .with_borrow(Clone::clone)
            .map(|(preflight, _)| preflight)
            .unwrap_or(omni_core::device_import::ScreenCapturePermission::Granted)
    }
    #[cfg(not(test))]
    {
        omni_core::device_import::preflight_screen_capture_permission()
    }
}

/// Request Screen Recording permission — the system prompt, raised only
/// when a Take Screenshot command is invoked with a denied preflight.
pub(crate) fn request_screen_capture_permission() -> ScreenCapturePermission {
    #[cfg(test)]
    {
        PERMISSION
            .with_borrow(Clone::clone)
            .map(|(_, request)| request)
            .unwrap_or(omni_core::device_import::ScreenCapturePermission::Granted)
    }
    #[cfg(not(test))]
    {
        omni_core::device_import::request_screen_capture_permission()
    }
}

/// Run the capture for `target` writing to `output`, and judge the
/// result (exit code plus the PNG probe). The interactive modes block
/// until the user finishes or cancels, so callers run this off the main
/// thread. Under `cfg(test)` the fixture answers instead.
pub(crate) fn capture_to_file(target: CaptureTarget, output: &std::path::Path) -> CaptureResult {
    let arguments = omni_core::device_import::capture_arguments(target, output);
    // `screencapture` does not create folders, and nothing has made the
    // staging folder before a first import.
    if let Some(folder) = output.parent()
        && let Err(error) = std::fs::create_dir_all(folder)
    {
        omni_core::observability::error(
            "omni_pane::device_import",
            "capture_folder_error",
            format!("Cannot create the capture folder: {error}"),
            None,
        );
        return CaptureResult::Failed;
    }
    #[cfg(test)]
    {
        let fixture = NEXT_CAPTURE
            .with_borrow_mut(|slot| slot.take())
            .unwrap_or(CaptureFixture::Failed);
        RUNS.with_borrow_mut(|slot| *slot += 1);
        LAST_ARGUMENTS.with_borrow_mut(|slot| *slot = arguments);
        match fixture {
            CaptureFixture::Captured => {
                let _ = std::fs::write(output, b"\x89PNG\r\n\x1a\ncaptured-pixels");
                omni_core::device_import::classify_capture(0, output)
            }
            CaptureFixture::Cancelled => {
                let _ = std::fs::remove_file(output);
                omni_core::device_import::classify_capture(1, output)
            }
            CaptureFixture::Failed => CaptureResult::Failed,
        }
    }
    #[cfg(not(test))]
    {
        let status = std::process::Command::new("/usr/sbin/screencapture")
            .args(&arguments)
            .status();
        match status {
            Ok(status) => {
                omni_core::device_import::classify_capture(status.code().unwrap_or(1), output)
            }
            Err(error) => {
                omni_core::observability::error(
                    "omni_pane::device_import",
                    "screencapture_spawn_error",
                    format!("Failed to launch screencapture: {error}"),
                    None,
                );
                CaptureResult::Failed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_creates_its_missing_output_folder() {
        let dir = std::env::temp_dir().join(format!("omni-461-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        capture_fixture(CaptureFixture::Captured);
        let result = capture_to_file(CaptureTarget::EntireScreen, &dir.join("shot.png"));
        assert_eq!(result, CaptureResult::Captured);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_fixture_records_arguments_and_outcomes() {
        let output = std::env::temp_dir().join(format!("omni-461-seam-{}.png", std::process::id()));
        let _ = std::fs::remove_file(&output);
        permission_fixture(
            ScreenCapturePermission::Granted,
            ScreenCapturePermission::Denied,
        );
        assert_eq!(
            preflight_screen_capture_permission(),
            ScreenCapturePermission::Granted
        );
        capture_fixture(CaptureFixture::Captured);
        let before = capture_runs();
        let result = capture_to_file(CaptureTarget::EntireScreen, &output);
        assert!(matches!(result, CaptureResult::Captured));
        assert_eq!(capture_runs(), before + 1);
        let arguments = last_capture_arguments();
        assert!(arguments.contains(&"-x".to_owned()));
        assert!(output.exists(), "a stubbed capture writes the PNG");
        let _ = std::fs::remove_file(&output);

        capture_fixture(CaptureFixture::Cancelled);
        let cancelled = capture_to_file(CaptureTarget::Selection, &output);
        assert!(matches!(cancelled, CaptureResult::Cancelled));
        assert!(!output.exists(), "a cancellation leaves no output behind");
    }
}
