pub(crate) use folder_sizes::FolderStats;
pub(crate) use git_status::{InspectorGitInfo, inspector_git_status};
pub(crate) use operations::delete_confirmation;

/// #517: compute folder statistics (total size + top 5 largest direct children)
/// and direct item count using the existing bounded FolderSizes and FolderCounts
/// engines (no new walk budgets).
pub(crate) fn compute_folder_stats(dir: &Path, hidden: bool) -> (FolderStats, Option<String>) {
    use folder_counts::CountSource as _;
    let stats = folder_sizes::walk_folder_stats(dir, &FsSizeSource, folder_sizes::ENTRY_BUDGET, 5);
    let count = FsCountSource
        .count_visible(dir, hidden)
        .ok()
        .flatten()
        .map(|c| c.label());
    (stats, count)
}
#[cfg(test)]
mod batch_open_test;
mod folder_counts;
mod folder_sizes;
#[cfg(test)]
mod footer_summary_test;
mod git_status;
mod listing;
mod operations;
#[cfg(test)]
mod perf_test;
pub(crate) mod rename;
#[cfg(test)]
mod row_style_test;
#[cfg(test)]
mod sort_test;
#[cfg(test)]
mod tree_selection_test;
mod view;
pub(crate) mod volumes;
use crate::home;
use crate::icons;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use crate::text_input::SetText as _;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
#[cfg(test)]
pub(crate) use view::QUICK_LOOKED;
pub(crate) use view::SelectionGate;
pub(crate) use view::quick_look_path;

/// #355: the path-bar dotfiles eye's tooltip — the next action's label plus
/// the shortcut resolved live from the window keymap (Settings overrides
/// included), falling back to the plain action label when unbound.
/// `hidden` is the Files surface's show-state, matching
/// [`Files::shows_hidden`].
pub(crate) fn hidden_files_tooltip(hidden: bool, w: &Window) -> String {
    crate::tooltip::format_tooltip(
        crate::tooltip::toggle_action(hidden, "Show Hidden Files", "Hide Hidden Files"),
        crate::commands::resolved_shortcut(crate::commands::Command::ToggleHiddenFiles, w)
            .as_deref(),
    )
}
use folder_counts::{FolderCounts, FsCountSource, apply_folder_count, folders_needing_counts};
use folder_sizes::{FolderSizes, FsSizeSource, apply_folder_size};
use gpui::{prelude::*, *};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::menu::PopupMenu;
#[cfg(not(target_os = "macos"))]
use gpui_component::menu::PopupMenuItem;
#[cfg(test)]
use listing::ItemCount;
use listing::{FsDirSource, Listing, ListingCache, Row, SidebarSpec};
use notify::{RecursiveMode, Watcher};
use omni_core::add_folder::{
    ADD_FOLDER_PLACEHOLDER, AddFolderDialog, AddFolderSubmit, resolve_add_folder_target,
    submit_add_folder,
};
use omni_core::creation_menu::{CreationAction, build_creation_menu};
use omni_core::dir_history::DirHistory;
use omni_core::dir_history_menu::{back_menu, forward_menu};
use omni_core::directory_columns::{ColumnSort, DirectoryColumn, DirectoryColumnLayout};
use omni_core::explorer_state::{
    is_accessible_dir, load_explorer_state, record_visit, resolve_fallback_folder,
    resolve_initial_explorer_roots, rewrite_moved_folder, save_explorer_state,
};
use omni_core::favorites::{Favorites, RowSection};
use omni_core::image_view::{FolderStep, folder_neighbor};
use omni_core::nav_gesture::{NavArrow, NavGestureAction, NavGestureState};
use omni_core::sidebar::SidebarSection;
use operations::{Operation, Undo, child};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub enum FileEvent {
    Open(PathBuf, bool),
    /// Sidebar tree preview (#228): open (or activate) as the single
    /// preview tab without stealing Explorer keyboard focus and without
    /// revealing the path in the tree. Distinct from a directory-tab
    /// `Open`, which follows the ordinary open policies.
    SidebarPreview(PathBuf),
    /// Sidebar tree permanent open (#228): behaves like an ordinary
    /// open (permanent tab) but keeps Explorer keyboard focus per its
    /// focus policy and skips the reveal. Distinct from `Navigate`
    /// (directory entry) and from a directory-tab `Open`.
    SidebarOpen(PathBuf),
    /// Tree view: enter this folder in the active pane's directory tab.
    Navigate(PathBuf),
    /// A directory tab drilled into this subfolder — a user-initiated
    /// open the shell records.
    Navigated(PathBuf),
    Terminal(PathBuf),
    Renamed(PathBuf, PathBuf),
    /// This item went to the Trash, by a command or by undoing its creation.
    Removed(PathBuf),
    /// A single item moved to Trash; the shell pushes the clickable
    /// Undo toast. `undo_id` names the undo entry (0 = none).
    Trashed {
        name: String,
        undo_id: u64,
    },
    Error(String),
    /// The listing selection changed (row click or menu select). The shell
    /// uses it to clear the ephemeral Get Info inspected-path override
    /// (#309).
    Selected,
    Changed,
    /// Favorites changed (#272): the surface mutated its favorites (star,
    /// unstar, reorder, or a rename-move rewrite) and persisted them. The
    /// event carries the full ordered list so every receiving surface
    /// applies it in memory only — exactly one surface writes the store.
    FavoritesChanged(Vec<PathBuf>),
}
impl EventEmitter<FileEvent> for Files {}
impl TabCapabilities for gpui::Entity<Files> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        use crate::commands::Command;
        !matches!(
            command,
            Command::DirectoryBack | Command::DirectoryForward | Command::DirectoryUp
        ) || self.read(cx).history_step(command).is_some()
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, path: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        let files = self.read(cx);
        let dir = files.directory();
        let name = path
            .or(dir.as_deref())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (items, hidden) = files.directory_counts();
        let selected = files.selected_paths();
        let (selected_count, selected_item) = files.selection_footer(&selected);
        TabSummary::Directory {
            path: dir.map(|p| p.display().to_string()),
            name,
            items,
            hidden,
            show_hidden: files.shows_hidden(),
            selected_count,
            selected_item,
        }
    }

    fn inspector_metadata(&self, _: &gpui::App) -> Vec<(String, String)> {
        Vec::new()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        _: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        self.read(cx)
            .directory()
            .map(omni_core::Resource::Directory)
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, _: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |files, cx| files.navigate(path, cx));
    }

    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let shown = self.read(cx).selected_paths().len() >= 2;
        shown.then(|| crate::toolbar::ToolbarLive::new(&crate::toolbar::directory::DECL))
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for Files {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const BUSY: &str = "Another file operation is in progress";

const VOLUME_POLL: std::time::Duration = std::time::Duration::from_secs(2);

thread_local! {static CLIP:RefCell<Option<(Vec<PathBuf>,bool)>>=const{RefCell::new(None)};}
/// #333 windowed-test seam: the current internal Copy/Cut clipboard.
#[cfg(test)]
pub(crate) fn clipboard_for_test() -> Option<(Vec<PathBuf>, bool)> {
    CLIP.with_borrow(Clone::clone)
}
use crate::name;

fn is_image_file(path: &Path) -> bool {
    omni_core::viewer::detect_kind(path) == Some(omni_core::ViewerKind::Image)
}

/// The image one folder step away from `current`, in Explorer listing order.
pub(crate) fn image_neighbor(current: &Path, hidden: bool, step: FolderStep) -> Option<PathBuf> {
    let entries = listing::files_in_listing_order(current.parent()?, hidden, current);
    folder_neighbor(current, &entries, step, is_image_file)
}

// Shared across windows. Ordinary operations retain their per-surface busy
// guards and undo sequencing. Extraction needs exclusive access to all of them.
#[derive(Default)]
struct Operations(Arc<std::sync::atomic::AtomicIsize>);
impl gpui::Global for Operations {}

pub(crate) struct OperationGuard(Arc<std::sync::atomic::AtomicIsize>, isize);

impl OperationGuard {
    pub(crate) fn acquire(cx: &mut gpui::App, extraction: bool) -> Option<Self> {
        use std::sync::atomic::Ordering;
        let state = &cx.default_global::<Operations>().0;
        let delta = if extraction { -1 } else { 1 };
        state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active == 0 || (!extraction && active > 0)).then_some(active + delta)
            })
            .ok()?;
        Some(Self(state.clone(), delta))
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        self.0
            .fetch_sub(self.1, std::sync::atomic::Ordering::Release);
    }
}

/// Whether `current`'s folder offers another visible image. Cheap enough for
/// applicability checks: no sort, and it stops at the first hit.
/// #462: the folder's images in listing order (hidden files off, current
/// included), for the slideshow's lone-image folder mode.
pub(crate) fn folder_images_in_listing_order(dir: &Path, keep: &Path) -> Vec<PathBuf> {
    listing::files_in_listing_order(dir, false, keep)
        .into_iter()
        .filter(|path| is_image_file(path))
        .collect()
}

pub(crate) fn has_image_neighbor(current: &Path, hidden: bool) -> bool {
    let Some(entries) = current.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        (hidden || !entry.file_name().as_encoded_bytes().starts_with(b"."))
            && path.file_name() != current.file_name()
            && path.is_file()
            && is_image_file(&path)
    })
}
/// Process-wide undo-entry id counter. Ids must be unique across every
/// Files instance — explorer sidebar and all directory tabs receive each
/// `FileEvent::Trashed` toast action, and only the owning surface's entry
/// matches the id — so per-instance counters (both starting at 0) would let
/// one surface undo another's operation.
static UNDO_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn next_undo_id() -> u64 {
    UNDO_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
}
pub(crate) fn pins_file() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_STATE_FILE.with(|slot| slot.borrow().clone()) {
        // Tests redirect both persisted stores so they never read or write
        // the real user favorites.
        return p;
    }
    crate::support().join("favorites.json")
}
// Windowed tests redirect the store to a temp file so they never read or
// write the real user state (thread-local: each `cargo test` runs on its
// own thread, so the default is `None` per test).
#[cfg(test)]
thread_local! {
    static TEST_STATE_FILE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_state_file(path: PathBuf) {
    TEST_STATE_FILE.with(|slot| *slot.borrow_mut() = Some(path));
}
#[cfg(test)]
pub(crate) fn clear_test_state_file() {
    TEST_STATE_FILE.with(|slot| *slot.borrow_mut() = None);
}
/// The home folder Locations are listed under.
#[cfg(not(test))]
fn locations_home() -> PathBuf {
    home()
}
// Tests never list, let alone act on, the real user folders: without an
// override the home-relative Locations point nowhere.
#[cfg(test)]
thread_local! {
    static TEST_LOCATIONS_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_locations_home(path: PathBuf) {
    TEST_LOCATIONS_HOME.with(|slot| *slot.borrow_mut() = Some(path));
}
#[cfg(test)]
fn locations_home() -> PathBuf {
    TEST_LOCATIONS_HOME
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| PathBuf::from("/nonexistent-omni-test-home"))
}
#[cfg(not(test))]
fn default_volume_source() -> Arc<dyn volumes::VolumeSource> {
    Arc::new(volumes::SystemVolumes)
}
// Windowed tests see no volumes unless they install a fake source, so they
// never depend on what the host has mounted.
#[cfg(test)]
fn default_volume_source() -> Arc<dyn volumes::VolumeSource> {
    struct NoVolumes;
    impl volumes::VolumeSource for NoVolumes {
        fn volumes(&self) -> Vec<omni_core::sidebar::Volume> {
            Vec::new()
        }
    }
    Arc::new(NoVolumes)
}
pub(crate) fn explorer_state_file() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_STATE_FILE.with(|slot| slot.borrow().clone()) {
        return p;
    }
    crate::support().join("explorer-state.json")
}
/// Root directory of the per-book EPUB reader-preference sidecars (#396),
/// inside the app's Application Support directory.
/// The encrypted signature store directory (#444), inside the app's
/// Application Support. The container file inside it is always encrypted
/// (see `omni_core::signature_store`); the directory is created 0700 on
/// first write.
pub(crate) fn signatures_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_SIGNATURES_DIR.with(|slot| slot.borrow().clone()) {
        return p;
    }
    crate::support().join("signatures")
}
// Windowed tests redirect the signature store to a temp directory so they
// never read or write the real user state (thread-local, like the
// reader-prefs override above).
#[cfg(test)]
thread_local! {
    static TEST_SIGNATURES_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_signatures_dir(path: PathBuf) {
    TEST_SIGNATURES_DIR.with(|slot| *slot.borrow_mut() = Some(path));
}
#[cfg(test)]
pub(crate) fn clear_test_signatures_dir() {
    TEST_SIGNATURES_DIR.with(|slot| *slot.borrow_mut() = None);
}
pub(crate) fn reader_prefs_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_READER_PREFS_DIR.with(|slot| slot.borrow().clone()) {
        return p;
    }
    crate::support().join("reader-prefs")
}
// Windowed tests redirect the reader-preference store to a temp directory
// so they never read or write the real user state (thread-local: each
// `cargo test` runs on its own thread, so the default is `None` per test).
#[cfg(test)]
thread_local! {
    static TEST_READER_PREFS_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_reader_prefs_dir(path: PathBuf) {
    TEST_READER_PREFS_DIR.with(|slot| *slot.borrow_mut() = Some(path));
}
#[cfg(test)]
pub(crate) fn clear_test_reader_prefs_dir() {
    TEST_READER_PREFS_DIR.with(|slot| *slot.borrow_mut() = None);
}
/// The shared last-folder → Downloads → Home fallback chain (#316), resolved
/// against persisted explorer state. `None` when no candidate is accessible —
/// callers degrade to their own last resort without erroring.
pub(crate) fn fallback_folder() -> Option<PathBuf> {
    let persisted = load_explorer_state(&explorer_state_file());
    resolve_fallback_folder(
        persisted.last_folder.as_deref(),
        &home(),
        &is_accessible_dir,
    )
}
fn containing(p: &Path) -> PathBuf {
    if p.is_dir() {
        p
    } else {
        p.parent().unwrap_or(p)
    }
    .to_owned()
}

/// The kind of inline edit the shared input strip hosts (#494): the four
/// create/rename/move flows keep one input entity and one submit path, but
/// the unified New File / New Folder / Rename / Move to Folder commands no
/// longer route through the Explorer-private `Command` enum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EditKind {
    NewFile,
    NewFolder,
    Rename,
    Move,
}

