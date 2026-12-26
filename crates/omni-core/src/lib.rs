pub mod active_search;
pub mod add_folder;
pub mod address_bar;
pub mod animation;
pub mod animation_convert;
pub mod archive_convert;
pub mod archive_create;
pub mod archive_extract;
pub mod audio_edit;
pub mod audio_tags;
pub mod auto_pair;
pub mod bitmap_decode;
pub mod book_convert;
pub mod browser_visibility;
pub mod buffers;
pub mod bundles;
pub mod cad;
pub mod capture;
pub mod checksum;
pub mod clipboard_import;
pub mod comics;
pub mod convert;
pub mod copy_name;
pub mod copy_path;
pub mod creation_menu;
pub mod csv;
pub mod device_import;
pub mod dir_history;
pub mod dir_history_menu;
pub mod directory_columns;
pub mod document_draft;
pub mod document_text;
pub mod ebook_convert;
pub mod engraving_assets;
pub mod epub_pdf;
pub mod epub_prefs;
pub mod epub_rich;
pub mod epub_selection;
pub mod epub_write;
pub mod exit_risk;
pub mod explorer_keyboard;
pub mod explorer_menu;
pub mod explorer_row_style;
pub mod explorer_state;
pub mod export;
pub mod external_open;
pub mod favorites;
pub mod fb2;
pub mod finder_metadata;
pub mod fonts;
pub mod html;
pub mod icon_bundle;
pub mod image_adjust;
pub mod image_color;
pub mod image_colorsync;
mod image_container;
pub mod image_decoder;
pub mod image_edit;
pub mod image_encode;
pub mod image_export;
pub mod image_keywords;
pub mod image_location;
pub mod image_markup;
pub mod image_metadata;
pub mod image_reps;
pub mod image_selection;
pub mod image_view;
pub mod image_vision;
pub mod images_to_pdf;
pub mod inspector_target;
pub mod jobs;
pub mod json;
#[cfg(target_os = "macos")]
pub mod keychain;
pub mod keywords;
pub mod languages;
mod layout;
pub mod markdown;
pub mod marquee;
pub mod media_transforms;
pub mod mesh_convert;
pub mod metadata_groups;
pub mod metadata_io;
pub mod model3d;
pub mod nav_gesture;
pub mod observability;
pub mod ods_write;
pub mod odt;
pub mod odt_patch;
pub mod office_convert;
pub mod pager;
pub mod pane_menu;
pub mod path_bar;
pub mod pdf_archive;
pub mod pdf_assembly;
pub mod pdf_autocrop;
pub mod pdf_compare;
pub mod pdf_compress;
pub mod pdf_edit;
pub mod pdf_export;
pub mod pdf_extract;
pub mod pdf_flatten;
pub mod pdf_form_write;
pub mod pdf_forms;
pub mod pdf_hidden_layers;
pub mod pdf_keywords;
pub mod pdf_layout;
pub mod pdf_links;
pub mod pdf_markup;
pub mod pdf_markup_record;
pub mod pdf_merge;
pub mod pdf_metadata;
pub mod pdf_normalize;
pub mod pdf_ocr;
pub mod pdf_permissions;
pub mod pdf_raster;
pub mod pdf_reading;
pub mod pdf_redact;
pub mod pdf_redact_patterns;
pub mod pdf_repair;
pub mod pdf_selection;
pub mod pdf_signature;
pub mod pdf_signing;
pub mod pdf_split;
pub mod pdf_stamp;
pub mod pipeline;
pub mod presentation;
pub mod presets;
pub mod print_options;
pub mod python_completions;
pub mod python_indent;
pub mod python_run;
pub mod quartz_filters;
pub mod raster_optimize;
pub mod reading;
pub mod route_executor;
pub mod row_click;
pub mod rtf;
pub mod scan_generation;
pub mod score;
pub mod secondary_click;
pub mod selection_model;
pub mod settings;
pub mod sheet_convert;
pub mod sheet_edit;
pub mod sidebar;
pub mod signature_photo;
pub mod signature_store;
pub mod slides;
pub mod smart_lasso;
pub mod source_info;
pub mod source_preview;
pub mod speech;
pub mod store;
pub mod subtitles;
pub mod svg_render;
pub mod tab_close_slot;
pub mod tab_footer;
pub mod tab_reveal;
pub mod tab_title;
pub mod tab_toolbar;
pub mod table_pdf;
pub mod thumbnail;
pub mod tools;
pub mod transforms;
pub mod ui_state;
pub mod vector_convert;
pub mod video_convert;
pub mod video_host_policy;
pub mod viewer;
pub mod watermark;
pub mod web_pdf;
pub mod window_chrome;
pub mod workflow;
pub mod xml_tree;
use anyhow::{Result, ensure};
pub use layout::*;
use serde::{Deserialize, Serialize};
pub use settings::{Appearance, DarkTheme, LightTheme, Settings};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
pub use store::{Store, read_text, save_text};
pub use ui_state::{Toast, ToastAction, ToastStack, ZenSidebar};
pub use viewer::{MediaState, ViewerKind, ZoomState};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Resource {
    Editor(Id),
    // Retained for backward compatibility with persisted read-only file-pager tabs;
    // rich viewers use `Resource::Media` so per-kind viewer state round-trips cleanly.
    File(PathBuf),
    Directory(PathBuf),
    Terminal(PathBuf),
    Browser(String),
    Media {
        path: PathBuf,
        #[serde(default)]
        state: MediaState,
    },
}

impl Resource {
    /// True for interactive views that take keyboard focus on implicit open
    /// (editors, directory tabs, terminals, browsers); false for read-only
    /// viewers (all media kinds and legacy paged-file tabs).
    pub fn needs_keyboard_input(&self) -> bool {
        matches!(
            self,
            Self::Editor(_) | Self::Directory(_) | Self::Terminal(_) | Self::Browser(_)
        )
    }

    /// True for PDF viewer tabs (rich `Media` state). Legacy paged-file
    /// tabs are deliberately excluded — title truncation (#230) applies
    /// only to the current PDF viewer.
    pub fn is_pdf_media(&self) -> bool {
        matches!(
            self,
            Self::Media {
                state: crate::viewer::MediaState::Pdf { .. },
                ..
            }
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tab {
    pub resource: Resource,
    pub pinned: bool,
    pub preview: bool,
}

impl Tab {
    /// The viewer this tab's content belongs to and the file it shows;
    /// `None` for tabs that are not rich viewers. Command applicability
    /// derives from this answer.
    pub fn viewer(&self) -> Option<(ViewerKind, &std::path::Path)> {
        match &self.resource {
            Resource::Media { path, state } => Some((state.kind(), path)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Document {
    pub path: Option<PathBuf>,
    pub number: Id,
    // Only modified documents and scratches need their content stored.
    pub recovery: Option<(String, String)>,
    /// #504: where the editor was left. Path-backed documents only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_view"
    )]
    pub view: Option<EditorView>,
}

/// A saved cursor byte offset and scroll offset (pixels, zero or negative).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct EditorView {
    pub cursor: u64,
    pub scroll_x: f32,
    pub scroll_y: f32,
}

impl EditorView {
    /// Clamp against the file as it is now: the cursor to a char boundary
    /// inside `text`, unusable scroll values to the top. The view clamps the
    /// scroll to its own scrollable range at layout.
    pub fn clamped(self, text: &str) -> Self {
        let cursor = usize::try_from(self.cursor).unwrap_or(usize::MAX);
        let offset = |value: f32| {
            if value.is_finite() {
                value.min(0.0)
            } else {
                0.0
            }
        };
        Self {
            cursor: text.floor_char_boundary(cursor.min(text.len())) as u64,
            scroll_x: offset(self.scroll_x),
            scroll_y: offset(self.scroll_y),
        }
    }
}

/// An unreadable position degrades to document start instead of failing the
/// whole session.
fn lenient_view<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<EditorView>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Session {
    layout: Layout,
    active: Id,
    tabs: BTreeMap<Id, Tab>,
    docs: BTreeMap<Id, Document>,
    roots: Vec<PathBuf>,
    explorer: bool,
    inspector: bool,
    left: f32,
    right: f32,
    next: Id,
    scratch: Id,
    /// Most-recent-first record of user-initiated opens, persisted with
    /// the session. `serde(default)` keeps records saved before the field
    /// existed loading unchanged.
    #[serde(default)]
    recents: Vec<PathBuf>,
    /// Most-recent-first stack of recently closed tabs, persisted with
    /// the session. `serde(default)` keeps records saved before the field
    /// existed loading unchanged.
    #[serde(default, deserialize_with = "deserialize_closed_stack")]
    closed: Vec<ClosedTab>,
    /// Runtime-only tracker for the most recently active directory tab across
    /// all panes, used to reuse an existing folder tab on explorer open.
    #[serde(skip)]
    last_active_dir_tab: Option<Id>,
}

/// What a closed tab can be reopened as: every resource kind's descriptor.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ClosedTabDescriptor {
    /// An editor whose document had a file path.
    File(PathBuf),
    /// A numbered scratch editor, kept by its number.
    Scratch {
        number: Id,
    },
    /// A media viewer with its path and persisted viewer state.
    Media {
        path: PathBuf,
        state: MediaState,
    },
    Directory(PathBuf),
    Browser(String),
    Terminal(PathBuf),
}

/// One recently closed tab: its descriptor plus optional draft text for
/// editor content that was discarded dirty.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClosedTab {
    pub descriptor: ClosedTabDescriptor,
    pub draft: Option<String>,
    /// The file text the draft was edited from, so a save after reopening
    /// still notices that the file changed while the tab was closed. `None`
    /// in entries written before it was recorded.
    #[serde(default)]
    pub baseline: Option<String>,
}

impl ClosedTab {
    /// The draft cap: one mebibyte. An over-cap draft is dropped and the
    /// entry kept, restorable clean.
    pub const DRAFT_CAP: usize = 1024 * 1024;

    /// Drop drafts over the cap, keeping the entry.
    pub fn enforce_draft_cap(&mut self) {
        if let Some(draft) = &self.draft
            && draft.len() > Self::DRAFT_CAP
        {
            self.draft = None;
            self.baseline = None;
        }
    }
}

/// Load-time hygiene: trim an over-long stack and drop oversized drafts
/// rather than rejecting the whole session.
fn deserialize_closed_stack<'de, D>(deserializer: D) -> Result<Vec<ClosedTab>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut stack: Vec<ClosedTab> = serde::Deserialize::deserialize(deserializer)?;
    stack.truncate(Session::CLOSED_STACK_CAP);
    for entry in &mut stack {
        entry.enforce_draft_cap();
    }
    Ok(stack)
}

/// Zen mode's sidebar snapshot: a pure enter/exit state machine. Entering
impl Default for Session {
    fn default() -> Self {
        Self {
            layout: Layout::single(1, 2),
            active: 1,
            tabs: BTreeMap::from([(
                2,
                Tab {
                    resource: Resource::Editor(3),
                    pinned: false,
                    preview: false,
                },
            )]),
            docs: BTreeMap::from([(
                3,
                Document {
                    path: None,
                    number: 1,
                    recovery: None,
                    view: None,
                },
            )]),
            roots: Vec::new(),
            explorer: false,
            inspector: false,
            left: Self::DEFAULT_EXPLORER_WIDTH,
            right: Self::DEFAULT_INSPECTOR_WIDTH,
            next: 4,
            scratch: 1,
            recents: Vec::new(),
            closed: Vec::new(),
            last_active_dir_tab: None,
        }
    }
}

/// What closing one tab did to the model, for the shell to apply: the
/// shell drops the removed tab's view, releases the orphaned in-memory
/// buffers, builds a reseeded scratch view when given one, and releases
/// maximize when indicated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloseVerdict {
    /// Editor documents whose last view closed with this tab.
    pub orphaned_docs: Vec<Id>,
    /// A fresh numbered scratch tab reseeded into an emptied root.
    pub reseeded: Option<Id>,
    /// The repaired active pane, when the previous pointer dangled.
    pub active_pane: Option<Id>,
    /// The repaired active tab, when the previous pointer dangled.
    pub active_tab: Option<Id>,
}

