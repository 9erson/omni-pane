// The test binary's unwind tables exceed the 16MB that ld's compact unwind
// format can encode; ld says so on every test build.
#![cfg_attr(all(test, target_os = "macos"), allow(linker_messages))]
// Code only macOS's own features reach stays compiled everywhere; the macOS
// build still reports what nothing uses.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
// A release is started from a folder or the taskbar, without a console.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(test)]
mod accessibility_app_test;
#[cfg(test)]
mod accessibility_dialogs_test;
#[cfg(test)]
mod accessibility_explorer_test;
#[cfg(test)]
mod accessibility_status_test;
#[cfg(test)]
mod accessibility_tabs_test;
#[cfg(test)]
mod accessibility_test;
#[cfg(test)]
mod accessibility_tree;
#[cfg(test)]
mod archive_convert_test;
#[cfg(test)]
mod archive_dispatch_test;
#[cfg(test)]
mod archive_selection_test;
mod archive_sheet;
#[cfg(test)]
mod archive_sheet_test;
mod audio;
#[cfg(test)]
mod audio_dispatch_test;
mod audio_join;
mod audio_tag_sheet;
#[cfg(test)]
mod batch_convert_test;
#[cfg_attr(not(target_os = "macos"), path = "unavailable/browser.rs")]
mod browser;
#[cfg(all(target_os = "macos", not(test)))]
mod camera_native;
// `camera_native` is its only user, so test builds would report it unused.
#[cfg(all(target_os = "macos", test))]
use objc2_av_foundation as _;
#[cfg(test)]
mod clipboard_dispatch_test;
mod clipboard_import;
mod command_registry;
mod commands;
mod completions;
mod conflict_sheet;
mod convert_sheet;
#[cfg(test)]
mod convert_sheet_test;
mod convert_viewer;
mod copy_target;
mod crash_report;
#[cfg(test)]
mod crash_report_test;
#[cfg(test)]
mod device_dispatch_test;
mod device_import;
#[cfg(all(target_os = "macos", not(test)))]
mod device_native;
#[cfg(test)]
mod perf_baseline_test;
// Test builds leave the native module, and so its frameworks, out.
#[cfg(all(target_os = "macos", test))]
use objc2_image_capture_core as _;
#[cfg(all(target_os = "macos", test))]
use objc2_quartz as _;
#[cfg(test)]
mod doc_edit_test;
mod docx;
mod docx_edit;
mod docx_patch;
mod drag;
#[cfg(test)]
mod duplicate_tab_test;
#[cfg(test)]
mod ebook_test;
mod editor;
#[cfg(test)]
mod editor_a11y_test;
#[cfg(test)]
mod editor_apply_test;
mod editor_find;
#[cfg(test)]
mod editor_find_test;
#[cfg(test)]
mod editor_pin_test;
#[cfg(test)]
mod editor_save_test;
#[cfg(test)]
mod editor_token_test;
#[cfg(test)]
mod editor_view_test;
#[cfg(test)]
mod editor_watch_test;
mod engines;
mod epub;
#[cfg(test)]
mod epub_dispatch_test;
#[cfg(test)]
mod epub_export_test;
#[cfg(test)]
mod epub_focus_test;
#[cfg(test)]
mod epub_position_test;
#[cfg(test)]
mod epub_prefs_test;
mod epub_reader;
#[cfg(test)]
mod epub_reader_test;
#[cfg(test)]
mod epub_selection_test;
#[cfg(test)]
mod epub_text_export_test;
#[cfg(test)]
mod export_menu_test;
#[cfg(all(test, target_os = "macos"))]
mod export_pdf_test;
mod external;
#[cfg(test)]
mod odt_dispatch_test;
mod odt_edit;

