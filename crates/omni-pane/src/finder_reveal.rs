//! Finder reveal for `Show in Finder` (#322).
//!
//! Pure, GPUI-free target filtering and toast wording live here so they
//! stay testable without GPUI; the platform handoff itself activates the
//! workspace multi-URL file-viewer API on macOS so single and multi
//! selections reveal together in one Finder window, falling back to
//! `open -R` when URL construction fails (or as the only path elsewhere).
//! Failure is reported, never silent: dispatch shows a transient toast.

use std::path::{Path, PathBuf};

use crate::file_target::FileTarget;

/// Keep only the resolved targets that still exist on disk, in resolution
/// order. A missing target (deleted or moved since resolution) is dropped
/// rather than failing the whole reveal.
pub(crate) fn existing_reveal_paths(targets: &[FileTarget]) -> Vec<PathBuf> {
    targets
        .iter()
        .filter(|t| t.exists)
        .map(|t| t.path.clone())
        .collect()
}

/// Reveal the existing targets in Finder with items highlighted. Returns
/// `false` when nothing could be revealed (no target exists, or the
/// handoff failed) so dispatch can show the failure toast.
pub(crate) fn reveal_in_finder(targets: &[FileTarget]) -> bool {
    let paths = existing_reveal_paths(targets);
    if paths.is_empty() {
        return false;
    }
    #[cfg(test)]
    if RECORDED_REVEALS.with(|slot| {
        if let Some(log) = slot.borrow_mut().as_mut() {
            log.extend(paths.iter().cloned());
            true
        } else {
            false
        }
    }) {
        return true;
    }
    reveal_paths(&paths.iter().map(|p| p.as_path()).collect::<Vec<_>>())
}

#[cfg(test)]
thread_local! {
    /// Opt-in recorder so windowed dispatch tests verify Finder handoffs
    /// without opening real Finder windows.
    static RECORDED_REVEALS: std::cell::RefCell<Option<Vec<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn begin_reveal_capture() {
    RECORDED_REVEALS.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
}

#[cfg(test)]
pub(crate) fn take_reveal_capture() -> Vec<PathBuf> {
    RECORDED_REVEALS.with(|slot| slot.borrow_mut().take().unwrap_or_default())
}

/// The file manager opens the folders the items are in; selecting them has no
/// command every one of them understands.
#[cfg(not(target_os = "macos"))]
fn reveal_paths(paths: &[&Path]) -> bool {
    let folders: std::collections::BTreeSet<&Path> =
        paths.iter().filter_map(|path| path.parent()).collect();
    folders
        .iter()
        .all(|folder| omni_core::external_open::open_with_default(folder).is_ok())
}

#[cfg(target_os = "macos")]
fn reveal_paths(paths: &[&Path]) -> bool {
    use objc2::rc::Retained;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSArray, NSURL};

    if let Some(urls) = paths
        .iter()
        .map(|p| NSURL::from_file_path(p))
        .collect::<Option<Vec<Retained<NSURL>>>>()
    {
        let array = NSArray::from_retained_slice(&urls);
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&array);
        return true;
    }
    // Non-UTF-8 or otherwise unrepresentable path: `open -R` fallback.
    reveal_via_open(paths)
}

/// Reveal with the `open -R` CLI: the documented fallback when the
/// workspace activation API is unavailable.
#[cfg(target_os = "macos")]
fn reveal_via_open(paths: &[&Path]) -> bool {
    std::process::Command::new("open")
        .arg("-R")
        .args(paths)
        .status()
        .is_ok_and(|s| s.success())
}

/// Toast for a failed reveal: concise, count-aware, never silent.
pub(crate) fn reveal_failure_message(count: usize) -> String {
    let place = if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "the file manager"
    };
    match count {
        1 => format!("Couldn't reveal item in {place}"),
        n => format!("Couldn't reveal {n} items in {place}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("omni-finder-reveal-{}-{name}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn target(path: PathBuf, exists: bool) -> FileTarget {
        FileTarget {
            path,
            folder: false,
            exists,
        }
    }

    #[test]
    fn only_existing_targets_survive_filtering_in_order() {
        let real = file("kept.txt");
        let missing = PathBuf::from("/definitely/missing");
        let filtered = existing_reveal_paths(&[
            target(missing.clone(), false),
            target(real.clone(), true),
            target(PathBuf::from("/also/missing"), false),
        ]);
        assert_eq!(filtered, vec![real]);
    }

    #[test]
    fn empty_or_all_missing_targets_do_not_reveal() {
        let missing = [target(PathBuf::from("/gone"), false)];
        assert!(!reveal_in_finder(&[]));
        assert!(!reveal_in_finder(&missing));
    }

    #[test]
    fn existing_targets_reveal() {
        let real = file("reveal.txt");
        begin_reveal_capture();
        assert!(reveal_in_finder(&[target(real.clone(), true)]));
        // The recorded handoff names the existing target.
        assert_eq!(take_reveal_capture(), vec![real]);
    }

    #[test]
    fn failure_message_is_count_aware() {
        assert_eq!(reveal_failure_message(1), "Couldn't reveal item in Finder");
        assert_eq!(
            reveal_failure_message(3),
            "Couldn't reveal 3 items in Finder"
        );
    }
}
