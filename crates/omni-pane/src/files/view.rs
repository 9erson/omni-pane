// Targeted imports (replacing the crate-root glob).
use crate::text_input::SetText as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::Command;
use super::Command::*;
use super::{CLIP, FileEvent, Files, containing, git_status, home, listing::Row, name, rename};
use super::{EditKind, TableCommand};
use crate::icons;
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{AccessibleAction, Role};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Div, DragMoveEvent,
    ExternalPaths, Focusable as _, FontWeight, Hsla, Image, ImageFormat, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Point, Render, ScrollStrategy, Size, Stateful,
    UniformListDecoration, Window, anchored, canvas, deferred, div, img, px, uniform_list,
};
use gpui_base::A11yDisabledExt as _;
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    button::ButtonVariants as _,
    input::Input,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use omni_core::directory_columns::{
    DirectoryColumn, DragSnapshot, HORIZONTAL_CHROME, ResolvedColumn,
};
use omni_core::explorer_menu::{
    ExplorerMenuAction, ExplorerMenuFlags, ExplorerTarget, build_explorer_menu,
    build_explorer_menu_multi,
};
use omni_core::explorer_row_style::{
    LabelWeight, ResolvedRowStyle, Rgb, RowEmphasis, RowSelectionInput, RowSelectionState,
    ThemePaletteInput, classify_row_selection, resolve_row_style,
};
use omni_core::explorer_row_style::{accessible_row_name, position_in_set};
use omni_core::favorites::RowSection;
use omni_core::marquee::{marquee_drag_started, marquee_row_range};
use omni_core::pane_menu::MenuDescriptor;
#[cfg(not(target_os = "macos"))]
use omni_core::pane_menu::MenuEntry;
use omni_core::row_click::{
    ClickPhase, RowClickOutcome, RowKind, RowModifiers, RowSurface, row_click_outcome,
};
use omni_core::secondary_click::{
    PointerButton, PointerModifiers, SecondaryClick, SelectionTransition, classify_secondary_click,
    selection_transition as secondary_selection_transition,
};
use omni_core::sidebar::SidebarSection;

/// Precomputed Explorer-menu enablement flags for the current selection,
/// built once per command-gate evaluation so checking every selection-gated
/// registry row avoids re-probing targets and rebuilding the menu descriptor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectionGate {
    rename: bool,
    move_to_folder: bool,
    quick_look: bool,
    copy: bool,
    cut: bool,
    terminal_here: bool,
    delete_or_duplicate: bool,
}

impl SelectionGate {
    /// Whether `cmd` is one [`Self::allows`] can refuse.
    pub(crate) fn covers(cmd: &crate::commands::Command) -> bool {
        use crate::commands::Command as Verb;
        matches!(
            cmd,
            Verb::RenameFile
                | Verb::MoveToFolder
                | Verb::QuickLook
                | Verb::CopyFiles
                | Verb::CutFiles
                | Verb::TerminalHere
                | Verb::DeleteFile
                | Verb::Duplicate
        )
    }

    pub(crate) fn allows(&self, cmd: &crate::commands::Command) -> bool {
        use crate::commands::Command as Verb;
        match cmd {
            Verb::RenameFile => self.rename,
            Verb::MoveToFolder => self.move_to_folder,
            Verb::QuickLook => self.quick_look,
            Verb::CopyFiles => self.copy,
            Verb::CutFiles => self.cut,
            Verb::TerminalHere => self.terminal_here,
            Verb::DeleteFile | Verb::Duplicate => self.delete_or_duplicate,
            _ => true,
        }
    }
}

/// An internal drag: the dragged paths (the whole ordered selection when the
/// dragged row belongs to it, #334; a single path otherwise) plus whether
/// the drag *origin* was a Favorites-section row (#271). The flag is
/// section-aware, not the derived star flag: a workspace row living inside
/// an expanded favorited folder still drags as a workspace item and moves,
/// never reorders.
#[derive(Clone)]
pub(crate) struct Drag {
    paths: Vec<PathBuf>,
    favorite_origin: bool,
    /// Esc-cancellation flag (#295). Lives on the payload entity — not on
    /// the source surface — so a drop handled by a different surface (a
    /// directory tab, the Explorer sidebar) sees the same cancellation.
    cancelled: bool,
}

/// #334: the ordered drag payload, pure — the whole selection in visual
/// order when the dragged row belongs to it, else just that row.
fn drag_payload(row: &Path, ordered_selection: &[PathBuf]) -> Vec<PathBuf> {
    if ordered_selection.len() > 1 && ordered_selection.iter().any(|p| p == row) {
        ordered_selection.to_vec()
    } else {
        vec![row.to_path_buf()]
    }
}
impl Render for Drag {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // #334: a multi-selection drag ghosts "<m> items" instead of one name.
        let mut ghost =
            div()
                .bg(cx.theme().popover)
                .rounded_md()
                .px_2()
                .child(if self.paths.len() > 1 {
                    format!("{} items", self.paths.len())
                } else {
                    self.paths
                        .first()
                        .map(|p| name(p))
                        .unwrap_or_else(|| String::from("(empty)"))
                });
        // ⌥-copy badge on the drag ghost (#295), shown live while Option is held.
        if window.modifiers().alt {
            ghost = ghost.child(
                div()
                    .ml_1()
                    .text_color(cx.theme().muted_foreground)
                    .child("⧉ copy"),
            );
        }
        ghost
    }
}

/// Directory-tab row height in px; the marquee geometry and the uniform
/// list share it (#328).
pub(crate) const ROW_HEIGHT_PX: f32 = 24.0;

/// Longest untruncated breadcrumb segment name before `…` clipping (#275).
const CRUMB_MAX_CHARS: usize = 24;

/// Live empty-space marquee state in a directory tab (#328). `start_*` and
/// `current_*` are viewport-relative px; `viewport_top` is the window y of
/// the list viewport captured at press. `active` flips once the press
/// passes the drag threshold; before that, a release is a plain empty-space
/// click that clears the selection.
#[derive(Clone)]
pub(crate) struct MarqueeState {
    start_y: f32,
    current_y: f32,
    start_x: f32,
    current_x: f32,
    viewport_top: f32,
    /// ⌘ or ⇧ at press: union with the pre-drag selection instead of
    /// replacing it.
    additive: bool,
    /// Selection snapshot at press — the additive base and the Esc restore.
    baseline: Vec<PathBuf>,
    active: bool,
}

/// Drag payload that lets an empty-space press become a marquee; the state
/// itself lives on [`Files::marquee`], the payload only carries the gesture.
struct MarqueeDrag;
impl Render for MarqueeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Translucent accent marquee rectangle drawn as a uniform-list decoration,
/// positioned in content coordinates and clipped to the list viewport by
/// the list's own content mask (#328).
struct MarqueeOverlay {
    top_content: f32,
    height: f32,
    color: Hsla,
}

impl UniformListDecoration for MarqueeOverlay {
    fn compute(
        &self,
        _: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        _: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        if self.height <= 0.0 {
            return div().into_any_element();
        }
        div()
            .absolute()
            .left(px(0.))
            .w(bounds.size.width)
            .top(px(self.top_content))
            .h(px(self.height))
            .bg(self.color)
            .into_any_element()
    }
}

/// Preview `p` with macOS Quick Look, off the UI thread.
pub(crate) fn quick_look_path(p: PathBuf, cx: &mut App) {
    #[cfg(test)]
    {
        let _ = cx;
        QUICK_LOOKED.with_borrow_mut(|log| log.push(p));
    }
    #[cfg(not(test))]
    {
        let mut command = std::process::Command::new("/usr/bin/qlmanage");
        command.arg("-p").arg(p);
        cx.background_executor()
            .spawn(async move {
                let _ = command.status();
            })
            .detach();
    }
}

#[cfg(test)]
thread_local! {
    /// Paths handed to Quick Look; tests never spawn the previewer.
    pub(crate) static QUICK_LOOKED: std::cell::RefCell<Vec<PathBuf>> = Default::default();
}

impl Files {
    /// #335: batch open of a multi-selection. Applies only when `p` belongs
    /// to a selection of two or more items; returning false lets single-item
    /// callers keep their ordinary path. Every selected item is handled in
    /// visual order: files open as kept (non-preview) tabs, folders expand
    /// in place in the sidebar tree or open as directory tabs in a
    /// directory-tab surface.
    pub(crate) fn batch_open(&mut self, p: &Path, cx: &mut Context<Self>) -> bool {
        if !self.selection.contains(p) || self.selection.len() < 2 {
            return false;
        }
        let paths = self.selected_paths();
        let tree = self.history.current().is_none();
        let mut expanded = false;
        for path in &paths {
            let folder = match self.rows.iter().find(|r| &r.path == path) {
                Some(row) => row.folder,
                None => path.is_dir(),
            };
            match (tree, folder) {
                // Sidebar tree: files open as kept tabs, folders expand.
                (true, true) => {
                    if self.expanded.insert(path.clone()) {
                        expanded = true;
                    }
                }
                (true, false) => cx.emit(FileEvent::SidebarOpen(path.clone())),
                // Directory tab: files open as kept tabs, folders open as
                // directory tabs.
                (false, _) => cx.emit(FileEvent::Open(path.clone(), false)),
            }
        }
        if expanded {
            self.refresh(cx);
        }
        true
    }