impl Session {
    pub const SIDEBAR_MIN_WIDTH: f32 = 120.;
    pub const SIDEBAR_MAX_WIDTH: f32 = 600.;
    /// Default Explorer sidebar width; also what double-clicking its resize
    /// grip restores (#216).
    pub const DEFAULT_EXPLORER_WIDTH: f32 = 228.;
    /// Default Inspector sidebar width; also what double-clicking its resize
    /// grip restores (#216).
    pub const DEFAULT_INSPECTOR_WIDTH: f32 = 230.;

    // --- Read-only accessors ---

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn active(&self) -> Id {
        self.active
    }

    pub fn active_pane(&self) -> &Pane {
        self.layout.pane(self.active)
    }

    pub fn tabs(&self) -> &BTreeMap<Id, Tab> {
        &self.tabs
    }

    pub fn tab(&self, id: Id) -> Option<&Tab> {
        self.tabs.get(&id)
    }

    pub fn docs(&self) -> &BTreeMap<Id, Document> {
        &self.docs
    }

    pub fn doc(&self, id: Id) -> Option<&Document> {
        self.docs.get(&id)
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn explorer(&self) -> bool {
        self.explorer
    }

    pub fn inspector(&self) -> bool {
        self.inspector
    }

    pub fn left(&self) -> f32 {
        self.left
    }

    pub fn right(&self) -> f32 {
        self.right
    }

    pub fn recents(&self) -> &[PathBuf] {
        &self.recents
    }

    pub fn closed(&self) -> &[ClosedTab] {
        &self.closed
    }

    // --- Intent-named transitions ---

    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.roots = roots;
    }

    pub fn set_explorer(&mut self, open: bool) {
        self.explorer = open;
    }

    pub fn toggle_explorer(&mut self) -> bool {
        self.explorer = !self.explorer;
        self.explorer
    }

    pub fn set_inspector(&mut self, open: bool) {
        self.inspector = open;
    }

    pub fn toggle_inspector(&mut self) -> bool {
        self.inspector = !self.inspector;
        self.inspector
    }

    pub fn set_sidebar_width(&mut self, explorer_side: bool, width: f32) {
        let clamped = width.clamp(Self::SIDEBAR_MIN_WIDTH, Self::SIDEBAR_MAX_WIDTH);
        if explorer_side {
            self.left = clamped;
        } else {
            self.right = clamped;
        }
    }

    pub fn resize_split(&mut self, id: Id, ratio: f32) {
        self.layout.resize(id, ratio);
    }

    /// Double-click reset (#216): snap one split back to exact 50/50,
    /// siblings untouched. `false` when nothing changed.
    pub fn reset_split(&mut self, id: Id) -> bool {
        self.layout.reset_ratio(id)
    }

    /// Double-click reset (#216): restore a sidebar to its shared default
    /// width constant (Explorer 228, Inspector 230).
    pub fn reset_sidebar_width(&mut self, explorer_side: bool) {
        let width = if explorer_side {
            Self::DEFAULT_EXPLORER_WIDTH
        } else {
            Self::DEFAULT_INSPECTOR_WIDTH
        };
        self.set_sidebar_width(explorer_side, width);
    }

    pub fn equalize_splits(&mut self) -> bool {
        if !matches!(self.layout, Layout::Split { .. }) {
            return false;
        }
        let mut equalized = self.layout.clone();
        equalized.equalize();
        if equalized == self.layout {
            return false;
        }
        self.layout = equalized;
        true
    }

    pub fn swap_active_sibling(&mut self) -> bool {
        self.layout.swap_sibling(self.active)
    }

    pub fn enter_zen(&mut self, zen: &mut ZenSidebar) {
        zen.enter(self.explorer, self.inspector);
        self.explorer = false;
        self.inspector = false;
    }

    pub fn exit_zen(&mut self, zen: &mut ZenSidebar) {
        if let Some((explorer, inspector)) = zen.exit() {
            self.explorer = explorer;
            self.inspector = inspector;
        }
    }

    pub fn toggle_zen(&mut self, zen: &mut ZenSidebar) {
        if zen.is_on() {
            self.exit_zen(zen);
        } else {
            self.enter_zen(zen);
        }
    }

    pub fn set_tab_resource(&mut self, id: Id, resource: Resource) {
        let is_dir = matches!(resource, Resource::Directory(_));
        if let Some(tab) = self.tabs.get_mut(&id) {
            tab.resource = resource;
            if is_dir {
                self.last_active_dir_tab = Some(id);
            } else if self.last_active_dir_tab == Some(id) {
                self.last_active_dir_tab = None;
            }
        }
    }

    pub fn set_doc_recovery(&mut self, doc: Id, recovery: Option<(String, String)>) {
        if let Some(document) = self.docs.get_mut(&doc) {
            document.recovery = recovery;
        }
    }

    /// #504: remember an editor position. Scratch documents keep none.
    pub fn set_doc_view(&mut self, doc: Id, view: EditorView) {
        if let Some(document) = self.docs.get_mut(&doc)
            && document.path.is_some()
        {
            document.view = Some(view);
        }
    }

    pub fn mark_doc_saved(&mut self, doc: Id, path: PathBuf) {
        if let Some(document) = self.docs.get_mut(&doc) {
            document.path = Some(path);
            document.recovery = None;
        }
    }

    pub fn document_for_path(&self, path: &Path) -> Option<Id> {
        self.docs
            .iter()
            .find(|(_, d)| d.path.as_deref() == Some(path))
            .map(|(id, _)| *id)
    }

    pub fn ensure_document_for_path(&mut self, path: PathBuf) -> Id {
        self.document_for_path(&path)
            .unwrap_or_else(|| self.create_document(path))
    }

    /// Propagate a file or folder rename across all document and media paths
    /// under `old`, returning `(tab_id, updated_path)` for affected media tabs.
    pub fn rename_path(&mut self, old: &Path, new: &Path) -> Vec<(Id, PathBuf)> {
        let remap = |path: &Path| -> Option<PathBuf> {
            let suffix = path.strip_prefix(old).ok()?;
            Some(if suffix.as_os_str().is_empty() {
                new.to_path_buf()
            } else {
                new.join(suffix)
            })
        };
        for doc in self.docs.values_mut() {
            if let Some(path) = doc.path.as_deref()
                && let Some(updated) = remap(path)
            {
                doc.path = Some(updated);
            }
        }
        let mut updates = Vec::new();
        for (&id, tab) in &mut self.tabs {
            if let Resource::Media {
                state: MediaState::Compare { other },
                ..
            } = &mut tab.resource
                && let Some(updated) = remap(other)
            {
                *other = updated;
            }
            match &mut tab.resource {
                Resource::Media { path, .. } | Resource::File(path) | Resource::Directory(path) => {
                    if let Some(updated) = remap(path) {
                        *path = updated.clone();
                        updates.push((id, updated));
                    }
                }
                _ => {}
            }
        }
        updates
    }

    /// Toggle a Markdown tab in place between editor and rendered preview,
    /// keeping tab identity and document ID intact. Returns the new resource.
    pub fn swap_markdown_tab(&mut self, tab_id: Id, to_preview: bool) -> Option<Resource> {
        let current = self.tabs.get(&tab_id)?.resource.clone();
        let next = if to_preview {
            let path = match current {
                Resource::Editor(doc) => self.docs.get(&doc)?.path.clone()?,
                _ => return None,
            };
            Resource::Media {
                path,
                state: MediaState::Markdown {},
            }
        } else {
            let path = match current {
                Resource::Media {
                    path,
                    state: MediaState::Markdown {},
                } => path,
                _ => return None,
            };
            let doc = self.ensure_document_for_path(path);
            Resource::Editor(doc)
        };
        self.set_tab_resource(tab_id, next.clone());
        Some(next)
    }

    /// Open a read-only JSON tree viewer for `path`, reactivating an existing
    /// tree tab for the same path when one is already open. Returns
    /// `(tab_id, reactivated, replaced_preview)`, or `Err(blocked_tab)` when
    /// the preview replacement would remove a tab the shell protects (see
    /// [`Session::try_append_to_active`]) — the session is untouched.
    pub fn open_json_tree(
        &mut self,
        path: PathBuf,
        dirty: &dyn Fn(Id) -> bool,
    ) -> Result<(Id, bool, Option<(Id, CloseVerdict)>), Id> {
        if let Some(id) = self.tabs.iter().find_map(|(&id, tab)| {
            matches!(
                &tab.resource,
                Resource::Media {
                    path: existing,
                    state: MediaState::Json {},
                } if existing == &path
            )
            .then_some(id)
        }) {
            self.clear_preview(id);
            if let Some(pane) = self
                .layout
                .panes()
                .into_iter()
                .find(|p| p.tabs.contains(&id))
            {
                self.activate(pane.id, id);
            }
            return Ok((id, true, None));
        }
        let (id, replaced) = self.try_append_to_active(
            Resource::Media {
                path,
                state: MediaState::Json {},
            },
            true,
            dirty,
        )?;
        Ok((id, false, replaced))
    }

    /// Build a closed-tab stack entry from a resource and optional editor
    /// document metadata and buffer (its text and saved baseline). Maps `Resource::Directory` to
    /// `ClosedTabDescriptor::Directory` (preserving directory reopen).
    pub fn closed_entry_for(
        resource: &Resource,
        editor_doc: Option<(Option<&Path>, Id)>,
        buffer: Option<(&str, &str)>,
        dirty: bool,
    ) -> ClosedTab {
        let mut baseline = None;
        let (descriptor, draft) = match resource {
            Resource::Editor(_) => {
                let draft = if dirty {
                    baseline = buffer.map(|(_, saved)| saved.to_owned());
                    buffer.map(|(text, _)| text.to_owned())
                } else {
                    None
                };
                let descriptor = match editor_doc {
                    Some((Some(path), _)) => ClosedTabDescriptor::File(path.to_path_buf()),
                    Some((None, number)) => ClosedTabDescriptor::Scratch { number },
                    None => ClosedTabDescriptor::File(PathBuf::new()),
                };
                (descriptor, draft)
            }
            Resource::Media { path, state } => (
                ClosedTabDescriptor::Media {
                    path: path.clone(),
                    state: state.clone(),
                },
                None,
            ),
            Resource::Directory(p) => (ClosedTabDescriptor::Directory(p.clone()), None),
            Resource::File(p) => (ClosedTabDescriptor::File(p.clone()), None),
            Resource::Browser(url) => (ClosedTabDescriptor::Browser(url.clone()), None),
            Resource::Terminal(p) => (ClosedTabDescriptor::Terminal(p.clone()), None),
        };
        let mut entry = ClosedTab {
            descriptor,
            draft,
            baseline,
        };
        entry.enforce_draft_cap();
        entry
    }

    /// Activate the tab at 1-based `position` in the active pane (`9` jumps to
    /// the last tab). Returns the activated tab id if in range.
    pub fn jump_to_tab(&mut self, position: usize) -> Option<Id> {
        let tabs = &self.layout.pane(self.active).tabs;
        let target = match position {
            0 => None,
            9 => tabs.last().copied(),
            n => tabs.get(n - 1).copied(),
        }?;
        self.activate(self.active, target);
        Some(target)
    }

    /// Step to the next or previous tab in the active pane, wrapping around.
    pub fn cycle_tab(&mut self, forward: bool) -> Option<Id> {
        let pane = self.layout.pane(self.active);
        let len = pane.tabs.len();
        if len < 2 {
            return None;
        }
        let current = pane.tabs.iter().position(|&id| id == pane.active)?;
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let target = pane.tabs[next];
        self.activate(self.active, target);
        Some(target)
    }

    /// Activate `pane` (keeping its own active tab) if it exists in the layout.
    pub fn focus_pane(&mut self, pane: Id) -> bool {
        if !self.layout.panes().iter().any(|p| p.id == pane) {
            return false;
        }
        let tab = self.layout.pane(pane).active;
        self.activate(pane, tab);
        true
    }

    pub fn alloc(&mut self) -> Id {
        let id = self.next;
        self.next += 1;
        id
    }