/// What a shared Explorer shortcut-table row dispatches (#494): a
/// Files-private command, or a promoted unified command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TableCommand {
    Private(Command),
    Unified(crate::commands::Command),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Command {
    Location,
    Duplicate,
    Undo,
    Pin,
    Remove,
    Open,
    Refresh,
    Back,
    Forward,
    Up,
}

pub struct Files {
    focus: FocusHandle,
    input: Entity<InputState>,
    /// Dedicated input entity for the in-place path bar (#275); kept apart
    /// from `input` so inline file operations never share path-bar state.
    path_input: Entity<InputState>,
    /// Ephemeral path-bar editing state (#275): draft text and inline
    /// validation error. `None` renders the unfocused breadcrumb; never
    /// persisted.
    path_edit: Option<omni_core::path_bar::PathBarEdit>,
    /// Dedicated input entity for the Add Folder dialog card (#273); kept
    /// apart so dialog state never shares inline file-operation drafts.
    add_input: Entity<InputState>,
    /// Ephemeral Add Folder dialog state (#273): pre-filled value, inline
    /// error, and the initial full-selection flag. `None` renders no card;
    /// never persisted.
    add_dialog: Option<AddFolderDialog>,
    /// The `+` button's creation-menu-open highlight (#274): highlighted
    /// while the native popup is open, cleared the moment an item is
    /// selected or the menu is dismissed. Ephemeral; never persisted.
    creation_menu_open: bool,
    edit: Option<(EditKind, PathBuf)>,
    /// The submitted create or rename still running, with the window its
    /// field had the keyboard in: a failure opens the field again.
    submitted: Option<(EditKind, PathBuf, Option<gpui::AnyWindowHandle>)>,
    /// A created or copied item to select once the listing shows it.
    select_on_landing: Option<PathBuf>,
    roots: Vec<PathBuf>,
    /// Favorited files and folders with local JSON persistence (#269).
    favorites: Favorites,
    /// Collapsed sidebar sections (#571): session state of this surface
    /// only. Toggling re-renders without any directory read.
    collapsed: HashSet<SidebarSection>,
    /// Where Mounted Volumes come from; swapped for a fake in tests.
    volume_source: Arc<dyn volumes::VolumeSource>,
    /// The volumes the current listing shows.
    volumes: Vec<omni_core::sidebar::Volume>,
    /// True once the initial sidebar refresh has read `volume_source`.
    volumes_loaded: bool,
    /// Watches the volume source while the sidebar is on screen (#658).
    volume_poll: Option<Task<()>>,
    /// The item shown in the window's active pane (sidebar only).
    current_location: Option<PathBuf>,
    /// Unified navigation state for the directory tab (#278): the active
    /// directory plus the back/forward stacks every entry point shares.
    history: DirHistory,
    expanded: HashSet<PathBuf>,
    hidden: bool,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    /// Which band the selection lives in, so a path that is both a favorite
    /// and a workspace root resolves to the row the user clicked (#269).
    selected_section: RowSection,
    /// The sidebar section of the selected row; tells apart the copies of a
    /// shared expanded folder.
    selected_band: SidebarSection,
    /// Ordered rows to advance the selection to once the selected item's
    /// forward trash succeeds (#769), worked out from the rows and section
    /// the selection rendered in when the deletion was requested. A watcher
    /// refresh that lands first may already have pruned the deleted row and
    /// emptied the selection, so the rows at completion are no longer
    /// trusted to contain the anchor. `None` unless the deletion of the
    /// selected row is in flight; cleared when its completion runs.
    pending_trash_advance: Option<(SidebarSection, Vec<(PathBuf, bool)>)>,
    /// Pure multi-selection state for directory tabs (#327): the selected
    /// set plus a fixed anchor and primary row. `selected` mirrors the
    /// primary so every single-path consumer keeps working.
    selection: omni_core::selection_model::SelectionModel,
    /// A secondary click whose canonical menu is waiting for the matching
    /// mouse-up (#337): the targeted path, whether it is a folder, and the
    /// pointer position recorded at mouse-down. The menu is presented from
    /// the mouse-up handler so AppKit's tracking loop never opens inside a
    /// GPUI update (which aborts through menu-item validation re-entry) nor
    /// while the button is still held. Ephemeral; cleared when presented.
    pending_row_menu: Option<(PathBuf, bool, gpui::Point<gpui::Pixels>)>,
    /// Windowed-test seams (#769): `trash_aside_for_test` redirects
    /// `Files::trash` to a plain no-clobber move into that directory — the
    /// identical completion plumbing as a Trash without writing the real
    /// `~/.Trash`; `op_gate_armed`/`op_gate_release` hold a dispatched
    /// operation's completion until the test releases it, so a watcher
    /// refresh can land between the filesystem work and the completion
    /// update — the order that used to strand the selection.
    #[cfg(test)]
    trash_aside_for_test: Option<PathBuf>,
    #[cfg(test)]
    op_gate_armed: bool,
    #[cfg(test)]
    op_gate_release: Option<smol::channel::Sender<()>>,
    scroll: UniformListScrollHandle,
    /// Converted GPUI images for finished icon keys, bounded by the same
    /// capacity as the bitmap cache (#263).
    icons: HashMap<icons::IconKey, Arc<Image>>,
    /// Bounded icon bitmap cache with per-key in-flight dedup; shared
    /// across the sidebar tree and directory tabs (#263).
    icon_cache: Arc<std::sync::Mutex<icons::IconCache>>,
    /// Native icon resolution seam; runs off the main thread only.
    icon_source: Arc<icons::NativeIconSource>,
    error: Option<String>,
    /// Undoable operations newest-last, each tagged with a unique id so
    /// toast actions can undo a specific entry.
    undo: Vec<(u64, Undo)>,
    busy: bool,
    watcher: Option<notify::RecommendedWatcher>,
    watched: HashSet<PathBuf>,
    scan: Option<Task<()>>,
    /// Whether the latest listing has yet to arrive.
    listing: bool,
    /// #276: monotonic scan generations with a pending navigation scroll
    /// reset; superseded completions are discarded without touching rows.
    scan_coord: omni_core::scan_generation::ScanCoordinator,
    width: Pixels,
    /// In-memory git status dots for the current roots; never persisted.
    git_badges: HashMap<PathBuf, git_status::Badge>,
    /// Bumped on every badge refresh request so an in-flight older run
    /// never clobbers a fresher one.
    git_epoch: u64,
    /// Per-directory listing cache keeping expand/collapse and targeted watcher
    /// refreshes proportional to the changed directories.
    cache: Arc<std::sync::Mutex<ListingCache>>,
    /// In-memory bounded folder-size cache for directory-tab listings (#176).
    folder_sizes: Arc<std::sync::Mutex<FolderSizes>>,
    /// In-memory bounded folder item-count cache for collapsed sidebar
    /// folders and directory-tab subfolder rows (#268). Never persisted.
    folder_counts: Arc<std::sync::Mutex<FolderCounts>>,
    /// The in-flight internal drag payload, if any (#295): Esc upgrades the
    /// weak handle and marks the payload cancelled, and the flag travels on
    /// the entity so a cross-surface drop sees the cancellation. A drag that
    /// ended releases its entity, so a stale handle reads as no drag.
    active_drag: Option<WeakEntity<view::Drag>>,
    /// Live directory column widths for directory tabs (#226): mutated by
    /// header-border drags and double-click reset, resolved per render and
    /// never persisted.
    column_layout: DirectoryColumnLayout,
    /// #503: this surface's header sort. Runtime-only.
    sort: ColumnSort,
    /// Control-click (#304): the row menu the library context menu cannot
    /// open (it only reacts to right-click), anchored at the press point.
    ctrl_menu: Option<(Point<Pixels>, Entity<PopupMenu>)>,
    /// Dismissal subscription for [`Self::ctrl_menu`]; dropped on replace.
    #[allow(dead_code)]
    ctrl_menu_dismiss: Option<Subscription>,
    /// Press-and-hold / secondary-click gesture machine for the directory
    /// tab back/forward arrows (#281, host wiring #283). Milliseconds come
    /// from a monotonic counter bumped per gesture event.
    nav_gesture: NavGestureState,
    /// Monotonic clock feeding [`Self::nav_gesture`]; never rewinds.
    nav_clock: u64,
    /// Empty-space marquee drag in a directory tab (#328): pending press or
    /// live drag state; `None` on the sidebar tree.
    marquee: Option<view::MarqueeState>,
    /// Lazily rebuilt per listing generation: every selectable entry path in
    /// visual order. Selection retention, the copy/file-target resolvers and
    /// the footer summary all consume this snapshot, so per-frame resolvers
    /// never re-clone the full listing (a 10,000-entry directory tab made
    /// every GPUI frame pay tens of thousands of path clones). Guarded by a
    /// rows fingerprint so any rows replacement drops it.
    selectable_cache: std::cell::RefCell<Option<((usize, usize), std::sync::Arc<Vec<PathBuf>>)>>,
    /// Entry and hidden-entry counts of the current rows for the footer
    /// summary, fingerprint-guarded like [`Self::selectable_cache`] (purely
    /// derived from entry/placeholder flags and dot-prefixed names; folder
    /// sizes and item-count badges never change them).
    kind_counts: RefCell<Option<((usize, usize), String)>>,
    entry_counts: std::cell::RefCell<((usize, usize), (usize, usize))>,
}