    /// #333 windowed-test seam: dispatch an Explorer command exactly as the
    /// shortcut table, menus and toolbar do.
    #[cfg(test)]
    pub(crate) fn command_for_test(
        &mut self,
        cmd: Command,
        p: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command(cmd, p, w, cx)
    }
    /// The private history command behind a unified directory-navigation
    /// verb, when this tab can take that step (#497): the same guards that
    /// disable the toolbar arrows.
    pub(crate) fn history_step(&self, cmd: &crate::commands::Command) -> Option<Command> {
        use crate::commands::Command as Verb;
        let current = self.history.current()?;
        match cmd {
            Verb::DirectoryBack => self.history.can_go_back().then_some(Back),
            Verb::DirectoryForward => self.history.can_go_forward().then_some(Forward),
            Verb::DirectoryUp => current.parent().map(|_| Up),
            _ => None,
        }
    }
    pub(crate) fn command(
        &mut self,
        cmd: Command,
        p: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #279: disabled navigation controls are fully inert. Whatever the
        // dispatch path (a stray synthetic click, a shortcut, a menu), a
        // direction with nothing to go to must not run — not even the
        // `self.error = None` below, so the error banner never flickers.
        match cmd {
            Back if !self.history.can_go_back() => return,
            Forward if !self.history.can_go_forward() => return,
            Up if p.parent().is_none() => return,
            _ => {}
        }
        self.error = None;
        // #275, #277: the Focus Location shortcut opens the unified in-place
        // path bar everywhere — directory tabs and the Explorer sidebar.
        if cmd == Location {
            self.begin_path_edit(w, cx);
            return;
        }
        match cmd {
            // #275/#277: Location is handled by the early return above.
            Location => {}
            // #228: a sidebar-originated open keeps Explorer focus and skips
            // the reveal; directory tabs keep the ordinary open policies.
            // #335: Open on a multi-selection opens every selected item as
            // one batch instead of just the primary.
            Open => {
                if !self.batch_open(&p, cx) {
                    if self.history.current().is_none() {
                        cx.emit(FileEvent::SidebarOpen(p))
                    } else {
                        cx.emit(FileEvent::Open(p, false))
                    }
                }
            }
            Duplicate => {
                let multi = self.selection.contains(&p) && self.selection.len() > 1;
                if multi {
                    let paths = self.selected_paths();
                    self.duplicate_many(paths, cx)
                } else {
                    self.duplicate(p, cx)
                }
            }
            Undo => {
                self.undo_last(cx);
            }
            Pin => self.toggle_favorite(&p, cx),
            Remove => {
                self.roots.retain(|x| x != &p);
                self.refresh(cx);
                cx.emit(FileEvent::Changed)
            }
            Refresh => {
                if let Ok(mut cache) = self.cache.lock() {
                    cache.clear();
                }
                // #268: a manual refresh recomputes badges from scratch.
                if let Ok(mut counts) = self.folder_counts.lock() {
                    counts.clear();
                }
                self.refresh(cx)
            }
            Back | Forward => {
                // Single-step traversal through the shared history model;
                // stale entries that no longer exist are pruned and skipped
                // (#282). When every entry in that direction was stale, the
                // current folder is kept and the last stale path is reported
                // through the explorer error banner.
                let step = if cmd == Forward {
                    self.history.guarded_forward(|p: &Path| p.is_dir())
                } else {
                    self.history.guarded_back(|p: &Path| p.is_dir())
                };
                match step {
                    omni_core::dir_history::GuardedStep::Moved(_) => self.reset(cx),
                    omni_core::dir_history::GuardedStep::Stale(p) => {
                        self.error = Some(format!("Folder no longer exists: {}", p.display()));
                    }
                    omni_core::dir_history::GuardedStep::Empty => {}
                }
            }
            Up => {
                if let Some(parent) = p.parent() {
                    self.navigate(parent.to_owned(), cx)
                }
            }
        }
        cx.notify()
    }
    /// Open the shared inline input for a create/rename/move flow on `p`;
    /// menus, shortcuts, the `+` menu and unified commands all land here.
    pub(crate) fn begin_edit(
        &mut self,
        kind: EditKind,
        p: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        let folder = containing(&p);

        let value = match kind {
            EditKind::Rename => name(&p),
            EditKind::Move => folder.display().to_string(),
            _ => String::new(),
        };
        let rename_value = value.clone();
        if kind == EditKind::NewFolder
            && self.history.current().is_none()
            && self.expanded.insert(folder.clone())
        {
            self.refresh(cx);
        }
        self.edit = Some((
            kind,
            if matches!(kind, EditKind::NewFile | EditKind::NewFolder) {
                folder
            } else {
                p
            },
        ));
        self.input.update(cx, |input, cx| {
            input.set_text(value, w, cx);
            input.focus(w, cx)
        });
        // A field out of view is not drawn, and keys sent to it are lost.
        if let Some(slot) = self.edit_slot() {
            self.scroll.scroll_to_item(slot, ScrollStrategy::Center);
        }
        // #372: Rename renders inline inside the target row instead
        // of the top-bar input strip. #406: the stem starts selected, so
        // typing keeps the extension.
        if kind == EditKind::Rename {
            let slot = inline_rename_slot(
                self.edit.as_ref(),
                self.selected_section,
                self.selected_band,
                &self.rows,
            );
            let is_dir = slot.is_some_and(|i| self.rows[i].folder);
            self.input.update(cx, |input, cx| {
                rename::select_stem(input, &rename_value, is_dir, cx)
            });
        }
        cx.notify()
    }
    /// Run a shortcut-table or context-menu row on `p`.
    fn dispatch_row(
        &mut self,
        row: TableCommand,
        p: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match row {
            TableCommand::Private(cmd) => self.command(cmd, p, w, cx),
            TableCommand::Unified(cmd) => self.run_verb(cmd, p, w, cx),
        }
    }
    /// The single implementation of each promoted unified command (#494),
    /// shared by the Explorer menus, shortcut table and workspace dispatch.
    pub(crate) fn run_verb(
        &mut self,
        cmd: crate::commands::Command,
        p: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::commands::Command as Verb;
        self.error = None;
        if matches!(cmd, Verb::RenameFile | Verb::MoveToFolder | Verb::CutFiles)
            && self.is_fixed(&p)
        {
            return;
        }
        match cmd {
            Verb::NewFile => self.begin_edit(EditKind::NewFile, p, w, cx),
            Verb::NewFolder => self.begin_edit(EditKind::NewFolder, p, w, cx),
            Verb::RenameFile => self.begin_edit(EditKind::Rename, p, w, cx),
            Verb::MoveToFolder => self.begin_edit(EditKind::Move, p, w, cx),
            Verb::QuickLook => quick_look_path(p, cx),
            // #333: the internal clipboard holds the whole multi-selection
            // (visual order) when the command targets a selected row, else
            // the single row.
            Verb::CopyFiles | Verb::CutFiles => {
                let paths = if self.selection.contains(&p) && self.selection.len() > 1 {
                    self.selected_paths()
                } else {
                    vec![p]
                };
                CLIP.with_borrow_mut(|c| *c = Some((paths, cmd == Verb::CutFiles)));
            }
            Verb::TerminalHere => cx.emit(FileEvent::Terminal(containing(&p))),
            Verb::PasteFiles => {
                let folder = containing(&p);
                if let Some((from, cut)) = CLIP.with_borrow(Clone::clone) {
                    if from.len() > 1 {
                        self.transfer_many(from, folder, cut, cx)
                    } else if let Some(from) = from.into_iter().next() {
                        self.transfer(from, folder, cut, false, false, false, cx)
                    }
                }
            }
            _ => {}
        }
        cx.notify()
    }
    fn toggle(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        if !self.expanded.remove(&p) {
            self.expanded.insert(p);
        } else if let Ok(mut cache) = self.cache.lock() {
            cache.remove(&p);
        }
        self.refresh(cx)
    }
    fn key(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        // #273: Escape during the Add Folder dialog closes the card without
        // touching roots and returns keyboard focus to the Explorer.
        if self.add_dialog.is_some() {
            if k.key == "escape" {
                self.cancel_add_dialog(w, cx);
                cx.stop_propagation()
            }
            return;
        }
        // #275: Escape during path-bar editing discards the draft and any
        // inline error, restores the unfocused breadcrumb, and returns
        // keyboard focus to the file list.
        if self.path_edit.is_some() {
            if k.key == "escape" {
                self.cancel_path_edit(w, cx);
                cx.stop_propagation()
            }
            return;
        }
        if self.edit.is_some() {
            if k.key == "escape" {
                self.edit = None;
                // #372: Escape also clears the input's selection so a stale
                // highlight never survives the cancelled edit.
                self.input.update(cx, |input, cx| input.unselect(w, cx));
                w.focus(&self.focus, cx);
                cx.notify();
                cx.stop_propagation()
            }
            return;
        }
        // Esc during an active file drag or marquee cancels it with zero
        // filesystem side effects (#295). The cancelled flag lives on the
        // Drag payload entity so a cross-surface drop sees it too. With
        // nothing in flight, Esc is *not* consumed here — it bubbles so the
        // workspace can dismiss toasts.
        if k.key == "escape" {
            // #328: Esc mid-marquee cancels the drag and restores the exact
            // pre-drag selection.
            if let Some(m) = self.marquee.take() {
                if m.active {
                    let baseline = m.baseline.clone();
                    self.apply_marquee(0..0, &baseline, true, cx);
                }
                cx.notify();
                cx.stop_propagation();
                return;
            }
            // A drag that already ended releases its payload entity, so a
            // stale weak handle upgrades to `None` and Esc stays free.
            if let Some(drag) = self.active_drag.take().and_then(|d| d.upgrade()) {
                let _ = drag.update(cx, |d, _| d.cancelled = true);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        // #327/#329: multi-select keyboard on both surfaces — directory tabs
        // and the sidebar tree. ⇧Up/⇧Down/⇧Home/⇧End extend or contract from
        // the fixed anchor, scrolling the moving edge into view; ⌘A selects
        // every visible selectable entry. Both stop before the shortcut
        // table so previews and navigation never fire.
        if !self.rows.is_empty() {
            let selectable = super::listing::selectable_paths(&self.rows);
            let extended = if k.modifiers.shift && !crate::platform::secondary(&k.modifiers) {
                match k.key.as_str() {
                    "up" => {
                        self.selection.extend_step(-1, &selectable);
                        true
                    }
                    "down" => {
                        self.selection.extend_step(1, &selectable);
                        true
                    }
                    "home" => {
                        if let Some(first) = selectable.first() {
                            self.selection.extend_to(first, &selectable);
                        }
                        true
                    }
                    "end" => {
                        if let Some(last) = selectable.last() {
                            self.selection.extend_to(last, &selectable);
                        }
                        true
                    }
                    _ => false,
                }
            } else {
                false
            };
            if extended {
                self.selected = self.selection.primary().map(Path::to_path_buf);
                // #358: collapsing onto the anchor re-syncs the mirror.
                self.sync_collapse_section();
                if let Some(i) = self.index() {
                    self.scroll.scroll_to_item(i, ScrollStrategy::Center);
                }
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if crate::platform::secondary(&k.modifiers) && k.key == "a" {
                self.selection.select_all(&selectable);
                self.selected = self.selection.primary().map(Path::to_path_buf);
                self.sync_collapse_section();
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        let current = self
            .history
            .current()
            .map(Path::to_path_buf)
            .or_else(|| self.roots.first().cloned())
            .unwrap_or_else(home);
        let p = self.selected.clone().unwrap_or_else(|| current.clone());
        // Dispatch comes straight from the shared declarative Explorer
        // shortcut table (#300), so the handler and the cheatsheet's
        // Explorer & Files section cannot drift. ⌘↑ keeps its own history
        // guard; with no history it falls through to selection movement.
        let cmd = crate::shortcuts_sheet::lookup_explorer_shortcut(
            crate::platform::secondary(&k.modifiers),
            k.modifiers.shift,
            k.modifiers.alt,
            k.key.as_str(),
        )
        .filter(|entry| !entry.needs_selection || self.selected.is_some())
        .filter(|entry| {
            entry.files_command != Some(TableCommand::Private(Command::Up))
                || self.history.current().is_some()
        })
        .and_then(|entry| entry.files_command);
        if let Some(cmd) = cmd {
            let target = if matches!(cmd, TableCommand::Private(Location | Up)) {
                current
            } else {
                p
            };
            self.dispatch_row(cmd, target, w, cx)
        } else if !self.rows.is_empty() {
            // #229: the whole tree-navigation key matrix resolves through
            // the pure omni-core transition model; this handler only
            // executes the typed decision. Modifier discipline: plain
            // Up/Down/Left/Right/Home/End/Enter (no ⌘/⌃/⌥) resolve to
            // intents; ⌘Down is the sole modifier-bearing navigation key;
            // every other combination stays unresolved so window-level
            // pane-focus and pane-split arrow shortcuts propagate while
            // the Explorer holds focus.
            let tree = self.history.current().is_none();
            let surface = if tree {
                RowSurface::SidebarTree
            } else {
                RowSurface::DirectoryTab
            };
            let plain = !crate::platform::secondary(&k.modifiers)
                && !crate::platform::mac_control(&k.modifiers)
                && !k.modifiers.alt;
            let key = match k.key.as_str() {
                key if plain => match key {
                    "up" => Some(omni_core::explorer_keyboard::NavKey::Up),
                    "down" => Some(omni_core::explorer_keyboard::NavKey::Down),
                    "left" => Some(omni_core::explorer_keyboard::NavKey::Left),
                    "right" => Some(omni_core::explorer_keyboard::NavKey::Right),
                    "home" => Some(omni_core::explorer_keyboard::NavKey::Home),
                    "end" => Some(omni_core::explorer_keyboard::NavKey::End),
                    "enter" => Some(omni_core::explorer_keyboard::NavKey::Enter),
                    _ => None,
                },
                "down"
                    if crate::platform::secondary(&k.modifiers)
                        && !crate::platform::mac_control(&k.modifiers)
                        && !k.modifiers.alt
                        && !k.modifiers.shift =>
                {
                    Some(omni_core::explorer_keyboard::NavKey::CommandDown)
                }
                _ => None,
            };
            let Some(key) = key else {
                return;
            };
            let nav_rows: Vec<omni_core::explorer_keyboard::NavRow> = self
                .rows
                .iter()
                .map(|r| omni_core::explorer_keyboard::NavRow {
                    path: r.path.clone(),
                    folder: r.folder,
                    depth: r.depth,
                    // #265: `Empty` placeholder rows are non-selectable, so
                    // pure navigation skips them uniformly.
                    selectable: super::listing::is_entry(r),
                })
                .collect();
            let decision = {
                let expanded = |p: &Path| self.expanded.contains(p);
                omni_core::explorer_keyboard::nav_decision(
                    surface,
                    key,
                    &nav_rows,
                    self.index(),
                    &expanded,
                )
            };
            use omni_core::explorer_keyboard::NavDecision;
            match decision {
                NavDecision::Unhandled => return,
                NavDecision::Select { index, preview } => {
                    self.selected = Some(self.rows[index].path.clone());
                    self.mark_selected_row(self.rows[index].section, self.rows[index].band);
                    // #327/#329: plain arrows collapse the selection back
                    // to one row on both surfaces.
                    let selectable = super::listing::selectable_paths(&self.rows);
                    self.selection
                        .select_single(&self.rows[index].path, &selectable);
                    // #229: minimal scroll — steps nudge the new row in at
                    // the near edge instead of center-jumping on every key;
                    // Home/End jumps still center.
                    let strategy = match key {
                        omni_core::explorer_keyboard::NavKey::Down
                        | omni_core::explorer_keyboard::NavKey::Right => ScrollStrategy::Bottom,
                        omni_core::explorer_keyboard::NavKey::Up
                        | omni_core::explorer_keyboard::NavKey::Left => ScrollStrategy::Top,
                        _ => ScrollStrategy::Center,
                    };
                    self.scroll.scroll_to_item(index, strategy);
                    // #229: instant preview on file steps rides #228's
                    // non-focus-stealing seam; folder steps stay select-only.
                    let row = &self.rows[index];
                    if let Some(p) = preview.filter(|_| !row.unavailable()) {
                        cx.emit(FileEvent::SidebarPreview(p));
                    }
                    cx.notify();
                }
                NavDecision::Expand(p) => {
                    // Reads only this folder through the per-directory
                    // listing cache (refresh's cached load).
                    if self.expanded.insert(p) {
                        self.refresh(cx);
                    }
                }
                NavDecision::Collapse(p) => {
                    // Zero reads: prune the cache entry while removing.
                    if self.expanded.remove(&p) {
                        if let Ok(mut cache) = self.cache.lock() {
                            cache.remove(&p);
                        }
                        self.refresh(cx);
                    }
                }
                NavDecision::RenameFile(p) => {
                    // #335 first: Enter on a file inside a multi-selection
                    // batch-opens the whole selection instead of renaming.
                    if self.batch_open(&p, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    // #373: Enter on a single selected file starts the
                    // in-row rename edit (same path as the context menu).
                    self.run_verb(crate::commands::Command::RenameFile, p, w, cx);
                    cx.stop_propagation();
                    return;
                }
                NavDecision::OpenFile(p) => {
                    // ⌘Down on a file: permanent open-and-focus.
                    // #228: the sidebar goes through the non-focus-stealing
                    // seam.
                    if self.index().is_some_and(|i| self.rows[i].unavailable()) {
                        cx.stop_propagation();
                        return;
                    }
                    if tree {
                        cx.emit(FileEvent::SidebarOpen(p))
                    } else {
                        cx.emit(FileEvent::Open(p, false))
                    }
                    cx.stop_propagation();
                    return;
                }
                NavDecision::ToggleFolder(p) => self.toggle(p, cx),
                NavDecision::OpenFolder(p) => {
                    // ⌘Down on a folder keeps opening it in a directory
                    // tab; directory-tab Enter drills in.
                    if self.index().is_some_and(|i| self.rows[i].unavailable()) {
                        cx.stop_propagation();
                        return;
                    }
                    if tree {
                        cx.emit(FileEvent::Navigate(p));
                    } else {
                        self.navigate(p, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
            }
        } else {
            return;
        }
        cx.stop_propagation()
    }
    fn menu(
        &self,
        p: PathBuf,
        folder: bool,
        background: bool,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        let mut items = vec![
            (
                "New File…",
                TableCommand::Unified(crate::commands::Command::NewFile),
            ),
            (
                "New Folder…",
                TableCommand::Unified(crate::commands::Command::NewFolder),
            ),
        ];
        if !background {
            items.extend([
                ("Open in Tab", TableCommand::Private(Open)),
                (
                    "Quick Look",
                    TableCommand::Unified(crate::commands::Command::QuickLook),
                ),
            ]);
            if self.roots.contains(&p) {
                items.push(("Remove from Workspace", TableCommand::Private(Remove)))
            } else if folder && self.history.current().is_none() {
                items.push((
                    if self.favorites.contains(&p) {
                        "Remove from Favorites"
                    } else {
                        "Add to Favorites"
                    },
                    TableCommand::Private(Pin),
                ))
            }
            items.extend([
                (
                    "Rename…",
                    TableCommand::Unified(crate::commands::Command::RenameFile),
                ),
                ("Duplicate", TableCommand::Private(Duplicate)),
                (
                    "Move to Folder…",
                    TableCommand::Unified(crate::commands::Command::MoveToFolder),
                ),
                (
                    "Copy",
                    TableCommand::Unified(crate::commands::Command::CopyFiles),
                ),
                (
                    "Cut",
                    TableCommand::Unified(crate::commands::Command::CutFiles),
                ),
            ]);
        }
        if CLIP.with_borrow(|c| c.is_some()) {
            items.push((
                "Paste",
                TableCommand::Unified(crate::commands::Command::PasteFiles),
            ))
        }
        items.extend([(
            "Terminal Here",
            TableCommand::Unified(crate::commands::Command::TerminalHere),
        )]);
        let has_undo = !self.undo.is_empty();
        if has_undo {
            items.push(("Undo", TableCommand::Private(Undo)))
        }
        let weak = cx.weak_entity();
        move |mut menu, _, _| {
            // Copy Path routes through the unified workspace command (#319):
            // focus this surface and select the explicit target so target
            // resolution picks it, then dispatch like the shortcuts and
            // palette do.
            let copy_path_menu = |menu: PopupMenu,
                                  weak: gpui::WeakEntity<Files>,
                                  menu_target: PathBuf|
             -> PopupMenu {
                menu.item(PopupMenuItem::new("Copy Path").on_click(move |_, w, cx| {
                    let target = menu_target.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.selected = Some(target);
                        w.focus(&this.focus, cx);
                        cx.notify();
                    });
                    w.dispatch_action(
                        Box::new(crate::commands::Run {
                            command: crate::commands::Command::CopyPath,
                        }),
                        cx,
                    );
                }))
            };
            for &(label, cmd) in &items {
                if matches!(cmd, TableCommand::Unified(cmd) if !crate::platform::offers(&cmd)) {
                    continue;
                }
                if matches!(
                    cmd,
                    TableCommand::Private(Open)
                        | TableCommand::Unified(crate::commands::Command::RenameFile)
                ) {
                    menu = menu.separator()
                }
                let weak = weak.clone();
                let p = p.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                    let _ = weak.update(cx, |this, cx| this.dispatch_row(cmd, p.clone(), w, cx));
                }));
            }
            // Show in Finder dispatches the unified #322 command on the
            // explicit menu target (the same `RunExplicit` pattern the row
            // menu uses), so the MRU record and the transient failure toast
            // match the shortcut, palette and row-menu sources exactly —
            // the legacy files-private `Finder` command is gone (#326).
            menu = copy_path_menu(menu, weak.clone(), p.clone());
            {
                let weak = weak.clone();
                let target = p.clone();
                menu = menu.item(
                    PopupMenuItem::new(crate::platform::SHOW_IN_FILE_MANAGER).on_click(
                        move |_, w, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.dispatch_explicit(
                                    crate::commands::Command::ShowInFinder,
                                    this.menu_targets(&target),
                                    w,
                                    cx,
                                );
                            });
                        },
                    ),
                );
            }
            if !background && crate::platform::TRASH {
                let weak = weak.clone();
                let target = p.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Move to Trash").on_click(move |_, w, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.selected = Some(target.clone());
                                w.focus(&this.focus, cx);
                                cx.notify();
                            });
                            w.dispatch_action(
                                Box::new(crate::commands::Run {
                                    command: crate::commands::Command::DeleteFile,
                                }),
                                cx,
                            );
                        }),
                    );
            }
            menu
        }
    }
    /// Look up the icon for a row, requesting an asynchronous native
    /// resolution on first sight (#263). Cached hits render immediately;
    /// misses render the reserved 16pt slot and fill in when the
    /// background task lands, so layout never shifts during load.
    fn icon(&mut self, row: &Row, cx: &mut Context<Self>) -> Option<Arc<Image>> {
        let key = icons::icon_key(&row.path, row.folder, &row.kind, &crate::home());
        if let Some(image) = self.icons.get(&key) {
            return Some(image.clone());
        }
        // Negative cache: a previously failed lookup never retries.
        let cached = self.icon_cache.lock().ok().and_then(|c| c.get(&key));
        if cached.is_some() {
            return None;
        }
        let claimed = self
            .icon_cache
            .lock()
            .map(|mut c| c.begin(key.clone()))
            .unwrap_or(false);
        if !claimed {
            return None;
        }
        let source = self.icon_source.clone();
        let fetch_key = key.clone();
        let work = cx.background_executor().spawn(async move {
            source.resolve(&fetch_key).map(|bitmap| {
                let png = to_gpui_png(&bitmap);
                (bitmap, png)
            })
        });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                if let Ok(mut cache) = this.icon_cache.lock() {
                    cache.complete(
                        key.clone(),
                        result.as_ref().map(|(bitmap, _)| bitmap.clone()),
                    );
                }
                if let Some((_, Some(png))) = result.as_ref() {
                    let image = Arc::new(Image::from_bytes(ImageFormat::Png, png.clone()));
                    if this.icons.len() > icons::CACHE_CAPACITY
                        && let Some(oldest) = this.icons.keys().next().cloned()
                    {
                        this.icons.remove(&oldest);
                    }
                    this.icons.insert(key.clone(), image);
                    cx.notify();
                }
            });
        })
        .detach();
        None
    }
}