#[cfg(test)]
mod command_offer_test;
#[cfg(test)]
mod explorer_focus_test;
#[cfg(test)]
mod favorites_expansion_test;
#[cfg(test)]
mod favorites_sync_test;
mod file_dialog;
mod file_target;
mod file_watch;
mod files;
#[cfg(test)]
mod files_add_folder_test;
#[cfg(test)]
mod files_batch_test;
#[cfg(test)]
mod files_click_test;
#[cfg(test)]
mod files_creation_menu_test;
#[cfg(test)]
mod files_delete_selection_test;
#[cfg(test)]
mod files_inline_rename_test;
#[cfg(test)]
mod files_navigation_test;
#[cfg(test)]
mod files_path_bar_test;
#[cfg(test)]
mod files_sidebar_path_bar_test;
#[cfg(test)]
mod files_undo_test;
#[cfg(test)]
mod files_volumes_test;
mod find_roots;
#[cfg(test)]
mod find_roots_panel_test;
mod finder_reveal;
mod font;
#[cfg(test)]
mod font_test;
#[cfg(test)]
mod frame_pacing_test;
#[cfg(target_os = "macos")]
mod gestures;
#[cfg(test)]
mod hidden_files_test;
#[cfg_attr(not(target_os = "macos"), path = "unavailable/html_preview.rs")]
mod html_preview;
mod icons;
#[cfg(test)]
mod image_export_test;
#[cfg(test)]
mod image_markup_test;
#[cfg(test)]
mod image_representations_test;
#[cfg(test)]
mod image_view_test;
#[cfg(test)]
mod image_vision_test;
mod images_pdf;
#[cfg(test)]
mod images_pdf_test;
mod import_copy;
#[cfg(test)]
mod import_lifecycle_test;
mod inspector;
#[cfg(test)]
mod inspector_dispatch_test;
mod jobs;
mod jobs_popover;
#[cfg(test)]
mod jobs_test;
mod json_tree;
mod large_file;
mod live_preview;
#[cfg(all(test, target_os = "macos"))]
mod main_thread_test;
mod markdown;
#[cfg(test)]
mod media_a11y_test;
mod media_inspector;
#[cfg(test)]
mod media_inspector_test;
mod menu_bar;
#[cfg(test)]
mod menu_dispatch_test;
mod menu_refresh;
mod metadata_export;
#[cfg(test)]
mod metadata_export_test;
mod metadata_sheet;
#[cfg(test)]
mod metadata_sheet_test;
mod model3d;
#[cfg(target_os = "macos")]
mod native_accessibility;
#[cfg(target_os = "macos")]
mod native_menu;
mod native_overlay;
mod offer;
mod open_with;
mod palette;
#[cfg(test)]
mod palette_gate_test;
mod pane_menu;
mod pane_popover;
mod password_sheet;
#[cfg(test)]
mod password_sheet_test;
mod pdf;
#[cfg(test)]
mod pdf_pipeline_test;
#[cfg(test)]
mod perf_wrap_test;
#[cfg(test)]
mod pipeline_test;
mod platform;
#[cfg(test)]
mod presentation_test;
#[cfg(test)]
mod presets_test;
mod presets_ui;
#[cfg_attr(not(target_os = "macos"), path = "unavailable/print.rs")]
mod print;
#[cfg(all(test, target_os = "macos"))]
mod print_dispatch_test;
#[cfg(not(target_os = "macos"))]
mod prompt;
mod quit;
mod reading;
#[cfg(test)]
mod reveal_activation_test;
mod rtf_edit;
mod save_flow;
mod score;
#[cfg_attr(not(test), allow(dead_code))]
mod score_engine;
#[cfg(test)]
mod score_export_test;
mod score_source;
#[cfg(test)]
mod score_source_test;
#[cfg(test)]
mod score_test;
#[cfg(test)]
mod score_transform_test;
mod settings_panel;
mod share;
#[cfg(test)]
mod sheet_batch_paste_test;
#[cfg(test)]
mod sheet_cell_edit_test;
#[cfg(test)]
mod sheet_column_resize_test;
#[cfg(test)]
mod sheet_filter_chips_test;
#[cfg(test)]
mod sheet_find_test;
#[cfg(test)]
mod sheet_formula_bar_test;
#[cfg(test)]
mod sheet_go_to_test;
mod sheet_merge;
#[cfg(test)]
mod sheet_save_close_test;
#[cfg(test)]
mod sheet_sort_click_test;
#[cfg(test)]
mod sheet_structure_test;
#[cfg(test)]
mod sheet_test_support;
mod shortcuts_sheet;
#[cfg(test)]
mod sidebar_keyboard_test;
#[cfg(test)]
mod sidebar_open_test;
mod slides;
#[cfg(test)]
mod slides_test;
mod slideshow;
#[cfg(not(test))]
mod smoke;
#[cfg(test)]
mod source_wrap_test;
mod speech;
#[cfg(test)]
mod speech_share_dispatch_test;
#[cfg(test)]
mod still_dispatch_test;
#[cfg(test)]
mod support_dir_test;
mod surface_a11y;
mod svg_raster;
#[cfg(test)]
mod svg_viewer_test;
mod tab_capabilities;
#[cfg(test)]
mod tab_capabilities_test;
#[cfg(test)]
mod tab_dispatch_test;
#[cfg(test)]
mod tab_gesture_test;
mod tab_menu;
#[cfg(test)]
mod tab_reveal_test;
#[cfg(test)]
mod tab_toolbar_test;
mod tab_view;
mod terminal;
mod text_input;
#[cfg(test)]
mod title_strip_test;
mod toolbar;
mod tooltip;
mod ui;
mod update;
#[cfg(test)]
mod update_test;
mod video;
mod video_edit;
mod viewer;
#[cfg(test)]
mod viewer_a11y_test;
mod viewer_commands;
#[cfg(test)]
mod viewer_commands_test;
#[cfg(test)]
mod viewer_focus_test;
#[cfg(test)]
mod viewer_menu_dispatch_test;
mod viewer_shell;
#[cfg(test)]
mod viewer_tooltip_test;
#[cfg_attr(not(target_os = "macos"), path = "unavailable/web_capture.rs")]
mod web_capture;
#[cfg(target_os = "macos")]
mod web_delegate;
#[cfg_attr(not(target_os = "macos"), path = "unavailable/web_pdf.rs")]
mod web_pdf;
#[cfg(target_os = "macos")]
mod webview;
mod workspace;
#[cfg(test)]
mod workspace_flow_test;
mod xlsx;