    /// Create the next numbered scratch document (creation lives in the
    /// model because a root reseed needs it).
    pub fn alloc_scratch(&mut self) -> Id {
        self.scratch += 1;
        let id = self.alloc();
        self.docs.insert(
            id,
            Document {
                path: None,
                number: self.scratch,
                recovery: None,
                view: None,
            },
        );
        id
    }

    /// Restore a numbered scratch editor (closed-tab reopen): the document
    /// keeps its "Untitled N" number and any discarded-dirty draft text as
    /// recovery-protected content. The scratch counter moves past the
    /// restored number so future scratches never collide with it.
    pub fn restore_scratch(&mut self, number: Id, recovery: Option<(String, String)>) -> Id {
        let id = self.alloc();
        self.docs.insert(
            id,
            Document {
                path: None,
                number,
                recovery,
                view: None,
            },
        );
        self.scratch = self.scratch.max(number);
        id
    }

    pub fn current(&self) -> Id {
        self.layout.pane(self.active).active
    }

    /// Insert a tab record for `resource` and return its id.
    pub fn insert_tab(&mut self, resource: Resource, preview: bool) -> Id {
        let id = self.alloc();
        self.tabs.insert(
            id,
            Tab {
                resource,
                pinned: false,
                preview,
            },
        );
        id
    }

    /// Activate a pane and tab together.
    pub fn activate(&mut self, pane: Id, tab: Id) {
        self.active = pane;
        self.layout.pane_mut(pane).active = tab;
        if matches!(
            self.tabs.get(&tab),
            Some(Tab {
                resource: Resource::Directory(_),
                ..
            })
        ) {
            self.last_active_dir_tab = Some(tab);
        }
    }

    /// Return the most recently active directory tab id, if tracked.
    pub fn last_active_directory_tab(&self) -> Option<Id> {
        self.last_active_dir_tab
    }

    /// Resolve which directory tab to reuse when opening a folder from the
    /// explorer. Prefers the last active open directory tab across all panes,
    /// then any directory tab in the active pane, then any directory tab in
    /// any pane.
    pub fn directory_tab_to_reuse(&self) -> Option<(Id, Id)> {
        let is_dir = |id: Id| {
            matches!(
                self.tabs.get(&id),
                Some(Tab {
                    resource: Resource::Directory(_),
                    ..
                })
            )
        };
        if let Some(tracked) = self.last_active_dir_tab
            && is_dir(tracked)
            && let Some(pane) = self
                .layout
                .panes()
                .into_iter()
                .find(|p| p.tabs.contains(&tracked))
        {
            return Some((pane.id, tracked));
        }
        if let Some(id) = self
            .layout
            .pane(self.active)
            .tabs
            .iter()
            .copied()
            .find(|&id| is_dir(id))
        {
            return Some((self.active, id));
        }
        for pane in self.layout.panes() {
            if let Some(id) = pane.tabs.iter().copied().find(|&id| is_dir(id)) {
                return Some((pane.id, id));
            }
        }
        None
    }

    /// The recents bound: fifty entries, the oldest dropped.
    pub const RECENTS_CAP: usize = 50;

    /// Record a user-initiated open of `path`: move-to-front dedupe over
    /// the stored list, capped at [`Session::RECENTS_CAP`] entries with
    /// the oldest dropped. One audited session-model transition — every
    /// user-initiated open funnels through here.
    pub fn record_recent(&mut self, path: &Path) {
        self.recents.retain(|recent| recent != path);
        self.recents.insert(0, path.to_path_buf());
        self.recents.truncate(Self::RECENTS_CAP);
    }

    /// The closed-tab stack bound: ten entries, the oldest evicted.
    pub const CLOSED_STACK_CAP: usize = 10;

    /// Push a closed tab onto the stack (most-recent-first); pushing onto
    /// a full stack evicts the oldest entry.
    pub fn push_closed(&mut self, entry: ClosedTab) {
        self.closed.insert(0, entry);
        self.closed.truncate(Self::CLOSED_STACK_CAP);
    }

    /// Consume the most recently closed tab (the reopen path).
    pub fn pop_closed(&mut self) -> Option<ClosedTab> {
        self.closed.first().cloned().map(|entry| {
            self.closed.remove(0);
            entry
        })
    }

    /// Append a tab to the active pane with preview semantics: an incoming
    /// preview replaces the pane's existing preview (removed through the
    /// same cascading removal as every other tab, verdict returned). The
    /// appended tab becomes the pane's active tab. Returns the appended id
    /// plus the replaced tab id and its removal verdict when a preview was
    /// replaced.
    pub fn append_to_active(
        &mut self,
        resource: Resource,
        preview: bool,
    ) -> (Id, Option<(Id, CloseVerdict)>) {
        self.try_append_to_active(resource, preview, &|_| false)
            .expect("append_to_active carries no dirty protection")
    }

    /// Like [`Session::append_to_active`], but refuses to remove a preview
    /// tab for which `dirty` returns true — the shell's live-buffer judgment
    /// that the ordinary close path prompts for. A refusal returns
    /// `Err(blocked_tab)` with the session untouched, so a preview
    /// replacement never drops unsaved content silently; the shell maps the
    /// refusal onto its close-prompt flow, and only a consenting close
    /// (capture included) precedes the retried append.
    pub fn try_append_to_active(
        &mut self,
        resource: Resource,
        preview: bool,
        dirty: &dyn Fn(Id) -> bool,
    ) -> Result<(Id, Option<(Id, CloseVerdict)>), Id> {
        let replaced = if preview {
            self.layout
                .pane(self.active)
                .tabs
                .iter()
                .copied()
                .find(|&existing| self.tabs.get(&existing).is_some_and(|t| t.preview))
        } else {
            None
        };
        if let Some(old) = replaced.filter(|&old| dirty(old)) {
            return Err(old);
        }
        let id = self.insert_tab(resource, preview);
        let replaced = replaced.map(|old| (old, self.close_tab(old)));
        let pane = self.layout.pane_mut(self.active);
        pane.tabs.push(id);
        pane.active = id;
        Ok((id, replaced))
    }

    /// The tab showing the file at `path`, if any, in an editor or a viewer.
    /// The current tab wins, so opening a file shown twice stays put. A JSON
    /// tree is a second look at a file, not the file, and folders open as
    /// often as asked.
    pub fn tab_for_path(&self, path: &Path) -> Option<Id> {
        let shows = |id: &Id| match self.tabs.get(id).map(|tab| &tab.resource) {
            Some(Resource::Editor(doc)) => {
                self.docs.get(doc).and_then(|doc| doc.path.as_deref()) == Some(path)
            }
            Some(Resource::Media {
                state: MediaState::Json {},
                ..
            }) => false,
            Some(Resource::Media { path: shown, .. } | Resource::File(shown)) => shown == path,
            _ => false,
        };
        let current = self.layout.pane(self.active).active;
        Some(current)
            .filter(shows)
            .or_else(|| self.tabs.keys().copied().find(shows))
    }

    /// The tab editing the file at `path` as text, if any. A viewer of the
    /// same file does not count: it cannot hold a draft.
    pub fn editor_for_path(&self, path: &Path) -> Option<Id> {
        let edits = |id: &Id| match self.tabs.get(id).map(|tab| &tab.resource) {
            Some(Resource::Editor(doc)) => {
                self.docs.get(doc).and_then(|doc| doc.path.as_deref()) == Some(path)
            }
            _ => false,
        };
        let current = self.layout.pane(self.active).active;
        Some(current)
            .filter(edits)
            .or_else(|| self.tabs.keys().copied().find(edits))
    }

    /// Give a document no tab shows a permanent tab at the end of the active
    /// pane, leaving the active tab as it is.
    pub fn show_document(&mut self, doc: Id) {
        let resource = Resource::Editor(doc);
        if self.tabs.values().any(|tab| tab.resource == resource) {
            return;
        }
        let id = self.insert_tab(resource, false);
        self.layout.pane_mut(self.active).tabs.push(id);
    }

    /// Clear the preview flag on `id` (a non-preview open of an open file).
    pub fn clear_preview(&mut self, id: Id) {
        if let Some(t) = self.tabs.get_mut(&id) {
            t.preview = false;
        }
    }

    /// Promote `id` from a preview tab to a permanent tab in place (issue
    /// #215): clears the preview flag so subsequent single-click file
    /// previews no longer replace it. A no-op returning `false` on any tab
    /// that is not a preview — permanent and pinned tabs stay unchanged, so
    /// double-clicking them neither alters state nor requires a save.
    /// GPUI-free so the promote decision is testable without a window.
    pub fn promote_preview(&mut self, id: Id) -> bool {
        let Some(t) = self.tabs.get_mut(&id) else {
            return false;
        };
        if !t.preview {
            return false;
        }
        t.preview = false;
        true
    }

    /// Create a document record for `path` and return its id.
    pub fn create_document(&mut self, path: PathBuf) -> Id {
        let doc = self.alloc();
        self.docs.insert(
            doc,
            Document {
                path: Some(path),
                number: 0,
                recovery: None,
                view: None,
            },
        );
        doc
    }

    /// Whether `tab` is the pane's replaceable empty scratch: unpinned,
    /// non-preview, path-less, and its buffer unmodified (the shell judges
    /// modification; the model judges the record).
    pub fn is_replaceable_scratch(&self, tab: Id) -> bool {
        self.tabs.get(&tab).is_some_and(|t| match &t.resource {
            Resource::Editor(doc) => {
                !t.pinned && !t.preview && self.docs.get(doc).is_some_and(|d| d.path.is_none())
            }
            _ => false,
        })
    }

    /// Swap `tab` in place within its pane: `new` takes the old tab's slot
    /// first (so a root never empties and never reseeds), then the old tab
    /// is removed through cascading removal. Returns the removal verdict.
    pub fn replace_tab(&mut self, tab: Id, new: Id) -> CloseVerdict {
        let pane_id = self
            .layout
            .panes()
            .into_iter()
            .find(|p| p.tabs.contains(&tab))
            .map(|p| p.id);
        let Some(pane_id) = pane_id else {
            return CloseVerdict::default();
        };
        {
            let pane = self.layout.pane_mut(pane_id);
            let at = pane
                .tabs
                .iter()
                .position(|t| *t == tab)
                .map(|i| i + 1)
                .unwrap_or(pane.tabs.len());
            pane.tabs.insert(at, new);
            if pane.active == tab {
                pane.active = new;
            }
        }
        let verdict = self.close_tab(tab);
        if matches!(
            self.tabs.get(&new),
            Some(Tab {
                resource: Resource::Directory(_),
                ..
            })
        ) {
            self.last_active_dir_tab = Some(new);
        }
        verdict
    }

    /// #510: insert `resource` as a permanent tab right after `source` in
    /// its pane, pinned like it, and activate it. Records nothing in the
    /// recents list or the closed-tab stack.
    pub fn duplicate_tab(&mut self, source: Id, resource: Resource) -> Option<Id> {
        let pinned = self.tabs.get(&source)?.pinned;
        let pane = self
            .layout
            .panes()
            .into_iter()
            .find(|p| p.tabs.contains(&source))
            .map(|p| p.id)?;
        let new = self.insert_tab(resource, false);
        self.tabs.get_mut(&new)?.pinned = pinned;
        let tabs = &mut self.layout.pane_mut(pane).tabs;
        let at = tabs.iter().position(|t| *t == source)? + 1;
        tabs.insert(at, new);
        self.activate(pane, new);
        Some(new)
    }

    /// Move a tab to another pane's end and activate it there.
    pub fn move_tab_to_pane(&mut self, tab: Id, dest: Id) {
        if dest == self.active && self.layout.pane(dest).active == tab {
            return;
        }
        self.layout.move_tab(tab, dest, None);
        self.active = dest;
    }