impl Files {
    pub fn new(
        roots: Vec<PathBuf>,
        directory: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    // Enter commits the rename and hands keyboard focus back
                    // to the Explorer list (#372).
                    this.submit(value, true, window, cx);
                }
                // #372: an inline rename commits on blur but must not steal
                // keyboard focus back to the Explorer list — whatever took
                // focus keeps it. Non-rename inline edits keep their existing
                // blur behavior (stay open).
                InputEvent::Blur => {
                    let rename = this
                        .edit
                        .as_ref()
                        .is_some_and(|(kind, _)| *kind == EditKind::Rename);
                    if rename {
                        let value = input.read(cx).value().to_string();
                        this.submit(value, false, window, cx);
                    }
                }
                _ => {}
            }
        })
        .detach();
        // #275: the path bar owns a dedicated input entity so its draft,
        // inline errors, and blur/escape transitions stay cleanly separated
        // from the New File / New Folder / Rename / Move / Add inline inputs.
        let path_input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(
            &path_input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    this.submit_path_bar(&value, window, cx);
                }
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    if let Some(edit) = this.path_edit.as_mut() {
                        edit.set_draft(value);
                    }
                }
                // Clicking away restores the unfocused breadcrumb and clears the
                // transient error without navigating.
                InputEvent::Blur => this.cancel_path_edit(window, cx),
                InputEvent::Focus => {}
            },
        )
        .detach();
        // #273: the Add Folder dialog card owns a dedicated input entity
        // (with the descriptive placeholder) so its drafts, inline errors,
        // and submit/escape transitions never touch inline file-operation
        // state.
        let add_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(ADD_FOLDER_PLACEHOLDER));
        cx.subscribe_in(
            &add_input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let value = input.read(cx).value().to_string();
                    this.submit_add_dialog(&value, window, cx);
                }
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    // Ignore echo of our own programmatic pre-fill: only a
                    // genuinely new value releases the initial selection and
                    // clears a stale error.
                    if let Some(dialog) = this.add_dialog.as_mut() {
                        if dialog.value != value {
                            dialog.set_value(value);
                            cx.notify();
                        }
                    }
                }
                // Blurring the field keeps the dialog open so the Add and
                // Cancel buttons stay clickable.
                InputEvent::Blur | InputEvent::Focus => {}
            },
        )
        .detach();
        let favorites = Favorites::load(&pins_file());
        let persisted = load_explorer_state(&explorer_state_file());
        #[cfg(test)]
        crate::allow_foreign_threads(cx);
        let (tx, rx) = smol::channel::unbounded::<Vec<PathBuf>>();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if let Ok(e) = event
                && !e.kind.is_access()
            {
                let _ = tx.try_send(e.paths);
            }
        })
        .ok();
        cx.spawn(async move |weak, cx| {
            while let Ok(first) = rx.recv().await {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(180))
                    .await;
                let mut touched = first;
                while let Ok(more) = rx.try_recv() {
                    touched.extend(more);
                }
                if weak
                    .update(cx, |this, cx| {
                        if let Ok(mut cache) = this.cache.lock() {
                            for path in &touched {
                                cache.invalidate(path);
                                if let Some(parent) = path.parent() {
                                    cache.invalidate(parent);
                                }
                            }
                        }
                        let mut touched_paths: Vec<&Path> = Vec::with_capacity(touched.len() * 2);
                        for p in &touched {
                            touched_paths.push(p);
                            if let Some(parent) = p.parent() {
                                touched_paths.push(parent);
                            }
                        }
                        this.invalidate_folder_counts(touched_paths);
                        this.refresh(cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // Canonicalize roots and the browsed directory so row paths line up
        // with the resolved paths git status reports (macOS /tmp symlinks).
        let roots = roots
            .into_iter()
            .map(|p| omni_core::file_ops::canonical(&p).unwrap_or(p))
            .collect::<Vec<_>>();
        let favorites = Favorites::from_paths(
            favorites
                .paths()
                .iter()
                .map(|p| omni_core::file_ops::canonical(&p).unwrap_or(p.clone()))
                .collect(),
        );
        let directory = directory.map(|d| omni_core::file_ops::canonical(&d).unwrap_or(d));
        // Startup resolution (#313): the sidebar explorer derives its roots
        // through the shared resolver chain — accessible session roots in
        // order, else remembered last folder, else Downloads, else Home —
        // while directory tabs keep their caller-supplied (empty) roots.
        // The expansion set starts empty in every case, so construction
        // never reads a directory's contents.
        let roots = if directory.is_none() {
            resolve_initial_explorer_roots(&roots, &persisted, &home(), &is_accessible_dir)
        } else {
            roots
        };
        let mut this = Self {
            focus: cx.focus_handle(),
            input,
            path_input,
            path_edit: None,
            add_input,
            add_dialog: None,
            creation_menu_open: false,
            pending_row_menu: None,
            #[cfg(test)]
            trash_aside_for_test: None,
            #[cfg(test)]
            op_gate_armed: false,
            #[cfg(test)]
            op_gate_release: None,
            edit: None,
            submitted: None,
            select_on_landing: None,
            expanded: HashSet::new(),
            roots,
            favorites,
            collapsed: HashSet::new(),
            volume_source: default_volume_source(),
            volumes: vec![],
            volumes_loaded: false,
            volume_poll: None,
            current_location: None,
            selected_section: RowSection::Entry,
            selected_band: SidebarSection::Workspace,
            pending_trash_advance: None,
            selection: omni_core::selection_model::SelectionModel::default(),
            history: DirHistory::new(directory.clone()),
            // #354: every new surface — Explorer sidebar, new directory tab,
            // lazily materialized session-restored tab — inherits the single
            // saved `show_hidden_files` preference at creation.
            hidden: cx
                .try_global::<crate::Preferences>()
                .map(|p| p.0.show_hidden_files)
                .unwrap_or(false),
            rows: vec![],
            selected: None,
            scroll: UniformListScrollHandle::new(),
            icons: HashMap::new(),
            icon_cache: Arc::new(std::sync::Mutex::new(icons::IconCache::default())),
            icon_source: Arc::new(icons::NativeIconSource),
            error: None,
            undo: vec![],
            busy: false,
            watcher,
            watched: HashSet::new(),
            scan: None,
            listing: false,
            scan_coord: omni_core::scan_generation::ScanCoordinator::new(),
            width: px(0.),
            git_badges: HashMap::new(),
            git_epoch: 0,
            cache: Arc::new(std::sync::Mutex::new(ListingCache::default())),
            folder_sizes: Arc::new(std::sync::Mutex::new(FolderSizes::default())),
            folder_counts: Arc::new(std::sync::Mutex::new(FolderCounts::default())),
            active_drag: None,
            column_layout: DirectoryColumnLayout::default(),
            sort: ColumnSort::default(),
            ctrl_menu: None,
            ctrl_menu_dismiss: None,
            nav_gesture: NavGestureState::new(),
            nav_clock: 0,
            marquee: None,
            selectable_cache: std::cell::RefCell::new(None),
            kind_counts: Default::default(),
            entry_counts: std::cell::RefCell::new(((usize::MAX, 0), (0, 0))),
        };
        // A directory tab opened from the tree (or a session-restored tab
        // the user previously opened) records its folder as visited (#314);
        // fresh windows have no directory and never touch the store, so a
        // fallback default does not overwrite last_folder without a visit.
        if let Some(d) = &directory {
            this.record_visited(d, cx);
        }
        this.refresh(cx);
        this
    }
    pub fn roots(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }
    #[cfg(test)]
    pub(crate) fn section_collapsed(&self, section: SidebarSection) -> bool {
        self.collapsed.contains(&section)
    }
    /// The ordered favorite list (test and shell seam for #272).
    pub(crate) fn favorite_paths(&self) -> Vec<PathBuf> {
        self.favorites.paths().to_vec()
    }

    #[cfg(test)]
    pub(crate) fn is_favorite(&self, path: &Path) -> bool {
        self.favorites.contains(path)
    }
    #[cfg(test)]
    pub(crate) fn expanded_dirs(&self) -> &HashSet<PathBuf> {
        &self.expanded
    }
    /// Windowed-test accessor for the Add Folder dialog (#273): whether it
    /// is open, its inline error, its draft value, and the initial
    /// full-selection flag.
    #[cfg(test)]
    pub(crate) fn add_dialog_state_for_test(&self) -> (bool, Option<String>, String, bool) {
        match &self.add_dialog {
            Some(d) => (true, d.error.clone(), d.value.clone(), d.select_all),
            None => (false, None, String::new(), false),
        }
    }
    #[cfg(test)]
    pub(crate) fn submit_add_dialog_for_test(
        &mut self,
        value: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_add_dialog(value, w, cx)
    }
    #[cfg(test)]
    pub(crate) fn add_input_focus_handle_for_test(&self, cx: &App) -> FocusHandle {
        self.add_input.read(cx).focus_handle(cx)
    }
    #[cfg(test)]
    pub(crate) fn add_input_set_value_for_test(
        &mut self,
        value: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_input
            .update(cx, |input, cx| input.set_text(value.to_string(), w, cx));
    }
    /// Current selected path in this explorer surface (tree or directory tab).
    pub fn selected(&self) -> Option<&Path> {
        self.selected.as_deref()
    }
    /// Windowed-test seam for the visible listing rows (#276).
    #[cfg(test)]
    pub(crate) fn rows_for_test(&self) -> Vec<PathBuf> {
        self.rows.iter().map(|r| r.path.clone()).collect()
    }
    /// #374 windowed-test seam: the active inline edit (command + target).
    #[cfg(test)]
    pub(crate) fn edit_for_test(&self) -> Option<(EditKind, PathBuf)> {
        self.edit.as_ref().map(|(cmd, p)| (*cmd, p.clone()))
    }
    /// #356 windowed-test seam: expand a folder through the same expansion
    /// set the click handlers mutate, then refresh.
    #[cfg(test)]
    pub(crate) fn expand_for_test(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.expanded.insert(path);
        self.refresh(cx)
    }
    /// #356 windowed-test seam: per-row placeholder flag and item-count
    /// badge (exact count, or `usize::MAX` for the 10,000+ overflow).
    #[cfg(test)]
    pub(crate) fn row_annotations_for_test(&self) -> Vec<(PathBuf, bool, Option<usize>)> {
        self.rows
            .iter()
            .map(|r| {
                (
                    r.path.clone(),
                    r.placeholder,
                    match r.item_count {
                        Some(ItemCount::Exact(n)) => Some(n),
                        Some(ItemCount::Overflow) => Some(usize::MAX),
                        None => None,
                    },
                )
            })
            .collect()
    }
    /// #769 windowed-test seams. See the field docs on `trash_aside_for_test`
    /// and `op_gate_armed`.
    #[cfg(test)]
    pub(crate) fn set_trash_aside_for_test(&mut self, dir: PathBuf) {
        self.trash_aside_for_test = Some(dir);
    }
    #[cfg(test)]
    pub(crate) fn arm_op_gate_for_test(&mut self) {
        self.op_gate_armed = true;
    }
    #[cfg(test)]
    pub(crate) fn op_gate_release_for_test(&mut self) -> Option<smol::channel::Sender<()>> {
        self.op_gate_release.take()
    }
    /// The watcher drain's cache invalidation, for tests that replay its
    /// refresh deterministically.
    #[cfg(test)]
    pub(crate) fn invalidate_cache_for_test(&self, path: &Path) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.invalidate(path);
            if let Some(parent) = path.parent() {
                cache.invalidate(parent);
            }
        }
    }
    /// Move `path` to the Trash through the shared async operation runner
    /// (busy guard, undo entry, `FileEvent::Changed`, refresh, selection clear).
    pub fn trash(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.is_fixed(&path) {
            return;
        }
        // #769: the neighbour is worked out now, from the rows and the
        // section the selected row renders in — not when the Trash
        // finishes, where a watcher refresh may already have pruned the
        // deleted row. Only the deletion of the selected row advances; an
        // unselected target (the Inspector's Trash row) leaves the
        // selection alone.
        // Band identity of the doomed row, so a mid-flight click on the
        // same path in another band still counts as a newer choice.
        let armed_band = self.row_index(&path).map(|i| self.rows[i].band);
        let armed = if self.selected.as_deref() == Some(path.as_path()) {
            Some(self.trash_advance_candidates(&[path.clone()]))
        } else {
            None
        };
        // #769 windowed-test seam: a Trash whose filesystem step is a plain
        // move into the aside directory, so tests never write the real
        // `~/.Trash`. The completion plumbing is identical.
        #[cfg(test)]
        if let Some(aside) = &self.trash_aside_for_test {
            let op = Operation::TrashAside(path.clone(), aside.join(name(&path)));
            if self.run(op, None, cx) {
                self.pending_trash_advance = armed.and_then(|c| armed_band.map(|b| (b, c)));
            }
            return;
        }
        if let Some(op) = operations::resolve_trash(Some(&path))
            && self.run(op, None, cx)
        {
            self.pending_trash_advance = armed.and_then(|c| armed_band.map(|b| (b, c)));
        }
    }
    /// Duplicate `path` in place with copy-style naming (#294): the shared
    /// async operation runner picks the next free `name copy N.ext`, selects
    /// the duplicate when it lands, and pushes the Trash inverse so undo
    /// removes the duplicate.
    pub fn duplicate(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.is_fixed(&path) {
            return;
        }
        match operations::duplicate(&path) {
            Ok(to) => {
                self.run(Operation::Copy(path, to), None, cx);
            }
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
            }
        }
    }
    /// Undo the entry a Trash toast names (`undo_id`); a no-op when this
    /// surface has no matching entry.
    pub fn undo_by_id(&mut self, undo_id: u64, cx: &mut Context<Self>) {
        let Some(pos) = self.undo.iter().position(|(id, _)| *id == undo_id) else {
            return;
        };
        let op = match self.undo[pos].1.checked() {
            Ok(op) => op,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        self.run(op, Some(undo_id), cx);
    }

    /// Undo this surface's latest file operation. False when there is none.
    pub(crate) fn undo_last(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.undo.last().map(|(id, _)| *id) else {
            return false;
        };
        self.undo_by_id(id, cx);
        true
    }

    /// Windowed-test seam: the live undo entry ids, oldest first.
    #[cfg(test)]
    pub(crate) fn undo_ids_for_test(&self) -> Vec<u64> {
        self.undo.iter().map(|(id, _)| *id).collect()
    }
    /// Windowed-test seam: push a synthesized undo entry whose inverse is
    /// `Move(from, to)`, captured exactly as a real forward operation
    /// captures it (`from` must exist), and return its id. Lets tests stage
    /// older entries naming the same path without executing any Trash
    /// against the real `~/.Trash`.
    #[cfg(test)]
    pub(crate) fn push_undo_move_entry_for_test(&mut self, from: PathBuf, to: PathBuf) -> u64 {
        let undo = operations::Undo::capture(Operation::Move(from, to))
            .expect("test inverse source must exist");
        let id = next_undo_id();
        self.undo.push((id, undo));
        id
    }
    /// Rename `path` to `new_name` in its parent directory through the shared
    /// validation, collision check, and async no-clobber move funnel. False
    /// when the name was refused, which is reported.
    pub fn rename_item(&mut self, path: PathBuf, new_name: &str, cx: &mut Context<Self>) -> bool {
        let result = match rename::validate_rename(&name(&path), new_name) {
            rename::RenameValidation::Unchanged => return true,
            rename::RenameValidation::Invalid(msg) => Err(msg.to_owned()),
            rename::RenameValidation::Valid(valid) => rename::check_collision(&path, &valid),
        };
        let started = result.and_then(|dest| {
            if self.run(Operation::Move(path, dest), None, cx) {
                Ok(())
            } else {
                Err(BUSY.to_owned())
            }
        });
        if let Err(msg) = &started {
            cx.emit(FileEvent::Error(msg.clone()));
        }
        started.is_ok()
    }
    pub fn directory(&self) -> Option<PathBuf> {
        self.history.current().map(Path::to_path_buf)
    }
    /// Windowed-test seam for the path bar (#275): editing visibility,
    /// inline error, and draft text without reaching into private state.
    #[cfg(test)]
    pub(crate) fn path_bar_state_for_test(&self, cx: &App) -> (bool, Option<String>, String) {
        (
            self.path_edit.is_some(),
            self.path_edit.as_ref().and_then(|e| e.error.clone()),
            self.path_input.read(cx).value().to_string(),
        )
    }
    /// #372 windowed-test seams: the active inline edit (command + target),
    /// the shared inline input entity, and the submit path including the
    /// blur variant's `refocus` flag.
    #[cfg(test)]
    pub(crate) fn inline_edit_for_test(&self) -> Option<(EditKind, PathBuf)> {
        self.edit.clone()
    }
    #[cfg(test)]
    pub(crate) fn scroll_offset_for_test(&self) -> f32 {
        -f32::from(self.scroll.0.borrow().base_handle.offset().y)
    }
    #[cfg(test)]
    pub(crate) fn rows_sections_for_test(
        &self,
    ) -> Vec<(PathBuf, omni_core::favorites::RowSection)> {
        self.rows
            .iter()
            .map(|r| (r.path.clone(), r.section))
            .collect()
    }
    /// The row hosting the inline rename field under the live edit state
    /// (#372), resolved through the same pure function render uses.
    #[cfg(test)]
    pub(crate) fn inline_rename_slot_for_test(&self) -> Option<usize> {
        view::inline_rename_slot(
            self.edit.as_ref(),
            self.selected_section,
            self.selected_band,
            &self.rows,
        )
    }
    #[cfg(test)]
    pub(crate) fn inline_input_for_test(&self) -> Entity<InputState> {
        self.input.clone()
    }
    #[cfg(test)]
    pub(crate) fn inline_input_focused_for_test(&self, w: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).is_focused(w)
    }
    #[cfg(test)]
    pub(crate) fn explorer_focused_for_test(&self, w: &Window, _cx: &App) -> bool {
        self.focus.is_focused(w)
    }
    #[cfg(test)]
    pub(crate) fn submit_for_test(
        &mut self,
        value: &str,
        refocus: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit(value.to_owned(), refocus, w, cx)
    }
    /// Windowed-test seam for the `+` creation menu (#274): highlight state
    /// and the inline edit the last New File / New Folder dispatch opened.
    #[cfg(test)]
    pub(crate) fn creation_menu_state_for_test(&self) -> (bool, Option<(EditKind, PathBuf)>) {
        (self.creation_menu_open, self.edit.clone())
    }
    #[cfg(test)]
    pub(crate) fn creation_menu_close_for_test(&mut self, cx: &mut Context<Self>) {
        self.creation_menu_open = false;
        cx.notify();
    }
    /// Windowed-test seam for the disabled navigation controls (#279): the
    /// model enable flags and the error banner, so tests can assert that a
    /// disabled Back/Forward/Up dispatch is completely inert.
    #[cfg(test)]
    pub(crate) fn history_current_for_test(&self) -> Option<PathBuf> {
        self.history.current().map(|d| d.to_path_buf())
    }
    #[cfg(test)]
    pub(crate) fn nav_state_for_test(&self) -> (bool, bool, bool, Option<String>) {
        (
            self.history.can_go_back(),
            self.history.can_go_forward(),
            self.history
                .current()
                .map(|d| d.parent().is_some())
                .unwrap_or(false),
            self.error.clone(),
        )
    }
    #[cfg(test)]
    pub(crate) fn begin_path_edit_for_test(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.begin_path_edit(w, cx)
    }
    #[cfg(test)]
    pub(crate) fn submit_path_bar_for_test(
        &mut self,
        value: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_path_bar(value, w, cx)
    }
    /// Whether hidden (dot-prefixed) files are currently shown.
    pub fn shows_hidden(&self) -> bool {
        self.hidden
    }
    /// Apply the shared saved hidden-files preference (#354): flip the
    /// in-memory visibility, clear the listing and folder-count caches
    /// (both are keyed by hidden mode), and refresh. Expanded folder state
    /// stays intact; the preference itself is never stored per-surface.
    /// Publishing lives with the workspace command — this only mirrors it.
    pub(crate) fn apply_hidden_preference(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if self.hidden == hidden {
            return;
        }
        self.hidden = hidden;
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        // #268: counts are keyed by hidden mode; a flip drops them all.
        if let Ok(mut counts) = self.folder_counts.lock() {
            counts.clear();
        }
        self.refresh(cx)
    }

    pub(crate) fn visible_kinds(&self) -> String {
        let key = self.rows_fingerprint();
        if let Some((old, label)) = &*self.kind_counts.borrow()
            && *old == key
        {
            return label.clone();
        }
        let mut counts = std::collections::BTreeMap::new();
        for row in self.rows.iter().filter(|r| listing::is_entry(r)) {
            *counts.entry(row.kind.as_str()).or_insert(0usize) += 1;
        }
        let mut kinds = counts.into_iter().collect::<Vec<_>>();
        kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let mut labels = kinds
            .iter()
            .take(12)
            .map(|(k, n)| format!("{k} × {n}"))
            .collect::<Vec<_>>();
        if kinds.len() > 12 {
            labels.push(format!("{} other kinds", kinds.len() - 12));
        }
        let label = labels.join(", ");
        *self.kind_counts.borrow_mut() = Some((key, label.clone()));
        label
    }

    /// Live footer counts for the active directory: total visible items and
    /// visible dot-prefixed hidden entries. Derived from the current rows
    /// with zero extra filesystem reads; cached per listing generation
    /// (fingerprint-guarded) rather than recomputed per consuming frame.
    pub fn directory_counts(&self) -> (usize, usize) {
        let fingerprint = self.rows_fingerprint();
        let mut cached = self.entry_counts.borrow_mut();
        if cached.0 != fingerprint {
            *cached = (fingerprint, listing::directory_counts(&self.rows));
        }
        cached.1
    }
    /// O(1) identity of the current rows buffer: the slice address plus its
    /// length. Any rows replacement (a refresh completion swapping the
    /// listing, or a test assigning `rows` directly) changes the fingerprint
    /// and drops both derived caches; in-place edits that keep the buffer
    /// (folder sizes, item-count badges) never invalidate them because they
    /// cannot change selectable membership or entry counts.
    fn rows_fingerprint(&self) -> (usize, usize) {
        (
            std::ptr::from_ref(self.rows.as_slice()).addr(),
            self.rows.len(),
        )
    }
    /// Every selectable entry path of the current listing, in visual order.
    /// Rebuilt lazily per rows generation; shared across the selection
    /// retention, the copy/file-target resolvers and the footer summary so
    /// per-frame callers never re-snapshot the full listing.
    pub(crate) fn selectable_snapshot(&self) -> std::sync::Arc<Vec<PathBuf>> {
        let fingerprint = self.rows_fingerprint();
        if let Some((cached_fp, snapshot)) = self.selectable_cache.borrow().as_ref()
            && *cached_fp == fingerprint
        {
            return snapshot.clone();
        }
        let snapshot = std::sync::Arc::new(listing::selectable_paths(&self.rows));
        *self.selectable_cache.borrow_mut() = Some((fingerprint, snapshot.clone()));
        snapshot
    }
    pub fn add_root(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !path.is_dir() {
            return;
        }
        // Adding a workspace root is an intentional folder visit (#314).
        self.record_visited(&path, cx);
        if !self
            .roots
            .iter()
            .any(|r| omni_core::file_ops::canonical(r).ok().as_deref() == Some(path.as_path()))
        {
            self.roots.push(path.clone());
            cx.emit(FileEvent::Changed)
        }
        self.expanded.insert(path);
        self.refresh(cx)
    }
    /// The item shown in the window's active pane, whose sidebar rows are
    /// marked. Only reads: nothing expands, scrolls, selects or takes focus.
    pub(crate) fn set_current_location(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.current_location != path {
            self.current_location = path;
            cx.notify();
        }
    }
    /// Poll the volume source while the sidebar is visible and refresh only
    /// when the listed volumes change. Hiding the sidebar stops the poll.
    pub(crate) fn set_sidebar_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible {
            self.volume_poll = None;
            return;
        }
        if self.volume_poll.is_some() || self.history.current().is_some() {
            return;
        }
        let source = self.volume_source.clone();
        self.volume_poll = Some(cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(VOLUME_POLL).await;
                let source = source.clone();
                let volumes = cx
                    .background_executor()
                    .spawn(async move { omni_core::sidebar::listed_volumes(source.volumes()) })
                    .await;
                let alive = weak.update(cx, |this, cx| {
                    if this.volumes != volumes {
                        this.refresh_with_volumes(
                            omni_core::scan_generation::ScrollIntent::Keep,
                            Some(volumes),
                            cx,
                        );
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }
    /// Swap in a fake volume source and relist.
    #[cfg(test)]
    pub(crate) fn set_volume_source_for_test(
        &mut self,
        source: Arc<dyn volumes::VolumeSource>,
        cx: &mut Context<Self>,
    ) {
        self.volume_source = source;
        self.volumes_loaded = false;
        self.refresh(cx)
    }
    #[cfg(test)]
    pub(crate) fn folder_count_cached_for_test(&self, path: &Path) -> bool {
        self.folder_counts.lock().is_ok_and(|c| c.contains(path))
    }
    #[cfg(test)]
    pub(crate) fn error_for_test(&self) -> Option<String> {
        self.error.clone()
    }
    #[cfg(test)]
    pub(crate) fn missing_rows_for_test(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter(|r| r.missing && !r.section.is_fixed())
            .map(|r| r.path.clone())
            .collect()
    }
    #[cfg(test)]
    pub(crate) fn watched_for_test(&self) -> &HashSet<PathBuf> {
        &self.watched
    }
    /// Refresh the git status dots in background work; missing git or
    /// non-repository roots degrade silently to no badges. Previously
    /// rendered badges remain until the fresher result swaps in: the
    /// epoch bump lets an in-flight older run be discarded instead, and a
    /// failed status run returns no result at all so rendered dots stay.
    fn refresh_git_badges(&mut self, cx: &mut Context<Self>) {
        self.git_epoch += 1;
        let epoch = self.git_epoch;
        // A directory tab browses one directory and holds no roots; the
        // browsed directory resolves the same badges so both surfaces agree.
        let roots: Vec<PathBuf> = self
            .history
            .current()
            .into_iter()
            .map(Path::to_path_buf)
            .chain(self.roots.iter().cloned())
            .collect();
        let work = cx
            .background_executor()
            .spawn(async move { git_status::badges_for_roots(&roots) });
        cx.spawn(async move |weak, cx| {
            let badges = work.await;
            let _ = weak.update(cx, |this, cx| {
                if this.git_epoch != epoch {
                    return; // a newer request supersedes this run
                }
                // A failed status run yields None: keep the rendered
                // badges rather than blanking them on a transient failure.
                let Some(badges) = badges else {
                    return;
                };
                if this.git_badges != badges {
                    this.git_badges = badges;
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub fn reveal(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.history.current().is_some() {
            self.navigate(containing(&path), cx)
        } else if let Some(root) = self
            .roots
            .iter()
            .chain(self.favorites.paths())
            .find(|p| path.starts_with(p))
        {
            for p in path.ancestors().skip(1).take_while(|p| p.starts_with(root)) {
                self.expanded.insert(p.to_owned());
            }
        } else {
            self.add_root(containing(&path), cx)
        }
        // #356: a reveal never mutates the saved hidden-files preference or
        // forces hidden rows into the listing. When the target is a hidden
        // path that the visible rows filter out, the selection keeps its
        // surviving primary instead of dangling on the invisible path; the
        // refresh completion re-syncs the mirror from the multi-selection.
        if self.hidden
            || !path.components().any(|c| {
                let bytes = c.as_os_str().as_encoded_bytes();
                // A dot-prefixed name is at least "." + one byte, and the
                // literal `.`/`..` traversal components are not names.
                bytes.len() > 2 && bytes[0] == b'.'
            })
        {
            self.selected = Some(path.clone());
        }
        // #276: a reveal centers on the revealed selection instead of the
        // navigation scroll-to-top reset `navigate` marked.
        self.refresh_with(
            omni_core::scan_generation::ScrollIntent::CenterSelection,
            cx,
        )
    }
    /// Progressively populate directory-tab folder sizes on the background
    /// executor so listings render immediately while sizes arrive per row.
    fn sort_directory_rows(&mut self) {
        // Refreshed listings already arrive in the default Name order.
        if self.sort != ColumnSort::default() {
            listing::sort_rows(&mut self.rows, self.sort);
        }
    }

    /// #503: a header click re-sorts in place, no filesystem read.
    pub(crate) fn sort_by_column(&mut self, column: DirectoryColumn, cx: &mut Context<Self>) {
        self.sort.click(column);
        listing::sort_rows(&mut self.rows, self.sort);
        cx.notify();
    }

    fn fill_folder_sizes(&mut self, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self
            .rows
            .iter()
            .filter(|r| r.folder)
            .map(|r| r.path.clone())
            .collect();
        for folder in folders {
            let sizes = self.folder_sizes.clone();
            let path = folder.clone();
            let work = cx.background_executor().spawn(async move {
                sizes
                    .lock()
                    .ok()
                    .map(|mut cache| cache.get_or_compute(&path, &FsSizeSource))
            });
            cx.spawn(async move |weak, cx| {
                let Some(size) = work.await else { return };
                let _ = weak.update(cx, |this, cx| {
                    if this.history.current().is_some()
                        && apply_folder_size(&mut this.rows, &folder, size)
                    {
                        if this.sort.column == DirectoryColumn::Size {
                            this.sort_directory_rows();
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// Progressively populate folder item-count badges (#268) for every
    /// selectable folder row still missing one — collapsed sidebar tree
    /// folders, roots, favorites, and directory-tab subfolder rows — on the
    /// background executor through the bounded cache, so listings render
    /// immediately while counts arrive per row. A completed count is applied
    /// only when the hidden-files mode still matches the request and a
    /// matching folder row still exists; stale results are silently dropped.
    fn fill_folder_counts(&mut self, cx: &mut Context<Self>) {
        let hidden = self.hidden;
        for folder in folders_needing_counts(&self.rows) {
            let counts = self.folder_counts.clone();
            let path = folder.clone();
            let work = cx.background_executor().spawn(async move {
                counts
                    .lock()
                    .ok()
                    .and_then(|mut cache| cache.get_or_compute(&path, hidden, &FsCountSource))
            });
            cx.spawn(async move |weak, cx| {
                let Some(count) = work.await else { return };
                let _ = weak.update(cx, |this, cx| {
                    // Stale hidden-mode result from a toggled request: drop.
                    if this.hidden != hidden {
                        return;
                    }
                    // apply_folder_count ignores file rows, missing rows,
                    // headers and placeholders; `false` means the row is
                    // gone, so the stale result is silently dropped.
                    if apply_folder_count(&mut this.rows, &folder, count) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// #268: drop cached folder item counts for `paths` (both hidden modes)
    /// wherever the ListingCache is invalidated, so watcher ticks, internal
    /// file operations and toggles keep badges accurate.
    fn invalidate_folder_counts<'a>(&self, paths: impl IntoIterator<Item = &'a Path>) {
        if let Ok(mut counts) = self.folder_counts.lock() {
            for p in paths {
                counts.invalidate(p);
            }
        }
    }
    fn invalidate_folder_counts_under<'a>(&self, prefixes: impl IntoIterator<Item = &'a Path>) {
        if let Ok(mut counts) = self.folder_counts.lock() {
            for p in prefixes {
                counts.invalidate_under(p);
            }
        }
    }
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        // #276: ordinary refreshes (watcher, operations, toggles) leave any
        // pending navigation scroll reset alone.
        self.refresh_with(omni_core::scan_generation::ScrollIntent::Keep, cx)
    }

    /// #276: stamp a monotonic scan generation for this refresh and keep the
    /// currently displayed rows visible while the listing loads in the
    /// background. A superseded completion is discarded without mutating
    /// rows, selection, or scroll state; the latest generation swaps rows
    /// atomically and consumes the pending scroll intent exactly once.
    fn refresh_with(
        &mut self,
        intent: omni_core::scan_generation::ScrollIntent,
        cx: &mut Context<Self>,
    ) {
        self.refresh_with_volumes(intent, None, cx)
    }

    fn refresh_with_volumes(
        &mut self,
        intent: omni_core::scan_generation::ScrollIntent,
        prefetched_volumes: Option<Vec<omni_core::sidebar::Volume>>,
        cx: &mut Context<Self>,
    ) {
        use omni_core::scan_generation::{ScanDecision, ScrollIntent as Intent};
        self.refresh_git_badges(cx);
        let roots = self.roots.clone();
        let sidebar = SidebarSpec {
            collapsed: self.collapsed.clone(),
            locations: omni_core::sidebar::locations(&locations_home()),
            volumes: Vec::new(),
        };
        let volume_source = self.volume_source.clone();
        let previous = self.volumes.clone();
        let poll_volumes = self.history.current().is_none()
            && (self.volume_poll.is_some() || !self.volumes_loaded);
        // Favorites render in their own section even when the same path is
        // also a workspace root: both rows appear, each with its own identity.
        let pins: Vec<PathBuf> = self.favorites.paths().to_vec();
        let (dir, mut expanded, hidden) = (
            self.history.current().map(Path::to_path_buf),
            self.expanded.clone(),
            self.hidden,
        );
        let roots_for_git: Vec<PathBuf> = self
            .history
            .current()
            .into_iter()
            .map(Path::to_path_buf)
            .chain(self.roots.iter().cloned())
            .collect();
        let cache = self.cache.clone();
        let load = cx.background_executor().spawn(async move {
            let mut sidebar = sidebar;
            let loaded_volumes = if dir.is_none() {
                if let Some(volumes) = prefetched_volumes {
                    sidebar.volumes = volumes;
                    true
                } else if poll_volumes {
                    sidebar.volumes = omni_core::sidebar::listed_volumes(volume_source.volumes());
                    true
                } else {
                    sidebar.volumes = previous.clone();
                    false
                }
            } else {
                false
            };
            // Forget everything under an ejected volume before listing, so
            // nothing tries to read it and report an error.
            let ejected = omni_core::sidebar::ejected_volumes(&previous, &sidebar.volumes);
            if !ejected.is_empty() {
                expanded.retain(|p| !ejected.iter().any(|gone| p.starts_with(gone)));
                if let Ok(mut cache) = cache.lock() {
                    for gone in &ejected {
                        cache.invalidate_under(gone);
                        if let Some(mount_dir) = gone.parent() {
                            cache.invalidate(mount_dir);
                        }
                    }
                }
            }
            let list = match cache.lock() {
                Ok(mut c) => c.load(
                    &roots,
                    &pins,
                    dir.as_deref(),
                    &expanded,
                    &sidebar,
                    hidden,
                    &FsDirSource,
                ),
                Err(_) => Listing::load(roots.clone(), pins, dir, expanded, &sidebar, hidden),
            };
            // Index and HEAD changes (staging, commits, checkouts, branch
            // switches) re-token badges even when no browsed file moved.
            let git_watch = git_status::watch_paths_for_roots(&roots_for_git);
            (list, git_watch, sidebar.volumes, ejected, loaded_volumes)
        });
        let generation = self.scan_coord.begin(intent);
        self.listing = true;
        self.scan = Some(cx.spawn(async move |weak, cx| {
            let (list, git_watch, volumes, ejected, loaded_volumes) = load.await;
            let _ = weak.update(cx, |this, cx| {
                // #276: an out-of-order completion from an older generation
                // is silently discarded — rows, selection and scroll stay.
                let intent = match this.scan_coord.complete(generation) {
                    ScanDecision::Discard => return,
                    ScanDecision::Apply(applied) => applied,
                };
                this.listing = false;
                if let Some(w) = &mut this.watcher {
                    for p in this.watched.difference(&list.watched) {
                        let _ = w.unwatch(p);
                    }
                    for p in list.watched.difference(&this.watched) {
                        let _ = w.watch(p, RecursiveMode::NonRecursive);
                    }
                    // Re-assert the git watch paths every cycle: the index
                    // may not exist yet, and watch() on a live path is
                    // idempotent.
                    for p in &git_watch {
                        let _ = w.watch(p, RecursiveMode::NonRecursive);
                    }
                }
                this.watched = list.watched;
                this.volumes = volumes;
                if loaded_volumes {
                    this.volumes_loaded = true;
                }
                for gone in &ejected {
                    this.expanded.retain(|p| !p.starts_with(gone));
                    this.invalidate_folder_counts_under([gone.as_path()]);
                }
                if list.error.is_some() {
                    this.error = list.error
                }
                this.rows = list.rows;
                if this.history.current().is_some() {
                    this.sort_directory_rows();
                }
                if this.history.current().is_some() {
                    this.fill_folder_sizes(cx);
                }
                // #268: both surfaces background-fill item-count badges —
                // the sidebar's collapsed folders, roots and favorites have
                // no synchronous count at all.
                this.fill_folder_counts(cx);
                // #327/#329: prune vanished paths on both surfaces — the
                // directory tab on every refresh, the sidebar tree on folder
                // collapse, the hidden-file toggle and external deletion.
                // Still-present selections stay; a vanished anchor or
                // primary is repaired onto a survivor by the model. An empty
                // selection has nothing to retain, so the present-path
                // snapshot (a clone of every entry path) is skipped.
                if let Some(path) = this.select_on_landing.take() {
                    let selectable = listing::selectable_paths(&this.rows);
                    if selectable.contains(&path) {
                        this.selection.select_single(&path, &selectable);
                    }
                }
                if this.selection.is_empty() {
                    if this.history.current().is_some() {
                        this.selected = None;
                    }
                } else {
                    let present = this.selectable_snapshot();
                    this.selection.retain_present(&present);
                    if this.selection.is_empty() {
                        // The prune emptied a previously non-empty model —
                        // an all-hidden toggle-off, an external deletion, a
                        // folder collapse. Clear the single mirror on BOTH
                        // surfaces: a vanished path left in `selected` would
                        // keep feeding Copy Path / Reveal / creation targets
                        // as an invisible selection. A model that was
                        // already empty never reaches this branch, so
                        // reveal's standalone sidebar mirror stays protected.
                        this.selected = None;
                    } else {
                        this.selected = this.selection.primary().map(Path::to_path_buf);
                        // #358: pruning down to one survivor re-syncs the
                        // mirror so the lone row never loses its highlight.
                        this.sync_collapse_section();
                    }
                }
                // #276: apply the completion's scroll intent — a navigation
                // resets to the top of the swapped listing; a reveal centers
                // on the revealed selection; an ordinary refresh keeps the
                // position unless a selected row needs centering.
                match intent {
                    Intent::Top => this.scroll.scroll_to_item(0, ScrollStrategy::Top),
                    Intent::CenterSelection | Intent::Keep => {
                        if let Some(i) = this.edit_slot().or_else(|| this.index()) {
                            this.scroll.scroll_to_item(i, ScrollStrategy::Center)
                        } else if intent == Intent::Keep {
                            this.selected = None
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify()
    }
    /// #358: any multi-selection transition that leaves a single surviving
    /// row (⌘-click toggling down to one, ⇧-click/⇧-arrow collapsing onto
    /// the anchor, a marquee committing one row, or refresh pruning to one
    /// survivor) re-syncs the single-selection mirror with that survivor so
    /// its highlight never disappears. The recorded section is kept when a
    /// rendered row still matches the survivor in that band; a survivor
    /// whose recorded band no longer renders falls back to its first
    /// rendered row.
    pub(crate) fn sync_collapse_section(&mut self) {
        if self.selection.len() != 1 {
            return;
        }
        let Some(primary) = self.selection.primary() else {
            return;
        };
        if self.selected.as_deref() != Some(primary) {
            self.selected = Some(primary.to_path_buf());
        }
        let primary = primary.to_path_buf();
        if let Some(i) = self.row_index(&primary) {
            self.selected_section = self.rows[i].section;
            self.selected_band = self.rows[i].band;
        }
    }

    fn index(&self) -> Option<usize> {
        self.row_index(self.selected.as_ref()?)
    }

    /// The row `path` means: the one in the selected section and band, else
    /// in the selected section, else the first one.
    fn row_index(&self, path: &Path) -> Option<usize> {
        let at = |exact: &dyn Fn(&Row) -> bool| {
            self.rows.iter().position(|r| r.path == path && exact(r))
        };
        at(&|r| r.section == self.selected_section && r.band == self.selected_band)
            .or_else(|| at(&|r| r.section == self.selected_section))
            .or_else(|| at(&|_| true))
    }

    /// Whether renaming, trashing, moving or cutting `path` would hit a fixed
    /// Location row (#571). A multi-selection carries only paths, so any
    /// member that names a fixed row refuses the whole selection.
    pub(crate) fn is_fixed(&self, path: &Path) -> bool {
        if self.selection.len() > 1 && self.selection.contains(path) {
            self.rows
                .iter()
                .any(|r| r.section.is_fixed() && self.selection.contains(&r.path))
        } else {
            self.row_index(path)
                .is_some_and(|i| self.rows[i].section.is_fixed())
        }
    }

    /// Point the single selection at the clicked `row`'s section.
    fn mark_selected_row(&mut self, section: RowSection, band: SidebarSection) {
        self.selected_section = section;
        self.selected_band = band;
    }

    /// Row index of `path` in the current listing (top = 0), if visible.
    #[cfg(test)]
    pub fn row_position(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|r| r.path == path)
    }
    /// Select a listing row's path, recording its section so duplicate paths
    /// across the Favorites and workspace sections keep distinct selections.
    pub fn select(&mut self, path: &Path, section: RowSection, cx: &mut Context<Self>) {
        // #327/#329: a plain click replaces the multi-selection (directory
        // tabs and the sidebar tree) and re-anchors it; the primary mirrors
        // into `selected`.
        let selectable = listing::selectable_paths(&self.rows);
        self.selection.select_single(path, &selectable);
        self.selected = Some(path.to_owned());
        self.selected_section = section;
        cx.emit(FileEvent::Selected);
    }

    /// #327/#329: current multi-selection in visual order (directory tabs
    /// and the sidebar tree).
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let selectable = self.selectable_snapshot();
        self.selection.ordered_selected(&selectable)
    }

    /// #333 windowed-test seam: replace the multi-selection with `paths`.
    #[cfg(test)]
    pub(crate) fn select_paths_for_test(&mut self, paths: &[PathBuf]) {
        let selectable = listing::selectable_paths(&self.rows);
        self.selection.clear();
        for p in paths {
            self.selection.toggle(p, &selectable);
        }
        self.selected = self.selection.primary().map(Path::to_path_buf);
        self.sync_collapse_section();
    }

    /// #297 directory-tab footer seam: takes a slice of selected paths (as
    /// produced by [`Self::selected_paths`]) so multi-select plugs in
    /// unchanged, and projects it onto the footer's `(count, sole-selected
    /// details)` pair. Details come from the rendered listing rows — no
    /// filesystem reads — so the Size/Kind footer segments surface even when
    /// the columns are width-gated away. `size` is `None` while a folder's
    /// background sizing is still in flight and flips to the formatted label
    /// (including the over-budget em dash) once computed.
    pub fn selection_footer(
        &self,
        selected: &[PathBuf],
    ) -> (usize, Option<omni_core::tab_footer::SelectedItemSummary>) {
        // Count only paths that are visible entry rows: a stale selection
        // (trashed, moved out, or hidden out of the listing) never counts.
        let visible: Vec<&PathBuf> = selected
            .iter()
            .filter(|p| {
                self.rows
                    .iter()
                    .any(|r| r.section == RowSection::Entry && &r.path == *p)
            })
            .collect();
        let count = visible.len();
        let item = if count == 1 {
            self.selected_item_summary(visible[0])
        } else {
            None
        };
        (count, item)
    }

    /// Footer details for one selected entry, resolved against the visible
    /// listing rows in the entry band.
    fn selected_item_summary(
        &self,
        path: &Path,
    ) -> Option<omni_core::tab_footer::SelectedItemSummary> {
        use omni_core::tab_footer::SelectedItemSummary;
        let row = self
            .rows
            .iter()
            .find(|r| r.section == RowSection::Entry && r.path == path)?;
        let name = row
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let size = (!row.size.trim().is_empty()).then(|| row.size.clone());
        let kind = (!row.kind.trim().is_empty()).then(|| row.kind.clone());
        Some(SelectedItemSummary { name, size, kind })
    }

    /// Collapse or expand one sidebar section. Zero directory reads: no
    /// expansion-set or cache entry changes, only the flag and a re-render.
    pub fn toggle_section(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
        self.refresh(cx)
    }

    /// Record a user-visited folder as `last_folder` and persist atomically
    /// (#314). Only directory visits change the store; a no-op visit writes
    /// nothing. Lives outside per-window session records, so closing a clean
    /// window never erases it.
    fn record_visited(&mut self, path: &Path, _cx: &mut Context<Self>) {
        let mut state = load_explorer_state(&explorer_state_file());
        if record_visit(&mut state, path) {
            if let Err(e) = save_explorer_state(&explorer_state_file(), &state) {
                omni_core::observability::warn(
                    "omni_pane::files",
                    "explorer_state_save_error",
                    format!("Failed to save explorer state: {e}"),
                    Some(serde_json::json!({ "error": e.to_string() })),
                );
                self.error = Some(e.to_string());
            }
        }
    }
    /// Rewrite the persisted `last_folder` across an internal move or rename
    /// (#314): exact matches and descendants under a moved ancestor re-anchor
    /// to the new path, saved atomically in one write.
    fn rewrite_visited_move(&mut self, from: &Path, to: &Path, _cx: &mut Context<Self>) {
        let mut state = load_explorer_state(&explorer_state_file());
        if rewrite_moved_folder(&mut state, from, to) {
            if let Err(e) = save_explorer_state(&explorer_state_file(), &state) {
                omni_core::observability::warn(
                    "omni_pane::files",
                    "explorer_state_save_error",
                    format!("Failed to save explorer state: {e}"),
                    Some(serde_json::json!({ "error": e.to_string() })),
                );
                self.error = Some(e.to_string());
            }
        }
    }

    /// Toggle favorite membership for `path` and persist atomically.
    pub fn toggle_favorite(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.favorites.toggle(path);
        self.save_favorites(cx)
    }

    /// Favorite-to-favorite drag reorder, persisted atomically.
    pub fn reorder_favorites(&mut self, source: &Path, dest: &Path, cx: &mut Context<Self>) {
        self.favorites.reorder(source, dest);
        self.save_favorites(cx)
    }
    /// Rewrite every favorite under `from` to live under `to` after an
    /// internal rename or move (#271) — a renamed favorite, or any favorite
    /// inside a moved ancestor, keeps pointing at the real path. Persists
    /// atomically in one write; a rewrite that changed nothing saves nothing.
    fn rewrite_favorites_move(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let before = self.favorites.paths().to_vec();
        self.favorites.rename_prefix(from, to);
        if self.favorites.paths() != before.as_slice() {
            self.save_favorites(cx);
        }
    }
    pub(super) fn navigate(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        // An LPDF bundle with a PDF opens as a document, not a folder (#435).
        if !p.is_dir() || omni_core::bundles::resolve_lpdf_bundle(&p).is_some() {
            cx.emit(FileEvent::Open(p, false));
            return;
        }
        // Same-path navigation is a no-op in the history model (#278).
        self.history.visit(p.clone());
        // Drilling into a subfolder inside this tab is a user-initiated
        // open of the new folder; the shell records it. The tree-click
        // path already records before calling navigate — the duplicate is
        // a no-op under move-to-front dedupe.
        cx.emit(FileEvent::Navigated(p.clone()));
        self.reset(cx)
    }
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        // Every entry into a directory tab here — drill-in, path entry, Up,
        // Back/Forward (#314) — is a user visit of the current folder.
        if let Some(dir) = self.history.current().map(Path::to_path_buf) {
            self.record_visited(&dir, cx);
        }
        // #276: navigation keeps the current rows visible and the scroll
        // handle intact while the replacement listing loads; the pending
        // scroll-to-top reset applies when the listing lands.
        self.selected = None;
        self.selection.clear();
        self.marquee = None;
        self.refresh_with(omni_core::scan_generation::ScrollIntent::Top, cx);
        cx.emit(FileEvent::Changed)
    }
    fn save_favorites(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.favorites.save(&pins_file()) {
            omni_core::observability::error(
                "omni_pane::files",
                "favorites_save_error",
                format!("Failed to save favorites: {e}"),
                Some(serde_json::json!({ "error": e.to_string() })),
            );
            self.error = Some(e.to_string())
        }
        // #272: announce the new list so sibling surfaces and other windows
        // synchronize; receivers never write the store themselves.
        cx.emit(FileEvent::FavoritesChanged(self.favorites.paths().to_vec()));
        self.refresh(cx)
    }
    /// Apply a favorites list received from a sibling surface or another
    /// window (#272): replace in memory and re-render, never writing the
    /// store. A list identical to the current one is a no-op, so echoes and
    /// redundant applications cost nothing.
    pub(crate) fn apply_favorites(&mut self, favorites: &[PathBuf], cx: &mut Context<Self>) {
        if self.favorites.paths() == favorites {
            return;
        }
        self.favorites = Favorites::from_paths(favorites.to_vec());
        self.refresh(cx)
    }
    /// Run `op` asynchronously. `undo_id` names the undo entry to drop on
    /// success (an explicit undo); `None` pushes the inverse as a new
    /// undoable entry instead. False when another operation is in the way.
    fn run(&mut self, op: Operation, undo_id: Option<u64>, cx: &mut Context<Self>) -> bool {
        let Some(guard) = OperationGuard::acquire(cx, false).filter(|_| !self.busy) else {
            self.error = Some(BUSY.into());
            cx.notify();
            return false;
        };
        self.busy = true;
        // What an earlier operation reported is over.
        self.error = None;
        // An accepted undo run registers its paths on the process-wide
        // sequencer first, so every operation task dispatched earlier — on
        // this or any other surface — observes the undo and aborts before
        // touching the filesystem.
        if undo_id.is_some() {
            operations::sequencer_note_undo(&op.touched_paths());
        }
        let ticket = operations::sequencer_dispatch();
        // #769 windowed-test gate: when armed, this operation's completion
        // waits on a channel after the filesystem work, so a test can land
        // a watcher refresh first — the order that used to strand the
        // selection. One-shot; inert in production builds.
        #[cfg(test)]
        let gate = if self.op_gate_armed {
            self.op_gate_armed = false;
            let (release, wait) = smol::channel::bounded::<()>(1);
            self.op_gate_release = Some(release);
            Some(wait)
        } else {
            None
        };
        let work = cx.background_executor().spawn(async move {
            let _guard = guard;
            let result = {
                let touched = op.touched_paths();
                // The outer Result guards sequencer observation ("superseded
                // by an undo"); the inner one is the operation itself.
                operations::sequencer_exclusive(ticket, &touched, || op.run()).and_then(|r| r)
            };
            // Held after the filesystem work so a refresh can land before
            // the completion update (test gate only).
            #[cfg(test)]
            if let Some(gate) = gate {
                let _ = gate.recv().await;
            }
            (op, result)
        });
        cx.spawn(async move |weak, cx| {
            let (op, result) = work.await;
            let reopened = weak.update(cx, |this, cx| {
                this.busy = false;
                // The request-time advance candidates (#769) belong to this
                // operation, whatever its outcome: a failed or superseded
                // run leaves the selection alone.
                let pending_advance = this.pending_trash_advance.take();
                let submitted = this.submitted.take();
                let mut reopened = None;
                match result {
                    Err(e) => {
                        let msg = e.to_string();
                        this.error = Some(msg.clone());
                        if matches!(op, Operation::Move(_, _)) {
                            cx.emit(FileEvent::Error(msg));
                        }
                        // The field still holds what was typed.
                        if let Some((kind, path, window)) = submitted
                            && this.edit.is_none()
                        {
                            this.edit = Some((kind, path));
                            reopened = window.map(|window| (window, this.input.clone()));
                        }
                    }
                    Ok(inverse) => {
                        if let Some(id) = undo_id {
                            this.undo.retain(|(entry_id, _)| *entry_id != id);
                            // Durability: the restore re-created subjects that
                            // older entries still name (their (device, inode)
                            // guards cannot tell), so a later undo.last() must
                            // never replay them against the restored path.
                            operations::prune_superseded(&mut this.undo, &op.touched_paths());
                        } else if let Some(u) = inverse {
                            this.undo.push((next_undo_id(), u));
                        }
                        let (selection, trashed) = this.apply_op_effects(&op, cx);
                        let mut trashed_paths = Vec::new();
                        match &op {
                            Operation::Trash(p) => trashed_paths.push(p.clone()),
                            // The test-only Trash stand-in emits the same
                            // forward-trash event.
                            #[cfg(test)]
                            Operation::TrashAside(p, _) => trashed_paths.push(p.clone()),
                            _ => {}
                        }
                        if let Some(p) = trashed_paths.last() {
                            let name = p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let undo_id = this.undo.last().map(|(id, _)| *id).unwrap_or(0);
                            cx.emit(FileEvent::Trashed { name, undo_id });
                        }
                        match selection {
                            Some(sel) => {
                                if matches!(op, Operation::Create(..) | Operation::Copy(..)) {
                                    this.select_on_landing = Some(sel.clone());
                                }
                                this.selected = Some(sel);
                            }
                            // A forward user-initiated trash advances to the
                            // next surviving row so keyboard triage keeps
                            // moving. An undo replay must not: its inverse
                            // steps are Trash ops (undoing a create/duplicate
                            // trashes the created item), and advancing there
                            // would clobber the live multi-selection. The
                            // advance resolves the candidates captured at
                            // request time (#769), so a refresh that landed
                            // first cannot strand the selection.
                            None if trashed && undo_id.is_none() => {
                                this.advance_after_trash(pending_advance, &trashed_paths, cx)
                            }
                            None if trashed => this.selected = None,
                            None => {}
                        }
                        cx.emit(FileEvent::Changed);
                        this.refresh(cx);
                        if let Operation::Create(path, false) = &op {
                            cx.emit(FileEvent::Open(path.clone(), false));
                        }
                    }
                }
                cx.notify();
                reopened
            });
            if let Ok(Some((window, input))) = reopened {
                let _ = window.update(cx, |_, w, cx| {
                    input.update(cx, |input, cx| input.focus(w, cx));
                });
            }
        })
        .detach();
        cx.notify();
        true
    }
    /// Advance selection to the next surviving row after trashing so
    /// keyboard triage keeps cycling through the listing. `pending` carries
    /// the candidates worked out when the deletion was requested (#769),
    /// from the rows and section the selected row rendered in then; a
    /// watcher refresh landing first may already have pruned the deleted
    /// row and emptied the selection, so the rows here are not trusted to
    /// contain the anchor. The batch trash (multi-selection) still anchors
    /// on the trashed rows as they render now.
    fn advance_after_trash(
        &mut self,
        pending: Option<(SidebarSection, Vec<(PathBuf, bool)>)>,
        trashed_paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let armed_band = pending.as_ref().map(|(band, _)| *band);
        let candidates = pending
            .map(|(_, candidates)| candidates)
            .unwrap_or_else(|| {
                let nav_rows = self.nav_rows();
                match omni_core::explorer_keyboard::next_selection_after_trash(
                    &nav_rows,
                    trashed_paths,
                ) {
                    Some(c) => vec![c],
                    None => Vec::new(),
                }
            });
        // A row chosen while the deletion ran wins; a selection emptied by
        // the refresh does not count as a new choice. The same path in a
        // different band is a different row, so its band must match the
        // doomed row's to count as no choice.
        if let Some(chosen) = self.selected.as_ref() {
            let clicked_away = self
                .row_index(chosen)
                .is_some_and(|i| armed_band.is_none_or(|b| self.rows[i].band != b));
            if clicked_away || !trashed_paths.iter().any(|p| p == chosen) {
                return;
            }
        }
        let listed = listing::selectable_paths(&self.rows);
        match candidates.into_iter().find(|(p, _)| listed.contains(p)) {
            Some((path, is_folder)) => {
                self.selected = Some(path.clone());
                self.selection.select_single(&path, &listed);
                // The survivor is rendered in `self.rows` here, so re-sync
                // the single mirror's section synchronously — a band-crossing
                // trash must not render the advanced row unselected until the
                // follow-up refresh lands.
                self.sync_collapse_section();
                if self.history.current().is_none() && !is_folder {
                    cx.emit(FileEvent::SidebarPreview(path));
                }
            }
            None => {
                self.selected = None;
                self.selection.clear();
            }
        }
    }

    /// The rendered rows as pure navigation rows for the explorer keyboard
    /// model.
    fn nav_rows(&self) -> Vec<omni_core::explorer_keyboard::NavRow> {
        self.rows
            .iter()
            .map(|r| omni_core::explorer_keyboard::NavRow {
                path: r.path.clone(),
                folder: r.folder,
                depth: r.depth,
                selectable: listing::is_entry(r),
            })
            .collect()
    }

    /// The ordered rows to advance to when `trashed` — always the selected
    /// row for a single delete — goes to the Trash (#769): the selectable
    /// rows after it, then the rows before it, nearest first, all within
    /// the band the deleted row renders in, so a last-row deletion never
    /// falls onto a Location and a path rendered twice (favorite and
    /// workspace root) advances within the band it was selected in. The
    /// candidates exclude the deleted path and everything beneath it, so an
    /// expanded folder's children never receive the selection.
    fn trash_advance_candidates(&self, trashed: &[PathBuf]) -> Vec<(PathBuf, bool)> {
        let Some(path) = trashed.first() else {
            return Vec::new();
        };
        let Some(anchor) = self.row_index(path) else {
            return Vec::new();
        };
        let band = self.rows[anchor].band;
        let mut band_rows = Vec::new();
        let mut band_anchor = None;
        for (i, r) in self.rows.iter().enumerate() {
            if r.band == band {
                if i == anchor {
                    band_anchor = Some(band_rows.len());
                }
                band_rows.push(r);
            }
        }
        let Some(band_anchor) = band_anchor else {
            return Vec::new();
        };
        let nav_rows: Vec<omni_core::explorer_keyboard::NavRow> = band_rows
            .iter()
            .map(|r| omni_core::explorer_keyboard::NavRow {
                path: r.path.clone(),
                folder: r.folder,
                depth: r.depth,
                selectable: listing::is_entry(r),
            })
            .collect();
        omni_core::explorer_keyboard::trash_advance_candidates(&nav_rows, band_anchor, trashed)
            .into_iter()
            .map(|i| {
                let r = band_rows[i];
                (r.path.clone(), r.folder)
            })
            .collect()
    }

    /// Post-success state effects shared by single operations (`run`) and
    /// batch runs (`run_batch`) (#333): invalidate the touched ListingCache
    /// entries, clear a consumed Cut clipboard entry, rewrite pins, roots,
    /// navigation history and the expansion set across moves. Returns the
    /// selection candidate (a move or copy target) and whether the
    /// operation trashed an item; event emission stays with the callers.
    fn apply_op_effects(
        &mut self,
        op: &Operation,
        cx: &mut Context<Self>,
    ) -> (Option<PathBuf>, bool) {
        match op {
            Operation::Move(a, b) => {
                if let Ok(mut cache) = self.cache.lock() {
                    cache.invalidate_under(a);
                    if let Some(parent) = a.parent() {
                        cache.invalidate(parent);
                    }
                    if let Some(parent) = b.parent() {
                        cache.invalidate(parent);
                    }
                }
                self.invalidate_folder_counts(
                    [a.as_path()]
                        .into_iter()
                        .chain(a.parent())
                        .chain(b.parent()),
                );
                CLIP.with_borrow_mut(|c| {
                    if let Some((paths, true)) = c.as_mut()
                        && let Some(pos) = paths.iter().position(|p| p == a)
                    {
                        paths.remove(pos);
                        if paths.is_empty() {
                            *c = None;
                        }
                    }
                });
                // Rewrite favorited paths across the internal rename or move
                // (#271) and persist atomically, so internal operations never
                // leave stale pins.
                self.rewrite_favorites_move(a, b, cx);
                // Keep the multi-selection pointed at the moved path so a
                // rename of the selected item never drops the footer's
                // selection details (the refresh's retain_present would
                // otherwise prune the old path).
                self.selection.rename_prefix(a, b);
                self.selected = self.selection.primary().map(Path::to_path_buf);
                self.sync_collapse_section();
                for p in self.roots.iter_mut() {
                    if let Ok(suffix) = p.strip_prefix(a) {
                        *p = b.join(suffix)
                    }
                }
                // Rewrite navigation history so back/forward and current
                // keep pointing at real paths.
                self.history.rename_prefix(a, b);
                // Keep the persisted last folder pointing at a real path
                // across internal moves (#314).
                self.rewrite_visited_move(a, b, cx);
                if self.expanded.remove(a) {
                    self.expanded.insert(b.clone());
                }
                cx.emit(FileEvent::Renamed(a.clone(), b.clone()));
                (Some(b.clone()), false)
            }
            Operation::Create(p, _) | Operation::Copy(_, p) => {
                if let Ok(mut cache) = self.cache.lock()
                    && let Some(parent) = p.parent()
                {
                    cache.invalidate(parent);
                }
                self.invalidate_folder_counts(p.parent().into_iter());
                if let Some(parent) = p.parent() {
                    self.expanded.insert(parent.to_owned());
                }
                (Some(p.clone()), false)
            }
            Operation::Trash(p) => {
                cx.emit(FileEvent::Removed(p.clone()));
                if let Ok(mut cache) = self.cache.lock() {
                    cache.invalidate_under(p);
                    if let Some(parent) = p.parent() {
                        cache.invalidate(parent);
                    }
                }
                self.invalidate_folder_counts([p.as_path()].into_iter().chain(p.parent()));
                (None, true)
            }
            // The test-only Trash stand-in applies the identical effects.
            #[cfg(test)]
            Operation::TrashAside(p, aside) => {
                cx.emit(FileEvent::Removed(p.clone()));
                if let Ok(mut cache) = self.cache.lock() {
                    cache.invalidate_under(p);
                    if let Some(parent) = p.parent() {
                        cache.invalidate(parent);
                    }
                    if let Some(parent) = aside.parent() {
                        cache.invalidate(parent);
                    }
                }
                self.invalidate_folder_counts([p.as_path()].into_iter().chain(p.parent()));
                (None, true)
            }
            // Undo entries execute through `Undo::checked()`, which wraps the
            // inverse steps in a `Batch`. Decompose so the restored paths
            // invalidate the ListingCache and folder-count badges exactly like
            // the same forward operations do — without this, an undo's
            // refresh re-serves the stale cached listing (the trash-time
            // refresh repopulated the entry) and the row, badge and sizes
            // stay pre-undo.
            Operation::Batch(steps) => {
                let mut selection = None;
                let mut trashed = false;
                for step in steps {
                    let (sel, was_trash) = self.apply_op_effects(step, cx);
                    selection = sel.or(selection);
                    trashed |= was_trash;
                }
                (selection, trashed)
            }
        }
    }
    /// #333: execute per-item operations in order as one compound undoable
    /// Explorer operation on the background executor. Successful inverses
    /// collect in reverse into a single Undo entry; ListingCache entries for
    /// every touched path invalidate; roots, pins, history and expansion
    /// update on moves; partial failures surface in one error without
    /// losing undoability for the completed steps.
    fn run_batch(&mut self, ops: Vec<Operation>, cx: &mut Context<Self>) {
        if ops.is_empty() {
            return;
        }
        let Some(guard) = OperationGuard::acquire(cx, false).filter(|_| !self.busy) else {
            self.error = Some(BUSY.into());
            cx.notify();
            return;
        };
        self.busy = true;
        self.error = None;
        let total = ops.len();
        let ticket = operations::sequencer_dispatch();
        let work = cx.background_executor().spawn(async move {
            let _guard = guard;
            let touched: Vec<PathBuf> = ops.iter().flat_map(|op| op.touched_paths()).collect();
            match operations::sequencer_exclusive(ticket, &touched, || operations::run_batch(ops)) {
                Ok(outcome) => (outcome, None),
                // Superseded before any step ran: nothing succeeded or failed.
                Err(e) => (
                    operations::BatchOutcome {
                        succeeded: Vec::new(),
                        inverses: Vec::new(),
                        failures: Vec::new(),
                    },
                    Some(e.to_string()),
                ),
            }
        });
        cx.spawn(async move |weak, cx| {
            let (mut outcome, outer_error) = work.await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                if outcome.succeeded.is_empty() {
                    if let Some((_, e)) = outcome.failures.first() {
                        this.error = Some(e.to_string());
                    } else if let Some(e) = outer_error {
                        this.error = Some(e);
                    }
                    cx.notify();
                    return;
                }
                if !outcome.inverses.is_empty() {
                    let entry = (
                        next_undo_id(),
                        operations::Undo::compound(std::mem::take(&mut outcome.inverses)),
                    );
                    this.undo.push(entry);
                }
                let mut selection = None;
                let mut trashed = 0usize;
                let mut trashed_name = None;
                let mut trashed_paths = Vec::new();
                for op in &outcome.succeeded {
                    let (sel, was_trash) = this.apply_op_effects(op, cx);
                    if was_trash {
                        trashed += 1;
                        if let Operation::Trash(p) = op {
                            trashed_paths.push(p.clone());
                            trashed_name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                        }
                    }
                    selection = sel.or(selection);
                }
                if trashed > 0 {
                    let name = if trashed == 1 {
                        trashed_name.unwrap_or_default()
                    } else {
                        format!("{trashed} items")
                    };
                    let undo_id = this.undo.last().map(|(id, _)| *id).unwrap_or(0);
                    cx.emit(FileEvent::Trashed { name, undo_id });
                    this.advance_after_trash(None, &trashed_paths, cx);
                } else if let Some(sel) = selection {
                    this.selected = Some(sel);
                }
                if !outcome.failures.is_empty() {
                    this.error = Some(format!(
                        "{} of {} items failed",
                        outcome.failures.len(),
                        total
                    ));
                }
                cx.emit(FileEvent::Changed);
                this.refresh(cx);
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    /// #333: Duplicate every selected item in visual order as one undoable
    /// operation. A selected ancestor folder subsumes its selected
    /// descendants first; same-stem items get distinct copy names.
    pub fn duplicate_many(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.iter().any(|p| self.is_fixed(p)) {
            return;
        }
        // Workspace roots cannot be duplicated: skip them instead of
        // failing the whole batch.
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| !self.roots.contains(p))
            .collect();
        if paths.is_empty() {
            return;
        }
        let paths = operations::prune_descendants(&paths);
        match operations::duplicate_batch(&paths) {
            Ok(ops) => self.run_batch(ops, cx),
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
            }
        }
    }
    /// #333: transfer the whole selection into `folder` as one undoable
    /// operation (Cut/Paste move, Copy/Paste duplicates). Every source goes
    /// through the pure drop seam (#295) before any filesystem work; any
    /// rejection aborts the whole batch with an error toast.
    pub fn transfer_many(
        &mut self,
        sources: Vec<PathBuf>,
        folder: PathBuf,
        cut: bool,
        cx: &mut Context<Self>,
    ) {
        let sources = operations::prune_descendants(&sources);
        let mut ops = Vec::new();
        for source in sources {
            let mut cut = cut;
            match operations::validate_drop(&source, &folder, &self.roots, false, false, cut, false)
            {
                operations::DropDecision::Reject(reason) => {
                    cx.emit(FileEvent::Error(reason.to_string()));
                    cx.notify();
                    return;
                }
                operations::DropDecision::Reorder | operations::DropDecision::Copy => cut = false,
                operations::DropDecision::Move => {}
            }
            let Some(file) = source.file_name() else {
                continue;
            };
            let to = folder.join(file);
            if cut && source == to {
                continue;
            }
            ops.push(if cut {
                Operation::Move(source, to)
            } else {
                Operation::Copy(source, to)
            });
        }
        self.run_batch(ops, cx)
    }
    /// #333: Move to Trash across the whole selection as one undoable
    /// operation; a selected ancestor folder subsumes its selected
    /// descendants. Protected roots (registered workspace roots and $HOME)
    /// stay blocked: a batch naming one surfaces the rejection without
    /// trashing anything.
    pub fn trash_many(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.iter().any(|p| self.is_fixed(p)) {
            return;
        }
        let protected: Vec<PathBuf> = paths
            .iter()
            .filter(|p| self.roots.contains(p) || **p == home())
            .cloned()
            .collect();
        if !protected.is_empty() {
            self.error = Some("Can't move a registered root folder".into());
            cx.notify();
            return;
        }
        let paths = operations::prune_descendants(&paths);
        let ops = paths.into_iter().map(Operation::Trash).collect();
        self.run_batch(ops, cx)
    }
    /// Reveal the in-place path bar (#275): pre-fill and fully select the
    /// current directory path. Only meaningful on a directory tab.
    /// The active root the sidebar's breadcrumb shows (#277): pure model in
    /// `omni_core::path_bar`, home injected here.
    pub(super) fn sidebar_active_root(&self) -> PathBuf {
        omni_core::path_bar::active_root(self.selected.as_deref(), &self.roots, &home())
    }
    /// Reveal the in-place path bar (#275, #277): pre-fill and fully select
    /// the current directory path on a tab, or the sidebar's active root.
    pub(super) fn begin_path_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let dir = match self.history.current().map(Path::to_path_buf) {
            Some(dir) => dir,
            None => self.sidebar_active_root(),
        };
        self.error = None;
        self.path_edit = Some(omni_core::path_bar::PathBarEdit::default());
        let value = dir.display().to_string();
        self.path_input.update(cx, |input, cx| {
            input.set_text(value, w, cx);
            input.focus(w, cx);
        });
        // Pre-filled and fully selected: the input context owns ⌘A, deferred
        // so the dispatch never draws re-entrantly. The focus may have moved
        // on by the time the deferred keystroke runs; select only if the
        // path input still holds it.
        if let Ok(select_all) = gpui::Keystroke::parse(crate::platform::key("cmd-a")) {
            let path_input = self.path_input.read(cx).focus_handle(cx);
            w.defer(cx, move |w, cx| {
                if path_input.is_focused(w) {
                    w.dispatch_keystroke(select_all, cx);
                }
            });
        }
        cx.notify();
    }

    /// Escape or blur: discard the draft and any inline error, restore the
    /// unfocused breadcrumb, and hand keyboard focus back to the file list.
    fn cancel_path_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.path_edit.take().is_some() {
            self.path_input
                .update(cx, |input, cx| input.unselect(w, cx));
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Open the `+` creation menu (#274): highlight the `+` button, capture
    /// the live trigger bounds, and present the three-item descriptor
    /// anchored directly beneath `+`. Selecting an item or dismissing the
    /// menu (outside click, Escape) clears the highlight immediately, so
    /// the control never appears stuck. Menu-open state is ephemeral.
    pub(crate) fn open_creation_menu(
        &mut self,
        trigger: omni_core::pane_menu::TriggerRect,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.creation_menu_open = true;
        cx.notify();
        let descriptor = build_creation_menu();
        #[cfg(target_os = "macos")]
        {
            // Capture the window up front; the popup itself must track with
            // NO App borrow held (see `native_menu::present_deferred`) — a
            // pending PTY pump poll during the tracking loop aborts on
            // `AsyncApp::update_entity` otherwise (#337 class).
            let Some(window_ns) = crate::ui::native_window_view(w).and_then(|v| v.window()) else {
                self.creation_menu_open = false;
                cx.notify();
                return;
            };
            crate::native_menu::present_deferred(
                descriptor,
                omni_core::pane_menu::PopupOrigin::Trigger(trigger),
                window_ns,
                w,
                cx,
                move |this, action, w, cx| {
                    this.creation_menu_open = false;
                    cx.notify();
                    if let Some(action) = action {
                        this.run_creation_action(action, w, cx);
                    }
                },
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            // Guarded GPUI popup fallback: anchor beneath the captured `+`
            // bounds and clear the highlight when the menu dismisses.
            let at = Point::new(
                px(trigger.x as f32),
                px((trigger.y + trigger.height) as f32),
            );
            let weak = cx.weak_entity();
            let builder = move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                for item in descriptor.items() {
                    let action = item.command;
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(item.label.clone()).on_click(
                        move |_, w, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.creation_menu_open = false;
                                cx.notify();
                                this.run_creation_action(action, w, cx);
                            });
                        },
                    ));
                }
                menu
            };
            let menu = PopupMenu::build(w, cx, builder);
            self.ctrl_menu_dismiss = Some(cx.subscribe(&menu, {
                move |this, _, _: &DismissEvent, cx| {
                    this.ctrl_menu = None;
                    this.ctrl_menu_dismiss = None;
                    this.creation_menu_open = false;
                    cx.notify();
                }
            }));
            self.ctrl_menu = Some((at, menu));
            cx.notify();
        }
    }

    /// Whether the `+` creation menu is currently open (#274): drives the
    /// button's active highlight styling.
    pub(crate) fn creation_menu_open(&self) -> bool {
        self.creation_menu_open
    }

    /// A left press landed on an enabled back/forward arrow (#283): start a
    /// hold in the #281 gesture machine and arm the 350 ms expiry timer. The
    /// generation token guards the timer so a stale firing can't open a
    /// menu for a replaced or cancelled hold.
    pub(crate) fn nav_press(
        &mut self,
        arrow: NavArrow,
        trigger: omni_core::pane_menu::TriggerRect,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nav_clock += 1;
        let now = self.nav_clock;
        self.nav_gesture.press(arrow, now);
        let generation = self.nav_gesture.active_generation();
        cx.spawn_in(w, async move |weak, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(
                    omni_core::nav_gesture::HOLD_THRESHOLD_MS,
                ))
                .await;
            let _ = cx.update(|w, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.nav_gesture.active_generation() != generation {
                        return;
                    }
                    this.nav_clock = now + omni_core::nav_gesture::HOLD_THRESHOLD_MS;
                    if let NavGestureAction::OpenHistoryMenu { arrow, .. } =
                        this.nav_gesture.expire(this.nav_clock)
                    {
                        this.open_history_menu(arrow, trigger, w, cx);
                    }
                });
            });
        })
        .detach();
    }

    /// The pressed left button came back up over the arrow (#283): an
    /// unexpired hold is a single step through the ordinary Back/Forward
    /// command; a menu-consumed hold is inert.
    pub(crate) fn nav_release(&mut self, _arrow: NavArrow, w: &mut Window, cx: &mut Context<Self>) {
        self.nav_clock += 1;
        if let NavGestureAction::Step { arrow, .. } = self.nav_gesture.release(self.nav_clock) {
            let current = self
                .history
                .current()
                .map(Path::to_path_buf)
                .unwrap_or_else(home);
            let cmd = match arrow {
                NavArrow::Back => Command::Back,
                NavArrow::Forward => Command::Forward,
            };
            self.command(cmd, current, w, cx);
        }
    }

    /// Open one arrow's history stack menu (#283): entries from the #280
    /// pure builder, each jumping via the guarded multi-step jump. Opening
    /// cancels the opposite arrow's pending hold; a dismissal (Escape,
    /// outside click) leaves the folder and both stacks untouched because
    /// the descriptor dispatches only on selection.
    pub(crate) fn open_history_menu(
        &mut self,
        arrow: NavArrow,
        trigger: omni_core::pane_menu::TriggerRect,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nav_gesture.menu_opened(arrow);
        let entries = match arrow {
            NavArrow::Back => back_menu(&self.history),
            NavArrow::Forward => forward_menu(&self.history),
        };
        if entries.is_empty() {
            cx.notify();
            return;
        }
        let descriptor = omni_core::pane_menu::MenuDescriptor::new(
            entries
                .into_iter()
                .map(|entry| {
                    omni_core::pane_menu::MenuEntry::Item(omni_core::pane_menu::MenuItem::pane(
                        entry.label,
                        None,
                        (arrow, entry.offset),
                    ))
                })
                .collect(),
        );
        #[cfg(target_os = "macos")]
        {
            // Capture the window up front; the popup must track with NO App
            // borrow held (see `native_menu::present_deferred`) — a pending
            // PTY pump poll during the tracking loop aborts on
            // `AsyncApp::update_entity` otherwise (#337 class).
            let Some(window_ns) = crate::ui::native_window_view(w).and_then(|v| v.window()) else {
                return;
            };
            crate::native_menu::present_deferred(
                descriptor,
                omni_core::pane_menu::PopupOrigin::Trigger(trigger),
                window_ns,
                w,
                cx,
                move |this, jump, _w, cx| {
                    if let Some((arrow, offset)) = jump {
                        this.jump_history(arrow, offset, cx);
                    }
                },
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            // #285: anchored controlled-popover fallback — identical entries
            // and ordering from the same descriptor, anchored directly
            // beneath the arrow's captured bounds. Same trigger set and the
            // same jump dispatch; dismissal carries zero side effects
            // because the popover only dispatches on selection.
            let at = Point::new(
                px(trigger.x as f32),
                px((trigger.y + trigger.height) as f32),
            );
            let weak = cx.weak_entity();
            let builder = move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                for item in descriptor.items() {
                    let (arrow, offset) = item.command;
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(item.label.clone()).on_click(
                        move |_, _, cx| {
                            let _ =
                                weak.update(cx, |this, cx| this.jump_history(arrow, offset, cx));
                        },
                    ));
                }
                menu
            };
            let menu = PopupMenu::build(w, cx, builder);
            self.ctrl_menu_dismiss = Some(cx.subscribe(&menu, {
                move |this, _, _: &DismissEvent, cx| {
                    this.ctrl_menu = None;
                    this.ctrl_menu_dismiss = None;
                    cx.notify();
                }
            }));
            self.ctrl_menu = Some((at, menu));
            cx.notify();
        }
    }

    /// Execute a history-menu jump (#283): the guarded multi-step jump in
    /// the shared model shifts the current folder plus every skipped
    /// intermediate onto the opposite stack in chronological order. Unlike
    /// `reset`, the landed folder is deliberately *not* recorded as a
    /// workspace visit — a history jump revisits, it doesn't discover.
    /// Title, listing, breadcrumb and footer all refresh because the shell
    /// observes `FileEvent::Changed` and the listing reloads.
    pub(crate) fn jump_history(&mut self, arrow: NavArrow, offset: usize, cx: &mut Context<Self>) {
        let step = match arrow {
            NavArrow::Back => self
                .history
                .guarded_jump_back(offset, |p: &Path| p.is_dir()),
            NavArrow::Forward => self
                .history
                .guarded_jump_forward(offset, |p: &Path| p.is_dir()),
        };
        match step {
            omni_core::dir_history::GuardedStep::Moved(_) => {
                self.error = None;
                self.selected = None;
                self.selection.clear();
                self.marquee = None;
                self.refresh_with(omni_core::scan_generation::ScrollIntent::Top, cx);
                cx.emit(FileEvent::Changed);
            }
            omni_core::dir_history::GuardedStep::Stale(p) => {
                self.error = Some(format!("Folder no longer exists: {}", p.display()));
            }
            omni_core::dir_history::GuardedStep::Empty => {}
        }
        cx.notify();
    }

    /// Dispatch a `+` creation-menu choice (#274) against the shared
    /// contextual target folder (selected file's parent, selected folder,
    /// first active root, or home). New File and New Folder reuse the
    /// existing inline creation flows untouched; Add Folder opens the
    /// dedicated #273 dialog pre-filled and selected. The `Path` label
    /// stays reserved for the separate path-navigation command.
    pub(crate) fn run_creation_action(
        &mut self,
        action: CreationAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected.as_ref().map(|p| (p.as_path(), p.is_dir()));
        let target = resolve_add_folder_target(selected, &self.roots, &home());
        match action {
            CreationAction::NewFile => self.begin_edit(EditKind::NewFile, target, w, cx),
            CreationAction::NewFolder => self.begin_edit(EditKind::NewFolder, target, w, cx),
            CreationAction::AddFolder => self.open_add_dialog(w, cx),
        }
    }

    /// The folder creation and Paste write into when no row names one
    /// (#494): a directory tab's own folder; the sidebar tree follows the
    /// `+` creation menu's selection-contextual resolution.
    pub(crate) fn current_folder(&self) -> PathBuf {
        self.directory().unwrap_or_else(|| {
            let selected = self.selected.as_ref().map(|p| (p.as_path(), p.is_dir()));
            resolve_add_folder_target(selected, &self.roots, &home())
        })
    }

    /// Whether the shared inline input is open and holds keyboard focus.
    #[cfg(test)]
    pub(crate) fn inline_edit_focused(&self, w: &Window, cx: &App) -> bool {
        self.edit.is_some() && self.input.read(cx).focus_handle(cx).is_focused(w)
    }

    /// Open the Add Folder dialog card (#273): pre-fill the focused input
    /// with the contextual folder (selected file's parent, selected folder,
    /// first active root, or home), wholly selected so typing replaces the
    /// initial value in one keystroke. Ephemeral; never persisted.
    pub(crate) fn open_add_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let selected = self.selected.as_ref().map(|p| (p.as_path(), p.is_dir()));
        let initial = resolve_add_folder_target(selected, &self.roots, &home());
        let initial = initial.display().to_string();
        // Set the text before the dialog state exists so the Change
        // subscriber cannot clear the initial full-selection flag.
        self.add_input
            .update(cx, |input, cx| input.set_text(initial.clone(), w, cx));
        self.add_dialog = Some(AddFolderDialog::open(initial));
        self.add_input.update(cx, |input, cx| input.focus(w, cx));
        // Defer the select-all keystroke: dispatching inside this update
        // would draw the window re-entrantly and double-lease the Root.
        if let Ok(select_all) = gpui::Keystroke::parse(crate::platform::key("cmd-a")) {
            w.defer(cx, move |w, cx| {
                w.dispatch_keystroke(select_all, cx);
            });
        }
        cx.notify();
    }

    /// Escape or Cancel: close the dialog without touching roots, clear the
    /// draft, and hand keyboard focus back to the Explorer.
    pub(crate) fn cancel_add_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.add_dialog.take().is_some() {
            self.add_input
                .update(cx, |input, cx| input.set_text("", w, cx));
            self.add_input.update(cx, |input, cx| input.unselect(w, cx));
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Return or the Add button (#273). Pure classification lives in
    /// `omni_core::add_folder`; a valid directory routes through the
    /// existing root-addition transition (`add_root`: append + expand +
    /// refresh + `Changed` for session persistence; duplicates expand and
    /// refresh idempotently). Invalid input keeps the dialog open with the
    /// user's text and an inline error beneath the field.
    fn submit_add_dialog(&mut self, value: &str, w: &mut Window, cx: &mut Context<Self>) {
        if self.add_dialog.is_none() {
            return;
        }
        let probe = |p: &Path| {
            if p.is_dir() {
                Some(omni_core::path_bar::PathKind::Dir)
            } else if p.exists() {
                Some(omni_core::path_bar::PathKind::File)
            } else {
                None
            }
        };
        match submit_add_folder(value, &home(), &self.roots, probe) {
            AddFolderSubmit::Invalid(msg) => {
                if let Some(dialog) = self.add_dialog.as_mut() {
                    dialog.fail(msg);
                }
                cx.notify();
            }
            AddFolderSubmit::Added(path) | AddFolderSubmit::Duplicate(path) => {
                self.add_dialog = None;
                self.add_input
                    .update(cx, |input, cx| input.set_text("", w, cx));
                self.add_root(path, cx);
                w.focus(&self.focus, cx);
                cx.notify();
            }
        }
    }

    /// Return on a path-bar submission (#275, #277). Pure classification
    /// lives in `omni_core::path_bar`; this applies the outcome to the tab,
    /// or to the sidebar tree via `reveal` (which adds the containing
    /// folder as a root when the target lies outside existing roots).
    fn submit_path_bar(&mut self, value: &str, w: &mut Window, cx: &mut Context<Self>) {
        let sidebar = self.history.current().is_none();
        let current = match self.history.current().map(Path::to_path_buf) {
            Some(dir) => dir,
            None => self.sidebar_active_root(),
        };
        let Some(edit) = self.path_edit.as_mut() else {
            return;
        };
        let home_dir = home();
        let probe = |p: &Path| {
            if p.is_dir() {
                Some(omni_core::path_bar::PathKind::Dir)
            } else if p.exists() {
                Some(omni_core::path_bar::PathKind::File)
            } else {
                None
            }
        };
        match omni_core::path_bar::submit_path_bar(value, &current, &home_dir, probe) {
            omni_core::path_bar::PathSubmit::Invalid(msg) => {
                // Keep the input open and focused; the draft stays untouched
                // and the error shows inline in the theme's danger color.
                edit.fail(msg);
                cx.notify();
            }
            outcome => {
                match outcome {
                    omni_core::path_bar::PathSubmit::Navigate(target) => {
                        if sidebar {
                            self.reveal(target, cx)
                        } else {
                            self.navigate(target, cx)
                        }
                    }
                    omni_core::path_bar::PathSubmit::Open(file) => {
                        // #277: the sidebar reveals the item in the tree
                        // (adding its containing folder as a root when it
                        // lies outside existing roots) instead of opening.
                        if sidebar {
                            self.reveal(file, cx)
                        } else {
                            cx.emit(FileEvent::Open(file, false))
                        }
                    }
                    // Same directory: exit cleanly, no duplicate history
                    // entry and no redundant refresh.
                    omni_core::path_bar::PathSubmit::Unchanged => {}
                    omni_core::path_bar::PathSubmit::Invalid(_) => unreachable!(),
                }
                self.path_edit = None;
                w.focus(&self.focus, cx);
                cx.notify();
            }
        }
    }
    fn submit(
        &mut self,
        value: String,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use EditKind::*;
        let Some((cmd, p)) = self.edit.clone() else {
            return;
        };
        let target = if value == "~" {
            home()
        } else if let Some(rest) = value.strip_prefix("~/") {
            home().join(rest)
        } else {
            PathBuf::from(&value)
        };
        self.error = None;
        let window_handle = refocus.then(|| window.window_handle());
        let result = (|| -> anyhow::Result<()> {
            match cmd {
                NewFile | NewFolder => {
                    let path = child(&p, &value)?;
                    anyhow::ensure!(
                        std::fs::symlink_metadata(&path).is_err(),
                        "\"{value}\" already exists"
                    );
                    let op = Operation::Create(path, cmd == NewFolder);
                    anyhow::ensure!(self.run(op, None, cx), BUSY);
                    self.submitted = Some((cmd, p, window_handle));
                }
                Rename => {
                    let current = name(&p);
                    match rename::validate_rename(&current, &value) {
                        rename::RenameValidation::Unchanged => {}
                        rename::RenameValidation::Invalid(msg) => {
                            cx.emit(FileEvent::Error(msg.to_owned()));
                            anyhow::bail!("{msg}");
                        }
                        rename::RenameValidation::Valid(new_name) => {
                            let dest = match rename::check_collision(&p, &new_name) {
                                Ok(dest) => dest,
                                Err(msg) => {
                                    cx.emit(FileEvent::Error(msg.clone()));
                                    anyhow::bail!("{msg}");
                                }
                            };
                            let op = Operation::Move(p.clone(), dest);
                            anyhow::ensure!(self.run(op, None, cx), BUSY);
                            self.submitted = Some((cmd, p, window_handle));
                        }
                    }
                }
                Move => {
                    anyhow::ensure!(
                        target.is_absolute() && target.is_dir(),
                        "Enter a destination folder"
                    );
                    // #333: Move to Folder transfers the whole multi-selection
                    // in visual order as one compound undoable operation; a
                    // single item keeps the existing single-op path.
                    let paths = if self.selection.contains(&p) && self.selection.len() > 1 {
                        self.selected_paths()
                    } else {
                        Vec::new()
                    };
                    if paths.len() > 1 {
                        self.transfer_many(paths, target, true, cx)
                    } else {
                        self.transfer(p, target, true, false, false, false, cx)
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.error = Some(e.to_string());
            // Return keeps the field and its text to correct; clicking away
            // has put the keyboard elsewhere.
            if cmd == Rename && !refocus {
                self.edit = None;
            }
        } else {
            self.edit = None;
            if refocus {
                window.focus(&self.focus, cx)
            }
        }
        cx.notify()
    }
    /// Move or copy `p` into `folder` after pure drop validation (#295).
    /// Favorite flags and `alt` feed the copy-vs-move and reorder decisions;
    /// rejects surface as error toasts without touching the filesystem.
    fn transfer(
        &mut self,
        p: PathBuf,
        folder: PathBuf,
        mut cut: bool,
        source_is_favorite: bool,
        target_is_favorite: bool,
        alt: bool,
        cx: &mut Context<Self>,
    ) {
        match operations::validate_drop(
            &p,
            &folder,
            &self.roots,
            source_is_favorite,
            target_is_favorite,
            cut && !alt,
            alt,
        ) {
            operations::DropDecision::Reject(reason) => {
                // Surface as a toast through the shared Error path instead of
                // an inline banner so rejections read like other file reports.
                cx.emit(FileEvent::Error(reason.to_string()));
                cx.notify();
                return;
            }
            operations::DropDecision::Reorder => return,
            operations::DropDecision::Copy => cut = false,
            operations::DropDecision::Move => {}
        }
        let Some(file) = p.file_name() else { return };
        let to = folder.join(file);
        if cut && p == to {
            return;
        }
        self.run(
            if cut {
                Operation::Move(p, to)
            } else {
                Operation::Copy(p, to)
            },
            None,
            cx,
        );
    }
}