fn inline_new_folder_slot(
    edit: Option<&(EditKind, PathBuf)>,
    is_tree: bool,
    rows: &[Row],
) -> Option<(usize, usize)> {
    if !is_tree {
        return None;
    }
    let (cmd, parent) = edit?;
    if *cmd != EditKind::NewFolder {
        return None;
    }
    let parent_idx = rows.iter().position(|r| r.folder && &r.path == parent)?;
    Some((parent_idx + 1, rows[parent_idx].depth + 1))
}

/// #372: which rendered row hosts the inline rename field, if any. A
/// favorited file appears in both the Favorites and Workspace bands, so the
/// row must match both the target path and the selected row's section; the
/// first bare path match falls back only when no row matches both.
pub(crate) fn inline_rename_slot(
    edit: Option<&(EditKind, PathBuf)>,
    selected_section: RowSection,
    selected_band: SidebarSection,
    rows: &[Row],
) -> Option<usize> {
    let (cmd, target) = edit?;
    if *cmd != EditKind::Rename {
        return None;
    }
    rows.iter()
        .position(|r| &r.path == target && r.section == selected_section && r.band == selected_band)
        .or_else(|| {
            rows.iter()
                .position(|r| &r.path == target && r.section == selected_section)
        })
        .or_else(|| rows.iter().position(|r| &r.path == target))
}

impl Files {
    /// The list position of the name field, when a row holds it.
    pub(super) fn edit_slot(&self) -> Option<usize> {
        let edit = self.edit.as_ref();
        let is_tree = self.history.current().is_none();
        inline_new_folder_slot(edit, is_tree, &self.rows)
            .map(|(slot, _)| slot)
            .or_else(|| {
                inline_rename_slot(edit, self.selected_section, self.selected_band, &self.rows)
            })
    }