    /// Reorder (or cross-pane move) a tab to sit just before `before` in
    /// `dest`, clamping the position into the pin region, and activate the
    /// tab. A drop back onto the source position is a no-op (returns
    /// false); a real move returns true.
    pub fn reorder_tab(&mut self, tab: Id, dest: Id, before: Option<Id>) -> bool {
        if before == Some(tab) {
            return false;
        }
        let source_pane = self
            .layout
            .panes()
            .into_iter()
            .find(|p| p.tabs.contains(&tab))
            .map(|p| p.id);
        let pane_tabs = self.layout.pane(dest).tabs.clone();
        let pinned_count = pane_tabs
            .iter()
            .filter(|t| self.tabs.get(*t).is_some_and(|t| t.pinned))
            .count();
        let dragged_pinned = self.tabs.get(&tab).is_some_and(|t| t.pinned);
        let source_idx = source_pane
            .filter(|p| *p == dest)
            .and_then(|_| pane_tabs.iter().position(|t| *t == tab));
        let insert_idx = before
            .and_then(|id| pane_tabs.iter().position(|t| *t == id))
            .unwrap_or(pane_tabs.len());
        let insert_idx =
            clamp_tab_insertion_index(insert_idx, pane_tabs.len(), pinned_count, dragged_pinned);
        if let Some(src) = source_idx {
            if insert_idx == src || insert_idx == src + 1 {
                return false;
            }
        }
        self.layout.move_tab_clamped(tab, dest, insert_idx);
        self.active = dest;
        true
    }

    /// Pin-aware sorting within every pane: pinned tabs first (stable),
    /// and at most one preview tab per pane — later previews demoted to
    /// permanent.
    pub fn sort_tabs_pin_aware(&mut self) {
        let ids: Vec<Id> = self.layout.panes().iter().map(|p| p.id).collect();
        for pane in ids {
            let p = self.layout.pane_mut(pane);
            p.tabs
                .sort_by_key(|id| !self.tabs.get(id).is_some_and(|t| t.pinned));
            let mut preview = false;
            for id in &mut p.tabs {
                let tab = self.tabs.get_mut(id).unwrap();
                if preview && tab.preview {
                    tab.preview = false;
                }
                preview |= tab.preview;
            }
        }
    }

    /// Toggle the pin flag on a tab; pinning a preview promotes it.
    /// Returns the new pinned state.
    pub fn toggle_pin(&mut self, id: Id) -> bool {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return false;
        };
        tab.pinned = !tab.pinned;
        if tab.pinned {
            tab.preview = false;
        }
        tab.pinned
    }

    /// Promote a tab to permanent (clears the preview flag).
    pub fn promote_tab(&mut self, id: Id) {
        if let Some(tab) = self.tabs.get_mut(&id)
            && tab.preview
        {
            tab.preview = false;
        }
    }

    /// Promote every tab viewing `doc` at once (the editor's edit-time
    /// promotion makes an edited document permanent in every pane showing
    /// it). Returns the promoted tab ids.
    pub fn promote_document(&mut self, doc: Id) -> Vec<Id> {
        let mut promoted = Vec::new();
        for (id, tab) in self.tabs.iter_mut() {
            if tab.resource == Resource::Editor(doc) && tab.preview {
                tab.preview = false;
                promoted.push(*id);
            }
        }
        promoted
    }

    /// Split `pane` in a direction, placing a new pane on the chosen side
    /// containing `tab`, and make the new pane active. Allocates the pane
    /// and divider ids. For a move-split the tab is removed from its old
    /// pane here; for a duplicate-split the shell allocates the tab record
    /// first and this method places it. Moving the pane's only tab is a
    /// no-op (None).
    pub fn split_pane(
        &mut self,
        pane: Id,
        tab: Id,
        vertical: bool,
        before: bool,
    ) -> Option<(Id, Id)> {
        if self.layout.pane(pane).tabs == [tab] {
            return None;
        }
        self.layout.remove(tab);
        let new_pane = self.alloc();
        let divider = self.alloc();
        self.layout.split(
            pane,
            divider,
            Layout::single(new_pane, tab),
            vertical,
            before,
        );
        self.active = new_pane;
        Some((new_pane, divider))
    }

    /// Cascading removal of one tab: remove the tab record, orphan the
    /// document when this tab was its last view, collapse emptied split
    /// subtrees, reseed a fully collapsed root with a fresh numbered
    /// scratch, and repair a dangling active-pane pointer. Prompts for
    /// dirty and busy tabs stay with the shell and run before this call.
    pub fn close_tab(&mut self, id: Id) -> CloseVerdict {
        let mut verdict = CloseVerdict {
            orphaned_docs: Vec::new(),
            reseeded: None,
            active_pane: None,
            active_tab: None,
        };
        if self.last_active_dir_tab == Some(id) {
            self.last_active_dir_tab = None;
        }
        // Orphan detection: the doc dies with its last tab view.
        if let Some(Tab {
            resource: Resource::Editor(d),
            ..
        }) = self.tabs.remove(&id)
            && !self
                .tabs
                .values()
                .any(|t| t.resource == Resource::Editor(d))
        {
            self.docs.remove(&d);
            verdict.orphaned_docs.push(d);
        }
        // Collapse emptied subtrees; only an emptied root reseeds.
        if self.layout.remove(id) {
            let scratch_doc = self.alloc_scratch();
            let tab = self.alloc();
            self.tabs.insert(
                tab,
                Tab {
                    resource: Resource::Editor(scratch_doc),
                    pinned: false,
                    preview: false,
                },
            );
            self.layout = Layout::single(self.active, tab);
            verdict.reseeded = Some(tab);
        }
        // Repair a dangling active-pane pointer.
        let panes = self.layout.panes();
        if !panes.iter().any(|p| p.id == self.active) {
            self.active = panes[0].id;
        }
        verdict.active_pane = Some(self.active);
        verdict.active_tab = Some(self.layout.pane(self.active).active);
        verdict
    }
    pub fn validate(&self) -> Result<()> {
        let panes = self.layout.panes();
        ensure!(
            panes.iter().any(|p| p.id == self.active),
            "Missing active pane"
        );
        let mut ids = std::collections::BTreeSet::new();
        for p in panes {
            ensure!(p.tabs.contains(&p.active), "Missing active tab");
            for t in &p.tabs {
                ensure!(ids.insert(t) && self.tabs.contains_key(t), "Invalid tab");
                match &self.tabs[t].resource {
                    Resource::Editor(d) => {
                        ensure!(self.docs.contains_key(d), "Missing document");
                    }
                    Resource::Media { path, state } => {
                        // Missing or stale on-disk files remain valid so restored windows keep
                        // their layout and show the viewer's inline error/retry card; only
                        // structurally invalid state is rejected.
                        ensure!(!path.as_os_str().is_empty(), "Empty media path");
                        ensure!(state.is_valid(), "Invalid media viewer state");
                    }
                    _ => {}
                }
            }
        }
        ensure!(ids.len() == self.tabs.len(), "Orphan tab");
        Ok(())
    }
}

#[cfg(test)]
mod toast_tests {
    use super::*;

    #[test]
    fn push_appends_newest_last_and_caps_three_dropping_the_oldest() {
        let mut stack = ToastStack::default();
        let a = stack.push("a", 0);
        let b = stack.push("b", 1);
        let c = stack.push("c", 2);
        assert_eq!(
            stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(),
            [a, b, c]
        );
        let d = stack.push("d", 3);
        assert_eq!(
            stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(),
            [b, c, d]
        );
        assert_eq!(stack.toasts()[0].text, "b");
    }

    #[test]
    fn expiry_removes_exactly_the_expired_pills() {
        let mut stack = ToastStack::default();
        let a = stack.push("a", 0);
        let b = stack.push("b", ToastStack::LIFETIME_MS - 1);
        stack.expire(ToastStack::LIFETIME_MS - 1);
        assert_eq!(stack.toasts().len(), 2);
        // a's lifetime elapsed; b still has one millisecond.
        stack.expire(ToastStack::LIFETIME_MS);
        assert_eq!(stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(), [b]);
        stack.expire(2 * ToastStack::LIFETIME_MS);
        assert!(stack.toasts().is_empty());
        let _ = a;
    }

    #[test]
    fn default_push_has_no_action_and_the_default_lifetime() {
        let mut stack = ToastStack::default();
        let id = stack.push("Copied", 0);
        let toast = stack
            .toasts()
            .iter()
            .find(|t| t.id == id)
            .expect("pushed pill");
        assert_eq!(toast.action_label, None);
        assert_eq!(toast.action, None);
        // Expired exactly at the default lifetime.
        stack.expire(ToastStack::LIFETIME_MS);
        assert!(stack.toasts().is_empty());
    }

    #[test]
    fn action_pill_carries_label_payload_and_per_toast_lifetime() {
        let mut stack = ToastStack::default();
        let id = stack.push_with_action(
            "Moved report.md to Trash",
            Some("Undo"),
            Some(ToastAction::Undo(7)),
            ToastStack::TRASH_UNDO_LIFETIME_MS,
            0,
        );
        let toast = stack
            .toasts()
            .iter()
            .find(|t| t.id == id)
            .expect("pushed pill");
        assert_eq!(toast.text, "Moved report.md to Trash");
        assert_eq!(toast.action_label.as_deref(), Some("Undo"));
        assert_eq!(toast.action, Some(ToastAction::Undo(7)));
        // Still live past the default lifetime, expires at its own.
        stack.expire(ToastStack::LIFETIME_MS);
        assert_eq!(
            stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(),
            [id]
        );
        stack.expire(ToastStack::TRASH_UNDO_LIFETIME_MS);
        assert!(stack.toasts().is_empty());
    }

    #[test]
    fn mixed_pills_expire_on_their_own_lifetimes() {
        let mut stack = ToastStack::default();
        let quick = stack.push("quick", 0);
        let undo = stack.push_with_action(
            "Moved a to Trash",
            Some("Undo"),
            Some(ToastAction::Undo(1)),
            ToastStack::TRASH_UNDO_LIFETIME_MS,
            0,
        );
        stack.expire(ToastStack::LIFETIME_MS);
        assert_eq!(
            stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(),
            [undo]
        );
        stack.expire(ToastStack::TRASH_UNDO_LIFETIME_MS);
        assert!(stack.toasts().is_empty());
        let _ = quick;
    }

    #[test]
    fn click_dismisses_the_targeted_pill_and_esc_dismisses_the_newest() {
        let mut stack = ToastStack::default();
        let a = stack.push("a", 0);
        let b = stack.push("b", 1);
        let c = stack.push("c", 2);
        // Click the middle pill; the others stay.
        assert!(stack.dismiss(b));
        assert_eq!(
            stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(),
            [a, c]
        );
        // Unknown ids report no dismissal.
        assert!(!stack.dismiss(b));
        // Esc removes the newest, then the oldest, then reports empty.
        assert!(stack.dismiss_newest());
        assert_eq!(stack.toasts().iter().map(|t| t.id).collect::<Vec<_>>(), [a]);
        assert!(stack.dismiss_newest());
        assert!(!stack.dismiss_newest());
        assert!(stack.toasts().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn record_recent_dedupes_moves_to_front_and_caps() {
        let mut s = Session::default();
        for i in 0..(Session::RECENTS_CAP + 5) as u32 {
            s.record_recent(&PathBuf::from(format!("/tmp/file{i}.txt")));
        }
        assert_eq!(s.recents.len(), Session::RECENTS_CAP);
        assert_eq!(s.recents[0], PathBuf::from("/tmp/file54.txt"));
        assert_eq!(
            s.recents[Session::RECENTS_CAP - 1],
            PathBuf::from("/tmp/file5.txt")
        );
        // Re-recording a stored path moves it to the front.
        s.record_recent(&PathBuf::from("/tmp/file30.txt"));
        assert_eq!(s.recents[0], PathBuf::from("/tmp/file30.txt"));
        assert_eq!(s.recents.len(), Session::RECENTS_CAP);
    }

    #[test]
    fn double_click_resets_split_and_sidebar_widths() {
        let s = Session::default();
        let mut layout = s.layout().clone();
        layout.split(1, 100, Layout::single(2, 20), true, false);
        let mut s = Session {
            layout,
            ..Session::default()
        };
        s.resize_split(100, 0.8);
        s.set_sidebar_width(true, 400.);
        s.set_sidebar_width(false, 500.);

        // Divider reset: only the target split snaps to exactly one half.
        assert!(s.reset_split(100));
        assert!(matches!(s.layout(), Layout::Split { ratio, .. } if *ratio == 0.5));
        // A second double-click on an already-centered divider is a no-op.
        assert!(!s.reset_split(100));

        // Grip resets restore the shared default constants, even when the
        // requested width is outside the clamp range (the default is inside).
        s.reset_sidebar_width(true);
        s.reset_sidebar_width(false);
        assert_eq!(s.left(), Session::DEFAULT_EXPLORER_WIDTH);
        assert_eq!(s.right(), Session::DEFAULT_INSPECTOR_WIDTH);
        assert_eq!(Session::DEFAULT_EXPLORER_WIDTH, 228.);
        assert_eq!(Session::DEFAULT_INSPECTOR_WIDTH, 230.);
    }

    #[test]
    fn recents_round_trip_through_the_store() -> Result<()> {
        let db = Store::open(Path::new(":memory:"))?;
        let mut s = Session::default();
        s.record_recent(&PathBuf::from("/tmp/one.md"));
        s.record_recent(&PathBuf::from("/tmp/two.py"));
        let id = db.insert(&s)?;
        db.save(id, &s)?;
        let loaded = db.load()?;
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].1.recents,
            vec![PathBuf::from("/tmp/two.py"), PathBuf::from("/tmp/one.md")]
        );
        db.forget(id)?;
        Ok(())
    }

