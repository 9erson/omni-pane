//! Application discovery and launch for `Open With…` (#323).
//!
//! The submenu builder and the launch/validation rules are pure,
//! GPUI-free, and unit-tested; the platform layer only feeds them raw
//! AppKit workspace results (registered + default handlers) and executes
//! the chosen handoff (workspace multi-URL application-open, falling
//! back to `open -a`). Launching never touches macOS default file
//! associations, and nothing discovered here is persisted.

use std::path::{Path, PathBuf};

/// Label of the always-present trailing entry that opens the native
/// application picker. Shared with the #324 menu builder so the submenu
/// and the picker label can never drift.
pub(crate) const OTHER_LABEL: &str = omni_core::explorer_menu::OPEN_WITH_OTHER_LABEL;

/// Annotation appended to the default application's display name.
pub(crate) const DEFAULT_SUFFIX: &str = " (default)";

/// One discovered application: its human-readable name and the bundle
/// path used to launch it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppEntry {
    pub(crate) name: String,
    pub(crate) bundle_path: PathBuf,
}

/// One normalized `Open With…` submenu row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmenuItem {
    /// A launchable application; `label` already carries the
    /// ` (default)` annotation when applicable.
    App {
        label: String,
        app: AppEntry,
    },
    Separator,
    Other,
}

/// Human-readable name for an application bundle: its file stem
/// (`/Applications/TextEdit.app` → `TextEdit`).
pub(crate) fn app_name_from_bundle(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Deduplication key: the canonical bundle path when the filesystem can
/// resolve one, the literal path otherwise.
fn canonical_key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_owned())
        .to_string_lossy()
        .into_owned()
}

/// A `.app` path is only usable when it names a directory on disk.
/// Anything else — a plain file, a missing path, a non-`.app` extension —
/// is rejected defensively rather than handed to the workspace.
pub(crate) fn validate_app_bundle(path: &Path) -> bool {
    path.is_dir()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

/// Display label for an entry, with the default annotation applied here
/// (after sorting, so ordering never sees the suffix).
fn display_label(app: &AppEntry, is_default: bool) -> String {
    if is_default {
        format!("{}{DEFAULT_SUFFIX}", app.name)
    } else {
        app.name.clone()
    }
}

/// Normalize raw discovery results into submenu rows: the default
/// application first annotated ` (default)`, the remaining registered
/// handlers sorted alphabetically case-insensitively, deduplicated by
/// canonical bundle path (the default wins when it also appears among
/// the handlers), then a separator, then `Other…` — always, even when
/// nothing was discovered.
pub(crate) fn build_submenu(default: Option<&AppEntry>, handlers: &[AppEntry]) -> Vec<SubmenuItem> {
    let mut rows: Vec<SubmenuItem> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    let mut rest: Vec<&AppEntry> = handlers.iter().collect();
    if let Some(default_app) = default {
        seen.push(canonical_key(&default_app.bundle_path));
        rows.push(SubmenuItem::App {
            label: display_label(default_app, true),
            app: default_app.clone(),
        });
    }
    // Registered handlers, deduped against what is already listed,
    // then sorted case-insensitively by name.
    rest.retain(|app| !seen.contains(&canonical_key(&app.bundle_path)));
    rest.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    for app in rest {
        let key = canonical_key(&app.bundle_path);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        rows.push(SubmenuItem::App {
            label: display_label(app, false),
            app: app.clone(),
        });
    }

    rows.push(SubmenuItem::Separator);
    rows.push(SubmenuItem::Other);
    rows
}

/// The application bundle holding `executable`, if it is in one.
fn bundle_of(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_owned)
}

/// Omni Pane is registered for the files it opens, but offering to open them
/// with itself is noise. Folders keep every handler.
fn without_running_app(
    mut handlers: Vec<AppEntry>,
    running: Option<&Path>,
    files: &[&Path],
) -> Vec<AppEntry> {
    if let Some(running) = running
        && !files.iter().any(|file| file.is_dir())
    {
        let running = canonical_key(running);
        handlers.retain(|app| canonical_key(&app.bundle_path) != running);
    }
    handlers
}