    fn inline_new_folder_row(&self, depth: usize, _cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("inline-new-folder")
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .w_full()
            .rounded_sm()
            .pr_2()
            .pl(px(7. + depth as f32 * 15.))
            .child(div().w(px(10.)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.input).small().aria_label("New folder")),
            )
            .into_any_element()
    }

    /// #358: pure omni-core classification of one rendered row's selection
    /// state. Section headers and `Empty` placeholders always classify
    /// Unselected; multi-selections distinguish primary from secondary; the
    /// legacy single-selection mirror requires a path *and* section match.
    pub(super) fn row_selection_state(&self, row: &Row) -> RowSelectionState {
        let path_str = row.path.to_string_lossy().into_owned();
        // The single mirror matches on exact `Path` equality — lossy string
        // comparison could collide distinct non-UTF-8 paths — so the mirror
        // strings are only surfaced for the exactly-matching row. Multi-
        // selection membership already compares `PathBuf`s exactly.
        // A shared expanded folder renders once per section; only the copy in
        // the selected band lights up.
        let other_copy = row.band != self.selected_band
            && self.rows.iter().any(|r| {
                r.path == row.path
                    && r.section == self.selected_section
                    && r.band == self.selected_band
            });
        let selected_str = (!other_copy && self.selected.as_deref() == Some(row.path.as_path()))
            .then_some(path_str.as_str());
        let primary_str = self
            .selection
            .primary()
            .is_some_and(|p| p == row.path)
            .then_some(path_str.as_str());
        let input = RowSelectionInput {
            path: &path_str,
            section: row.section,
            is_empty_placeholder: row.placeholder,
            selected_path: selected_str,
            selected_section: Some(self.selected_section),
            selection_len: self.selection.len(),
            is_selected_member: self.selection.contains(&row.path),
            primary_path: primary_str,
        };
        classify_row_selection(&input)
    }

    /// What the sidebar marks on a row besides selection. Directory tabs
    /// mark nothing.
    fn row_emphasis(&self, row: &Row) -> RowEmphasis {
        if self.history.current().is_some() || row.placeholder {
            return RowEmphasis::default();
        }
        RowEmphasis {
            current: self.current_location.as_ref() == Some(&row.path),
            root: row.band == SidebarSection::Workspace
                && row.section == RowSection::Entry
                && row.depth == 0,
        }
    }

    /// #358: the theme-aware visual style for one rendered row, resolved
    /// from the active GPUI theme tokens through the pure omni-core
    /// resolver. Global theme tokens are read, never mutated.
    pub(super) fn resolved_row_style(&self, row: &Row, cx: &App) -> ResolvedRowStyle {
        let mut palette = theme_palette(cx);
        // The sidebar sits on the chrome tier, where the list's own hover
        // colour would not show; directory tabs stay on the content surface.
        if self.history.current().is_none() {
            let t = cx.theme();
            palette.list_hover = token_rgb(t.muted).blend(token_rgb(t.foreground), 0.08);
        }
        resolve_row_style(
            self.row_selection_state(row),
            self.row_emphasis(row),
            &palette,
        )
    }

    /// #239 fix: section header rows are display-only — no selection,
    /// preview, context menu or drag, and no empty-path payload. Every header
    /// carries a chevron and toggles its own section (#571).
    fn header_row(
        &mut self,
        i: usize,
        section: SidebarSection,
        levels: &[usize],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = self.collapsed.contains(&section);
        let chevron = Icon::new(if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        })
        .size(px(12.))
        .flex_shrink_0();
        let workspace = cx.weak_entity();
        div()
            .id(("header", i))
            .role(Role::TreeItem)
            .aria_label(section.title())
            .aria_level(1)
            .aria_expanded(!collapsed)
            .when(!levels.is_empty(), |d| {
                let (position, size) = position_in_set(levels, i);
                d.aria_position_in_set(position).aria_size_of_set(size)
            })
            .when(collapsed, |d| d.aria_description("collapsed"))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                let _ = workspace.update(cx, |this, cx| this.toggle_section(section, cx));
            })
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .w_full()
            .rounded_sm()
            .pr_2()
            .pl(px(7.))
            .text_color(cx.theme().muted_foreground)
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .child(chevron)
            .child(div().flex_1().min_w_0().truncate().child(section.title()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.toggle_section(section, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }
    /// Every row's nesting level in row order, for positions in a set.
    fn row_levels(&self) -> Vec<usize> {
        let tree = self.history.current().is_none();
        self.rows
            .iter()
            .map(|row| match row.section.header() {
                Some(_) => 1,
                None if tree => row.depth + 2,
                None => 1,
            })
            .collect()
    }

    /// `levels` is empty while no screen reader is listening.
    fn row(&mut self, i: usize, levels: &[usize], cx: &mut Context<Self>) -> AnyElement {
        let row = self.rows[i].clone();
        let p = row.path.clone();
        let tree = self.history.current().is_none();
        // #239 fix: section header rows are display-only — no selection,
        // preview, context menu, drag or drop; headers only toggle their
        // section.
        if let Some(section) = row.section.header() {
            return self.header_row(i, section, levels, cx);
        }
        // #265: `Empty` placeholder rows are fully inert — no icon, star,
        // chevron, git dot, favorite star, hover/selection highlight,
        // click, double-click, context menu or drag/drop. Just dimmed,
        // muted, indented text separating the folder from its siblings.
        if row.placeholder {
            return div()
                .id(("entry", i))
                .role(if tree { Role::TreeItem } else { Role::Row })
                .aria_label("Empty")
                .when(!levels.is_empty(), |d| {
                    let (position, size) = position_in_set(levels, i);
                    d.aria_level(levels[i])
                        .aria_position_in_set(position)
                        .aria_size_of_set(size)
                })
                .flex()
                .items_center()
                .h(px(24.))
                .w_full()
                .rounded_sm()
                .pr_2()
                .pl(if tree {
                    px(7. + row.depth as f32 * 15.)
                } else {
                    px(8. + row.depth as f32 * 15.)
                })
                .text_color(cx.theme().muted_foreground)
                .opacity(0.55)
                .child(div().w(px(10.)).flex_shrink_0())
                .child(div().flex_1().min_w_0().truncate().child("Empty"))
                .into_any_element();
        }
        // #329/#358: both surfaces classify every row through omni-core's
        // pure `explorer_row_style` module. Non-entry rows never appear in
        // the model's selectable set (headers are skipped by
        // `selectable_paths`), so they never highlight; the classifier keeps
        // the section-aware single-selection mirror and the primary/
        // secondary split for multi-selections. All colors resolve from the
        // active theme tokens — global token definitions stay untouched.
        let style = self.resolved_row_style(&row, cx);
        let expanded = self.expanded.contains(&p);
        let icon = self.icon(&row, cx);
        let target = p.clone();
        let completed = p.clone();
        let external = p.clone();
        let secondary_target = p.clone();
        let secondary_section = row.section;
        let unavailable = row.unavailable();
        let band = row.band;
        // #372: this row hosts the inline rename field when it matches the
        // active `Command::Rename` target. Section-aware disambiguation: a
        // favorited file renders in both the Favorites and Workspace bands,
        // so only the band matching the selected row's section edits; the
        // first bare path match wins only when no row matches both.
        let mut inline_rename = false;
        if let Some((EditKind::Rename, t)) = self.edit.as_ref() {
            if t == &p {
                let section_match = self
                    .rows
                    .iter()
                    .any(|r| &r.path == t && r.section == self.selected_section);
                inline_rename = if section_match {
                    self.row_index(t) == Some(i)
                } else {
                    true
                };
            }
        }
        // #210: resolve the column layout once per row; directory-tab rows
        // drop the flex gap so metadata cells line up with the header, and
        // the Name group gets a bounded container matching the header cell.
        let resolved = if tree {
            None
        } else {
            Some(
                self.column_layout
                    .resolve(f32::from(self.width), HORIZONTAL_CHROME),
            )
        };
        // #270: interactive favorite star. Favorited rows keep an
        // accent-filled star visible; every other selectable entry reveals a
        // muted outline star on row hover (group-hover). Section headers
        // never show one.
        let star = if !row.section.is_header() {
            let (tip, icon) = if row.favorite {
                // Filled stars take the theme's primary: its accent token is
                // the pale selection fill, unseen on the chrome tier.
                let star_fg = style
                    .star_fg
                    .map(token_hsla)
                    .unwrap_or_else(|| cx.theme().primary);
                (
                    "Remove from Favorites",
                    Icon::new(IconName::StarFill).text_color(star_fg),
                )
            } else {
                (
                    "Add to Favorites",
                    Icon::new(IconName::Star).text_color(token_hsla(style.secondary_fg)),
                )
            };
            let tooltip = |text: &'static str| {
                move |window: &mut gpui::Window, cx: &mut gpui::App| {
                    gpui_component::tooltip::Tooltip::new(text.to_string()).build(window, cx)
                }
            };
            let star_target = p.clone();
            Some(
                div()
                    .id(("fav-star", i))
                    .role(Role::Button)
                    .aria_label(tip)
                    .flex_shrink_0()
                    .cursor_pointer()
                    .size(px(13.))
                    .child(icon.size(px(13.)))
                    .when(!row.favorite, |s| {
                        s.opacity(0.).group_hover("row", |d| d.opacity(1.))
                    })
                    .tooltip(tooltip(tip))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_favorite(&star_target, cx);
                        cx.stop_propagation()
                    })),
            )
        } else {
            None
        };
        let mut line = div()
            .id(("entry", i))
            .flex()
            .items_center()
            .h(px(24.))
            .w_full()
            .rounded_sm()
            .pr_2()
            .pl(if tree {
                px(7. + row.depth as f32 * 15.)
            } else {
                px(8. + row.depth as f32 * 15.)
            })
            .when(tree, |s| s.gap_1())
            .group("row")
            // #358: hovering a selected row deepens its selected fill instead
            // of reverting to the generic unselected hover; unselected rows
            // keep `list_hover`. No accent-edge bar or border anywhere.
            .hover(move |s| s.bg(token_hsla(style.hover_bg)))
            .when_some(style.bg, |s, bg| s.bg(token_hsla(bg)))
            // #239 fix: missing-on-disk favorites render dimmed.
            .when(row.missing, |s| s.opacity(0.45))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                    // #304: macOS Control-left-click is a secondary context
                    // click, never a plain left-click: select + focus the
                    // row and open its menu; no preview, navigation or drag.
                    let pointer_mods = PointerModifiers {
                        control: crate::platform::mac_control(&e.modifiers),
                        shift: e.modifiers.shift,
                        alt: e.modifiers.alt,
                        platform: crate::platform::secondary(&e.modifiers),
                    };
                    if classify_secondary_click(PointerButton::Left, pointer_mods)
                        == SecondaryClick::Yes
                    {
                        w.focus(&this.focus, cx);
                        this.secondary_select(&p, secondary_section, band, cx);
                        // #337: hold the menu for the mouse-up — see the
                        // right-click handler below.
                        this.pending_row_menu = Some((p.clone(), row.folder, e.position));
                        cx.stop_propagation();
                        return;
                    }
                    w.focus(&this.focus, cx);
                    // #327/#329: both surfaces route ⌘- and ⇧-clicks through
                    // the pure selection model; neither previews, opens or
                    // navigates. Plain clicks keep the row-click outcomes.
                    {
                        let selectable = super::listing::selectable_paths(&this.rows);
                        if crate::platform::secondary(&e.modifiers) {
                            this.selection.toggle(&p, &selectable);
                            this.selected = this.selection.primary().map(Path::to_path_buf);
                            // #358: toggling down to one row re-syncs the mirror.
                            this.sync_collapse_section();
                            if this.selected.as_deref() == Some(p.as_path()) {
                                this.mark_selected_row(row.section, band);
                            }
                            cx.emit(FileEvent::Selected);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        if e.modifiers.shift {
                            this.selection.extend_to(&p, &selectable);
                            this.selected = this.selection.primary().map(Path::to_path_buf);
                            // #358: collapsing onto the anchor re-syncs the mirror.
                            this.sync_collapse_section();
                            cx.emit(FileEvent::Selected);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    this.select(&p.clone(), row.section, cx);
                    this.mark_selected_row(row.section, band);
                    // #259: evaluate multi-click gestures on mouse-down so
                    // pointer movement, drag tracking or re-layout cannot
                    // swallow the second click. Folder navigation routes
                    // through the same transition keyboard Return uses.
                    let surface = if tree {
                        RowSurface::SidebarTree
                    } else {
                        RowSurface::DirectoryTab
                    };
                    // A missing root or Location is unavailable, not a file (#571).
                    if unavailable {
                        cx.notify();
                        return;
                    }
                    let kind = if row.folder {
                        RowKind::Folder
                    } else {
                        RowKind::File
                    };
                    let mods = RowModifiers {
                        platform: crate::platform::secondary(&e.modifiers),
                        shift: e.modifiers.shift,
                    };
                    match row_click_outcome(
                        surface,
                        kind,
                        ClickPhase::MouseDown,
                        e.click_count,
                        mods,
                    ) {
                        RowClickOutcome::NavigateFolder => this.navigate(target.clone(), cx),
                        RowClickOutcome::ExpandNavigateTree => {
                            if this.expanded.insert(target.clone()) {
                                this.refresh(cx);
                            }
                            cx.emit(FileEvent::Navigate(target.clone()));
                        }
                        // #228: sidebar double-clicks open permanently through
                        // the non-focus-stealing seam.
                        RowClickOutcome::OpenPermanent => {
                            if surface == RowSurface::SidebarTree {
                                cx.emit(FileEvent::SidebarOpen(target.clone()))
                            } else {
                                cx.emit(FileEvent::Open(target.clone(), false))
                            }
                        }
                        _ => {}
                    }
                    cx.notify()
                }),
            )
            // Click completion only ever previews (unmodified single click);
            // every multi-click decision already ran on mouse-down above, so
            // its completion is a no-op and triple-clicks resolve cleanly.
            .on_click(cx.listener(move |_this, e: &ClickEvent, _, cx| {
                // #304: a secondary click's completion must never preview.
                let pointer_mods = PointerModifiers {
                    control: crate::platform::mac_control(&e.modifiers()),
                    shift: e.modifiers().shift,
                    alt: e.modifiers().alt,
                    platform: crate::platform::secondary(&e.modifiers()),
                };
                if classify_secondary_click(PointerButton::Left, pointer_mods)
                    == SecondaryClick::Yes
                    || unavailable
                {
                    return;
                }
                let surface = if tree {
                    RowSurface::SidebarTree
                } else {
                    RowSurface::DirectoryTab
                };
                let kind = if row.folder {
                    RowKind::Folder
                } else {
                    RowKind::File
                };
                let mods = RowModifiers {
                    platform: crate::platform::secondary(&e.modifiers()),
                    shift: e.modifiers().shift,
                };
                if row_click_outcome(
                    surface,
                    kind,
                    ClickPhase::ClickComplete,
                    e.click_count(),
                    mods,
                ) == RowClickOutcome::PreviewFile
                {
                    // #228: sidebar previews go through the non-focus-stealing
                    // seam (single preview tab, focus kept, reveal skipped).
                    if surface == RowSurface::SidebarTree {
                        cx.emit(FileEvent::SidebarPreview(completed.clone()))
                    } else {
                        cx.emit(FileEvent::Open(completed.clone(), true))
                    }
                }
            }))
            // #304: macOS Control-left-click is a secondary click, so its
            // canonical menu also waits for the mouse-up (#337). A plain
            // left-click leaves no pending menu and this handler is a no-op.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, w, cx| {
                    this.present_pending_row_menu(w, cx);
                }),
            )
            // #304: right-click is a reliable secondary click: select + focus
            // the row (preserving an existing selection); the unified
            // canonical menu (#306) opens at the pointer on the matching
            // mouse-up (#337), so AppKit's tracking loop never starts inside
            // a GPUI update or while the button is still held; no preview,
            // navigation or drag.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                    w.focus(&this.focus, cx);
                    this.secondary_select(&secondary_target, secondary_section, band, cx);
                    this.pending_row_menu =
                        Some((secondary_target.clone(), row.folder, e.position));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseUpEvent, w, cx| {
                    this.present_pending_row_menu(w, cx);
                }),
            );
        // Fixed Location rows are never a drag source (#571).
        if !row.section.is_fixed() {
            line = line.on_drag(
                Drag {
                    paths: drag_payload(&row.path, &self.selected_paths()),
                    favorite_origin: row.section.is_favorite(),
                    cancelled: false,
                },
                {
                    // Fresh drags start un-cancelled; the payload entity is
                    // remembered so Esc can mark it cancelled (#295).
                    let drag_state = cx.weak_entity();
                    move |d, _, _, cx| {
                        let drag = cx.new(|_| d.clone());
                        let _ = drag_state.update(cx, |this, _| {
                            this.active_drag = Some(drag.downgrade());
                        });
                        drag
                    }
                },
            );
        }
        // Drop targets: folders accept transfers (and favorite-to-favorite
        // reorders, #271); Favorites-section rows accept reorders even when
        // they are files, so a pin can drop onto any pin. Workspace rows
        // that merely carry the star (inside an expanded favorite) stay
        // non-targets for reorder but folders among them still transfer.
        let target_is_favorite = row.section.is_favorite();
        if row.folder || target_is_favorite {
            let dest = row.path.clone();
            let target_folder = row.folder;
            let mut drop_line = line
                .drag_over::<Drag>(|s, _, _, cx| s.bg(cx.theme().drop_target))
                .on_drop(cx.listener(move |this, d: &Drag, w, cx| {
                    if d.cancelled {
                        // Esc-cancelled drag: consume the drop with no side
                        // effects (#295); the flag travels on the payload.
                        return;
                    }
                    this.drag_drop(
                        d.paths.clone(),
                        dest.clone(),
                        d.favorite_origin,
                        target_is_favorite,
                        target_folder,
                        w.modifiers().alt,
                        cx,
                    );
                    cx.stop_propagation()
                }));
            if row.folder {
                drop_line = drop_line
                    .drag_over::<ExternalPaths>(|s, _, _, cx| s.bg(cx.theme().drop_target))
                    .on_drop(cx.listener(move |this, d: &ExternalPaths, _, cx| {
                        this.finder_drop(d, Some(external.clone()), cx);
                        cx.stop_propagation()
                    }));
            }
            line = drop_line;
        }
        let full_name = row.label.clone().unwrap_or_else(|| name(&row.path));
        let selection = self.row_selection_state(&row);
        let git = self.git_badges.get(&row.path).copied();
        line = line
            .role(if tree { Role::TreeItem } else { Role::Row })
            .aria_label(accessible_row_name(
                &full_name,
                // A directory tab has a Kind cell.
                tree.then_some(row.kind.as_str()),
                &[
                    (row.favorite, "favorite"),
                    (git == Some(git_status::Badge::Modified), "modified"),
                    (git == Some(git_status::Badge::Untracked), "untracked"),
                    (row.missing, "unavailable"),
                ],
            ))
            .aria_selected(selection != RowSelectionState::Unselected)
            .when(tree && row.folder, |d| d.aria_expanded(expanded))
            // The list keeps keyboard focus; the highlighted row is what
            // assistive technology is told about.
            .when(
                selection == RowSelectionState::Primary && !inline_rename,
                |d| d.aria_active_descendant(),
            );
        if !levels.is_empty() {
            let (position, size) = position_in_set(levels, i);
            line = line.aria_position_in_set(position).aria_size_of_set(size);
            let mut said = Vec::new();
            if tree {
                line = line.aria_level(levels[i]);
                // macOS is not given level, position or expansion, so they
                // are also said in words.
                said.push(format!("level {}, {position} of {size}", levels[i]));
                if row.folder {
                    said.push(if expanded { "expanded" } else { "collapsed" }.to_owned());
                }
                if style.said_open {
                    said.push("open".to_owned());
                }
            } else {
                line = line.aria_row_index(i + 1);
                said.extend(self.hidden_cells(&row));
            }
            if !said.is_empty() {
                line = line.aria_description(said.join(", "));
            }
        }
        if tree {
            // The disclosure arrow toggles expansion only. #260: it reacts on
            // mouse-down and stops propagation there, so its press never
            // reaches the row's gesture — a rapid chevron double-click toggles
            // twice and never expands-navigates.
            let arrow = row.path.clone();
            let mut chevron = div()
                .id(("disclose", i))
                .w(px(10.))
                .flex_shrink_0()
                .text_color(token_hsla(style.secondary_fg));
            chevron = if row.folder {
                let workspace = cx.weak_entity();
                let folder = row.path.clone();
                let verb = if expanded { "Collapse" } else { "Expand" };
                chevron
                    .role(Role::Button)
                    .aria_label(format!("{verb} {full_name}"))
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                        let _ = workspace.update(cx, |this, cx| this.toggle(folder.clone(), cx));
                    })
                    .child(if expanded { "⌄" } else { "›" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle(arrow.clone(), cx);
                            cx.stop_propagation();
                        }),
                    )
            } else {
                chevron.child("")
            };
            line = line.child(chevron);
        }
        // The 16pt slot is always reserved so async icon arrival (#263)
        // never shifts layout mid-load.
        let icon_slot = div().size(px(16.)).flex_shrink_0().map(|s| match icon {
            Some(icon) => s.child(img(icon).size(px(16.))),
            // macOS's own icon is on its way; elsewhere there is none.
            None if cfg!(target_os = "macos") => s,
            None => s.child(
                Icon::new(if row.folder {
                    IconName::Folder
                } else {
                    IconName::File
                })
                .size(px(14.))
                .text_color(cx.theme().muted_foreground),
            ),
        });
        // #266: single-line ellipsis truncation stays for narrow widths, and
        // the tooltip carries the complete untruncated case-exact filename.
        // Header rows and `Empty` placeholders returned above, so only
        // selectable rows get here.
        // #358: the primary label uses the theme-aware selected foreground
        // (brightened in Dark mode for AA contrast); unselected rows resolve
        // to the ambient foreground, so resting rows are unchanged.
        let name_fg = token_hsla(style.fg);
        let name_text: AnyElement = {
            // Tooltip requires a stateful element.
            div()
                .id(("entry-name", i))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(name_fg)
                .when(tree, |d| {
                    d.font_weight(match style.weight {
                        LabelWeight::Regular => FontWeight::NORMAL,
                        LabelWeight::Medium => FontWeight::MEDIUM,
                        LabelWeight::Semibold => FontWeight::SEMIBOLD,
                    })
                })
                .child(full_name.clone())
                .tooltip({
                    let full_name = full_name.clone();
                    move |window: &mut gpui::Window, cx: &mut gpui::App| {
                        gpui_component::tooltip::Tooltip::new(full_name.clone()).build(window, cx)
                    }
                })
                .into_any_element()
        };
        // #267: direct visible item-count badge for expanded folders — subtle
        // 11 px text immediately after the name, ahead of trailing git
        // dots, stars and tab columns. Non-shrinking, so long names truncate
        // with an ellipsis first while the badge stays visible and unclipped.
        // #358: the badge is secondary row chrome, so it follows
        // `secondary_fg` (muted on unselected rows).
        let count_badge = row.item_count.map(|c| {
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(token_hsla(style.secondary_fg))
                .child(c.label())
        });
        // Git status dot: one color for modified, another for untracked;
        // clean files render nothing.
        let git_dot = self.git_badges.get(&row.path).copied().map(|badge| {
            let color = match badge {
                git_status::Badge::Modified => cx.theme().warning,
                git_status::Badge::Untracked => cx.theme().link,
            };
            div()
                .w(px(6.))
                .h(px(6.))
                .flex_shrink_0()
                .rounded_full()
                .bg(color)
        });
        // #372: while the inline rename field is active in this row, the
        // trailing decorations (count badge, git dot, favorite star) hide so
        // the field has clean room; the row's structural slots stay.
        let name_area: AnyElement = if inline_rename {
            div()
                .id(("rename-field", i))
                .flex_1()
                .min_w_0()
                // Pointer isolation: clicks, double-clicks and right-clicks
                // inside the field edit text — they never reach the row's
                // selection, preview, open, drag or context-menu handlers.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(Input::new(&self.input).small().aria_label("Rename"))
                .into_any_element()
        } else {
            name_text
        };
        if tree {
            line = line.child(icon_slot).child(name_area);
            if !inline_rename {
                if let Some(badge) = count_badge {
                    line = line.child(badge);
                }
                if let Some(dot) = git_dot {
                    line = line.child(dot);
                }
                if let Some(star) = star {
                    line = line.child(star)
                }
            }
        } else {
            // #210: the Name group lives inside a container sized to the
            // resolved Name width, so the Name cell's outer bounds match
            // the Name header cell exactly.
            let r = resolved.as_ref().expect("directory tab resolves columns");
            let mut name_cell = div()
                .id(("name-cell", i))
                .role(Role::Cell)
                .aria_label(full_name.clone())
                .flex()
                .items_center()
                .gap_1()
                .w(px(r.name_width))
                .flex_shrink_0()
                .child(icon_slot)
                .child(name_area);
            if !inline_rename {
                if let Some(badge) = count_badge {
                    name_cell = name_cell.child(badge);
                }
                if let Some(dot) = git_dot {
                    name_cell = name_cell.child(dot);
                }
                if let Some(star) = star {
                    name_cell = name_cell.child(star);
                }
            }
            line = line.child(name_cell);
        }
        if !tree {
            line = self.columns(
                line,
                i,
                resolved.as_ref().expect("directory tab resolves columns"),
                row.date,
                row.size,
                row.kind,
                token_hsla(style.secondary_fg),
                cx,
            )
        }
        line.into_any_element()
    }
    /// The metadata of the columns too narrow to show, for assistive
    /// technology.
    fn hidden_cells(&self, row: &Row) -> Vec<String> {
        let shown = self
            .column_layout
            .resolve(f32::from(self.width), HORIZONTAL_CHROME);
        [
            (DirectoryColumn::DateModified, &row.date),
            (DirectoryColumn::Size, &row.size),
            (DirectoryColumn::Kind, &row.kind),
        ]
        .into_iter()
        .filter(|(column, _)| !shown.visible.iter().any(|c| c.column == *column))
        .filter(|(_, value)| !value.is_empty())
        .map(|(column, value)| format!("{}: {value}", column.label()))
        .collect()
    }

    fn columns(
        &self,
        mut line: Stateful<Div>,
        i: usize,
        resolved: &omni_core::directory_columns::ResolvedColumns,
        date: String,
        size: String,
        kind: String,
        fg: Hsla,
        _cx: &App,
    ) -> Stateful<Div> {
        // #225: header and rows share one pure layout model — widths,
        // alignment, padding and width-gating all come from omni-core.
        // #226: widths come from the live column layout so drags resize
        // header and rows together.
        let find = |column| {
            resolved
                .visible
                .iter()
                .find(|c| c.column == column)
                .copied()
        };
        // #358: metadata cells use the resolved secondary foreground so they
        // stay legible on selected fills; the header row keeps
        // `muted_foreground` (see its own call site).
        if let Some(col) = find(DirectoryColumn::DateModified) {
            line = line.child(
                directory_cell(&col, date.clone(), fg)
                    .id(("date-cell", i))
                    .role(Role::Cell)
                    .aria_label(date),
            )
        }
        if let Some(col) = find(DirectoryColumn::Size) {
            line = line.child(
                directory_cell(&col, size.clone(), fg)
                    .id(("size-cell", i))
                    .role(Role::Cell)
                    .aria_label(size),
            )
        }
        if let Some(col) = find(DirectoryColumn::Kind) {
            line = line.child(
                directory_cell(&col, kind.clone(), fg)
                    .id(("kind-cell", i))
                    .role(Role::Cell)
                    .aria_label(kind),
            )
        }
        line
    }
    /// #503: the column label, marked with the direction when it sorts.
    fn header_label(&self, column: DirectoryColumn) -> String {
        let label = column.label();
        match self.sort {
            sort if sort.column != column => label.to_owned(),
            sort if sort.descending => format!("{label} ▾"),
            _ => format!("{label} ▴"),
        }
    }

    fn sort_header(
        &self,
        column: DirectoryColumn,
        cell: Div,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = match self.sort {
            sort if sort.column != column => column.label().to_owned(),
            sort if sort.descending => format!("{}, sorted descending", column.label()),
            _ => format!("{}, sorted ascending", column.label()),
        };
        cell.id(column.label())
            .role(Role::ColumnHeader)
            .aria_label(name)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.sort_by_column(column, cx)))
    }

    /// #226: one interior/trailing border handle in the directory header.
    /// 6px hit target centered on the boundary with a -3px margin so the
    /// zero-width handle never shifts header-to-row alignment; a 1px
    /// hairline appears on hover and the cursor switches to column resize.
    fn border_handle(
        &self,
        id: &'static str,
        border: ColumnBorder,
        snapshot: DragSnapshot,
        start_x: &Arc<Mutex<Pixels>>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let start = start_x.clone();
        let start_for_drag = start_x.clone();
        let name = match border {
            ColumnBorder::Interior(left) => format!("Resize {} Column", left.label()),
            ColumnBorder::Boundary => "Resize Columns".to_owned(),
        };
        div()
            .id(id)
            .role(Role::Splitter)
            .aria_label(name)
            .aria_orientation(gpui::accesskit::Orientation::Vertical)
            .w(px(6.))
            .h_full()
            .flex_shrink_0()
            .ml(px(-3.))
            .mr(px(-3.))
            .flex()
            .justify_center()
            .cursor_col_resize()
            .group("col-border")
            .child(
                div()
                    .w(px(1.))
                    .h_full()
                    .bg(cx.theme().border)
                    .invisible()
                    .group_hover("col-border", |d| d.visible()),
            )
            .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, cx| {
                *start.lock().unwrap() = e.position.x;
                cx.stop_propagation();
            })
            .on_drag(
                ColumnResizeDrag {
                    border,
                    snapshot: Arc::new(snapshot),
                    start_x: start_for_drag,
                },
                |drag, _, _, cx| cx.new(|_| drag.clone()),
            )
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<ColumnResizeDrag>, _, cx| {
                    let drag = event.drag(cx).clone();
                    let dx = f32::from(event.event.position.x - *drag.start_x.lock().unwrap());
                    this.column_layout = match drag.border {
                        ColumnBorder::Interior(left) => {
                            this.column_layout
                                .apply_interior_drag(&drag.snapshot, left, dx)
                        }
                        ColumnBorder::Boundary => {
                            this.column_layout.apply_boundary_drag(&drag.snapshot, dx)
                        }
                    };
                    cx.notify();
                },
            ))
            // Double-click any border resets every trailing column to its
            // default width.
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                if e.click_count() >= 2 {
                    this.column_layout.reset_columns();
                    cx.notify();
                }
                cx.stop_propagation();
            }))
    }
    /// Esc during an active file drag cancels it: the next drop is consumed
    /// with zero filesystem side effects (#295).
    /// #304: apply the pure selection transition for a secondary click —
    /// replace the selection with the clicked row unless it already holds it.
    fn secondary_select(
        &mut self,
        p: &Path,
        section: RowSection,
        band: SidebarSection,
        cx: &mut Context<Self>,
    ) {
        // #332: a secondary click on any member of a multi-selection
        // preserves the whole selection — the primary-only comparison in
        // `selection_transition` would otherwise collapse it.
        if self.selection.len() > 1 && self.selection.contains(p) {
            return;
        }
        let clicked = p.to_string_lossy().into_owned();
        let current = self
            .selected
            .as_deref()
            .map(|s| s.to_string_lossy().into_owned());
        if secondary_selection_transition(current.as_deref(), &clicked)
            == SelectionTransition::Preserve
        {
            // Same path, maybe another section's row: the menu and its
            // protection follow the row that was clicked.
            self.mark_selected_row(section, band);
            cx.notify();
            return;
        }
        self.select(p, section, cx);
        self.mark_selected_row(section, band);
        cx.notify();
    }

    /// #328: set the directory-tab selection to the marquee's intersected
    /// rows — replaced outright, or unioned with `baseline` when the press
    /// carried ⌘/⇧. Non-entry rows (headers) are filtered out before the
    /// update, so they never join the selection. Also restores the pre-drag
    /// snapshot on Esc: passing an empty range with `additive` yields
    /// exactly `baseline`.
    pub(crate) fn apply_marquee(
        &mut self,
        range: std::ops::Range<usize>,
        baseline: &[PathBuf],
        additive: bool,
        cx: &mut Context<Self>,
    ) {
        let selectable: Vec<PathBuf> = self.rows.iter().map(|r| r.path.clone()).collect();
        let mut target: Vec<PathBuf> = if additive { baseline.to_vec() } else { vec![] };
        for i in range {
            // Headers and placeholder rows (e.g. the Empty card) never join
            // a marquee selection — the same guard every other path uses.
            if !super::listing::is_entry(&self.rows[i]) {
                continue;
            }
            let p = self.rows[i].path.clone();
            if !target.contains(&p) {
                target.push(p);
            }
        }
        self.selection.clear();
        for p in &target {
            self.selection.toggle(p, &selectable);
        }
        self.selected = self.selection.primary().map(Path::to_path_buf);
        // #358: a marquee committing one row re-syncs the mirror.
        self.sync_collapse_section();
        cx.emit(FileEvent::Selected);
    }

    /// #306: present the unified canonical Explorer context menu at the
    /// press point. Both surfaces (sidebar tree and directory tab) build
    /// the descriptor from the same pure builder; on macOS it is presented
    /// as a native AppKit popup anchored at the pointer (#305), elsewhere
    /// as the GPUI popup overlay with disabled items kept visible.
    /// #337: present the canonical menu a secondary mouse-down queued, at
    /// the pointer position recorded then. Runs on the matching mouse-up, so
    /// a plain click or a release outside the list simply clears it.
    fn present_pending_row_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some((path, folder, at)) = self.pending_row_menu.take() {
            self.open_row_menu(&path, folder, at, w, cx);
        }
    }

    fn open_row_menu(
        &mut self,
        p: &Path,
        _folder: bool,
        at: Point<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #332: a secondary click inside the selection preserves it, so the
        // descriptor receives the whole ordered slice with per-item
        // metadata; an unselected row was already collapsed to itself by
        // `secondary_select`, yielding a single-member slice.
        let ordered: Vec<PathBuf> = if self.selection.contains(p) {
            let selectable: Vec<PathBuf> = self.rows.iter().map(|r| r.path.clone()).collect();
            self.selection.ordered_selected(&selectable)
        } else {
            vec![p.to_path_buf()]
        };
        let targets = self.explorer_targets(&ordered);
        // #324: the Open With submenu rows are discovered across the whole
        // slice, intersected so only handlers for every member list.
        let open_with_apps: Vec<String> = crate::open_with::discover_apps(&ordered)
            .iter()
            .filter_map(|row| match row {
                crate::open_with::SubmenuItem::App { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        let applies = |operation| omni_core::convert::batch_applicable(&ordered, operation);
        let flags = ExplorerMenuFlags {
            batch_convert_available: applies(omni_core::convert::OperationKind::Convert),
            batch_optimize_available: applies(omni_core::convert::OperationKind::Optimize),
            compress_pdfs_available: omni_core::pdf_compress::selection_applicable(&ordered),
            repair_pdf_available: ordered.first().is_some_and(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                    && path.is_file()
            }),
            watermark_available: applies(omni_core::convert::OperationKind::Watermark),
            stills_available: omni_core::thumbnail::applicable(&ordered),
            merge_sheets_available: omni_core::sheet_convert::merge_applicable(&ordered),
            bates_available: omni_core::pdf_stamp::numberable(&ordered),
            combine_images_available: omni_core::images_to_pdf::combinable(&ordered),
            merge_pdfs_available: omni_core::pdf_merge::selection_applicable(&ordered),
            pdf_pipeline_available: ordered.iter().all(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                    && path.is_file()
            }),
            compare_pdfs_available: omni_core::pdf_compare::selection_applicable(&ordered),
            metadata_edit_available: ordered
                .iter()
                .all(|path| omni_core::metadata_io::EditTarget::of(path).is_some()),
            audio_tags_available: ordered
                .iter()
                .all(|path| omni_core::audio_tags::is_taggable(path)),
            merge_audio_available: ordered.len() >= 2
                && ordered.iter().all(|path| crate::audio_join::is_audio(path)),
            ..self.explorer_menu_flags()
        };
        let descriptor =
            build_explorer_menu_multi(&targets, flags, &open_with_apps, &mut |action, hint| {
                explorer_menu_hint(action, hint, w)
            });
        self.present_explorer_menu(descriptor, p, at, w, cx);
    }

    /// Per-item menu metadata for `paths`.
    fn explorer_targets(&self, paths: &[PathBuf]) -> Vec<ExplorerTarget> {
        #[cfg(test)]
        crate::file_target::STATTED.set(crate::file_target::STATTED.get() + paths.len());
        paths
            .iter()
            .map(|path| {
                let fixed_location = self.is_fixed(path);
                ExplorerTarget {
                    fixed_location,
                    ..ExplorerTarget::for_path(
                        path,
                        path.is_dir(),
                        !fixed_location && self.roots.contains(path),
                        self.favorites.contains(path),
                    )
                }
            })
            .collect()
    }

    /// Snapshot of whether the current selection enables each mirrored
    /// Explorer command, built with one target probe and menu pass.
    pub(crate) fn selection_gate(&self) -> SelectionGate {
        let paths = self.selected_paths();
        let delete_or_duplicate = !paths.iter().any(|p| self.is_fixed(p));
        let descriptor = build_explorer_menu_multi(
            &self.explorer_targets(&paths),
            self.explorer_menu_flags(),
            &[],
            &mut |_, _| None,
        );
        let enabled = |action| {
            descriptor
                .items()
                .any(|item| item.command == action && item.enabled)
        };
        SelectionGate {
            rename: enabled(ExplorerMenuAction::Rename),
            move_to_folder: enabled(ExplorerMenuAction::MoveToFolder),
            quick_look: enabled(ExplorerMenuAction::QuickLook),
            copy: enabled(ExplorerMenuAction::Copy),
            cut: enabled(ExplorerMenuAction::Cut),
            terminal_here: enabled(ExplorerMenuAction::TerminalHere),
            delete_or_duplicate,
        }
    }

    /// Whether the current selection's context menu would enable the item a
    /// unified command mirrors, so palette rows apply exactly when it does.
    /// Commands without such an item are always allowed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn selection_allows(&self, cmd: &crate::commands::Command) -> bool {
        self.selection_gate().allows(cmd)
    }

    /// Live capability flags shared by the row and background menus (#310).
    fn explorer_menu_flags(&self) -> ExplorerMenuFlags {
        ExplorerMenuFlags {
            clipboard_occupied: CLIP.with_borrow(|c| c.is_some()),
            undo_available: !self.undo.is_empty(),
            ..Default::default()
        }
    }

    /// The folder a background (empty-space) menu targets (#310): the
    /// directory tab's current directory, else the sidebar's selected folder,
    /// else the first workspace root, else home.
    fn background_target(&self) -> PathBuf {
        self.history
            .current()
            .map(Path::to_path_buf)
            .or_else(|| self.selected.clone().filter(|p| p.is_dir()))
            .or_else(|| self.roots.first().cloned())
            .unwrap_or_else(home)
    }

    /// #310: present the unified canonical menu on an empty-space secondary
    /// click. The same descriptor builder in background mode targets the
    /// surface's folder, so only the background-applicable subset appears and
    /// presentation is identical to the row menu.
    fn open_background_menu(&mut self, at: Point<Pixels>, w: &mut Window, cx: &mut Context<Self>) {
        let dir = self.background_target();
        let target = ExplorerTarget::for_path(&dir, true, self.roots.contains(&dir), false);
        let descriptor = build_explorer_menu(
            &target,
            self.explorer_menu_flags(),
            true,
            &[],
            &mut |action, hint| explorer_menu_hint(action, hint, w),
        );
        self.present_explorer_menu(descriptor, &dir, at, w, cx);
    }

    /// Shared presentation for both menu variants (#306, #310): native
    /// AppKit at the pointer on macOS, the guarded GPUI popup elsewhere.
    fn present_explorer_menu(
        &mut self,
        mut descriptor: MenuDescriptor<ExplorerMenuAction>,
        p: &Path,
        at: Point<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        descriptor.retain(|action| {
            use crate::commands::Command as WorkspaceCommand;
            let command = match action {
                ExplorerMenuAction::OpenWithApp(_) | ExplorerMenuAction::OpenWithOther => {
                    WorkspaceCommand::OpenWith
                }
                ExplorerMenuAction::Share => WorkspaceCommand::Share,
                ExplorerMenuAction::QuickLook => WorkspaceCommand::QuickLook,
                ExplorerMenuAction::MoveToTrash => WorkspaceCommand::DeleteFile,
                _ => return true,
            };
            crate::platform::offers(&command)
        });
        #[cfg(target_os = "macos")]
        {
            // Present the popup from a spawned task that yields once and
            // then tracks with NO App borrow held (see
            // `native_menu::present_deferred`): the nested AppKit tracking
            // loop services the main dispatch queue, so a pending foreground
            // task — a live terminal's PTY pump — polls during it, and a
            // borrow held across the loop aborts that poll's
            // `AsyncApp::update_entity` (#337 class). Synchronous
            // presentation or a defer both still sit inside the flush, and
            // AppKit's menu-item validation re-enters GPUI's app-menu
            // handler. The selection forwards through the unified action
            // runner below, borrowing fresh after the popup returns.
            let Some(window_ns) = crate::ui::native_window_view(w).and_then(|v| v.window()) else {
                return;
            };
            let p = p.to_owned();
            crate::native_menu::present_deferred(
                descriptor,
                omni_core::pane_menu::PopupOrigin::Pointer(omni_core::pane_menu::PointerPoint {
                    x: at.x.to_f64(),
                    y: at.y.to_f64(),
                }),
                window_ns,
                w,
                cx,
                move |this, action, w, cx| {
                    if let Some(action) = action {
                        this.run_menu_action(action, &p, w, cx);
                    }
                },
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let weak = cx.weak_entity();
            let target = p.to_owned();
            let builder = move |mut menu: PopupMenu,
                                w: &mut Window,
                                cx: &mut Context<PopupMenu>|
                  -> PopupMenu {
                for entry in &descriptor.entries {
                    menu = match entry {
                        MenuEntry::Separator => menu.separator(),
                        MenuEntry::Item(item) => {
                            let action = item.command;
                            let enabled = item.enabled;
                            let p = target.clone();
                            let weak = weak.clone();
                            menu.item(
                                PopupMenuItem::new(item.label.clone())
                                    .disabled(!enabled)
                                    .on_click(move |_, w, cx| {
                                        if !enabled {
                                            return;
                                        }
                                        let _ = weak.update(cx, |this, cx| {
                                            this.run_menu_action(action, &p, w, cx)
                                        });
                                    }),
                            )
                        }
                        // #324: the Open With submenu; a disabled header
                        // greys in place and never presents its children.
                        MenuEntry::Submenu(sub) => {
                            let rows = sub.items.clone();
                            let (target, weak) = (target.clone(), weak.clone());
                            menu.submenu(sub.label.clone(), w, cx, move |sub_menu, _, _| {
                                let mut m = sub_menu;
                                for item in &rows {
                                    let action = item.command;
                                    let p = target.clone();
                                    let weak = weak.clone();
                                    m = m.item(PopupMenuItem::new(item.label.clone()).on_click(
                                        move |_, w, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.run_menu_action(action, &p, w, cx)
                                            });
                                        },
                                    ));
                                }
                                m
                            })
                        }
                    };
                }
                menu
            };
            let menu = PopupMenu::build(w, cx, builder);
            self.ctrl_menu_dismiss = Some(cx.subscribe(&menu, {
                move |this, _, _: &gpui::DismissEvent, cx| {
                    this.ctrl_menu = None;
                    this.ctrl_menu_dismiss = None;
                    cx.notify();
                }
            }));
            self.ctrl_menu = Some((at, menu));
            cx.notify();
        }
    }
    /// Dispatch a unified workspace command carrying the menu's explicit
    /// targets: the identical `Workspace::run` path the shortcuts and
    /// palette use — same clipboard format, same transient toast, same MRU
    /// record — with the context menu's own resolution riding the action
    /// instead of being re-derived from focus (#306/#321).
    fn dispatch_explicit(
        &mut self,
        command: crate::commands::Command,
        targets: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        w.dispatch_action(
            Box::new(crate::commands::RunExplicit { command, targets }),
            cx,
        );
        cx.notify()
    }

    /// #306: dispatch a canonical menu action end to end. Placeholder
    /// actions (Open With, Get Info) stay disabled in the builder, so no
    /// dispatch path exists until their slices land.
    fn run_menu_action(
        &mut self,
        action: ExplorerMenuAction,
        p: &Path,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ExplorerMenuAction::EditMetadata => self.dispatch_explicit(
                crate::commands::Command::EditMetadata,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::ExportMetadata => self.dispatch_explicit(
                crate::commands::Command::ExportMetadata,
                vec![p.to_path_buf()],
                w,
                cx,
            ),
            ExplorerMenuAction::ExportMetadataCsv | ExplorerMenuAction::ExportMetadataJson => {
                let json = action == ExplorerMenuAction::ExportMetadataJson;
                self.dispatch_explicit(
                    crate::commands::Command::ExportSelectionMetadata(json),
                    self.menu_targets(p),
                    w,
                    cx,
                )
            }
            ExplorerMenuAction::CreateArchive => self.dispatch_explicit(
                crate::commands::Command::CreateArchive,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::BatchConvert => self.dispatch_explicit(
                crate::commands::Command::BatchConvert,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::CombineImages => self.dispatch_explicit(
                crate::commands::Command::CombineImagesToPdf,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::MergePdfs => self.dispatch_explicit(
                crate::commands::Command::MergeSelectedPdfs,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::PdfPipeline => self.dispatch_explicit(
                crate::commands::Command::RunPdfPipeline,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::ComparePdfs => self.dispatch_explicit(
                crate::commands::Command::ComparePdfs,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::BatesNumber => self.dispatch_explicit(
                crate::commands::Command::BatesNumberPdfs,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::MergeSheets => self.dispatch_explicit(
                crate::commands::Command::MergeSheets,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::Watermark => self.dispatch_explicit(
                crate::commands::Command::WatermarkImage,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::GenerateThumbnail => self.dispatch_explicit(
                crate::commands::Command::GenerateThumbnail,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::CreateContactSheet => self.dispatch_explicit(
                crate::commands::Command::CreateContactSheet,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::EditAudioMetadata => self.dispatch_explicit(
                crate::commands::Command::EditAudioMetadata,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::MergeAudio => self.dispatch_explicit(
                crate::commands::Command::MergeAudio,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::BatchOptimize => self.dispatch_explicit(
                crate::commands::Command::BatchOptimize,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::CompressPdfs => self.dispatch_explicit(
                crate::commands::Command::CompressSelectedPdfs,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::RepairPdf => self.dispatch_explicit(
                crate::commands::Command::RepairPdf,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::Open => {
                // #335: a multi-selection opens as one batch through the
                // same seam the keyboard and command paths use; single-item
                // falls through to the ordinary open.
                if self.batch_open(p, cx) {
                    cx.notify();
                    return;
                }
                if p.is_dir() {
                    if self.history.current().is_none() {
                        // Sidebar folder: expand and enter like a
                        // double-click (#304's ExpandNavigateTree path).
                        if self.expanded.insert(p.to_owned()) {
                            self.refresh(cx);
                        }
                        cx.emit(FileEvent::Navigate(p.to_owned()));
                    } else {
                        self.navigate(p.to_owned(), cx)
                    }
                } else if self.history.current().is_none() {
                    // #228: sidebar menu Open goes through the
                    // non-focus-stealing seam.
                    cx.emit(FileEvent::SidebarOpen(p.to_owned()))
                } else {
                    cx.emit(FileEvent::Open(p.to_owned(), false))
                }
            }
            ExplorerMenuAction::ShowInFinder => {
                // #322: the unified command reports failure through the
                // transient toast and records the same MRU entry as the
                // shortcut and palette — never the inline error banner.
                self.dispatch_explicit(
                    crate::commands::Command::ShowInFinder,
                    self.menu_targets(p),
                    w,
                    cx,
                )
            }
            ExplorerMenuAction::OpenInDefaultBrowser => self.dispatch_explicit(
                crate::commands::Command::OpenInDefaultBrowser,
                self.menu_targets(p),
                w,
                cx,
            ),
            ExplorerMenuAction::Share => {
                // #464: the native Share Sheet over the menu targets — the
                // unified dispatch resolves and gates exactly like Show in
                // Finder; the system picker owns the actual sharing.
                self.dispatch_explicit(crate::commands::Command::Share, self.menu_targets(p), w, cx)
            }
            ExplorerMenuAction::CopyPath => {
                // #319/#335: the whole menu-target slice — a single row or a
                // preserved multi-selection — rides the unified dispatch, so
                // the clipboard format, the `N paths copied` pill and the
                // MRU match the shortcut and palette exactly.
                self.dispatch_explicit(
                    crate::commands::Command::CopyPath,
                    self.menu_targets(p),
                    w,
                    cx,
                )
            }
            ExplorerMenuAction::CopyPosixPath => {
                // #320/#335: same unified dispatch as Copy Path, POSIX-quoted.
                self.dispatch_explicit(
                    crate::commands::Command::CopyPosixPath,
                    self.menu_targets(p),
                    w,
                    cx,
                )
            }
            ExplorerMenuAction::CopyName => {
                // #307/#335: same unified dispatch as Copy Path, names only.
                self.dispatch_explicit(
                    crate::commands::Command::CopyName,
                    self.menu_targets(p),
                    w,
                    cx,
                )
            }
            ExplorerMenuAction::MoveToTrash => {
                self.selected = Some(p.to_owned());
                w.focus(&self.focus, cx);
                w.dispatch_action(
                    Box::new(crate::commands::Run {
                        command: crate::commands::Command::DeleteFile,
                    }),
                    cx,
                );
                cx.notify()
            }
            ExplorerMenuAction::Rename => {
                self.run_verb(crate::commands::Command::RenameFile, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Duplicate => self.command(Duplicate, p.to_owned(), w, cx),
            ExplorerMenuAction::QuickLook => {
                self.run_verb(crate::commands::Command::QuickLook, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::NewFile => {
                self.run_verb(crate::commands::Command::NewFile, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::NewFolder => {
                self.run_verb(crate::commands::Command::NewFolder, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Pin | ExplorerMenuAction::Unpin => {
                self.command(Pin, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::RemoveFromWorkspace => self.command(Remove, p.to_owned(), w, cx),
            ExplorerMenuAction::MoveToFolder => {
                self.run_verb(crate::commands::Command::MoveToFolder, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Copy => {
                self.run_verb(crate::commands::Command::CopyFiles, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Cut => {
                self.run_verb(crate::commands::Command::CutFiles, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Paste => {
                self.run_verb(crate::commands::Command::PasteFiles, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::TerminalHere => {
                self.run_verb(crate::commands::Command::TerminalHere, p.to_owned(), w, cx)
            }
            ExplorerMenuAction::Undo => self.command(Undo, p.to_owned(), w, cx),
            ExplorerMenuAction::GetInfo => {
                // #309: unified Get Info routes through the workspace
                // dispatcher like Move to Trash: focus this surface, select
                // the explicit target, then dispatch. The shell opens the
                // Inspector if closed and binds the ephemeral
                // inspected-path override.
                self.selected = Some(p.to_owned());
                w.focus(&self.focus, cx);
                w.dispatch_action(
                    Box::new(crate::commands::Run {
                        command: crate::commands::Command::GetInfo,
                    }),
                    cx,
                );
                cx.notify()
            }
            ExplorerMenuAction::OpenWith => {
                // #324/#332: the flat slot became the submenu header — the
                // builder never emits it as an invokable item and the native
                // layer resolves only child rows, so this arm is unreachable
                // on any dispatch path.
            }
            ExplorerMenuAction::OpenWithApp(ix) => {
                // #324: launch the chosen submenu application with the
                // explicit row target (or preserved multi-selection). The
                // discovery list re-resolves at dispatch time; the modal
                // menu means the registry cannot have changed meaningfully.
                let files = self.menu_targets(p);
                let app = crate::open_with::discover_apps(&files)
                    .iter()
                    .filter_map(|row| match row {
                        crate::open_with::SubmenuItem::App { app, .. } => Some(app.clone()),
                        _ => None,
                    })
                    .nth(ix);
                let Some(app) = app else { return };
                if !crate::open_with::launch_with_app(&app.bundle_path, &files) {
                    self.error = Some(format!(
                        "Open With failed for {}: {}",
                        app.name,
                        crate::open_with::failure_message(&files)
                    ));
                }
            }
            ExplorerMenuAction::OpenWithOther => {
                // #324: the `Other…` row drives #323's native picker flow
                // with the explicit targets.
                let files = self.menu_targets(p);
                crate::open_with::pick_and_launch(
                    files.clone(),
                    w,
                    cx,
                    move |this, outcome, cx| {
                        if outcome == crate::open_with::PickerOutcome::Failed {
                            this.error = Some(crate::open_with::failure_message(&files));
                            cx.notify();
                        }
                    },
                );
            }
        }
        cx.notify()
    }
    /// #324: the explicit targets a context-menu invocation acts on: the
    /// preserved multi-selection when the right-clicked row belongs to it,
    /// else the row alone. Callers pass these straight into the shared
    /// reveal/open helpers instead of re-deriving focus.
    fn menu_targets(&self, p: &Path) -> Vec<PathBuf> {
        if self.selection.len() > 1 && self.selection.contains(p) {
            let selectable = super::listing::selectable_paths(&self.rows);
            self.selection.ordered_selected(&selectable)
        } else {
            vec![p.to_owned()]
        }
    }
    /// Drop point for an internal file drag (#295, #271, #334). The payload
    /// carries one path or the whole ordered selection: a single path keeps
    /// the original semantics — favorite-to-favorite is a pure pin reorder,
    /// everything else validates before any filesystem work, and a non-folder
    /// target (a favorited file hit by a non-favorite drag) is a silent
    /// no-op. A multi-selection dropped onto a folder transfers every item
    /// through `transfer_many`, so descendant pruning applies and the move
    /// lands as one compound undoable `Batch` operation (#333); ⌥ still
    /// flips the drag into a copy batch.
    fn drag_drop(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        source_is_favorite: bool,
        target_is_favorite: bool,
        target_is_folder: bool,
        alt: bool,
        cx: &mut Context<Self>,
    ) {
        if let [source] = sources.as_slice() {
            let source = source.clone();
            if source_is_favorite && target_is_favorite {
                self.reorder_favorites(&source, &dest, cx);
                return;
            }
            if !target_is_folder {
                return;
            }
            self.transfer(
                source,
                dest,
                true,
                source_is_favorite,
                target_is_favorite,
                alt,
                cx,
            );
            return;
        }
        if !target_is_folder || sources.is_empty() {
            return;
        }
        if !alt && sources.iter().any(|p| self.is_fixed(p)) {
            cx.emit(FileEvent::Error("Can't move a sidebar location".to_owned()));
            return;
        }
        self.transfer_many(sources, dest, !alt, cx)
    }
    /// #334 windowed-test seam: drop an internal drag payload exactly as the
    /// row and background drop handlers do.
    #[cfg(test)]
    pub(crate) fn drag_drop_for_test(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_drop(sources, dest, false, false, true, false, cx)
    }
    fn finder_drop(&mut self, d: &ExternalPaths, to: Option<PathBuf>, cx: &mut Context<Self>) {
        if let Some(to) = to {
            if let [p] = d.paths() {
                self.transfer(p.clone(), to, false, false, false, false, cx)
            } else {
                self.error = Some("Drop one item at a time".into());
                cx.notify()
            }
        } else {
            for p in d.paths() {
                if p.is_dir() {
                    self.add_root(p.clone(), cx)
                } else {
                    cx.emit(FileEvent::Open(p.clone(), false))
                }
            }
        }
    }
    /// The Add Folder dialog card (#273): the "Add folder" label (never
    /// "Path"), the pre-filled input with the descriptive placeholder, the
    /// inline validation error directly beneath the field, and the Add
    /// (primary) / Cancel buttons. Sized to narrow sidebar widths: column
    /// flex with `min_w_0` + `truncate`, no horizontal overflow.
    fn add_folder_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.add_dialog.as_ref() else {
            return div().into_any_element();
        };
        let mut card = div()
            .id("add-folder-dialog")
            .role(Role::Dialog)
            .aria_label(dialog.label())
            .mx_2()
            .my_1()
            .p_2()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_lg()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(dialog.label()),
            )
            .child(
                Input::new(&self.add_input)
                    .small()
                    .aria_label(dialog.label()),
            );
        if let Some(err) = &dialog.error {
            card = card.child(
                div()
                    .id("add-folder-error")
                    .truncate()
                    .text_color(cx.theme().danger)
                    .child(LiveRegion::new("add-folder-error-text", err.clone()).assertive()),
            );
        }
        // Spec #778: the dialog action row — Cancel first, the main action
        // last, right-aligned.
        card.child(crate::ui::action_row(vec![
            crate::ui::labeled_button("add-folder-cancel", gpui_component::Size::Small)
                .label("Cancel")
                .on_click(cx.listener(|this, _, w, cx| this.cancel_add_dialog(w, cx)))
                .into_any_element(),
            crate::ui::labeled_button("add-folder-add", gpui_component::Size::Small)
                .primary()
                .label("Add")
                .on_click(cx.listener(|this, _, w, cx| {
                    let value = this.add_input.read(cx).value().to_string();
                    this.submit_add_dialog(&value, w, cx);
                }))
                .into_any_element(),
        ]))
        .into_any_element()
    }

    /// The Explorer `+` creation button (#274): a compact `＋` control that
    /// captures its live window-relative bounds at paint time and opens the
    /// three-item native creation menu anchored beneath itself. While the
    /// menu is open the button shows the active accent styling; the menu's
    /// selection or dismissal clears it (#274's highlight contract).
    fn creation_button(&self, cx: &mut Context<Self>) -> Div {
        let creation_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>> = std::rc::Rc::new(
            std::cell::Cell::new(Bounds::new(Point::default(), Size::default())),
        );
        let open_creation = cx.listener({
            let creation_bounds = creation_bounds.clone();
            move |this, _, w, cx| {
                let bounds = creation_bounds.get();
                this.open_creation_menu(
                    omni_core::pane_menu::TriggerRect {
                        x: bounds.origin.x.to_f64(),
                        y: bounds.origin.y.to_f64(),
                        width: bounds.size.width.to_f64(),
                        height: bounds.size.height.to_f64(),
                    },
                    w,
                    cx,
                );
            }
        });
        let hover = crate::ui::hover_fill(cx);
        div()
            .relative()
            .flex_shrink_0()
            // Capture the trigger button's live window-relative bounds at
            // paint time so the native popup anchors beneath `+` even after
            // window resizes, moves, or narrow sidebars.
            .child(
                canvas(
                    {
                        let creation_bounds = creation_bounds.clone();
                        move |bounds, _, _| creation_bounds.set(bounds)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .id("add-root")
                    .role(Role::Button)
                    .aria_label("Create")
                    .px_1()
                    .rounded_sm()
                    .truncate()
                    .text_size(px(16.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    // Active highlight while the creation menu is open.
                    .when(self.creation_menu_open(), |s| {
                        crate::ui::selected_surface(s, cx)
                    })
                    .child(if cfg!(target_os = "macos") {
                        "＋"
                    } else {
                        // Few fonts elsewhere have the wide one.
                        "+"
                    })
                    .on_click(open_creation)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new("Create").build(window, cx)
                    }),
            )
    }

    fn toolbar(&self, _w: &Window, cx: &mut Context<Self>) -> Div {
        let mut bar = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(30.))
            .flex_shrink_0()
            .overflow_hidden();
        let current = self
            .history
            .current()
            .map(Path::to_path_buf)
            .or_else(|| self.roots.first().cloned())
            .unwrap_or_else(home);
        let hover = crate::ui::hover_fill(cx);
        // Built before the `button` helper captures `cx` immutably via its
        // listeners; the creation button needs its own mutable listener.
        let creation = self.creation_button(cx);
        let button = |id: usize, label: String, cmd, p: PathBuf| {
            div()
                .id(("file-control", id))
                .role(Role::Button)
                .px_1()
                .rounded_sm()
                .truncate()
                .hover(move |s| s.bg(hover))
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, w, cx| this.command(cmd, p.clone(), w, cx)))
        };
        // #302: tooltip labels and their shortcut glyphs come from the shared
        // Explorer shortcut table (#300) via the #299 formatter.
        let tip = |label: &str, action: &str| {
            crate::shortcuts_sheet::explorer_tooltip(label, action).to_owned()
        };
        let tooltip = |text: String| {
            move |window: &mut gpui::Window, cx: &mut gpui::App| {
                gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
            }
        };
        if let Some(dir) = self.history.current() {
            let nav = [
                ("‹", "Back", "Go Back", Back, self.history.can_go_back()),
                (
                    "›",
                    "Forward",
                    "Go Forward",
                    Forward,
                    self.history.can_go_forward(),
                ),
                (
                    "↑",
                    "Enclosing Folder",
                    "Open Enclosing Folder",
                    Up,
                    dir.parent().is_some(),
                ),
            ];
            for (i, (glyph, label, action, cmd, enabled)) in nav.into_iter().enumerate() {
                let current = current.clone();
                // #279: the arrows keep their slot in the bar whether enabled
                // or not (no layout shift), but a disabled control renders
                // dimmed with a default cursor, no hover highlight and —
                // because no click handler is mounted at all — completely
                // ignores left-clicks, right-clicks, Control-clicks and
                // press-and-hold gestures. `command` re-checks the same
                // model flags so stray dispatches stay inert too.
                let control = div()
                    .id(("file-control", i))
                    .role(gpui::Role::Button)
                    .aria_label(tip(label, action))
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .truncate()
                    .text_size(px(16.))
                    .tooltip(tooltip(tip(label, action)));
                bar = bar.child(if enabled {
                    // #283: Back/Forward mount the history-menu triggers —
                    // right-click, ⌃-click, and a 350 ms press-and-hold open
                    // the native menu anchored beneath the arrow, a short
                    // click still steps once. Up keeps the plain on_click.
                    let history_arrow = match cmd {
                        Back => Some(omni_core::nav_gesture::NavArrow::Back),
                        Forward => Some(omni_core::nav_gesture::NavArrow::Forward),
                        _ => None,
                    };
                    let control = control.cursor_pointer().hover(move |s| s.bg(hover));
                    match history_arrow {
                        Some(arrow) => {
                            let workspace = cx.weak_entity();
                            let folder = current.clone();
                            // The arrows step on mouse down and up, which
                            // offers assistive technology nothing to press.
                            let control = control.on_a11y_action(
                                gpui::AccessibleAction::Click,
                                move |_, w, cx| {
                                    let _ = workspace.update(cx, |this, cx| {
                                        this.command(cmd, folder.clone(), w, cx)
                                    });
                                },
                            );
                            let arrow_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>> =
                                std::rc::Rc::new(std::cell::Cell::new(Bounds::new(
                                    Point::default(),
                                    Size::default(),
                                )));
                            let trigger =
                                |bounds: Bounds<Pixels>| omni_core::pane_menu::TriggerRect {
                                    x: bounds.origin.x.to_f64(),
                                    y: bounds.origin.y.to_f64(),
                                    width: bounds.size.width.to_f64(),
                                    height: bounds.size.height.to_f64(),
                                };
                            let down_bounds = arrow_bounds.clone();
                            let right_bounds = arrow_bounds.clone();
                            let ctrl_bounds = arrow_bounds.clone();
                            control
                                .relative()
                                .child(
                                    canvas(
                                        {
                                            let arrow_bounds = arrow_bounds.clone();
                                            move |bounds, _, _| arrow_bounds.set(bounds)
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                                .child(glyph)
                                // #283: the hold starts on mouse-down, not
                                // click, so the 350 ms timer runs while the
                                // button is physically held.
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                                        let pointer_mods = PointerModifiers {
                                            control: crate::platform::mac_control(&e.modifiers),
                                            shift: e.modifiers.shift,
                                            alt: e.modifiers.alt,
                                            platform: crate::platform::secondary(&e.modifiers),
                                        };
                                        if classify_secondary_click(
                                            PointerButton::Left,
                                            pointer_mods,
                                        ) == SecondaryClick::Yes
                                        {
                                            this.nav_gesture.cancel();
                                            this.open_history_menu(
                                                arrow,
                                                trigger(ctrl_bounds.get()),
                                                w,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                            return;
                                        }
                                        this.nav_press(arrow, trigger(down_bounds.get()), w, cx);
                                    }),
                                )
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, w, cx| {
                                        this.nav_release(arrow, w, cx)
                                    }),
                                )
                                .on_mouse_up_out(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, _cx| {
                                        // Released elsewhere: cancel rather
                                        // than step; the #281 machine drops
                                        // menu-consumed holds silently.
                                        this.nav_gesture.cancel();
                                    }),
                                )
                                // Right-click opens the history menu directly.
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, _, w, cx| {
                                        this.nav_gesture.cancel();
                                        this.open_history_menu(
                                            arrow,
                                            trigger(right_bounds.get()),
                                            w,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                )
                                // Pointer leaving cancels any in-flight hold.
                                .on_hover(cx.listener(move |this, over: &bool, _, _cx| {
                                    if !*over {
                                        this.nav_gesture.cancel();
                                    }
                                }))
                        }
                        None => {
                            control
                                .child(glyph)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.command(cmd, current.clone(), w, cx)
                                }))
                        }
                    }
                    .a11y_disabled(false)
                } else {
                    control
                        .cursor_default()
                        .opacity(0.35)
                        .child(glyph)
                        .a11y_disabled(true)
                });
            }
            let mut crumbs = div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .overflow_hidden();
            // #275: editing mode hides the breadcrumb in place and shows the
            // `Path` label beside a dedicated input, pre-filled and fully
            // selected — no Go button and no duplicate second row.
            if self.path_edit.is_some() {
                crumbs = crumbs.child("Path").child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.path_input).small().aria_label("Path")),
                );
            } else {
                // #275: width-aware derivation — narrow panes show fewer
                // segments and long names truncate gracefully.
                let count = if self.width > px(550.) { 5 } else { 2 };
                let line = omni_core::path_bar::derive_breadcrumbs(dir, count, CRUMB_MAX_CHARS);
                if line.elided_leading {
                    crumbs = crumbs.child(div().text_color(cx.theme().muted_foreground).child("…"));
                }
                let leaf = line.segments.len().saturating_sub(1);
                for (i, segment) in line.segments.iter().enumerate() {
                    if i > 0 {
                        crumbs =
                            crumbs.child(div().text_color(cx.theme().muted_foreground).child("›"));
                    }
                    let path = segment.path.clone();
                    crumbs = crumbs.child(
                        div()
                            .id(("crumb", i))
                            .role(Role::Button)
                            .aria_label(segment.name.clone())
                            .truncate()
                            .px_1()
                            .rounded_sm()
                            .hover(move |s| s.bg(hover))
                            .child(segment.name.clone())
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if i == leaf {
                                    // The active segment reveals the in-place
                                    // path editor.
                                    this.begin_path_edit(w, cx)
                                } else {
                                    this.navigate(path.clone(), cx)
                                }
                            })),
                    );
                }
                // Trailing empty space in the bar also reveals the editor;
                // stopping propagation keeps the surface's focus grab from
                // swallowing the click.
                crumbs = crumbs.child(
                    div()
                        .id("crumb-spacer")
                        .flex_1()
                        .h_full()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, cx| {
                                this.begin_path_edit(w, cx);
                                cx.stop_propagation();
                            }),
                        ),
                );
            }
            bar = bar.child(crumbs);
        } else {
            // #277: the sidebar's primary root-header slot shows the active
            // root as a width-adaptive clickable breadcrumb (no `Path`
            // label, no input, no Go). Editing mode swaps the breadcrumb in
            // place for the `Path` label beside the shared input — same
            // elements as a directory tab, no duplicate location row.
            let root = self.sidebar_active_root();
            if self.path_edit.is_some() {
                bar = bar.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .overflow_hidden()
                        .child("Path")
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.path_input).small().aria_label("Path")),
                        ),
                );
            } else {
                let mut crumbs = div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .font_weight(FontWeight::SEMIBOLD);
                // Narrow sidebars show fewer segments; long names truncate.
                let count = if self.width > px(550.) { 5 } else { 2 };
                let line = omni_core::path_bar::derive_breadcrumbs(&root, count, CRUMB_MAX_CHARS);
                if line.elided_leading {
                    crumbs = crumbs.child(div().text_color(cx.theme().muted_foreground).child("…"));
                }
                let leaf = line.segments.len().saturating_sub(1);
                for (i, segment) in line.segments.iter().enumerate() {
                    if i > 0 {
                        crumbs =
                            crumbs.child(div().text_color(cx.theme().muted_foreground).child("›"));
                    }
                    let path = segment.path.clone();
                    crumbs = crumbs.child(
                        div()
                            .id(("sidebar-crumb", i))
                            .role(Role::Button)
                            .aria_label(segment.name.clone())
                            .truncate()
                            .px_1()
                            .rounded_sm()
                            .hover(move |s| s.bg(hover))
                            .child(segment.name.clone())
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if i == leaf {
                                    // The active segment reveals the editor.
                                    this.begin_path_edit(w, cx)
                                } else {
                                    // An ancestor reveals or adds that
                                    // ancestor directory in the sidebar.
                                    this.reveal(path.clone(), cx)
                                }
                            })),
                    );
                }
                // Trailing empty space in the bar also reveals the editor.
                crumbs = crumbs.child(
                    div()
                        .id("sidebar-crumb-spacer")
                        .flex_1()
                        .h_full()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, w, cx| {
                                this.begin_path_edit(w, cx);
                                cx.stop_propagation();
                            }),
                        ),
                );
                bar = bar.child(crumbs);
            }
            bar = bar.child(creation);
        }
        // #355: the dotfiles control is a compact symbolic Lucide eye in a
        // fixed 22×22 slot beside Refresh, replacing #354's text label.
        // Shown state: the active accent fill and accent foreground of the
        // `+` creation button, with hover gated to the inactive state so
        // hovering never washes out the highlight. Hidden state: a quiet
        // transparent slot with a muted crossed eye and a subtle hover.
        // Both dispatch the unified Toggle Hidden Files workspace command;
        // the tooltip resolves live from the window's keymap so Settings
        // overrides flow in automatically.
        let hidden = self.hidden;
        bar.child(
            div()
                .id("file-control-4")
                .role(Role::Button)
                .aria_label(crate::files::hidden_files_tooltip(hidden, _w))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .border_color(gpui::transparent_black())
                .when(hidden, |el| crate::ui::selected_surface(el, cx))
                .when(!hidden, |el| {
                    el.hover(move |s| s.bg(hover))
                        .text_color(cx.theme().muted_foreground)
                })
                .child(
                    Icon::new(if hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    })
                    .size(px(14.)),
                )
                .on_click(cx.listener(|_, _, w, cx| {
                    w.dispatch_action(
                        Box::new(crate::commands::Run {
                            command: crate::commands::Command::ToggleHiddenFiles,
                        }),
                        cx,
                    );
                }))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(crate::files::hidden_files_tooltip(
                        hidden, window,
                    ))
                    .build(window, cx)
                }),
        )
        .child(
            button(5, "↻".into(), Refresh, current.clone())
                .aria_label(tip("Refresh", "Refresh"))
                .tooltip(tooltip(tip("Refresh", "Refresh"))),
        )
        .child(
            button(6, "•••".into(), Location, current.clone())
                .aria_label(tip("More Actions", ""))
                .tooltip(tooltip(tip("More Actions", "")))
                .context_menu(self.menu(current, true, true, cx)),
        )
    }
}

impl Render for Files {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let dir = self.history.current().map(Path::to_path_buf);
        let target = dir.clone();
        let mut root = div()
            .id("files")
            .role(Role::Group)
            .aria_label("Files")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .key_context(crate::command_registry::KEY_CTX_FILES)
            .track_focus(&self.focus)
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(cx.theme().foreground)
            .bg(if self.history.current().is_none() {
                cx.theme().muted
            } else {
                cx.theme().background
            })
            .on_key_down(cx.listener(Self::key))
            // #227: clicking anywhere inside the Explorer surface — including
            // empty space beneath the rows — gives it keyboard focus, but
            // never steals it from an active inline input field (#275
            // includes the path bar).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, w, cx| {
                    if !this.input.focus_handle(cx).is_focused(w)
                        && !this.path_input.focus_handle(cx).is_focused(w)
                    {
                        w.focus(&this.focus, cx);
                    }
                }),
            )
            .on_drop(cx.listener(move |this, d: &ExternalPaths, _, cx| {
                this.finder_drop(d, dir.clone(), cx);
                cx.stop_propagation()
            }))
            .on_drop(cx.listener(move |this, d: &Drag, w, cx| {
                if d.cancelled {
                    return;
                }
                if let Some(p) = target.clone() {
                    this.drag_drop(
                        d.paths.clone(),
                        p,
                        d.favorite_origin,
                        false,
                        true,
                        w.modifiers().alt,
                        cx,
                    )
                }
            }))
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.width != bounds.size.width {
                                this.width = bounds.size.width;
                                // GPUI drops a notify made while drawing.
                                let view = cx.entity_id();
                                cx.defer(move |cx| cx.notify(view));
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .w_full()
                .h(px(0.)),
            )
            .child(self.toolbar(w, cx));
        // #273: the dedicated Add Folder dialog card sits directly beneath
        // the Explorer header: label, pre-filled input, inline validation
        // error, and Add / Cancel buttons.
        if self.add_dialog.is_some() {
            root = root.child(self.add_folder_card(cx));
        }
        // #275: the path bar's inline validation error sits directly
        // beneath the path input, in the theme's danger color, and is
        // separate from general file-operation errors (`self.error`).
        if let Some(err) = self.path_edit.as_ref().and_then(|e| e.error.clone()) {
            root = root.child(
                div()
                    .id("path-error")
                    .px_2()
                    .text_color(cx.theme().danger)
                    .truncate()
                    .child(LiveRegion::new("path-error-text", err).assertive()),
            );
        }
        let inline_slot = inline_new_folder_slot(
            self.edit.as_ref(),
            self.history.current().is_none(),
            &self.rows,
        );
        // #372: an active Rename renders inline inside its row instead of
        // the top-bar input strip; every other command keeps the strip.
        let rename_inline_active = inline_rename_slot(
            self.edit.as_ref(),
            self.selected_section,
            self.selected_band,
            &self.rows,
        )
        .is_some();
        if inline_slot.is_none()
            && !rename_inline_active
            && let Some((cmd, _)) = &self.edit
        {
            let label = match cmd {
                EditKind::NewFile => "New file",
                EditKind::NewFolder => "New folder",
                EditKind::Rename => "Rename",
                EditKind::Move => "Move to",
            };
            root = root.child(
                div()
                    .flex()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .child(label)
                    .child(Input::new(&self.input).small().aria_label(label)),
            );
        }
        if let Some(err) = self.error.clone() {
            root = root.child(
                div()
                    .id("file-error")
                    .px_2()
                    .text_color(cx.theme().danger)
                    .child(LiveRegion::new("file-error-text", err).assertive())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        cx.notify()
                    })),
            )
        }
        // Header and rows are one table, or the sidebar's rows one tree.
        let mut listing = div().id("listing").flex_1().min_h_0().flex().flex_col();
        listing = match self.history.current() {
            Some(dir) => {
                let columns = self
                    .column_layout
                    .resolve(f32::from(self.width), HORIZONTAL_CHROME)
                    .visible
                    .len();
                listing
                    .role(Role::Table)
                    .aria_label(name(dir))
                    .aria_row_count(self.rows.len() + 1)
                    .aria_column_count(columns + 1)
            }
            None => listing.role(Role::Tree).aria_label("Files"),
        };
        if let Some(dir) = self.history.current().map(Path::to_path_buf) {
            // #226: the header carries an interactive resize handle on every
            // interior column border plus the trailing boundary. Handles are
            // zero-width (6px target, -3px margins) so header and data rows
            // stay perfectly aligned while widths come from the live layout.
            let resolved = self
                .column_layout
                .resolve(f32::from(self.width), HORIZONTAL_CHROME);
            let snapshot = self
                .column_layout
                .start_drag(f32::from(self.width), HORIZONTAL_CHROME);
            let start_x = Arc::new(Mutex::new(px(0.)));
            let mut header = div()
                .id("columns")
                .role(Role::Row)
                .aria_row_index(0)
                .flex()
                .items_center()
                .px_2()
                .h(px(24.))
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().muted_foreground)
                .child(
                    self.sort_header(
                        DirectoryColumn::Name,
                        div()
                            .flex_1()
                            .child(self.header_label(DirectoryColumn::Name)),
                        cx,
                    ),
                );
            for (i, col) in resolved.visible.iter().enumerate() {
                let border = if i == 0 {
                    ColumnBorder::Interior(DirectoryColumn::Name)
                } else {
                    ColumnBorder::Interior(resolved.visible[i - 1].column)
                };
                let id = match i {
                    0 => "col-border-0",
                    1 => "col-border-1",
                    _ => "col-border-2",
                };
                header =
                    header.child(self.border_handle(id, border, snapshot.clone(), &start_x, cx));
                let cell = directory_cell(
                    col,
                    self.header_label(col.column),
                    cx.theme().muted_foreground,
                );
                header = header.child(self.sort_header(col.column, cell, cx));
            }
            if !resolved.visible.is_empty() {
                header = header.child(self.border_handle(
                    "col-border-end",
                    ColumnBorder::Boundary,
                    snapshot,
                    &start_x,
                    cx,
                ));
            }
            listing = listing.child(header.context_menu(self.menu(dir, true, true, cx)));
        }
        let total_rows = self.rows.len() + usize::from(inline_slot.is_some());
        let dir_tab = self.history.current().is_some();
        // #328: the live marquee rectangle in content coordinates, drawn as
        // a decoration so the list's content mask clips it to the viewport.
        let marquee_overlay = self.marquee.as_ref().filter(|m| m.active).map(|m| {
            let scroll_top = -f32::from(self.scroll.0.borrow().base_handle.offset().y);
            let lo = m.start_y.min(m.current_y) + scroll_top;
            let hi = m.start_y.max(m.current_y) + scroll_top;
            let mut color = cx.theme().accent;
            color.a = 0.25;
            MarqueeOverlay {
                top_content: lo,
                height: hi - lo,
                color,
            }
        });
        let mut list = uniform_list(
            "files-list",
            total_rows,
            cx.processor(move |this, range: std::ops::Range<usize>, w, cx| {
                let levels = if w.is_a11y_active() {
                    this.row_levels()
                } else {
                    Vec::new()
                };
                let slot = inline_new_folder_slot(
                    this.edit.as_ref(),
                    this.history.current().is_none(),
                    &this.rows,
                );
                range
                    .filter_map(|i| {
                        if let Some((insert_at, depth)) = slot {
                            if i == insert_at {
                                return Some(this.inline_new_folder_row(depth, cx));
                            }
                            let row_idx = if i > insert_at { i - 1 } else { i };
                            return (row_idx < this.rows.len())
                                .then(|| this.row(row_idx, &levels, cx));
                        }
                        (i < this.rows.len()).then(|| this.row(i, &levels, cx))
                    })
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0()
        .w_full();
        if dir_tab {
            list = list.when_some(marquee_overlay, |l, o| l.with_decoration(o));
        }
        // #265: a directory tab with zero visible entries and no listing
        // error renders a subtle centered empty-folder state. The listing
        // rows stay strictly empty (no placeholder row is ever inserted),
        // keeping footer item counts exact.
        let show_empty_dir_state = dir_tab
            && self.error.is_none()
            && !self.rows.iter().any(|r| super::listing::is_entry(r));
        let list_body: AnyElement = if show_empty_dir_state {
            div()
                .id("dir-empty-state")
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(cx.theme().muted_foreground)
                .text_size(px(13.))
                .child("Empty Folder")
                .into_any_element()
        } else {
            list.into_any_element()
        };
        // The #310 background-menu handlers live on this wrapper (an
        // ancestor of the rows either way): row presses stop propagation,
        // so they still only ever fire on empty space — including over the
        // #265 empty state.
        let list_host = div()
            .id("files-list-host")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            // #310: empty space in the file list presents the background menu.
            // Row clicks stop propagation on mouse-down, so these handlers only
            // ever fire on empty space.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                    w.focus(&this.focus, cx);
                    this.open_background_menu(e.position, w, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                    // #304: Control-left-click is a secondary click on macOS.
                    let pointer_mods = PointerModifiers {
                        control: crate::platform::mac_control(&e.modifiers),
                        shift: e.modifiers.shift,
                        alt: e.modifiers.alt,
                        platform: crate::platform::secondary(&e.modifiers),
                    };
                    if classify_secondary_click(PointerButton::Left, pointer_mods)
                        == SecondaryClick::Yes
                    {
                        w.focus(&this.focus, cx);
                        this.open_background_menu(e.position, w, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .child(list_body);
        // #328: the marquee gesture lives on a stateful wrapper — plain
        // mouse-down/up/move handlers are carried by the wrapper's bubbling,
        // while `on_drag` needs a stateful element. A press that lands inside
        // the rendered rows is a row press that bubbled up — it never starts
        // a marquee, keeping row clicks and drag-and-drop untouched.
        // ⌃-click is a secondary click: the background menu above owns it,
        // not the marquee.
        let list_area = div()
            .id("files-list-area")
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(list_host)
            .when(dir_tab, |a| {
                a.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, w, cx| {
                        let pointer_mods = PointerModifiers {
                            control: crate::platform::mac_control(&e.modifiers),
                            shift: e.modifiers.shift,
                            alt: e.modifiers.alt,
                            platform: crate::platform::secondary(&e.modifiers),
                        };
                        if classify_secondary_click(PointerButton::Left, pointer_mods)
                            == SecondaryClick::Yes
                        {
                            return;
                        }
                        let scroll = this.scroll.0.borrow();
                        let b = scroll.base_handle.bounds();
                        let scroll_top = -f32::from(scroll.base_handle.offset().y);
                        let viewport_top = f32::from(b.top());
                        let content_y = f32::from(e.position.y) - viewport_top + scroll_top;
                        if content_y < this.rows.len() as f32 * ROW_HEIGHT_PX {
                            return;
                        }
                        let selectable: Vec<PathBuf> =
                            this.rows.iter().map(|r| r.path.clone()).collect();
                        w.focus(&this.focus, cx);
                        this.marquee = Some(MarqueeState {
                            start_y: f32::from(e.position.y) - viewport_top,
                            current_y: f32::from(e.position.y) - viewport_top,
                            start_x: f32::from(e.position.x - b.left()),
                            current_x: f32::from(e.position.x - b.left()),
                            viewport_top,
                            additive: crate::platform::secondary(&e.modifiers) || e.modifiers.shift,
                            baseline: this.selection.ordered_selected(&selectable),
                            active: false,
                        });
                        cx.notify();
                    }),
                )
                .on_drag(MarqueeDrag, |_, _, _, cx| cx.new(|_| MarqueeDrag))
                .on_drag_move(cx.listener(|this, e: &DragMoveEvent<MarqueeDrag>, _, cx| {
                    let Some(m) = this.marquee.as_mut() else {
                        return;
                    };
                    let viewport_left =
                        f32::from(this.scroll.0.borrow().base_handle.bounds().left());
                    let y = f32::from(e.event.position.y) - m.viewport_top;
                    let x = f32::from(e.event.position.x) - viewport_left;
                    if !m.active {
                        if !marquee_drag_started(x - m.start_x, y - m.start_y) {
                            return;
                        }
                        m.active = true;
                    }
                    m.current_y = y;
                    m.current_x = x;
                    let scroll_top = -f32::from(this.scroll.0.borrow().base_handle.offset().y);
                    let range = marquee_row_range(
                        m.start_y,
                        m.current_y,
                        scroll_top,
                        ROW_HEIGHT_PX,
                        this.rows.len(),
                    );
                    let baseline = m.baseline.clone();
                    let additive = m.additive;
                    this.apply_marquee(range, &baseline, additive, cx);
                    cx.notify();
                }))
                .on_drop(cx.listener(|this, _: &MarqueeDrag, _, cx| {
                    this.marquee = None;
                    cx.notify();
                }))
                // #328: a release outside the list (over another pane) never
                // reaches `on_drop`/`on_mouse_up`, which would leave the
                // marquee stuck active and let the next Esc revert the
                // committed selection. Commit whatever is on screen instead.
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        if this.marquee.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        // A release before the drag threshold is a plain
                        // empty-space click: clear the selection (#328).
                        if let Some(m) = this.marquee.take() {
                            if !m.active && this.history.current().is_some() {
                                this.selection.clear();
                                this.selected = None;
                                cx.emit(FileEvent::Selected);
                            }
                            cx.notify();
                        }
                    }),
                )
            });
        root = root.child(listing.child(list_area)).when(self.busy, |s| {
            s.child(div().px_2().child(LiveRegion::new("working", "Working…")))
        });
        if w.is_a11y_active() {
            // Said, not shown: the screen already draws these states.
            let entries = self.rows.iter().any(super::listing::is_entry);
            let state = if self.listing && !entries {
                "Loading folder"
            } else if show_empty_dir_state {
                "Empty Folder"
            } else {
                ""
            };
            let selected = match self.selection.len() {
                0 | 1 => String::new(),
                count => format!("{count} items selected"),
            };
            for (id, text) in [
                ("listing-state", state.to_owned()),
                ("selection-count", selected),
            ] {
                root = root.child(
                    LiveRegion::new(id, text)
                        .absolute()
                        .size_0()
                        .overflow_hidden(),
                );
            }
        }
        // #304: the Control-click row menu, anchored at the press point.
        if let Some((at, menu)) = self.ctrl_menu.clone() {
            root = root.child(
                deferred(
                    anchored()
                        .position(at)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu),
                )
                .with_priority(usize::MAX - 1),
            );
        }
        root
    }
}