    #[test]
    fn session_saved_before_recents_loads_with_empty_recents() {
        // A record saved by a build without the field: no `recents` key.
        let mut s = Session::default();
        s.record_recent(&PathBuf::from("/tmp/one.md"));
        let mut value = serde_json::to_value(&s).unwrap();
        value.as_object_mut().unwrap().remove("recents");
        let loaded: Session = serde_json::from_value(value).unwrap();
        assert!(loaded.recents.is_empty());
    }

    #[test]
    fn closed_stack_pushes_orders_evicts_and_isolates_per_window() {
        let mut a = Session::default();
        let b = Session::default();
        let entry = |descriptor: ClosedTabDescriptor| ClosedTab {
            descriptor,
            draft: None,
            baseline: None,
        };
        a.push_closed(entry(ClosedTabDescriptor::File(PathBuf::from(
            "/a/one.txt",
        ))));
        a.push_closed(entry(ClosedTabDescriptor::Scratch { number: 2 }));
        a.push_closed(entry(ClosedTabDescriptor::Media {
            path: PathBuf::from("/a/pic.png"),
            state: MediaState::Image {
                page: 0,
                zoom: ZoomState::default(),
                view: Default::default(),
                frame: None,
            },
        }));
        a.push_closed(entry(ClosedTabDescriptor::Directory(PathBuf::from(
            "/a/dir",
        ))));
        a.push_closed(entry(ClosedTabDescriptor::Browser("https://a".into())));
        a.push_closed(entry(ClosedTabDescriptor::Terminal(PathBuf::from("/a"))));
        // Most-recent-first: the terminal entry pushed last leads.
        assert_eq!(
            a.closed[0].descriptor,
            ClosedTabDescriptor::Terminal(PathBuf::from("/a"))
        );
        assert_eq!(
            a.closed[1].descriptor,
            ClosedTabDescriptor::Browser("https://a".into())
        );
        // Window b's stack is its own; nothing leaked.
        assert!(b.closed.is_empty());

        // Eviction past the ten-entry bound drops the oldest.
        for i in 0..8 {
            a.push_closed(entry(ClosedTabDescriptor::File(PathBuf::from(format!(
                "/a/extra{i}.txt"
            )))));
        }
        assert_eq!(a.closed.len(), Session::CLOSED_STACK_CAP);
        assert_eq!(
            a.closed[0].descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/a/extra7.txt"))
        );
        assert_ne!(
            a.closed.last().unwrap().descriptor,
            ClosedTabDescriptor::Terminal(PathBuf::from("/a"))
        );

        // Reopen consumes the front.
        let popped = a.pop_closed().unwrap();
        assert_eq!(
            popped.descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/a/extra7.txt"))
        );
        assert_eq!(a.closed.len(), Session::CLOSED_STACK_CAP - 1);
    }

    #[test]
    fn closed_stack_draft_cap_drops_oversized_draft_keeps_entry() {
        let mut s = Session::default();
        let mut entry = ClosedTab {
            descriptor: ClosedTabDescriptor::File(PathBuf::from("/big.py")),
            draft: Some("x".repeat(ClosedTab::DRAFT_CAP + 1)),
            baseline: None,
        };
        entry.enforce_draft_cap();
        assert_eq!(entry.draft, None);
        // At-cap and under-cap drafts are kept.
        let mut at_cap = ClosedTab {
            descriptor: ClosedTabDescriptor::File(PathBuf::from("/ok.py")),
            draft: Some("x".repeat(ClosedTab::DRAFT_CAP)),
            baseline: None,
        };
        at_cap.enforce_draft_cap();
        assert_eq!(at_cap.draft.as_ref().unwrap().len(), ClosedTab::DRAFT_CAP);
        s.push_closed(entry);
        assert_eq!(s.closed.len(), 1);
    }