/// The argv for the `open -a` fallback launch: the application bundle
/// followed by every target file, in resolution order.
pub(crate) fn open_a_args(app: &Path, files: &[PathBuf]) -> Vec<String> {
    let mut args = vec!["-a".to_string(), app.display().to_string()];
    args.extend(files.iter().map(|f| f.display().to_string()));
    args
}

/// Launch `files` with `app` without altering default file
/// associations. Returns `false` when the bundle is invalid or every
/// launch path failed, so dispatch can report the failure.
#[cfg(target_os = "macos")]
pub(crate) fn launch_with_app(app: &Path, files: &[PathBuf]) -> bool {
    if !validate_app_bundle(app) {
        return false;
    }
    if launch_via_workspace(app, files) {
        return true;
    }
    launch_via_open_a(app, files)
}

/// `true` when the workspace handoff was accepted; `false` sends the
/// caller to the `open -a` fallback.
#[cfg(target_os = "macos")]
fn launch_via_workspace(app: &Path, files: &[PathBuf]) -> bool {
    use objc2::rc::Retained;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSURL};
    use std::rc::Rc;

    let (Some(app_url), Some(urls)) = (
        NSURL::from_file_path(app),
        files
            .iter()
            .map(NSURL::from_file_path)
            .collect::<Option<Vec<Retained<NSURL>>>>(),
    ) else {
        // Unrepresentable path: fall back to `open -a`.
        return false;
    };
    let url_array = NSArray::from_retained_slice(&urls);
    // Fire-and-forget completion: launch errors surface as `false` only
    // through the `open -a` fallback; the workspace call itself is
    // accepted once the system takes the handoff.
    let completion = Rc::new(block2::RcBlock::new(
        |_app: *mut objc2_app_kit::NSRunningApplication, _err: *mut objc2_foundation::NSError| {},
    ));
    NSWorkspace::sharedWorkspace().openURLs_withApplicationAtURL_configuration_completionHandler(
        &url_array,
        &app_url,
        &NSWorkspaceOpenConfiguration::configuration(),
        Some(&completion),
    );
    true
}

#[cfg(target_os = "macos")]
fn launch_via_open_a(app: &Path, files: &[PathBuf]) -> bool {
    std::process::Command::new("/usr/bin/open")
        .args(open_a_args(app, files))
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn launch_with_app(app: &Path, files: &[PathBuf]) -> bool {
    if !validate_app_bundle(app) {
        return false;
    }
    std::process::Command::new("open")
        .args(open_a_args(app, files))
        .status()
        .is_ok_and(|s| s.success())
}

/// Present the native application picker (`Other…`): an open panel started
/// at `/Applications` and restricted to application bundles, as a sheet on
/// `window`. Resolves to `None` when it is dismissed.
///
/// Call it with no App borrow held. The panel reports through a completion
/// handler, so there is no nested run loop to re-enter GPUI from.
#[cfg(all(target_os = "macos", not(test)))]
async fn choose_app(
    window: Option<objc2::rc::Retained<objc2_app_kit::NSWindow>>,
) -> Option<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSString, NSURL};

    let window = window?;
    let panel = NSOpenPanel::openPanel(MainThreadMarker::new()?);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    if let Some(apps) = NSURL::from_file_path(Path::new("/Applications")) {
        panel.setDirectoryURL(Some(&apps));
    }
    if let Some(bundle_type) = objc2_uniform_type_identifiers::UTType::typeWithIdentifier(
        &NSString::from_str("com.apple.application-bundle"),
    ) {
        panel.setAllowedContentTypes(&objc2_foundation::NSArray::from_retained_slice(&[
            bundle_type,
        ]));
    }
    let (reply, response) = futures::channel::oneshot::channel::<NSModalResponse>();
    let reply = std::cell::Cell::new(Some(reply));
    let handler = block2::RcBlock::new(move |response: NSModalResponse| {
        if let Some(reply) = reply.take() {
            let _ = reply.send(response);
        }
    });
    panel.beginSheetModalForWindow_completionHandler(&window, &handler);
    if response.await.ok()? != NSModalResponseOK {
        return None;
    }
    panel
        .URLs()
        .firstObject()
        .and_then(|url| url.path())
        .map(|p| PathBuf::from(p.to_string()))
}