/// #306: resolve a canonical menu action's shortcut hint live. Registered
/// workspace commands come from the command registry/keymap; Explorer
/// bindings come from the declarative Explorer shortcut table (#300).
/// Falls back to the builder's canonical default hint.
fn explorer_menu_hint(
    action: ExplorerMenuAction,
    default: Option<&str>,
    w: &Window,
) -> Option<String> {
    use crate::commands::Command as WorkspaceCommand;
    use crate::shortcuts_sheet::lookup_explorer_shortcut as lookup;
    // Canonical glyph order matches `commands::shortcut_label` (⌘⇧⌥⌃).
    let key_glyph = |key: &str| match key {
        "space" => "Space".to_string(),
        "backspace" => "⌫".to_string(),
        other if other.chars().count() == 1 => other.to_uppercase(),
        other => other.to_string(),
    };
    let display = |cmd: bool, alt: bool, key: &str| -> Option<String> {
        lookup(cmd, false, alt, key)?;
        let mut hint = String::new();
        if cmd {
            hint.push('⌘');
        }
        if alt {
            hint.push('⌥');
        }
        hint.push_str(&key_glyph(key));
        Some(hint)
    };
    let hint = match action {
        ExplorerMenuAction::CopyPath => {
            crate::commands::resolved_shortcut(WorkspaceCommand::CopyPath, w)
                .or_else(|| default.map(str::to_string))
        }
        ExplorerMenuAction::CopyPosixPath => {
            crate::commands::resolved_shortcut(WorkspaceCommand::CopyPosixPath, w)
                .or_else(|| default.map(str::to_string))
        }
        ExplorerMenuAction::MoveToTrash => {
            crate::commands::resolved_shortcut(WorkspaceCommand::DeleteFile, w)
                .or_else(|| default.map(str::to_string))
        }
        ExplorerMenuAction::ShowInFinder => {
            crate::commands::resolved_shortcut(WorkspaceCommand::ShowInFinder, w)
                .or_else(|| default.map(str::to_string))
        }
        ExplorerMenuAction::GetInfo => {
            crate::commands::resolved_shortcut(WorkspaceCommand::GetInfo, w)
                .or_else(|| display(true, false, "i"))
                .or_else(|| default.map(str::to_string))
        }
        // #374: Rename keeps the builder's resolved ↩ hint (single regular
        // file only) — F2 is retired, so no table lookup runs here.
        ExplorerMenuAction::Duplicate => {
            display(true, false, "d").or_else(|| default.map(str::to_string))
        }
        ExplorerMenuAction::QuickLook => {
            display(false, false, "space").or_else(|| default.map(str::to_string))
        }
        _ => default.map(str::to_string),
    };
    hint.map(|hint| crate::platform::glyphs(&hint))
}