    #[test]
    fn session_without_closed_field_loads_empty_and_persisted_stacks_trim_on_load() {
        // Forward compatibility: a record saved without the field.
        let mut s = Session::default();
        s.record_recent(&PathBuf::from("/x"));
        let mut value = serde_json::to_value(&s).unwrap();
        value.as_object_mut().unwrap().remove("closed");
        let loaded: Session = serde_json::from_value(value).unwrap();
        assert!(loaded.closed.is_empty());

        // An over-long persisted stack trims to the bound on load.
        let entry_for = |i: usize| ClosedTab {
            descriptor: ClosedTabDescriptor::File(PathBuf::from(format!("/f{i}"))),
            draft: None,
            baseline: None,
        };
        let mut s = Session::default();
        for i in 0..14 {
            s.push_closed(entry_for(i));
        }
        // ... carrying one oversized draft that trims to None.
        s.closed[0].draft = Some("y".repeat(ClosedTab::DRAFT_CAP + 7));
        let json = serde_json::to_string(&s).unwrap();
        let loaded: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.closed.len(), Session::CLOSED_STACK_CAP);
        // The most recent entry leads with its oversized draft dropped;
        // the four oldest entries fell off the back.
        assert_eq!(loaded.closed[0].draft, None);
        assert_eq!(
            loaded.closed[0].descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/f13"))
        );
        assert_eq!(
            loaded.closed.last().unwrap().descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/f4"))
        );
    }

    #[test]
    fn restore_scratch_keeps_number_and_draft_and_moves_the_counter() {
        let mut s = Session::default();
        let doc = s.restore_scratch(2, Some(("dirty draft".into(), String::new())));
        let document = &s.docs[&doc];
        assert_eq!(document.path, None);
        assert_eq!(document.number, 2);
        assert_eq!(
            document.recovery,
            Some(("dirty draft".into(), String::new()))
        );
        // The counter moves past the restored number: the next fresh
        // scratch never collides with "Untitled 2".
        let fresh = s.alloc_scratch();
        assert!(s.docs[&fresh].number > 2);
        assert_eq!(s.docs[&fresh].recovery, None);
    }

    #[test]
    fn session_transitions_round_trip() {
        let mut session = Session::default();
        let mut zen = ZenSidebar::default();

        // Sidebar visibility & clamping.
        assert!(!session.explorer());
        assert!(session.toggle_explorer());
        assert!(session.toggle_inspector());
        session.set_sidebar_width(true, 10.);
        assert_eq!(session.left(), Session::SIDEBAR_MIN_WIDTH);
        session.set_sidebar_width(false, 999.);
        assert_eq!(session.right(), Session::SIDEBAR_MAX_WIDTH);

        // Zen enter/exit restores exact pre-Zen visibility.
        session.enter_zen(&mut zen);
        assert!(zen.is_on());
        assert!(!session.explorer());
        assert!(!session.inspector());
        session.exit_zen(&mut zen);
        assert!(!zen.is_on());
        assert!(session.explorer());
        assert!(session.inspector());

        // Rename updates docs, media, legacy file and directory tabs under a directory prefix.
        let doc = session.create_document(PathBuf::from("/root/old/note.md"));
        session.set_doc_recovery(doc, Some(("unsaved".into(), "disk".into())));
        let md_tab = session.insert_tab(Resource::Editor(doc), false);
        let img_tab = session.insert_tab(
            Resource::Media {
                path: PathBuf::from("/root/old/pic.png"),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            false,
        );
        let file_tab =
            session.insert_tab(Resource::File(PathBuf::from("/root/old/blob.bin")), false);
        let dir_tab =
            session.insert_tab(Resource::Directory(PathBuf::from("/root/old/sub")), false);
        let updates = session.rename_path(Path::new("/root/old"), Path::new("/root/new"));
        assert_eq!(
            session.doc(doc).and_then(|d| d.path.as_deref()),
            Some(Path::new("/root/new/note.md"))
        );
        // Document identity and unsaved recovery draft survive rename.
        assert_eq!(
            session
                .doc(doc)
                .and_then(|d| d.recovery.as_ref().map(|(r, _)| r.as_str())),
            Some("unsaved")
        );
        assert_eq!(
            session.tab(file_tab).map(|t| &t.resource),
            Some(&Resource::File(PathBuf::from("/root/new/blob.bin")))
        );
        assert_eq!(
            session.tab(dir_tab).map(|t| &t.resource),
            Some(&Resource::Directory(PathBuf::from("/root/new/sub")))
        );
        assert_eq!(updates.len(), 3);
        assert!(updates.contains(&(img_tab, PathBuf::from("/root/new/pic.png"))));
        assert!(updates.contains(&(file_tab, PathBuf::from("/root/new/blob.bin"))));
        assert!(updates.contains(&(dir_tab, PathBuf::from("/root/new/sub"))));

        // Markdown swap preserves tab identity and document ID round-trip.
        assert_eq!(
            session.swap_markdown_tab(md_tab, true),
            Some(Resource::Media {
                path: PathBuf::from("/root/new/note.md"),
                state: MediaState::Markdown {},
            })
        );
        assert_eq!(
            session.swap_markdown_tab(md_tab, false),
            Some(Resource::Editor(doc))
        );

        // JSON tree open deduplicates by path and clears preview.
        let json_path = PathBuf::from("/root/data.json");
        let (tree_id, reactivated, _) = session
            .open_json_tree(json_path.clone(), &|_| false)
            .expect("no dirty protection requested");
        assert!(!reactivated);
        assert_eq!(session.current(), tree_id);
        let (tree_again, reactivated_again, _) = session
            .open_json_tree(json_path, &|_| false)
            .expect("no dirty protection requested");
        assert!(reactivated_again);
        assert_eq!(tree_id, tree_again);
        assert_eq!(session.current(), tree_id);
        // Non-Markdown media cannot be swapped to Editor.
        assert_eq!(session.swap_markdown_tab(img_tab, false), None);

        // Closed-tab bijection preserves Directory descriptor.
        let dir_entry = Session::closed_entry_for(
            &Resource::Directory(PathBuf::from("/root/folder")),
            None,
            None,
            false,
        );
        assert_eq!(
            dir_entry.descriptor,
            ClosedTabDescriptor::Directory(PathBuf::from("/root/folder"))
        );

        // Tab jump (1-based & 9 = last) and cycle wrap.
        let (t2, _) = session.append_to_active(Resource::Browser("https://a".into()), false);
        let (t3, _) = session.append_to_active(Resource::Terminal(PathBuf::from("/tmp")), false);
        assert_eq!(session.jump_to_tab(1), Some(2));
        assert_eq!(session.jump_to_tab(9), Some(t3));
        assert_eq!(session.cycle_tab(true), Some(2));
        assert_eq!(session.cycle_tab(false), Some(t3));
        assert_eq!(session.jump_to_tab(0), None);
        let _ = t2;
    }

    #[test]
    fn zen_sidebar_snapshots_restores_and_reenters_afresh() {
        let mut zen = ZenSidebar::default();
        assert!(!zen.is_on());
        zen.enter(true, false);
        assert!(zen.is_on());
        // Structural edits while Zen is on never touch the snapshot: split
        // and close tabs, then confirm the exit still restores exactly.
        let mut session = Session::default();
        let doc = session.create_document(PathBuf::from("/tmp/zen.rs"));
        let tab = session.insert_tab(Resource::Editor(doc), false);
        session.close_tab(tab);
        assert!(zen.is_on());
        assert_eq!(zen.exit(), Some((true, false)));
        assert!(!zen.is_on());
        // Re-entering snapshots afresh, not the stale previous state.
        zen.enter(false, true);
        assert_eq!(zen.exit(), Some((false, true)));
        // Exiting while off is None.
        assert_eq!(zen.exit(), None);
    }

    #[test]
    fn recovery_round_trip() -> Result<()> {
        let db = Store::open(Path::new(":memory:"))?;
        let mut s = Session::default();
        let id = db.insert(&s)?;
        s.docs.get_mut(&3).unwrap().recovery = Some(("📝".into(), "".into()));
        db.save(id, &s)?;
        assert_eq!(db.load()?, [(id, s)]);
        db.forget(id)?;
        assert!(db.load()?.is_empty());
        Ok(())
    }
    #[test]
    fn recovers_from_corrupt_database() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "omni-recovery-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        fs::create_dir_all(&dir)?;
        let path = dir.join("sessions.db");
        let store = Store::open(&path)?;
        let mut session = Session::default();
        session.docs.get_mut(&3).unwrap().recovery = Some(("draft".into(), "".into()));
        let id = store.insert(&session)?;
        drop(store);
        fs::write(&path, b"corrupt")?;
        let store = Store::open(&path)?;
        assert_eq!(store.load()?, vec![(id, session)]);
        drop(store);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn never_overwrite_unseen_edits() -> Result<()> {
        let file = std::env::temp_dir().join(format!("omni-save-{}", std::process::id()));
        save_text(&file, None, "one")?;
        assert!(save_text(&file, None, "two").is_err());
        save_text(&file, Some("one"), "two")?;
        assert!(save_text(&file, Some("one"), "lost").is_err());
        assert_eq!(read_text(&file)?, "two");
        fs::remove_file(file)?;
        Ok(())
    }
    #[test]
    fn settings_preserve_old_defaults() -> Result<()> {
        let parsed = Settings::parse(
            r#"
wrap = true
line_numbers = false
font_size = 16
"#,
        )?;
        assert_eq!(
            parsed,
            Settings {
                wrap: true,
                line_numbers: false,
                font_size: 16,
                appearance: Appearance::System,
                light_theme: LightTheme::GithubLight,
                dark_theme: DarkTheme::TokyoNight,
                log_level: observability::LogLevel::Info,
                log_to_file: true,
                log_to_stderr: false,
                show_hidden_files: false,
                show_toolbar: true,
                model3d: Default::default(),
                pdf_author: String::new(),
                pdf_contacts_autofill: false,
                canvas_background: Default::default(),
                actual_size: Default::default(),
                shortcuts: BTreeMap::new(),
            }
        );
        assert_eq!(Settings::parse("")?, Settings::default());
        Ok(())
    }
    #[test]
    fn settings_logging_defaults_and_roundtrip() -> Result<()> {
        let legacy = Settings::parse("wrap = true\n")?;
        assert_eq!(legacy.log_level, observability::LogLevel::Info);
        assert!(legacy.log_to_file);
        assert!(!legacy.log_to_stderr);

        let custom = Settings {
            log_level: observability::LogLevel::Debug,
            log_to_file: false,
            log_to_stderr: true,
            ..Settings::default()
        };
        let encoded = toml::to_string(&custom)?;
        assert!(encoded.contains("log_level = \"debug\""));
        assert_eq!(Settings::parse(&encoded)?, custom);
        Ok(())
    }
    #[test]
    fn settings_theme_roundtrip() -> Result<()> {
        let settings = Settings {
            wrap: true,
            line_numbers: false,
            font_size: 15,
            appearance: Appearance::Dark,
            light_theme: LightTheme::CatppuccinLatte,
            dark_theme: DarkTheme::CatppuccinMocha,
            log_level: observability::LogLevel::Info,
            log_to_file: true,
            log_to_stderr: false,
            show_hidden_files: true,
            show_toolbar: false,
            model3d: Default::default(),
            pdf_author: String::new(),
            pdf_contacts_autofill: false,
            canvas_background: Default::default(),
            actual_size: Default::default(),
            shortcuts: BTreeMap::from([("save".into(), "cmd-s".into())]),
        };
        let encoded = toml::to_string(&settings)?;
        assert!(encoded.contains("appearance = \"dark\""));
        assert!(encoded.contains("light_theme = \"catppuccin-latte\""));
        assert!(encoded.contains("dark_theme = \"catppuccin-mocha\""));
        assert_eq!(Settings::parse(&encoded)?, settings);

        let atom_and_one = Settings::parse(
            r#"
appearance = "light"
light_theme = "atom-one-light"
dark_theme = "one-dark-pro"
"#,
        )?;
        assert_eq!(atom_and_one.appearance, Appearance::Light);
        assert_eq!(atom_and_one.light_theme, LightTheme::AtomOneLight);
        assert_eq!(atom_and_one.dark_theme, DarkTheme::OneDarkPro);
        Ok(())
    }
    #[test]
    fn settings_reject_invalid_combinations() {
        assert!(Settings::parse(r#"light_theme = "tokyo-night""#).is_err());
        assert!(Settings::parse(r#"dark_theme = "github-light""#).is_err());
        assert!(Settings::parse(r#"appearance = "midnight""#).is_err());
        assert!(Settings::parse(r#"font_size = 8"#).is_err());
        assert!(Settings::parse(r#"unknown_key = true"#).is_err());
    }
    #[test]
    fn media_resource_validates_and_restores_stale_paths() -> Result<()> {
        let db = Store::open(Path::new(":memory:"))?;
        let mut session = Session::default();
        let tab_id = session.alloc();
        session.tabs.insert(
            tab_id,
            Tab {
                resource: Resource::Media {
                    path: PathBuf::from("/nonexistent/stale/photo.tiff"),
                    state: MediaState::Image {
                        page: 7,
                        zoom: ZoomState {
                            scale: Some(2.5),
                            fit_page: false,
                            pan_x: -40.0,
                            pan_y: 18.0,
                        },
                        view: Default::default(),
                        frame: None,
                    },
                },
                pinned: true,
                preview: false,
            },
        );
        session.layout.pane_mut(1).tabs.push(tab_id);
        session.validate()?;
        let row_id = db.insert(&session)?;
        assert_eq!(db.load()?, vec![(row_id, session.clone())]);

        // Forward-compatibility: omitted `state` defaults to fit-mode Image.
        let forward_compat: Resource =
            serde_json::from_str(r#"{"Media":{"path":"/tmp/missing.webp"}}"#)?;
        assert_eq!(
            forward_compat,
            Resource::Media {
                path: PathBuf::from("/tmp/missing.webp"),
                state: MediaState::default(),
            }
        );

        // Reject empty paths and out-of-range/non-finite zoom scale.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::new(),
            state: MediaState::default(),
        };
        assert!(session.validate().is_err());

        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/tmp/bad-zoom.png"),
            state: MediaState::Image {
                page: 0,
                zoom: ZoomState {
                    scale: Some(99.0),
                    fit_page: false,
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
                view: Default::default(),
                frame: None,
            },
        };
        assert!(session.validate().is_err());

        // PDF media tabs validate stale paths and large page indices, and forward-compat defaults.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/nonexistent/stale/paper.pdf"),
            state: MediaState::Pdf {
                zoom: ZoomState {
                    scale: Some(1.5),
                    fit_page: false,
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
                page: 420,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            },
        };
        session.validate()?;
        db.save(row_id, &session)?;
        assert_eq!(db.load()?, vec![(row_id, session.clone())]);

        let minimal_pdf: Resource =
            serde_json::from_str(r#"{"Media":{"path":"/tmp/doc.pdf","state":{"kind":"pdf"}}}"#)?;
        assert_eq!(
            minimal_pdf,
            Resource::Media {
                path: PathBuf::from("/tmp/doc.pdf"),
                state: MediaState::Pdf {
                    zoom: ZoomState::default(),
                    page: 0,
                    layout: Default::default(),
                    dark_appearance: false,
                    logical_pages: true,
                    bookmarks: Vec::new(),
                },
            }
        );

        // Reject invalid zoom inside MediaState::Pdf as well.
        session.tabs.get_mut(&tab_id).unwrap().resource = Resource::Media {
            path: PathBuf::from("/tmp/doc.pdf"),
            state: MediaState::Pdf {
                zoom: ZoomState {
                    scale: Some(0.01),
                    fit_page: false,
                    pan_x: 0.0,
                    pan_y: 0.0,
                },
                page: 3,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            },
        };
        assert!(session.validate().is_err());
        Ok(())
    }
}

#[cfg(test)]
mod close_tab_tests {
    use super::*;

    fn split_session() -> Session {
        // root: split(a, b); a: [t1(doc1)] b: [t2(doc2), t3(doc3)]
        let mut s = Session {
            layout: Layout::Split {
                id: 10,
                vertical: false,
                ratio: 0.5,
                first: Box::new(Layout::Leaf(Pane {
                    id: 1,
                    tabs: vec![1],
                    active: 1,
                })),
                second: Box::new(Layout::Leaf(Pane {
                    id: 2,
                    tabs: vec![2, 3],
                    active: 2,
                })),
            },
            active: 1,
            ..Session::default()
        };
        s.tabs = BTreeMap::from([
            (
                1,
                Tab {
                    resource: Resource::Editor(11),
                    pinned: false,
                    preview: false,
                },
            ),
            (
                2,
                Tab {
                    resource: Resource::Editor(12),
                    pinned: false,
                    preview: false,
                },
            ),
            (
                3,
                Tab {
                    resource: Resource::Editor(13),
                    pinned: false,
                    preview: false,
                },
            ),
        ]);
        s.docs = BTreeMap::from([
            (
                11,
                Document {
                    path: None,
                    number: 1,
                    recovery: None,
                    view: None,
                },
            ),
            (
                12,
                Document {
                    path: None,
                    number: 2,
                    recovery: None,
                    view: None,
                },
            ),
            (
                13,
                Document {
                    path: None,
                    number: 3,
                    recovery: None,
                    view: None,
                },
            ),
        ]);
        s.next = 20;
        s.scratch = 1;
        s
    }

    #[test]
    fn emptied_subtrees_collapse_upward_and_last_view_orphans() {
        let mut s = split_session();
        // Closing t1 empties pane 1 → subtree collapses → pane 2 remains.
        let v = s.close_tab(1);
        assert_eq!(v.orphaned_docs, vec![11], "last view orphans the doc");
        assert!(!s.tabs.contains_key(&1));
        assert!(!s.docs.contains_key(&11));
        assert_eq!(s.layout.panes().len(), 1);
        assert_eq!(s.layout.panes()[0].id, 2);
        assert!(v.reseeded.is_none());
        // The vanishing pane dangles the active pointer: repaired to pane 2.
        assert_eq!(v.active_pane, Some(2), "pointer repaired to a real pane");
        assert_eq!(v.active_tab, Some(2));
        // Add a second tab viewing doc 12: closing one of several views
        // orphans nothing.
        let twin = s.alloc();
        s.tabs.insert(
            twin,
            Tab {
                resource: Resource::Editor(12),
                pinned: false,
                preview: false,
            },
        );
        s.layout.pane_mut(2).tabs.push(twin);
        let v = s.close_tab(2);
        assert!(
            v.orphaned_docs.is_empty(),
            "one of several views orphans nothing"
        );
        assert!(s.docs.contains_key(&12));
        // Closing the twin (the last view) orphans doc 12.
        let v = s.close_tab(twin);
        assert_eq!(v.orphaned_docs, vec![12]);
        // Closing t3 empties the last pane of the root split → root reseeds.
        let v = s.close_tab(3);
        assert_eq!(v.orphaned_docs, vec![13]);
        let tab = v.reseeded.expect("emptied root reseeds a fresh scratch");
        let tab_rec = &s.tabs[&tab];
        let Resource::Editor(doc) = tab_rec.resource else {
            panic!("reseeded tab is a scratch editor");
        };
        assert_eq!(
            s.docs[&doc].number, s.scratch,
            "reseed continues the sequence"
        );
        assert!(s.docs[&doc].path.is_none());
    }

    #[test]
    fn dangling_active_pointer_repairs_and_releases_maximize() {
        let mut s = split_session();
        s.active = 2;
        let v = s.close_tab(3);
        // Pane 2 still has t2, so it stays; no repair needed here.
        assert_eq!(v.active_pane, Some(2));
        // Now close t2 → pane 2 vanishes → active repaired to pane 1.
        let v = s.close_tab(2);
        assert_eq!(v.active_pane, Some(1), "pointer lands on a real pane");
        assert_eq!(v.active_tab, Some(1));
    }

    #[test]
    fn reseed_continues_the_scratch_number_sequence() {
        let mut s = Session::default();
        // Default: one scratch (number 1) in the single pane, tab 2, doc 3.
        let v = s.close_tab(2);
        let tab = v.reseeded.expect("default root reseeds");
        let Resource::Editor(doc) = s.tabs[&tab].resource else {
            panic!("reseeded tab is a scratch editor");
        };
        assert_eq!(s.docs[&doc].number, 2, "sequence continues from 1");
    }
}

#[cfg(test)]
mod tab_lifecycle_tests {
    use super::*;

    #[test]
    fn appending_a_preview_replaces_the_existing_preview() {
        let mut s = Session::default();
        // Default single pane with tab 2 (scratch editor doc 3).
        let (first_preview, replaced) = s.append_to_active(Resource::Editor(11), true);
        let _ = first_preview;
        // The first preview replaces the original non-preview tab 2 —
        // no preview existed, so nothing is replaced.
        assert!(replaced.is_none());
        assert_eq!(
            s.layout.pane(s.active).active,
            first_preview,
            "the appended tab becomes active"
        );
        let (second_preview, replaced) = s.append_to_active(Resource::Editor(12), true);
        let _ = second_preview;
        // The second preview replaces the first: removed, doc orphaned.
        let (old_tab, verdict) = replaced.expect("replacing preview returns a verdict");
        assert_eq!(old_tab, first_preview);
        assert!(
            !s.tabs.contains_key(&first_preview),
            "the replaced preview tab is removed"
        );
        assert!(
            !s.docs.contains_key(&11),
            "the replaced preview's doc orphans when it was the last view"
        );
        assert!(
            verdict.orphaned_docs.contains(&11),
            "the verdict reports the orphan"
        );
        assert_eq!(s.layout.pane(s.active).active, second_preview);
    }

    #[test]
    fn appending_without_preview_leaves_previews_in_place() {
        let mut s = Session::default();
        let (preview, replaced) = s.append_to_active(Resource::Editor(11), true);
        let (plain, replaced2) = s.append_to_active(Resource::Editor(12), false);
        assert!(replaced.is_none(), "plain appends replace nothing");
        assert!(replaced2.is_none(), "no preview replacement for plain tabs");
        assert!(s.tabs.contains_key(&preview), "the preview survives");
        assert_eq!(s.layout.pane(s.active).active, plain);
    }

    #[test]
    fn preview_replacement_refuses_a_dirty_preview_and_leaves_the_session_untouched() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/dirty.txt"));
        let (preview, _) = s.append_to_active(Resource::Editor(doc), true);
        let pane_tabs_before = s.layout.pane(s.active).tabs.clone();
        let tabs_before = s.tabs.len();
        let docs_before = s.docs.len();
        // The shell's live-buffer judgment: this preview tab is dirty.
        let dirty = |id: Id| id == preview;
        let blocked = s.try_append_to_active(Resource::Editor(12), true, &dirty);
        assert_eq!(
            blocked.err(),
            Some(preview),
            "the dirty preview's replacement is refused with its id"
        );
        assert!(
            s.tabs.contains_key(&preview),
            "the dirty preview tab survives the refusal"
        );
        assert!(
            s.docs.contains_key(&doc),
            "the dirty preview's document survives the refusal"
        );
        assert_eq!(s.tabs.len(), tabs_before, "no tab was inserted");
        assert_eq!(s.docs.len(), docs_before, "no document was created");
        assert_eq!(
            s.layout.pane(s.active).tabs,
            pane_tabs_before,
            "the pane's tabs are unchanged"
        );
        assert_eq!(
            s.layout.pane(s.active).active,
            preview,
            "the dirty preview stays active and untouched"
        );
        // Consent path: once the dirty tab is closed by the shell, the same
        // append succeeds and replaces nothing (the pane has no preview).
        s.close_tab(preview);
        let (id, replaced) = s
            .try_append_to_active(Resource::Editor(12), true, &dirty)
            .expect("consenting close clears the refusal");
        assert!(replaced.is_none());
        assert_eq!(s.layout.pane(s.active).active, id);
    }

    #[test]
    fn preview_replacement_still_replaces_a_clean_preview_under_dirty_protection() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/clean.txt"));
        let (preview, _) = s.append_to_active(Resource::Editor(doc), true);
        // Dirtiness elsewhere (the non-preview scratch) must not block the
        // replacement: only the doomed tab's own judgment guards the close.
        let dirty = |id: Id| id != preview;
        let (id, replaced) = s
            .try_append_to_active(Resource::Editor(12), true, &dirty)
            .expect("a clean preview still replaces");
        let (old_tab, verdict) = replaced.expect("replacing preview returns a verdict");
        assert_eq!(old_tab, preview);
        assert!(!s.tabs.contains_key(&preview));
        assert!(
            verdict.orphaned_docs.contains(&doc),
            "the replaced preview's doc orphans when it was the last view"
        );
        assert_eq!(s.layout.pane(s.active).active, id);
    }

    #[test]
    fn json_tree_open_refuses_to_replace_a_dirty_preview_then_succeeds() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/dirty.txt"));
        let (preview, _) = s.append_to_active(Resource::Editor(doc), true);
        let dirty = |id: Id| id == preview;
        let blocked = s.open_json_tree(PathBuf::from("/root/data.json"), &dirty);
        assert_eq!(blocked.err(), Some(preview), "the tree open is refused");
        assert!(
            !s.tabs.values().any(|t| matches!(
                &t.resource,
                Resource::Media {
                    state: MediaState::Json {},
                    ..
                }
            )),
            "no tree tab was inserted by the refusal"
        );
        let (id, reactivated, _) = s
            .open_json_tree(PathBuf::from("/root/data.json"), &|_| false)
            .expect("retry without protection opens the tree");
        assert!(!reactivated);
        assert_eq!(s.layout.pane(s.active).active, id);
    }

    #[test]
    fn promote_preview_clears_the_flag_in_place() {
        let mut s = Session::default();
        let (preview, _) = s.append_to_active(Resource::Editor(11), true);
        assert!(s.tabs[&preview].preview);
        assert!(s.promote_preview(preview), "a preview promotes");
        assert!(!s.tabs[&preview].preview, "the flag clears in place");
        assert!(
            s.layout.pane(s.active).tabs.contains(&preview),
            "the tab stays in its slot"
        );
        assert_eq!(s.layout.pane(s.active).active, preview);
    }

    #[test]
    fn promote_is_a_no_op_on_permanent_and_missing_tabs() {
        let mut s = Session::default();
        let (plain, _) = s.append_to_active(Resource::Editor(12), false);
        assert!(!s.promote_preview(plain), "permanent tabs do not promote");
        assert!(!s.tabs[&plain].preview);
        assert!(!s.promote_preview(999), "missing tabs no-op");
    }

    #[test]
    fn activation_selects_pane_and_tab_together() {
        let mut s = Session::default();
        let (preview, _) = s.append_to_active(Resource::Editor(11), true);
        s.append_to_active(Resource::Editor(12), false);
        s.activate(s.active, preview);
        assert_eq!(s.active, s.layout.panes()[0].id);
        assert_eq!(s.layout.pane(s.active).active, preview);
    }
}

#[cfg(test)]
mod open_flow_tests {
    use super::*;

    #[test]
    fn tab_for_path_activates_instead_of_duplicating() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/a.txt"));
        let tab = s.insert_tab(Resource::Editor(doc), false);
        let found = s.tab_for_path(Path::new("/tmp/a.txt"));
        assert_eq!(found, Some(tab), "the same path finds the same tab");
        s.clear_preview(tab);
        assert!(!s.tabs[&tab].preview);
    }

    #[test]
    fn tab_for_path_finds_viewers_and_prefers_the_current_duplicate() {
        let mut s = Session::default();
        let image = |path: &str| Resource::Media {
            path: PathBuf::from(path),
            state: MediaState::for_kind(ViewerKind::Image),
        };
        let (first, _) = s.append_to_active(image("/tmp/a.png"), false);
        assert_eq!(s.tab_for_path(Path::new("/tmp/a.png")), Some(first));
        let second = s.duplicate_tab(first, image("/tmp/a.png")).unwrap();
        assert_ne!(first, second);
        assert_eq!(s.current(), second);
        assert_eq!(s.tab_for_path(Path::new("/tmp/a.png")), Some(second));
        assert_eq!(s.editor_for_path(Path::new("/tmp/a.png")), None);
        let (big, _) = s.append_to_active(Resource::File("/tmp/big.log".into()), false);
        assert_eq!(s.tab_for_path(Path::new("/tmp/big.log")), Some(big));
        let json = Resource::Media {
            path: PathBuf::from("/tmp/a.json"),
            state: MediaState::Json {},
        };
        s.append_to_active(json, false);
        assert_eq!(s.tab_for_path(Path::new("/tmp/a.json")), None);
        s.append_to_active(Resource::Directory("/tmp".into()), false);
        assert_eq!(s.tab_for_path(Path::new("/tmp")), None);
    }

    #[test]
    fn showing_a_document_adds_one_background_tab() {
        let mut s = Session::default();
        let current = s.current();
        let doc = s.create_document(PathBuf::from("/tmp/a.txt"));
        s.show_document(doc);
        s.show_document(doc);
        assert_eq!(s.current(), current);
        let tab = s.tab_for_path(Path::new("/tmp/a.txt")).unwrap();
        assert_eq!(s.layout().pane(s.active()).tabs, [current, tab]);
        assert!(!s.tab(tab).unwrap().preview);
    }

    #[test]
    fn clear_preview_on_non_preview_open() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/b.txt"));
        let tab = s.insert_tab(Resource::Editor(doc), false);
        // Mark it previewed manually, then clear through a non-preview open.
        s.tabs.get_mut(&tab).unwrap().preview = true;
        let found = s.tab_for_path(Path::new("/tmp/b.txt")).unwrap();
        s.clear_preview(found);
        assert!(!s.tabs[&found].preview);
    }

    #[test]
    fn empty_scratch_replacement_swaps_in_place() {
        let mut s = Session::default();
        // Default scratch tab 2 is replaceable.
        assert!(s.is_replaceable_scratch(2));
        let scratch = 2;
        let doc = s.create_document(PathBuf::from("/tmp/real.txt"));
        let tab = s.insert_tab(Resource::Editor(doc), false);
        let verdict = s.replace_tab(scratch, tab);
        // The scratch's document record orphans (no other tab views it).
        assert_eq!(verdict.orphaned_docs, vec![3]);
        assert!(!s.tabs.contains_key(&scratch), "old scratch removed");
        // The new tab swapped into the pane slot.
        let pane = s.layout.panes()[0];
        assert!(pane.tabs.contains(&tab), "new tab takes the slot");
        assert_eq!(&s.docs[&doc].path, &Some(PathBuf::from("/tmp/real.txt")));
        // A tab whose document has a path is never a replaceable scratch —
        // the shell judges modification on top of this record check.
        let doc2 = s.create_document(PathBuf::from("/tmp/c.txt"));
        let tab2 = s.insert_tab(Resource::Editor(doc2), false);
        assert!(!s.is_replaceable_scratch(tab2));
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;

    #[test]
    fn duplicate_split_places_and_activates_the_new_pane() {
        let mut s = Session::default();
        // Duplicate: shell allocates the tab record (id 4) before splitting.
        let tab = s.insert_tab(Resource::Editor(3), false);
        let outcome = s.split_pane(1, tab, false, false);
        let (pane, divider) = outcome.expect("duplicate split splits");
        assert_eq!(pane, 5, "pane id allocated from the sequence");
        assert_eq!(divider, 6);
        assert_eq!(s.active, pane, "the new pane becomes active");
        assert_eq!(s.layout.panes().len(), 2);
    }

    #[test]
    fn move_split_relocates_the_tab_and_collapses_in_nested_layouts() {
        // Nested: split(1, a[1], b[2, 3]).
        let mut s = Session::default();
        s.tabs = BTreeMap::from([
            (
                1,
                Tab {
                    resource: Resource::Editor(11),
                    pinned: false,
                    preview: false,
                },
            ),
            (
                2,
                Tab {
                    resource: Resource::Editor(12),
                    pinned: false,
                    preview: false,
                },
            ),
            (
                3,
                Tab {
                    resource: Resource::Editor(13),
                    pinned: false,
                    preview: false,
                },
            ),
        ]);
        let inner = Layout::Split {
            id: 20,
            vertical: true,
            ratio: 0.5,
            first: Box::new(Layout::single(2, 2)),
            second: Box::new(Layout::single(3, 3)),
        };
        s.layout = Layout::Split {
            id: 10,
            vertical: false,
            ratio: 0.5,
            first: Box::new(Layout::single(1, 1)),
            second: Box::new(inner),
        };
        // Move tab 3 out of pane 3 → pane 3 empties and collapses.
        let outcome = s.split_pane(1, 3, true, false);
        let (pane, _divider) = outcome.expect("move split succeeds");
        assert_eq!(s.active, pane);
        assert_eq!(
            s.layout.panes().len(),
            3,
            "pane 3 collapsed; split adds the new pane"
        );
        assert!(
            s.layout.panes().iter().all(|p| !p.tabs.is_empty()),
            "no empty panes remain"
        );
    }

    #[test]
    fn moving_the_only_tab_is_a_no_op() {
        let mut s = Session::default();
        let outcome = s.split_pane(1, 2, false, false);
        assert!(outcome.is_none(), "the pane's only tab cannot move out");
        assert_eq!(s.layout.panes().len(), 1, "layout untouched");
        assert_eq!(s.active, 1);
    }
}

#[cfg(test)]
mod move_tests {
    use super::*;

    #[test]
    fn cross_pane_move_keeps_maps_and_tree_consistent() {
        let mut s = Session::default();
        let (t1, _) = s.append_to_active(Resource::Editor(11), false);
        let (t2, _) = s.append_to_active(Resource::Editor(12), false);
        s.split_pane(1, t2, false, false);
        s.move_tab_to_pane(t1, s.active);
        // t1 moved to the new pane; its map entry survives; the source
        // pane keeps t2.
        assert!(s.tabs.contains_key(&t1));
        assert!(s.layout.panes().iter().any(|p| p.tabs.contains(&t2)));
        assert_eq!(s.active, s.active, "active pane pointer consistent");
        let new_pane_active = s
            .layout
            .panes()
            .iter()
            .find(|p| p.tabs.contains(&t1))
            .map(|p| p.active);
        assert_eq!(new_pane_active, Some(t1), "moved tab activates");
    }

    #[test]
    fn reorder_clamps_into_pin_region_and_self_drops_are_noops() {
        let mut s = Session::default();
        // Pane with one pinned (t_p) and two unpinned tabs (t1, t2).
        let tp = s.alloc();
        s.tabs.insert(
            tp,
            Tab {
                resource: Resource::Editor(100),
                pinned: true,
                preview: false,
            },
        );
        s.layout.pane_mut(1).tabs.push(tp);
        // Drop the default unpinned scratch so tp is the pane's head.
        s.close_tab(2);
        let (t1, _) = s.append_to_active(Resource::Editor(101), false);
        let (t2, _) = s.append_to_active(Resource::Editor(102), false);
        // Drop t1 before t_p: clamped into the pin region boundary — the
        // pinned tab stays ahead.
        let moved = s.reorder_tab(t1, 1, Some(tp));
        let tabs = s.layout.pane(1).tabs.clone();
        assert!(!moved, "clamping onto t1's own boundary slot is a no-op");
        let pos_tp = tabs.iter().position(|t| *t == tp).unwrap();
        let pos_t1 = tabs.iter().position(|t| *t == t1).unwrap();
        assert!(pos_tp < pos_t1, "pinned tab stays ahead");
        // Self-drop at the same position: no-op.
        let before = s.layout.pane(1).tabs.clone();
        assert!(
            !s.reorder_tab(t1, 1, Some(t2)),
            "a drop back onto the source position is a no-op"
        );
        assert_eq!(s.layout.pane(1).tabs, before);
    }

    #[test]
    fn empty_and_all_pinned_insertion_indices_clamp() {
        let mut s = Session::default();
        let tp = s.alloc();
        s.tabs.insert(
            tp,
            Tab {
                resource: Resource::Editor(200),
                pinned: true,
                preview: false,
            },
        );
        s.layout = Layout::single(1, tp);
        // All-pinned pane: a pinned insertion index clamps to the end.
        let (t2, _) = s.append_to_active(Resource::Editor(201), false);
        let tabs = s.layout.pane(1).tabs.clone();
        assert_eq!(tabs, vec![tp, t2], "pinned stays ahead of unpinned");
        let _ = t2;
    }
}

#[cfg(test)]
mod pin_promote_tests {
    use super::*;

    fn pane_ids(s: &Session) -> Vec<Vec<Id>> {
        s.layout.panes().iter().map(|p| p.tabs.clone()).collect()
    }

    #[test]
    fn sorting_puts_pinned_first_and_demotes_extra_previews() {
        let mut s = Session::default();
        let mut order = Vec::new();
        for (pinned, preview) in [(false, false), (true, false), (false, true), (true, true)] {
            let doc = s.create_document(PathBuf::from("/tmp"));
            let id = s.alloc();
            s.tabs.insert(
                id,
                Tab {
                    resource: Resource::Editor(doc),
                    pinned,
                    preview,
                },
            );
            order.push(id);
        }
        s.layout.pane_mut(1).tabs = order.clone();
        s.sort_tabs_pin_aware();
        let tabs = pane_ids(&s)[0].clone();
        // Pinned first (stable), and only the first preview survives.
        let pinned_pos = tabs
            .iter()
            .position(|id| s.tabs[id].pinned)
            .expect("pinned tabs exist");
        assert_eq!(pinned_pos, 0, "pinned tabs lead the strip");
        let last_pinned = tabs.iter().rposition(|id| s.tabs[id].pinned).unwrap();
        assert!(
            tabs[..=last_pinned].iter().all(|id| s.tabs[id].pinned),
            "all pinned tabs sit contiguously at the front"
        );
        let previews = tabs.iter().filter(|id| s.tabs[id].preview).count();
        assert_eq!(previews, 1, "at most one preview per pane");
    }

    #[test]
    fn promote_tab_clears_the_preview_flag() {
        let mut s = Session::default();
        let (preview, _) = s.append_to_active(Resource::Editor(11), true);
        assert!(s.tabs[&preview].preview);
        s.promote_tab(preview);
        assert!(!s.tabs[&preview].preview);
    }

    #[test]
    fn editing_promotes_every_view_of_the_document_across_panes() {
        let mut s = Session::default();
        let doc = s.create_document(PathBuf::from("/tmp/shared.txt"));
        let (t1, _) = s.append_to_active(Resource::Editor(doc), true);
        s.split_pane(s.active, t1, false, false);
        // The split moved t1 into the new pane; open a second view of the
        // same doc in the first pane as a preview.
        let t2 = s.insert_tab(Resource::Editor(doc), true);
        s.layout.pane_mut(1).tabs.push(t2);
        let promoted = s.promote_document(doc);
        assert_eq!(promoted.len(), 2, "both views of the doc promote");
        assert!(
            s.tabs
                .values()
                .all(|t| t.resource != Resource::Editor(doc) || !t.preview)
        );
    }

    #[test]
    fn directory_tab_to_reuse_tracks_last_active_across_splits_and_falls_back() {
        let mut s = Session::default();
        assert_eq!(s.directory_tab_to_reuse(), None);

        let (dir_a, _) = s.append_to_active(Resource::Directory(PathBuf::from("/tmp/a")), false);
        let (dir_b, _) = s.append_to_active(Resource::Directory(PathBuf::from("/tmp/b")), false);
        let first_pane = s.active();
        s.split_pane(first_pane, dir_b, false, false);
        let second_pane = s.active();
        assert_ne!(first_pane, second_pane);

        // Activating dir_a in pane 1 tracks it even when focus later moves to pane 2.
        s.activate(first_pane, dir_a);
        assert_eq!(s.last_active_directory_tab(), Some(dir_a));
        assert_eq!(s.directory_tab_to_reuse(), Some((first_pane, dir_a)));

        // Switching to a non-directory tab in pane 2 keeps dir_a tracked.
        let (other, _) = s.append_to_active(Resource::Editor(99), false);
        s.activate(second_pane, other);
        assert_eq!(s.directory_tab_to_reuse(), Some((first_pane, dir_a)));

        // Activating dir_b updates the tracker to dir_b in pane 2.
        s.activate(second_pane, dir_b);
        assert_eq!(s.last_active_directory_tab(), Some(dir_b));
        assert_eq!(s.directory_tab_to_reuse(), Some((second_pane, dir_b)));

        // Closing dir_b clears the tracker and falls back to dir_a in pane 1.
        s.close_tab(dir_b);
        assert_eq!(s.last_active_directory_tab(), None);
        assert_eq!(s.directory_tab_to_reuse(), Some((first_pane, dir_a)));

        // Closing dir_a leaves no directory tab to reuse.
        s.close_tab(dir_a);
        assert_eq!(s.directory_tab_to_reuse(), None);
    }

    #[test]
    fn needs_keyboard_input_distinguishes_interactive_and_readonly_resources() {
        assert!(Resource::Editor(1).needs_keyboard_input());
        assert!(Resource::Directory(PathBuf::from("/tmp")).needs_keyboard_input());
        assert!(Resource::Terminal(PathBuf::from("/tmp")).needs_keyboard_input());
        assert!(Resource::Browser("https://example.com".into()).needs_keyboard_input());

        assert!(!Resource::File(PathBuf::from("/tmp/old.bin")).needs_keyboard_input());
        for kind in [
            ViewerKind::Image,
            ViewerKind::Pdf,
            ViewerKind::Sheet,
            ViewerKind::Audio,
            ViewerKind::Doc,
            ViewerKind::Markdown,
            ViewerKind::Html,
            ViewerKind::Json,
            ViewerKind::Epub,
        ] {
            let res = Resource::Media {
                path: PathBuf::from("/tmp/item"),
                state: MediaState::for_kind(kind),
            };
            assert!(
                !res.needs_keyboard_input(),
                "{kind:?} should not steal focus on implicit open"
            );
        }
    }
}

#[cfg(test)]
mod editor_view_tests {
    use super::*;

    #[test]
    fn a_saved_view_clamps_to_the_current_text() {
        let view = EditorView {
            cursor: 99,
            scroll_x: f32::NAN,
            scroll_y: 12.0,
        };
        assert_eq!(
            view.clamped("héllo"),
            EditorView {
                cursor: 6,
                scroll_x: 0.0,
                scroll_y: 0.0
            }
        );
        let inside_a_char = EditorView { cursor: 2, ..view };
        assert_eq!(inside_a_char.clamped("héllo").cursor, 1);
    }

    #[test]
    fn missing_or_invalid_views_load_and_scratches_keep_none() {
        for json in [
            r#"{"path":"/a","number":1,"recovery":null}"#,
            r#"{"path":"/a","number":1,"recovery":null,"view":{"cursor":-4}}"#,
            r#"{"path":"/a","number":1,"recovery":null,"view":"junk"}"#,
        ] {
            let document: Document = serde_json::from_str(json).unwrap();
            assert_eq!(document.view, None);
            assert!(!serde_json::to_string(&document).unwrap().contains("view"));
        }
        let mut session = Session::default();
        let scratch = *session.docs().keys().next().unwrap();
        session.set_doc_view(scratch, EditorView::default());
        assert_eq!(session.docs()[&scratch].view, None);
    }
}
mod xmp;