#[cfg(all(not(target_os = "macos"), not(test)))]
async fn choose_app(_window: Option<()>) -> Option<PathBuf> {
    None
}

/// Windowed tests answer the picker from a queue and count its showings.
#[cfg(test)]
pub(crate) mod fixture {
    use std::{cell::RefCell, path::PathBuf};

    thread_local! {
        static SHOWN: RefCell<usize> = const { RefCell::new(0) };
        static ANSWER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// The next picker returns `app`; unanswered pickers are dismissed.
    pub(crate) fn answer(app: PathBuf) {
        ANSWER.with_borrow_mut(|next| *next = Some(app));
    }

    pub(crate) fn shown() -> usize {
        SHOWN.with_borrow(|count| *count)
    }

    pub(super) fn show() -> Option<PathBuf> {
        SHOWN.with_borrow_mut(|count| *count += 1);
        ANSWER.with_borrow_mut(Option::take)
    }
}

/// Toast for a failed Open With launch (#336): concise, count-aware,
/// never silent. One file names it; several report the count.
pub(crate) fn failure_message(files: &[PathBuf]) -> String {
    match files.len() {
        1 => format!("Open With failed for {}", files[0].display()),
        n => format!("Open With failed for {n} files"),
    }
}

/// How the `Other…` handoff ended. `Canceled` is silent; anything else
/// may be reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerOutcome {
    /// The picker was dismissed without a choice.
    Canceled,
    /// The chosen application accepted all target files.
    Launched,
    /// A choice was made but the launch could not be handed off.
    Failed,
}

/// Discover applications that can open the given files and normalize
/// them into `Open With…` submenu rows: the default application first
/// annotated ` (default)`, remaining common registered handlers sorted,
/// separator, `Other…`. The lookup runs for the lead target file URL,
/// intersected across every existing file so multi-selections only list
/// handlers that can open all of them. Purely local AppKit workspace
/// calls; nothing is persisted.
#[cfg(target_os = "macos")]
pub(crate) fn discover_apps(files: &[PathBuf]) -> Vec<SubmenuItem> {
    use objc2::rc::Retained;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSURL;

    let existing: Vec<&Path> = files
        .iter()
        .filter(|f| f.exists())
        .map(|f| f.as_path())
        .collect();
    let Some(_lead) = existing.first() else {
        return build_submenu(None, &[]);
    };
    let urls: Option<Vec<Retained<NSURL>>> = existing.iter().map(NSURL::from_file_path).collect();
    let Some(urls) = urls else {
        return build_submenu(None, &[]);
    };
    let lead_url = &urls[0];
    let workspace = NSWorkspace::sharedWorkspace();
    let default = workspace
        .URLForApplicationToOpenURL(lead_url)
        .and_then(|url| url.path())
        .map(|p| PathBuf::from(p.to_string()));
    // Common handlers: registered for the lead file, then narrowed to
    // bundles present for every other target.
    let mut common: Option<Vec<String>> = None;
    for url in &urls {
        let paths: Vec<String> = workspace
            .URLsForApplicationsToOpenURL(url)
            .to_vec()
            .iter()
            .filter_map(|u| u.path().map(|p| p.to_string()))
            .collect();
        common = Some(match common {
            None => paths,
            Some(prev) => prev.into_iter().filter(|p| paths.contains(p)).collect(),
        });
    }
    let mut handlers: Vec<AppEntry> = common
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let path = PathBuf::from(p);
            AppEntry {
                name: app_name_from_bundle(&path),
                bundle_path: path,
            }
        })
        .collect();
    let running = std::env::current_exe().ok().and_then(|exe| bundle_of(&exe));
    handlers = without_running_app(handlers, running.as_deref(), &existing);
    let default_entry = default.map(|bundle_path| AppEntry {
        name: app_name_from_bundle(&bundle_path),
        bundle_path,
    });
    // build_submenu dedupes and orders: the default is positioned and
    // annotated, the other handlers sorted after it.
    build_submenu(default_entry.as_ref(), &handlers)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn discover_apps(_files: &[PathBuf]) -> Vec<SubmenuItem> {
    build_submenu(None, &[])
}