use browser::Browser;
use commands::{Command, Overlay};
use files::{FileEvent, Files};
use gpui::{prelude::*, *};
use gpui_component::{Root, Theme};
use omni_core::{Id, MediaState, Resource, Session, Settings, Store};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
use terminal::Terminal;

struct Database(Store);
impl Global for Database {}
struct Preferences(Settings);
impl Global for Preferences {}

fn home() -> PathBuf {
    omni_core::app_paths::home()
}
/// The app's data folder. Every file the app keeps of its own lives under it,
/// so a new store must build its path from here rather than from the home
/// folder.
#[cfg(not(test))]
fn support() -> PathBuf {
    smoke::folder().unwrap_or_else(omni_core::app_paths::support_dir)
}
/// Test builds never resolve to the real data folder: each test thread gets a
/// temp folder of its own, removed when the thread ends.
#[cfg(test)]
fn support() -> PathBuf {
    thread_local! {
        static SUPPORT: tempfile::TempDir =
            tempfile::tempdir().expect("temp app data folder for tests");
    }
    SUPPORT.with(|dir| dir.path().to_path_buf())
}
// Windowed tests redirect the settings file to a temp path (or an
// intentionally unwritable one for rollback tests) so they never touch the
// real user settings (thread-local: each `cargo test` runs on its own
// thread, so the default is `None` per test). #354 test-only seam.
#[cfg(test)]
thread_local! {
    static TEST_SETTINGS_FILE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_settings_file(path: PathBuf) {
    TEST_SETTINGS_FILE.with(|slot| *slot.borrow_mut() = Some(path));
}
#[cfg(test)]
pub(crate) fn clear_test_settings_file() {
    TEST_SETTINGS_FILE.with(|slot| *slot.borrow_mut() = None);
}
fn settings_file() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_SETTINGS_FILE.with(|slot| slot.borrow().clone()) {
        return p;
    }
    support().join("settings.toml")
}
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