/// One directory-column border: interior (to the right of `left`) or the
/// trailing boundary at the right edge of the last visible column (#226).
#[derive(Clone, Copy, Debug, PartialEq)]
enum ColumnBorder {
    Interior(DirectoryColumn),
    Boundary,
}

/// Drag payload for a column-border handle (#226). The snapshot captured at
/// drag start drives every redistribute, so pointer moves never accumulate
/// rounding drift; `start_x` is captured on mouse-down.
#[derive(Clone)]
struct ColumnResizeDrag {
    border: ColumnBorder,
    snapshot: Arc<DragSnapshot>,
    start_x: Arc<Mutex<Pixels>>,
}

impl Render for ColumnResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// #358: convert a GPUI `Hsla` theme token to the pure sRGB type the
/// omni-core style resolver consumes.
fn token_rgb(c: Hsla) -> Rgb {
    let rgba = c.to_rgb();
    Rgb::new(rgba.r, rgba.g, rgba.b)
}

/// #358: convert a resolved pure sRGB color back to a GPUI paint color.
fn token_hsla(c: Rgb) -> Hsla {
    Hsla::from(gpui::Rgba {
        r: c.r,
        g: c.g,
        b: c.b,
        a: 1.0,
    })
}

/// #358: the active theme's row-relevant tokens, read-only — global theme
/// token definitions stay untouched so every other surface keeps its colors.
pub(crate) fn theme_palette(cx: &App) -> ThemePaletteInput {
    let t = cx.theme();
    ThemePaletteInput {
        is_dark: t.is_dark(),
        bg: token_rgb(t.background),
        fg: token_rgb(t.foreground),
        muted_fg: token_rgb(t.muted_foreground),
        primary: token_rgb(t.primary),
        list_hover: token_rgb(t.list_hover),
    }
}