/// The full `Other…` handoff: pick an application bundle, validate it
/// defensively, then launch all resolved target files with it. The picker
/// opens from a spawned task, after the calling update has returned, and
/// `on_outcome` reports back in a fresh one.
pub(crate) fn pick_and_launch<E: 'static>(
    files: Vec<PathBuf>,
    w: &mut gpui::Window,
    cx: &mut gpui::Context<E>,
    on_outcome: impl FnOnce(&mut E, PickerOutcome, &mut gpui::Context<E>) + 'static,
) {
    #[cfg(all(target_os = "macos", not(test)))]
    let window = crate::ui::native_window_view(w).and_then(|view| view.window());
    cx.spawn_in(w, async move |weak, cx| {
        // One-tick yield so the presenting update's borrow is released before
        // AppKit takes over (#274/#337 hygiene).
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1))
            .await;
        #[cfg(test)]
        let app = fixture::show();
        #[cfg(not(test))]
        let app = choose_app(window).await;
        let outcome = match app {
            None => {
                restore_workspace_focus();
                PickerOutcome::Canceled
            }
            Some(app) if validate_app_bundle(&app) && launch_with_app(&app, &files) => {
                PickerOutcome::Launched
            }
            Some(_) => PickerOutcome::Failed,
        };
        let _ = weak.update(cx, |this, cx| on_outcome(this, outcome, cx));
    })
    .detach();
}