use tab_view::TabView;

struct Workspace {
    /// Files being inspected for a conversion sheet; replaced or dropped to
    /// cancel.
    probe_task: Option<gpui::Task<()>>,
    // GPUI rebuilds the handle between mouse-down and the drag threshold.
    resize_origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    id: i64,
    /// The title last given to the window.
    window_title: String,
    state: Session,
    views: HashMap<Id, TabView>,
    readings: HashMap<Id, reading::Snapshot>,
    buffers: omni_core::buffers::DocumentBuffers,
    explorer: Entity<Files>,
    /// Explorer surface focused when the palette opened (sidebar or a
    /// directory tab), captured so palette-dispatched Copy Path still
    /// resolves the Explorer-focused selection after focus moves to the
    /// palette input. Cleared whenever the overlay dismisses.
    palette_files_focus: Option<Entity<Files>>,
    /// What held keyboard focus when the palette opened, so palette Undo /
    /// Redo forward to it like ⌘Z / ⌘⇧Z would (#500).
    palette_prior_focus: Option<gpui::FocusHandle>,
    focus: FocusHandle,
    zen: omni_core::ZenSidebar,
    overlay: Option<Overlay>,
    /// A crash report waiting for the open dialog to close.
    pending_crash: Option<omni_core::crash::CrashReport>,
    /// Held by the overlay's dialog, so Tab stays inside it.
    overlay_focus: gpui::FocusHandle,
    /// What had focus, and on which tab, before the open overlay.
    focus_before_overlay: Option<(gpui::FocusHandle, omni_core::Id)>,
    settings: Settings,
    pending: Option<Task<()>>,
    /// A question about one editor's file is on screen; others wait.
    editor_prompt: bool,
    previews: HashMap<Id, live_preview::Preview>,
    /// The pages of tabs whose score is an editor document (#671).
    scores: HashMap<Id, Entity<score::ScoreView>>,
    /// Open editor find bars by tab. Runtime-only.
    find_bars: HashMap<Id, editor_find::FindBar>,
    last_find: Option<editor_find::LastFind>,
    /// Skippable auto-inserted closers by editor tab (#507).
    auto_pairs: HashMap<Id, omni_core::auto_pair::AutoPairs>,
    /// Columns the Tab key indents by, by editor tab.
    editor_indents: HashMap<Id, usize>,
    /// Cursor and scroll by editor tab (#504).
    editor_positions: HashMap<Id, editor::EditorPosition>,
    /// Whether each tab's editor wraps long lines (#733). Runtime-only
    /// per-tab state; a tab without an entry wraps.
    tab_wrap: HashMap<Id, bool>,
    visible: Vec<Id>,
    drag_target: Option<(Id, Option<(bool, bool)>)>,
    drag_ui: std::cell::RefCell<drag::DragUiState>,
    /// Per-window, in-memory most-recent-first record of executed palette
    /// rows feeding the palette's ranking. Never persisted.
    command_mru: palette::CommandMru,
    preset_manager: presets_ui::PresetManager,
    /// Set while a toolbar is built or runs a command: see
    /// [`Workspace::multi_selection_for`].
    toolbar_scope: std::cell::Cell<bool>,
    /// Keyboard place and last layout of each tab's toolbar. Runtime only.
    toolbar_nav: std::cell::RefCell<HashMap<Id, std::rc::Rc<toolbar::row::ToolbarNav>>>,
    /// Per-window memoization cache for [`Workspace::command_gate`] (#655):
    /// path-sniffed viewer facts keyed on metadata stamp and untitled-buffer
    /// JSON sniff keyed on `(doc, revision)`. Never persisted.
    command_gate_cache: std::cell::RefCell<command_registry::CommandGateCache>,
    /// Per-window floating toast pill stack (runtime-only).
    toasts: omni_core::ToastStack,
    /// The app-scoped background job manager, shared by every window.
    jobs: Entity<jobs::JobManager>,
    /// Active inline rename editor for either the active tab title or the inspector.
    inline_rename: Option<InlineRename>,
    /// Per-window Inspector section collapse state (Preview, Outline,
    /// Metadata). Defaults expanded; runtime-only, never persisted.
    inspector_kind: inspector::DetectedKind,
    inspector_checksum: omni_core::checksum::ChecksumCache,
    inspector_folder_stats: inspector::InspectorFolderStatsCache,
    inspector_git: inspector::InspectorGitCache,
    inspector_pdf_thumb: inspector::InspectorPdfThumbCache,
    source_info: omni_core::source_info::SourceInfo,
    inspector_sections: inspector::InspectorSections,
    /// Window-runtime Get Info inspected-target state (#309, #519): current
    /// override path, pin toggle, and deduplicated history (capped at 8).
    /// Pinning suspends tab-activation and Explorer-selection clears;
    /// runtime-only, never persisted.
    inspected: omni_core::inspector_target::InspectorTargetState,
    /// #331: ephemeral Get Info multi-selection override, set when ⌘I runs
    /// on two or more selected items. Cleared alongside `inspected`;
    /// runtime-only, never persisted.
    inspected_multi: Option<Vec<std::path::PathBuf>>,
    /// Balanced count of workspace-registered controlled popovers currently
    /// open. Ephemeral runtime-only state, never persisted; it feeds the
    /// shared browser-visibility predicate so GPU-rendered popovers are never
    /// covered by embedded native browser views.
    open_popovers: omni_core::browser_visibility::PopoverCounter,
    /// Live non-macOS pane `⋯` controlled popover (the GPUI-rendered
    /// fallback for the native AppKit popup). Runtime-only, never persisted;
    /// its lifecycle drives [`Self::open_popovers`].
    pane_menu_popover: Option<crate::pane_popover::PaneMenuPopover>,
    /// Live shared Style popover (#720, #722) for images and PDFs.
    style_popover: Option<crate::toolbar::style_popover::StylePopover>,
    /// Full-screen Slideshow session (#462). Ephemeral, never persisted.
    slideshow: crate::slideshow::SlideShow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenameTarget {
    Tab(Id),
    Inspector(Id),
}

pub(crate) struct InlineRename {
    target: RenameTarget,
    path: PathBuf,
    input: Entity<gpui_component::input::InputState>,
    _sub: gpui::Subscription,
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// The window exists once the task finishes. Await it before opening another
/// or looking for a window: both the cascade offset and [`open_paths`] read
/// the windows already open.
fn open_window(saved: Option<(i64, Session)>, paths: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    let (id, state) = saved.unwrap_or_else(|| {
        let state = Session::default();
        let id = cx
            .global::<Database>()
            .0
            .insert(&state)
            .unwrap_or_else(|e| {
                omni_core::observability::error(
                    "omni_pane::main",
                    "session_insert_error",
                    format!("{e}"),
                    None,
                );
                0
            });
        (id, state)
    });
    let mut bounds = Bounds::centered(None, size(px(1040.), px(720.)), cx);
    let offset = px((cx.windows().len() % 6) as f32 * 20.);
    bounds.origin += point(offset, offset);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(460.), px(280.))),
        // The title strip is the title bar on macOS. Elsewhere the system
        // draws its own above it.
        titlebar: Some(TitlebarOptions {
            title: Some("Omni Pane".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(12.), px(9.))),
        }),
        window_decorations: Some(WindowDecorations::Server),
        app_id: Some("omni-pane".into()),
        // Playback and streaming output keep their frame rate in a window
        // that is not in front.
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        // GPUI test windows panic on raw window access.
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(view) = ui::native_window_view(window) {
            native_accessibility::keep_embedded_views(view);
        }
        let _window_open = omni_core::workflow::span("window_open");
        let workspace = cx.new(|cx| Workspace::new(id, state, paths, window, cx));
        cx.new(|cx| Root::new(workspace, window, cx))
    });
    cx.spawn(async move |_| match opening.await {
        Ok(window) => quit::track_window(window.into()),
        Err(error) => omni_core::observability::error(
            "omni_pane::main",
            "window_open_error",
            format!("Cannot open window: {error:#}"),
            None,
        ),
    })
}