/// One directory column cell, shared by the header row and data rows (#225).
/// #358: the text color is passed in — the header row keeps
/// `muted_foreground`, data rows use the resolved `secondary_fg`.
fn directory_cell(col: &ResolvedColumn, text: String, fg: Hsla) -> Div {
    let cell = div()
        .w(px(col.width))
        .flex_shrink_0()
        .px_2()
        .truncate()
        .text_size(px(12.))
        .text_color(fg)
        .child(text);
    match col.alignment {
        omni_core::directory_columns::ColumnAlignment::Left => cell,
        omni_core::directory_columns::ColumnAlignment::Center => cell.text_center(),
        omni_core::directory_columns::ColumnAlignment::Right => cell.text_right(),
    }
}

/// #225/#226: resolve the live directory column layout for one pane width.
/// Test-only: production code resolves through `Files::column_layout`.
#[cfg(test)]
fn resolved_columns(width: f32) -> omni_core::directory_columns::ResolvedColumns {
    omni_core::directory_columns::DirectoryColumnLayout::default().resolve(width, HORIZONTAL_CHROME)
}

/// Encode a resolved RGBA bitmap into PNG bytes for GPUI conversion.
fn to_gpui_png(bitmap: &crate::icons::IconBitmap) -> Option<Vec<u8>> {
    let raw =
        image::RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.rgba.as_ref().to_vec())?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(raw)
        .write_to(&mut out, image::ImageFormat::Png)
        .ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str, folder: bool, depth: usize) -> Row {
        Row {
            path: PathBuf::from(path),
            folder,
            depth,
            favorite: false,
            section: omni_core::favorites::RowSection::Entry,
            band: SidebarSection::Workspace,
            label: None,
            missing: false,
            kind: String::new(),
            size: String::new(),
            bytes: None,
            modified: None,
            date: String::new(),
            item_count: None,
            placeholder: false,
        }
    }

    #[test]
    fn resolved_columns_gates_by_width() {
        use omni_core::directory_columns::DirectoryColumn as DC;
        // Size needs 120 + 88 + 16 = 224 usable; 200 is too narrow.
        let r = resolved_columns(200.0);
        assert!(
            !r.is_visible(DC::Size) && !r.is_visible(DC::DateModified) && !r.is_visible(DC::Kind)
        );
        // At 320 usable (304) fits Size but not Date Modified: gating stops
        // at the first non-fitting trailing column, so Kind is hidden too —
        // the hide order on narrowing stays monotonic (Kind, then Date).
        let r = resolved_columns(320.0);
        assert!(
            r.is_visible(DC::Size) && !r.is_visible(DC::DateModified) && !r.is_visible(DC::Kind)
        );
        // Kind needs 120 + 88 + 148 + 84 + 16 = 456; 440 falls short.
        let r = resolved_columns(440.0);
        assert!(
            r.is_visible(DC::Size) && r.is_visible(DC::DateModified) && !r.is_visible(DC::Kind)
        );
        let r = resolved_columns(700.0);
        assert!(r.is_visible(DC::Size) && r.is_visible(DC::DateModified) && r.is_visible(DC::Kind));
    }

    #[test]
    fn explorer_table_carries_the_new_menu_bindings() {
        use crate::shortcuts_sheet::EXPLORER_SHORTCUTS;
        // #321: Show in Finder's single binding is the workspace global
        // ⌥⌘R, so the Explorer table must not re-bind it.
        assert!(
            !EXPLORER_SHORTCUTS
                .iter()
                .any(|e| e.action == "Show in Finder"),
            "Show in Finder must not appear in the Explorer key table"
        );
        let info = EXPLORER_SHORTCUTS
            .iter()
            .find(|e| e.action == "Get Info")
            .expect("Get Info entry");
        assert_eq!(
            (info.cmd, info.shift, info.alt, info.key),
            (true, false, false, "i")
        );
        assert_eq!(info.files_command, None);
    }

    #[test]
    fn drag_payload_carries_the_ordered_selection_only_for_selected_rows() {
        // #334: a row inside the multi-selection drags the whole ordered slice.
        let sel = vec![PathBuf::from("/d/a"), PathBuf::from("/d/b")];
        assert_eq!(drag_payload(Path::new("/d/a"), &sel), sel);
        // An unselected row drags only itself.
        assert_eq!(
            drag_payload(Path::new("/d/c"), &sel),
            vec![PathBuf::from("/d/c")]
        );
        // A single-selection row drags only itself even when selected.
        let one = vec![PathBuf::from("/d/a")];
        assert_eq!(
            drag_payload(Path::new("/d/a"), &one),
            vec![PathBuf::from("/d/a")]
        );
    }

    #[test]
    fn inline_new_folder_slot_places_row_directly_under_parent_in_tree_mode() {
        let rows = vec![
            row("/root", true, 0),
            row("/root/sub", true, 1),
            row("/root/file.txt", false, 1),
        ];
        let edit = (EditKind::NewFolder, PathBuf::from("/root/sub"));
        assert_eq!(
            inline_new_folder_slot(Some(&edit), true, &rows),
            Some((2, 2))
        );
        assert_eq!(inline_new_folder_slot(Some(&edit), false, &rows), None);
        let rename = (EditKind::Rename, PathBuf::from("/root/sub"));
        assert_eq!(inline_new_folder_slot(Some(&rename), true, &rows), None);
    }

    /// #265: the inline new-folder slot anchors immediately beneath an
    /// expanded empty parent — between the folder row and its `Empty`
    /// placeholder.
    #[test]
    fn inline_new_folder_slot_anchors_between_empty_parent_and_placeholder() {
        let mut rows = vec![
            row("/root", true, 0),
            row("/root/empty", true, 1),
            row("/root/empty", false, 2), // `Empty` placeholder (parent path)
            row("/root/sib", true, 1),
        ];
        rows[2].placeholder = true;
        let edit = (EditKind::NewFolder, PathBuf::from("/root/empty"));
        // Slot lands at index 2 — directly beneath the folder row, before
        // the placeholder — at the child depth.
        assert_eq!(
            inline_new_folder_slot(Some(&edit), true, &rows),
            Some((2, 2))
        );
    }

    /// #372: section-aware inline-rename slot resolution. A favorited file
    /// renders in both bands; only the band matching the selected row's
    /// section edits, with a bare path match as the fallback.
    #[test]
    fn inline_rename_slot_is_section_aware_with_path_fallback() {
        let mut fav = row("/root/note.txt", false, 0);
        fav.section = omni_core::favorites::RowSection::Favorite;
        let mut work = row("/root/note.txt", false, 0);
        work.section = omni_core::favorites::RowSection::Entry;
        let rows = vec![row("/root", true, 0), fav, work];
        let edit = (EditKind::Rename, PathBuf::from("/root/note.txt"));
        // The selected section wins over order.
        assert_eq!(
            inline_rename_slot(
                Some(&edit),
                RowSection::Entry,
                SidebarSection::Workspace,
                &rows
            ),
            Some(2)
        );
        assert_eq!(
            inline_rename_slot(
                Some(&edit),
                RowSection::Favorite,
                SidebarSection::Workspace,
                &rows
            ),
            Some(1)
        );
        // No section-matching row: fall back to the first path match.
        assert_eq!(
            inline_rename_slot(
                Some(&edit),
                RowSection::FavoritesHeader,
                SidebarSection::Workspace,
                &rows
            ),
            Some(1)
        );
        // Non-rename edits never host an inline rename field.
        let other = (EditKind::NewFile, PathBuf::from("/root/note.txt"));
        assert_eq!(
            inline_rename_slot(
                Some(&other),
                RowSection::Entry,
                SidebarSection::Workspace,
                &rows
            ),
            None
        );
        // No edit at all.
        assert_eq!(
            inline_rename_slot(None, RowSection::Entry, SidebarSection::Workspace, &rows),
            None
        );
    }
}