/// Re-focus Omni Pane after the picker is dismissed without a choice.
#[cfg(all(target_os = "macos", not(test)))]
fn restore_workspace_focus() {
    use objc2_app_kit::NSApplication;
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).activate();
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn restore_workspace_focus() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, path: &str) -> AppEntry {
        AppEntry {
            name: name.to_string(),
            bundle_path: PathBuf::from(path),
        }
    }

    fn labels(rows: &[SubmenuItem]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                SubmenuItem::App { label, .. } => label.clone(),
                SubmenuItem::Separator => "<sep>".to_string(),
                SubmenuItem::Other => OTHER_LABEL.to_string(),
            })
            .collect()
    }

    fn create_bundle(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(format!("{name}.app"));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn the_running_app_is_not_offered_for_files_but_stays_default_and_folder_handler() {
        let dir = tempfile::tempdir().unwrap();
        let running = create_bundle(dir.path(), "Omni Pane");
        let file = dir.path().join("a.md");
        std::fs::write(&file, b"a").unwrap();
        let handlers = vec![
            app("Omni Pane", running.to_str().unwrap()),
            app("BBEdit", "/Applications/BBEdit.app"),
        ];
        let names = |apps: Vec<AppEntry>| apps.into_iter().map(|a| a.name).collect::<Vec<_>>();
        let files = [file.as_path()];
        let offered = without_running_app(handlers.clone(), Some(&running), &files);
        assert_eq!(names(offered.clone()), vec!["BBEdit"]);
        // Made the default by the user, it is still shown as the default.
        let rows = build_submenu(Some(&handlers[0]), &offered);
        assert_eq!(
            labels(&rows),
            vec!["Omni Pane (default)", "BBEdit", "<sep>", OTHER_LABEL]
        );
        let folders = [dir.path()];
        assert_eq!(
            names(without_running_app(
                handlers.clone(),
                Some(&running),
                &folders
            )),
            vec!["Omni Pane", "BBEdit"]
        );
        // Run outside a bundle there is nothing to drop.
        assert_eq!(without_running_app(handlers, None, &files).len(), 2);
    }

    #[test]
    fn the_running_bundle_is_found_above_its_executable() {
        assert_eq!(
            bundle_of(Path::new("/A/Omni Pane.app/Contents/MacOS/omni-pane")),
            Some(PathBuf::from("/A/Omni Pane.app"))
        );
        assert_eq!(bundle_of(Path::new("/repo/target/debug/omni-pane")), None);
    }

    #[test]
    fn default_first_annotated_and_rest_sorted_case_insensitively() {
        let default = app("TextEdit", "/Applications/TextEdit.app");
        let handlers = [
            app("zshEdit", "/Applications/zshEdit.app"),
            app("Alpha", "/Applications/Alpha.app"),
            app("beta", "/Applications/beta.app"),
        ];
        let rows = build_submenu(Some(&default), &handlers);
        assert_eq!(
            labels(&rows),
            vec![
                "TextEdit (default)",
                "Alpha",
                "beta",
                "zshEdit",
                "<sep>",
                OTHER_LABEL,
            ]
        );
    }

    #[test]
    fn duplicate_bundle_paths_are_deduped_with_default_winning() {
        let default = app("TextEdit", "/Applications/TextEdit.app");
        let handlers = [
            app("TextEdit", "/Applications/TextEdit.app"),
            app("BBEdit", "/Applications/BBEdit.app"),
            app("BBEdit Alias", "/Applications/BBEdit.app"),
        ];
        let rows = build_submenu(Some(&default), &handlers);
        assert_eq!(
            labels(&rows),
            vec!["TextEdit (default)", "BBEdit", "<sep>", OTHER_LABEL]
        );
    }

    #[test]
    fn other_is_always_present_even_with_zero_handlers() {
        let rows = build_submenu(None, &[]);
        assert_eq!(labels(&rows), vec!["<sep>", OTHER_LABEL]);

        let rows = build_submenu(Some(&app("Only", "/Applications/Only.app")), &[]);
        assert_eq!(labels(&rows), vec!["Only (default)", "<sep>", OTHER_LABEL]);
    }

    #[test]
    fn bundle_validation_rejects_non_app_paths_and_files() {
        let dir = std::env::temp_dir().join(format!("omni-open-with-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bundle = create_bundle(&dir, "Good");
        assert!(validate_app_bundle(&bundle));

        let not_app = dir.join("Bad");
        std::fs::create_dir_all(&not_app).unwrap();
        assert!(!validate_app_bundle(&not_app));

        let missing = dir.join("Missing.app");
        assert!(!validate_app_bundle(&missing));

        let plain_file = dir.join("plain.txt");
        std::fs::write(&plain_file, b"x").unwrap();
        assert!(!validate_app_bundle(&plain_file));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn launch_with_invalid_bundle_is_rejected_defensively() {
        let missing = PathBuf::from("/definitely/Not There.app");
        let files = vec![PathBuf::from("/tmp/report.md")];
        assert!(!launch_with_app(&missing, &files));
    }

    #[test]
    fn open_a_fallback_passes_bundle_then_every_file() {
        let args = open_a_args(
            Path::new("/Applications/TextEdit.app"),
            &[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")],
        );
        assert_eq!(
            args,
            vec!["-a", "/Applications/TextEdit.app", "/tmp/a.md", "/tmp/b.md"]
        );
    }

    #[test]
    fn discovery_without_existing_files_falls_back_to_other_only() {
        let rows = discover_apps(&[PathBuf::from("/definitely/missing.txt")]);
        assert_eq!(labels(&rows), vec!["<sep>", OTHER_LABEL]);
    }

    #[test]
    fn bundle_names_come_from_the_file_stem() {
        assert_eq!(
            app_name_from_bundle(Path::new("/Applications/TextEdit.app")),
            "TextEdit"
        );
        assert_eq!(app_name_from_bundle(Path::new("/")), "/");
    }

    #[test]
    fn failure_message_is_count_aware() {
        assert_eq!(
            failure_message(&[PathBuf::from("/tmp/a.md")]),
            "Open With failed for /tmp/a.md"
        );
        assert_eq!(
            failure_message(&[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")]),
            "Open With failed for 2 files"
        );
    }
}