fn open_paths(paths: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    if paths.is_empty() {
        return Task::ready(());
    }
    if let Some(handle) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    {
        let _ = handle.update(cx, |_, w, cx| {
            if let Ok(view) = Root::read(w, cx).view().clone().downcast::<Workspace>() {
                view.update(cx, |this, cx| this.open_paths(paths, w, cx));
                w.activate_window();
            }
        });
        Task::ready(())
    } else {
        open_window(None, paths, cx)
    }
}

/// The window without its root view's type. Updating through a typed handle
/// holds the root, and a keystroke dispatched meanwhile updates it again.
#[cfg(test)]
fn untyped(window: impl std::borrow::Borrow<gpui::WindowHandle<Root>>) -> gpui::AnyWindowHandle {
    (*window.borrow()).into()
}

/// PDFium and the file watcher wake tasks from their own threads, which the
/// test scheduler rejects unless parking is allowed.
#[cfg(test)]
pub(crate) fn allow_foreign_threads(cx: &App) {
    cx.background_executor().allow_parking();
}

/// Application asset source: the embedded gpui-component assets plus this
/// workspace's own icons. The whole Lucide set is embedded (about 750 KB), so
/// a toolbar declaration can name any icon.
struct AppAssets;

impl gpui::AssetSource for AppAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == "icons/pin.svg" {
            return Ok(Some(std::borrow::Cow::Borrowed(
                include_bytes!("../../../assets/icons/pin.svg").as_slice(),
            )));
        }
        gpui_kit_assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<gpui::SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}

/// Set by `scripts/package-macos.sh` for release bundles.
const COMMIT: Option<&str> = option_env!("OMNI_PANE_COMMIT");

fn main() {
    // Engraving workers (#666) are this executable; they never open a window.
    if score_engine::run_worker() {
        return;
    }
    #[cfg(not(test))]
    smoke::begin();
    omni_core::epub_write::set_docx_reader(docx::read_text_model);
    let application =
        Application::with_platform(gpui_platform::current_platform(false)).with_assets(AppAssets);
    #[cfg(target_os = "macos")]
    quit::install_delegate_hook();
    let (tx, rx) = smol::channel::unbounded();
    application.on_open_urls(move |urls| {
        let _ = tx.try_send(
            urls.into_iter()
                .filter_map(|s| url::Url::parse(&s).ok()?.to_file_path().ok())
                .collect::<Vec<_>>(),
        );
    });
    application.on_reopen(|cx| {
        if cx.windows().is_empty() {
            open_window(None, vec![], cx).detach();
        }
    });
    application.run(move |cx| {
        let app_launch = omni_core::workflow::span("app_launch");
        quit::attach(cx);
        gpui_component::init(cx);
        #[cfg(not(target_os = "macos"))]
        prompt::install(cx);
        Theme::sync_system_appearance(None, cx);
        let (settings, settings_problem) = match Settings::load(&settings_file()) {
            Ok(settings) => (settings, None),
            Err(error) => (Default::default(), Some(error)),
        };
        // #460: an unsaved import's only copy must outlive a quit.
        omni_core::clipboard_import::set_staging_dir(support().join("Unsaved Imports"));
        omni_core::observability::init(omni_core::observability::LogConfig {
            level: settings.log_level,
            log_to_file: settings.log_to_file,
            log_to_stderr: settings.log_to_stderr,
            file_path: Some(support().join("logs/omni-pane.jsonl")),
            max_bytes: omni_core::observability::DEFAULT_MAX_LOG_BYTES,
        });
        // Logged only now: the settings configure the logger.
        if let Some(error) = &settings_problem {
            omni_core::observability::warn(
                "omni_pane::main",
                "settings_load_error",
                format!("Cannot load settings.toml; using defaults: {error}"),
                None,
            );
        }
        // A trace-level settings log also switches on workflow timing
        // spans, so users chasing a slow flow need no env var.
        if settings.log_level == omni_core::observability::LogLevel::Trace {
            omni_core::workflow::set_verbose(true);
        }
        omni_core::observability::info(
            "omni_pane::main",
            "startup",
            "Omni Pane initialized",
            // Enough to match this run's events to a macOS crash report.
            Some(serde_json::json!({
                "log_level": settings.log_level.as_str(),
                "version": env!("CARGO_PKG_VERSION"),
                "commit": COMMIT,
                "executable": std::env::current_exe()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                "pid": std::process::id(),
            })),
        );
        crash_report::start(COMMIT, cx);
        // Log panics to the local JSONL before the previous hook runs, so a
        // crash leaves a trace in the same file as every other event instead
        // of existing only on stderr. Emitting waits for the logger's locks;
        // no logging code panics while it holds them, so the hook cannot wait
        // on its own thread. The chained hook preserves the platform's own
        // crash reporting.
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_string()
            };
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".to_string());
            crash_report::record_panic(&message, &location);
            omni_core::observability::error(
                "omni_pane::panic",
                "panic",
                message,
                Some(omni_core::observability::panic_fields(
                    env!("CARGO_PKG_VERSION"),
                    COMMIT,
                    &location,
                )),
            );
            previous_hook(info);
        }));
        let db = fs::create_dir_all(support())
            .map_err(anyhow::Error::from)
            .and_then(|_| Store::open(&support().join("session.sqlite3")))
            .unwrap_or_else(|error| {
                omni_core::observability::error(
                    "omni_pane::main",
                    "session_storage_unavailable",
                    format!("Session storage unavailable: {error}"),
                    None,
                );
                Store::open(Path::new(":memory:")).unwrap()
            });
        let sessions = db.load().unwrap_or_else(|e| {
            omni_core::observability::error(
                "omni_pane::main",
                "session_load_error",
                format!("{e}"),
                None,
            );
            vec![]
        });
        cx.set_global(Database(db));
        cx.set_global(Preferences(settings));
        cx.set_global(commands::SettingsProblem(settings_problem));
        let current = cx.global::<Preferences>().0.clone();
        settings_panel::apply(&current, cx);
        cx.observe_global::<Preferences>(|cx| {
            let settings = cx.global::<Preferences>().0.clone();
            settings_panel::apply(&settings, cx);
            for w in cx.windows() {
                let _ = w.update(cx, |_, w, _| w.refresh());
            }
        })
        .detach();
        commands::install(cx);
        commands::watch_settings(cx);
        presets_ui::watch(cx);
        let paths: Vec<PathBuf> = std::env::args_os()
            .skip(1)
            .filter(|s| !s.to_string_lossy().starts_with("-psn_"))
            .map(PathBuf::from)
            .collect();
        cx.spawn(async move |cx| {
            for saved in sessions {
                cx.update(|cx| open_window(Some(saved), vec![], cx)).await;
            }
            if cx.update(|cx| cx.windows().is_empty()) {
                cx.update(|cx| open_window(None, paths, cx)).await;
            } else {
                cx.update(|cx| open_paths(paths, cx)).await;
            }
            #[cfg(not(test))]
            smoke::finish(cx).await;
            // Behind the restored windows, so nothing waits for it.
            cx.spawn(async |cx| crash_report::offer(cx).await).detach();
            cx.update(|cx| update::schedule(&mut cx.to_async()).detach());
            // A crash on demand, to exercise the report by hand.
            #[cfg(debug_assertions)]
            if std::env::var_os("OMNI_PANE_DEBUG_PANIC").is_some() {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                cx.update(|_| panic!("debug panic on demand"));
            }
            // Files from Finder wait here until the windows above exist.
            while let Ok(paths) = rx.recv().await {
                cx.update(|cx| open_paths(paths, cx)).await;
            }
        })
        .detach();
        cx.activate(true);
        // Startup ends where the app is ready to serve its first window.
        drop(app_launch);
    });
}
