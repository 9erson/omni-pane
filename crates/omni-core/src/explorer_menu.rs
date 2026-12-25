//! GPUI-free builder for the unified canonical Explorer context menu
//! (#306): the single source for the menu presented on both Explorer
//! sidebar rows and directory-tab rows. A pure descriptor
//! ([`crate::pane_menu::MenuDescriptor`]) is parameterized by the surface
//! kind, the target's filesystem/workspace metadata, and contextual flags
//! (clipboard occupancy, undo availability, per-item capability flags for
//! later slices). Inapplicable primary entries stay visible and disabled;
//! secondary entries appear only when applicable, below a separator.

use std::path::Path;

use crate::pane_menu::{MenuDescriptor, MenuEntry, MenuItem, MenuSubmenu};

/// #324: the always-present trailing Open With submenu row that opens the
/// native application picker. The pane's #323 builder reuses this label so
/// the submenu and the flat #308 item can never drift.
pub const OPEN_WITH_OTHER_LABEL: &str = "Other…";

/// Which Explorer surface the menu is anchored on. By construction both
/// surfaces receive the same item set for the same inputs; the surface
/// only feeds rules that legitimately differ (surface parity is asserted in
/// tests; the favorite toggle applies to both surfaces since #270).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerSurface {
    Sidebar,
    DirectoryTab,
}

/// One canonical menu action. Primary items are the fixed ten; secondary
/// items reuse the same dispatch vocabulary as the Explorer key bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerMenuAction {
    Open,
    OpenWith,
    /// #324: launch with the i-th discovered application of the Open With
    /// submenu, in the builder's normalized order.
    OpenWithApp(usize),
    /// #324: open the native application picker (the `Other…` row).
    OpenWithOther,
    ShowInFinder,
    /// Hand the file to its default handler, the system browser for HTML.
    OpenInDefaultBrowser,
    /// #464: open the native macOS Share Sheet (`NSSharingServicePicker`)
    /// over the menu targets; the system picker owns the sharing.
    Share,
    CopyPath,
    /// #320: shell-safe POSIX single-quoted variant of Copy Path.
    CopyPosixPath,
    CopyName,
    Rename,
    Duplicate,
    QuickLook,
    GetInfo,
    MoveToTrash,
    // Secondary section.
    NewFile,
    NewFolder,
    Pin,
    Unpin,
    RemoveFromWorkspace,
    MoveToFolder,
    Copy,
    Cut,
    Paste,
    TerminalHere,
    Undo,
    /// #624: convert the selected files; only present when one applies.
    CreateArchive,
    BatchConvert,
    BatchOptimize,
    CompressPdfs,
    CombineImages,
    RepairPdf,
    /// #645: two or more CSV files or spreadsheets.
    MergeSheets,
    BatesNumber,
    MergePdfs,
    ComparePdfs,
    PdfPipeline,
    Watermark,
    /// #643: only present when an image, PDF or video is selected.
    GenerateThumbnail,
    CreateContactSheet,
    /// #650: edit or strip one file's metadata.
    EditMetadata,
    /// #644: the metadata report of one file.
    ExportMetadata,
    /// #644: a manifest of two or more selected rows.
    ExportMetadataCsv,
    ExportMetadataJson,
    /// #640: join the selected audio files into one.
    MergeAudio,
    /// #632: tags and cover art of one or more audio files.
    EditAudioMetadata,
}

/// Everything the builder needs to know about the right-clicked target.
/// Pure data: the caller probes the filesystem once and passes results in,
/// so the builder stays GPUI-free and trivially testable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerTarget {
    pub folder: bool,
    /// A row registered as a workspace root (sidebar top-level entry).
    pub workspace_root: bool,
    /// The filesystem root (`/`): never renames, never trashes.
    pub filesystem_root: bool,
    /// A fixed top-level sidebar row (Locations): protected like a root.
    pub fixed_location: bool,
    /// The target still exists on disk (missing rows keep their menu).
    pub exists: bool,
    /// The containing directory accepts writes (rename/duplicate/trash).
    pub parent_writable: bool,
    /// The target is currently pinned to Favorites.
    pub pinned: bool,
    /// How many rows the selection holds (1 for a plain row click).
    pub selection_count: usize,
}

/// Contextual switches: live surface state plus capability flags that
/// later slices (#307-#309, #321+) flip to true as they land. A disabled
/// capability keeps its item visible but inert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExplorerMenuFlags {
    pub clipboard_occupied: bool,
    pub undo_available: bool,
    pub open_with_available: bool,
    pub copy_name_available: bool,
    pub get_info_available: bool,
    pub batch_convert_available: bool,
    pub batch_optimize_available: bool,
    pub compress_pdfs_available: bool,
    pub repair_pdf_available: bool,
    pub watermark_available: bool,
    pub stills_available: bool,
    pub merge_sheets_available: bool,
    pub bates_available: bool,
    pub combine_images_available: bool,
    pub merge_pdfs_available: bool,
    pub compare_pdfs_available: bool,
    pub pdf_pipeline_available: bool,
    pub merge_audio_available: bool,
    pub audio_tags_available: bool,
    pub metadata_edit_available: bool,
}

impl Default for ExplorerMenuFlags {
    fn default() -> Self {
        Self {
            clipboard_occupied: false,
            undo_available: false,
            open_with_available: false,
            copy_name_available: false,
            get_info_available: false,
            batch_convert_available: false,
            batch_optimize_available: false,
            compress_pdfs_available: false,
            repair_pdf_available: false,
            watermark_available: false,
            stills_available: false,
            merge_sheets_available: false,
            bates_available: false,
            combine_images_available: false,
            merge_pdfs_available: false,
            compare_pdfs_available: false,
            pdf_pipeline_available: false,
            merge_audio_available: false,
            audio_tags_available: false,
            metadata_edit_available: false,
        }
    }
}

/// Canonical shortcut hints for the fixed primary items; the caller's
/// resolver may override any hint with a live registry/table lookup.
fn default_hint(action: ExplorerMenuAction) -> Option<&'static str> {
    match action {
        ExplorerMenuAction::Open => Some("⌘↓"),
        ExplorerMenuAction::OpenWith => None,
        ExplorerMenuAction::ShowInFinder => Some("⌥⌘R"),
        ExplorerMenuAction::CopyPath => Some("⌥⌘C"),
        ExplorerMenuAction::CopyPosixPath => Some("⌥⌘⇧C"),
        ExplorerMenuAction::CopyName => None,
        // #374: Rename carries no fixed default — its ↩ hint applies only
        // to a single regular file, resolved per target in the builder.
        ExplorerMenuAction::Rename => None,
        ExplorerMenuAction::Duplicate => Some("⌘D"),
        ExplorerMenuAction::QuickLook => Some("Space"),
        ExplorerMenuAction::GetInfo => Some("⌘I"),
        ExplorerMenuAction::MoveToTrash => Some("⌫"),
        _ => None,
    }
}

const fn label(action: ExplorerMenuAction) -> &'static str {
    match action {
        ExplorerMenuAction::Open => "Open",
        ExplorerMenuAction::OpenWith => "Open With",
        ExplorerMenuAction::OpenWithApp(_) => "Open With App",
        ExplorerMenuAction::OpenWithOther => "Other…",
        ExplorerMenuAction::ShowInFinder => "Show in Finder",
        ExplorerMenuAction::OpenInDefaultBrowser => "Open in Default Browser",
        ExplorerMenuAction::Share => "Share…",
        ExplorerMenuAction::CopyPath => "Copy Path",
        ExplorerMenuAction::CopyPosixPath => "Copy POSIX Path",
        ExplorerMenuAction::CopyName => "Copy Name",
        ExplorerMenuAction::Rename => "Rename…",
        ExplorerMenuAction::Duplicate => "Duplicate",
        ExplorerMenuAction::QuickLook => "Quick Look",
        ExplorerMenuAction::GetInfo => "Get Info",
        ExplorerMenuAction::MoveToTrash => "Move to Trash",
        ExplorerMenuAction::NewFile => "New File…",
        ExplorerMenuAction::NewFolder => "New Folder…",
        ExplorerMenuAction::Pin => "Add to Favorites",
        ExplorerMenuAction::Unpin => "Remove from Favorites",
        ExplorerMenuAction::RemoveFromWorkspace => "Remove from Workspace",
        ExplorerMenuAction::MoveToFolder => "Move to Folder…",
        ExplorerMenuAction::Copy => "Copy",
        ExplorerMenuAction::Cut => "Cut",
        ExplorerMenuAction::Paste => "Paste",
        ExplorerMenuAction::TerminalHere => "Terminal Here",
        ExplorerMenuAction::Undo => "Undo",
        ExplorerMenuAction::CreateArchive => "Create Archive…",
        ExplorerMenuAction::EditMetadata => "Edit Metadata…",
        ExplorerMenuAction::ExportMetadata => "Export Metadata as JSON…",
        ExplorerMenuAction::ExportMetadataCsv => "Export Selection Metadata as CSV…",
        ExplorerMenuAction::ExportMetadataJson => "Export Selection Metadata as JSON…",
        ExplorerMenuAction::BatchConvert => "Batch Convert…",
        ExplorerMenuAction::BatchOptimize => "Batch Optimize…",
        ExplorerMenuAction::CompressPdfs => "Compress Selected PDFs…",
        ExplorerMenuAction::CombineImages => "Combine Selected Images to PDF…",
        ExplorerMenuAction::RepairPdf => "Repair PDF…",
        ExplorerMenuAction::MergeSheets => "Merge CSVs / Sheets into Workbook…",
        ExplorerMenuAction::BatesNumber => "Bates Number Selected PDFs…",
        ExplorerMenuAction::MergePdfs => "Merge Selected PDFs…",
        ExplorerMenuAction::ComparePdfs => "Compare Selected PDFs",
        ExplorerMenuAction::PdfPipeline => "Run PDF Pipeline…",
        ExplorerMenuAction::Watermark => "Watermark Image…",
        ExplorerMenuAction::GenerateThumbnail => "Generate Thumbnail…",
        ExplorerMenuAction::CreateContactSheet => "Create Contact Sheet…",
        ExplorerMenuAction::MergeAudio => "Merge Audio Files…",
        ExplorerMenuAction::EditAudioMetadata => "Edit Audio Metadata…",
    }
}

/// Probe the filesystem once for the metadata the builder needs. Pure std,
/// no GPUI: the pane calls this at menu-open time and passes the result in.
impl ExplorerTarget {
    pub fn for_path(
        path: &Path,
        folder: bool,
        workspace_root: bool,
        pinned: bool,
    ) -> ExplorerTarget {
        let filesystem_root = path == Path::new("/");
        let exists = path.exists();
        let parent_writable = if filesystem_root {
            true
        } else {
            path.parent()
                .and_then(|dir| dir.metadata().ok())
                .map(|m| !m.permissions().readonly())
                .unwrap_or(false)
        };
        ExplorerTarget {
            folder,
            workspace_root,
            filesystem_root,
            fixed_location: false,
            exists,
            parent_writable,
            pinned,
            selection_count: 1,
        }
    }
}

/// Build the canonical descriptor. `resolve` receives each action with its
/// canonical default hint and returns the displayed shortcut (or `None` to
/// drop the hint), so live registry/table lookups can override defaults.
///
/// `background` selects the empty-space variant (#310): the same descriptor
/// builder, but with the row-only canonical actions absent and only the
/// background-applicable subset present — New File, New Folder, Paste, Copy
/// Path, Show in Finder, Terminal Here and Undo, each enabled per its
/// applicability flags (clipboard occupancy, undo availability, folder
/// target).
pub fn build_explorer_menu(
    _surface: ExplorerSurface,
    target: &ExplorerTarget,
    flags: ExplorerMenuFlags,
    background: bool,
    open_with_apps: &[String],
    resolve: &mut dyn FnMut(ExplorerMenuAction, Option<&str>) -> Option<String>,
) -> MenuDescriptor<ExplorerMenuAction> {
    if background {
        let mut entries: Vec<MenuEntry<ExplorerMenuAction>> = Vec::new();
        let mut bg_item = |entries: &mut Vec<MenuEntry<ExplorerMenuAction>>,
                           action: ExplorerMenuAction,
                           enabled: bool| {
            let shortcut = resolve(action, default_hint(action));
            entries.push(MenuEntry::Item(MenuItem {
                label: label(action).to_string(),
                shortcut,
                enabled,
                command: action,
                activates_target: false,
                checked: false,
                reason: None,
            }));
        };
        // The background target is the folder itself; writes land in it.
        let writable = target.exists && target.parent_writable;
        bg_item(&mut entries, ExplorerMenuAction::NewFile, writable);
        bg_item(&mut entries, ExplorerMenuAction::NewFolder, writable);
        if flags.clipboard_occupied {
            bg_item(&mut entries, ExplorerMenuAction::Paste, writable);
        }
        entries.push(MenuEntry::Separator);
        bg_item(&mut entries, ExplorerMenuAction::CopyPath, target.exists);
        bg_item(
            &mut entries,
            ExplorerMenuAction::CopyPosixPath,
            target.exists,
        );
        bg_item(
            &mut entries,
            ExplorerMenuAction::ShowInFinder,
            target.exists,
        );
        // #464: the native Share Sheet rides the Show in Finder group.
        bg_item(&mut entries, ExplorerMenuAction::Share, target.exists);
        entries.push(MenuEntry::Separator);
        bg_item(
            &mut entries,
            ExplorerMenuAction::TerminalHere,
            target.exists,
        );
        if flags.undo_available {
            bg_item(&mut entries, ExplorerMenuAction::Undo, true);
        }
        return MenuDescriptor::new(entries);
    }
    let single = target.selection_count == 1;
    let protected = target.workspace_root || target.filesystem_root || target.fixed_location;
    let mut entries: Vec<MenuEntry<ExplorerMenuAction>> = Vec::new();
    // The Open With submenu header's hint resolves before the `item`
    // closure takes its exclusive borrow of `resolve` (#324).
    let open_with_shortcut = resolve(
        ExplorerMenuAction::OpenWith,
        default_hint(ExplorerMenuAction::OpenWith),
    );
    let mut item = |entries: &mut Vec<MenuEntry<ExplorerMenuAction>>,
                    action: ExplorerMenuAction,
                    enabled: bool,
                    hint: Option<&str>| {
        let shortcut = resolve(action, hint.or_else(|| default_hint(action)));
        entries.push(MenuEntry::Item(MenuItem {
            label: label(action).to_string(),
            shortcut,
            enabled,
            command: action,
            activates_target: false,
            checked: false,
            reason: None,
        }));
    };

    // Fixed primary section, canonical order.
    item(&mut entries, ExplorerMenuAction::Open, target.exists, None);
    // #324/#332: slot 2 carries the discovered-application submenu — the
    // normalized registered handlers from #323 plus `Other…`. The header
    // gates on the whole selection being existing regular files (any
    // folder or missing member disables); a disabled header greys out in
    // place and never opens its children.
    let open_with_enabled = flags.open_with_available && !target.folder && target.exists;
    let submenu_items = open_with_apps
        .iter()
        .enumerate()
        .map(|(ix, app_label)| MenuItem {
            label: app_label.clone(),
            shortcut: None,
            enabled: true,
            command: ExplorerMenuAction::OpenWithApp(ix),
            activates_target: false,
            checked: false,
            reason: None,
        })
        .chain(std::iter::once(MenuItem {
            label: OPEN_WITH_OTHER_LABEL.to_string(),
            shortcut: None,
            enabled: true,
            command: ExplorerMenuAction::OpenWithOther,
            activates_target: false,
            checked: false,
            reason: None,
        }))
        .collect();
    entries.push(MenuEntry::Submenu(MenuSubmenu {
        label: label(ExplorerMenuAction::OpenWith).to_string(),
        shortcut: open_with_shortcut,
        enabled: open_with_enabled,
        items: submenu_items,
    }));
    entries.push(MenuEntry::Separator);
    item(
        &mut entries,
        ExplorerMenuAction::ShowInFinder,
        target.exists,
        None,
    );
    item(
        &mut entries,
        ExplorerMenuAction::OpenInDefaultBrowser,
        open_with_enabled,
        None,
    );
    // #464: the native Share Sheet sits in the Show in Finder group.
    item(&mut entries, ExplorerMenuAction::Share, target.exists, None);
    entries.push(MenuEntry::Separator);
    item(
        &mut entries,
        ExplorerMenuAction::CopyPath,
        target.exists,
        None,
    );
    item(
        &mut entries,
        ExplorerMenuAction::CopyPosixPath,
        target.exists,
        None,
    );
    item(
        &mut entries,
        ExplorerMenuAction::CopyName,
        flags.copy_name_available && target.selection_count > 0,
        None,
    );
    entries.push(MenuEntry::Separator);
    // #374: Rename hints ↩ only on a single regular file — Enter starts the
    // in-row rename there; folders and multi-selections carry no hint.
    item(
        &mut entries,
        ExplorerMenuAction::Rename,
        single && !protected && target.exists && target.parent_writable,
        (!target.folder && single).then_some("↩"),
    );
    item(
        &mut entries,
        ExplorerMenuAction::Duplicate,
        !protected && target.exists && target.parent_writable,
        None,
    );
    item(
        &mut entries,
        ExplorerMenuAction::QuickLook,
        single && target.exists,
        None,
    );
    entries.push(MenuEntry::Separator);
    item(
        &mut entries,
        ExplorerMenuAction::GetInfo,
        // #331: multi-selections get the summary card, so Get Info stays
        // enabled for any non-empty selection.
        flags.get_info_available && target.selection_count > 0,
        None,
    );
    entries.push(MenuEntry::Separator);
    item(
        &mut entries,
        ExplorerMenuAction::MoveToTrash,
        !protected && target.exists && target.parent_writable,
        None,
    );

    // Secondary section: existing extras, only when applicable.
    entries.push(MenuEntry::Separator);
    item(&mut entries, ExplorerMenuAction::NewFile, true, None);
    item(&mut entries, ExplorerMenuAction::NewFolder, true, None);
    // #270: the favorite toggle targets any entry on both surfaces.
    // Missing-on-disk favorites stay removable; a workspace root that is
    // also favorited offers Unpin (Remove from Favorites) alongside
    // Remove from Workspace.
    // #332: favorite and workspace-root entries act on one row; a batch
    // selection never offers them.
    if single && (target.exists || target.pinned) {
        if target.pinned {
            item(&mut entries, ExplorerMenuAction::Unpin, true, None);
        } else if !target.workspace_root {
            item(&mut entries, ExplorerMenuAction::Pin, true, None);
        }
    }
    if single && target.workspace_root {
        item(
            &mut entries,
            ExplorerMenuAction::RemoveFromWorkspace,
            true,
            None,
        );
    }
    // #641: any existing selection can be packed.
    item(
        &mut entries,
        ExplorerMenuAction::CreateArchive,
        target.exists,
        None,
    );
    // #650: one file, or (#651) a selection of supported files.
    if !target.folder && target.exists && flags.metadata_edit_available {
        item(&mut entries, ExplorerMenuAction::EditMetadata, true, None);
    }
    // #644: a report for one file, a manifest for a selection.
    if single && !target.folder && target.exists {
        item(&mut entries, ExplorerMenuAction::ExportMetadata, true, None);
    } else if !single {
        for action in [
            ExplorerMenuAction::ExportMetadataCsv,
            ExplorerMenuAction::ExportMetadataJson,
        ] {
            item(&mut entries, action, true, None);
        }
    }
    // #624: conversions of the selection, hidden when nothing applies.
    if flags.batch_convert_available {
        item(&mut entries, ExplorerMenuAction::BatchConvert, true, None);
    }
    if flags.pdf_pipeline_available {
        item(&mut entries, ExplorerMenuAction::PdfPipeline, true, None);
    }
    if flags.compare_pdfs_available {
        item(&mut entries, ExplorerMenuAction::ComparePdfs, true, None);
    }
    if flags.merge_pdfs_available {
        item(&mut entries, ExplorerMenuAction::MergePdfs, true, None);
    }
    if flags.bates_available {
        item(&mut entries, ExplorerMenuAction::BatesNumber, true, None);
    }
    if flags.combine_images_available {
        item(&mut entries, ExplorerMenuAction::CombineImages, true, None);
    }
    if flags.merge_sheets_available {
        item(&mut entries, ExplorerMenuAction::MergeSheets, true, None);
    }
    if flags.batch_optimize_available {
        item(&mut entries, ExplorerMenuAction::BatchOptimize, true, None);
    }
    if flags.compress_pdfs_available && !single {
        item(&mut entries, ExplorerMenuAction::CompressPdfs, true, None);
    }
    if flags.repair_pdf_available && single {
        item(&mut entries, ExplorerMenuAction::RepairPdf, true, None);
    }
    if flags.watermark_available {
        item(&mut entries, ExplorerMenuAction::Watermark, true, None);
    }
    if flags.stills_available {
        item(
            &mut entries,
            ExplorerMenuAction::GenerateThumbnail,
            true,
            None,
        );
        item(
            &mut entries,
            ExplorerMenuAction::CreateContactSheet,
            true,
            None,
        );
    }
    if flags.audio_tags_available {
        item(
            &mut entries,
            ExplorerMenuAction::EditAudioMetadata,
            true,
            None,
        );
    }
    if flags.merge_audio_available && !single {
        item(&mut entries, ExplorerMenuAction::MergeAudio, true, None);
    }
    // #332: batch move/copy actions also disable on a protected member or
    // an unwritable parent anywhere in the slice.
    item(
        &mut entries,
        ExplorerMenuAction::MoveToFolder,
        target.exists && !protected && target.parent_writable,
        None,
    );
    item(&mut entries, ExplorerMenuAction::Copy, target.exists, None);
    item(
        &mut entries,
        ExplorerMenuAction::Cut,
        target.exists && !protected && target.parent_writable,
        None,
    );
    if flags.clipboard_occupied {
        item(
            &mut entries,
            ExplorerMenuAction::Paste,
            target.parent_writable,
            None,
        );
    }
    item(
        &mut entries,
        ExplorerMenuAction::TerminalHere,
        target.exists,
        None,
    );
    if flags.undo_available {
        item(&mut entries, ExplorerMenuAction::Undo, true, None);
    }
    // A single file is not a "batch" to the reader.
    if single {
        for entry in &mut entries {
            if let MenuEntry::Item(item) = entry {
                match item.command {
                    ExplorerMenuAction::BatchConvert => item.label = "Convert…".into(),
                    ExplorerMenuAction::BatchOptimize => item.label = "Optimize / Compress…".into(),
                    _ => {}
                }
            }
        }
    }
    MenuDescriptor::new(entries)
}

/// #332: aggregate the ordered multi-selection slice into one
/// [`ExplorerTarget`] whose rules read as "any"/"all" over the members: a
/// folder, workspace root, filesystem root, missing or unwritable member
/// anywhere disables the corresponding batch gating, and the count drives
/// the Rename/Quick Look single-only rules. An empty slice yields an
/// existing-less target, so every row action stays visible but disabled.
pub fn aggregate_selection(targets: &[ExplorerTarget]) -> ExplorerTarget {
    let empty = || ExplorerTarget {
        folder: false,
        workspace_root: false,
        filesystem_root: false,
        fixed_location: false,
        exists: false,
        parent_writable: false,
        pinned: false,
        selection_count: 0,
    };
    let Some(first) = targets.first() else {
        return empty();
    };
    ExplorerTarget {
        folder: targets.iter().any(|t| t.folder),
        workspace_root: targets.iter().any(|t| t.workspace_root),
        filesystem_root: targets.iter().any(|t| t.filesystem_root),
        fixed_location: targets.iter().any(|t| t.fixed_location),
        exists: targets.iter().all(|t| t.exists),
        parent_writable: targets.iter().all(|t| t.parent_writable),
        pinned: first.pinned,
        selection_count: targets.len(),
    }
}

/// #332: build the descriptor for a whole ordered selection slice. The
/// caller probes each member's filesystem metadata once and passes the
/// slice in; the aggregated gating then reads exactly as the single-target
/// rules with any/all semantics over the members.
pub fn build_explorer_menu_multi(
    surface: ExplorerSurface,
    targets: &[ExplorerTarget],
    flags: ExplorerMenuFlags,
    open_with_apps: &[String],
    resolve: &mut dyn FnMut(ExplorerMenuAction, Option<&str>) -> Option<String>,
) -> MenuDescriptor<ExplorerMenuAction> {
    let aggregated = aggregate_selection(targets);
    build_explorer_menu(surface, &aggregated, flags, false, open_with_apps, resolve)
}

/// Convenience wrapper: build with the canonical default hints unchanged.
pub fn build_explorer_menu_default(
    surface: ExplorerSurface,
    target: &ExplorerTarget,
    flags: ExplorerMenuFlags,
    background: bool,
    open_with_apps: &[String],
) -> MenuDescriptor<ExplorerMenuAction> {
    build_explorer_menu(
        surface,
        target,
        flags,
        background,
        open_with_apps,
        &mut |_, hint| hint.map(str::to_string),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> ExplorerTarget {
        ExplorerTarget {
            folder: false,
            workspace_root: false,
            filesystem_root: false,
            fixed_location: false,
            exists: true,
            parent_writable: true,
            pinned: false,
            selection_count: 1,
        }
    }

    fn actions(descriptor: &MenuDescriptor<ExplorerMenuAction>) -> Vec<ExplorerMenuAction> {
        descriptor.items().map(|i| i.command).collect()
    }

    #[test]
    fn batch_entries_appear_only_when_applicable_on_both_surfaces() {
        let flags = ExplorerMenuFlags {
            batch_convert_available: true,
            batch_optimize_available: true,
            watermark_available: true,
            stills_available: true,
            ..Default::default()
        };
        for surface in [ExplorerSurface::Sidebar, ExplorerSurface::DirectoryTab] {
            for (count, convert, optimize) in [
                (1, "Convert…", "Optimize / Compress…"),
                (3, "Batch Convert…", "Batch Optimize…"),
            ] {
                let mut selection = target();
                selection.selection_count = count;
                let labels: Vec<String> =
                    build_explorer_menu_default(surface, &selection, flags, false, &[])
                        .items()
                        .map(|i| i.label.clone())
                        .collect();
                assert!(labels.iter().any(|l| l == convert), "{surface:?} {count}");
                assert!(labels.iter().any(|l| l == optimize), "{surface:?} {count}");
            }
            let none =
                build_explorer_menu_default(surface, &target(), Default::default(), false, &[]);
            assert!(!actions(&none).contains(&ExplorerMenuAction::BatchConvert));
            assert!(!actions(&none).contains(&ExplorerMenuAction::BatchOptimize));
        }
    }

    #[test]
    fn compress_selected_pdfs_needs_a_multi_selection_on_both_surfaces() {
        let flags = ExplorerMenuFlags {
            compress_pdfs_available: true,
            ..Default::default()
        };
        for surface in [ExplorerSurface::Sidebar, ExplorerSurface::DirectoryTab] {
            for (count, offered) in [(1, false), (2, true)] {
                let mut selection = target();
                selection.selection_count = count;
                let menu = build_explorer_menu_default(surface, &selection, flags, false, &[]);
                assert_eq!(
                    actions(&menu).contains(&ExplorerMenuAction::CompressPdfs),
                    offered
                );
            }
        }
    }

    #[test]
    fn edit_audio_metadata_is_offered_for_one_or_many_audio_files() {
        for count in [1, 2] {
            for offered in [false, true] {
                let flags = ExplorerMenuFlags {
                    audio_tags_available: offered,
                    ..Default::default()
                };
                let mut selection = target();
                selection.selection_count = count;
                let menu = build_explorer_menu_default(
                    ExplorerSurface::Sidebar,
                    &selection,
                    flags,
                    false,
                    &[],
                );
                assert_eq!(
                    actions(&menu).contains(&ExplorerMenuAction::EditAudioMetadata),
                    offered
                );
            }
        }
    }

    #[test]
    fn merge_audio_needs_an_audio_multi_selection() {
        let flags = ExplorerMenuFlags {
            merge_audio_available: true,
            ..Default::default()
        };
        for (count, offered) in [(1, false), (2, true)] {
            let mut selection = target();
            selection.selection_count = count;
            let menu = build_explorer_menu_default(
                ExplorerSurface::Sidebar,
                &selection,
                flags,
                false,
                &[],
            );
            assert_eq!(
                actions(&menu).contains(&ExplorerMenuAction::MergeAudio),
                offered
            );
        }
    }

    #[test]
    fn primary_section_is_fixed_in_canonical_order() {
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            Default::default(),
            false,
            &[],
        );
        let all: Vec<_> = actions(&d);
        let expected = [
            ExplorerMenuAction::Open,
            // #324: Open With occupies canonical slot 2 as a submenu header.
            ExplorerMenuAction::ShowInFinder,
            ExplorerMenuAction::OpenInDefaultBrowser,
            // #464: the Share Sheet joins the Show in Finder group.
            ExplorerMenuAction::Share,
            ExplorerMenuAction::CopyPath,
            // #320: POSIX variant sits between Copy Path and Copy Name.
            ExplorerMenuAction::CopyPosixPath,
            ExplorerMenuAction::CopyName,
            ExplorerMenuAction::Rename,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::QuickLook,
            ExplorerMenuAction::GetInfo,
            ExplorerMenuAction::MoveToTrash,
        ];
        assert_eq!(&all[..expected.len()], &expected);
        // Every primary entry stays visible even when unavailable: the
        // capability-gated placeholders are present and disabled, and the
        // Open With submenu header greys in place (#324).
        let open_with = d.submenus().find(|s| s.label == "Open With").unwrap();
        assert!(!open_with.enabled);
        // The browser handoff gates exactly like Open With.
        let browser = d
            .items()
            .find(|i| i.command == ExplorerMenuAction::OpenInDefaultBrowser)
            .unwrap();
        assert_eq!(browser.enabled, open_with.enabled);
        for action in [ExplorerMenuAction::CopyName, ExplorerMenuAction::GetInfo] {
            let item = d.items().find(|i| i.command == action).unwrap();
            assert!(!item.enabled, "{action:?} must be visible but disabled");
        }
    }

    #[test]
    fn open_with_enables_only_when_every_selection_member_is_an_existing_regular_file() {
        // #308: the capability flag alone is not enough — every selected
        // item must be an existing regular file (#332 extends this to the
        // whole ordered slice).
        let available = ExplorerMenuFlags {
            open_with_available: true,
            ..Default::default()
        };
        let enabled_for = |surface, t: &ExplorerTarget| {
            build_explorer_menu_default(surface, t, available, false, &[])
                .submenus()
                .find(|s| s.label == "Open With")
                .unwrap()
                .enabled
        };
        // Single existing file: enabled, on both surfaces.
        for surface in [ExplorerSurface::Sidebar, ExplorerSurface::DirectoryTab] {
            assert!(enabled_for(surface, &target()), "{surface:?}");
        }
        // Folder: visible but disabled.
        let mut folder = target();
        folder.folder = true;
        assert!(!enabled_for(ExplorerSurface::Sidebar, &folder));
        // Missing target: visible but disabled.
        let mut missing = target();
        missing.exists = false;
        assert!(!enabled_for(ExplorerSurface::Sidebar, &missing));
        // Without the capability the placeholder stays visible, disabled.
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            Default::default(),
            false,
            &[],
        );
        let sub = d.submenus().find(|s| s.label == "Open With").unwrap();
        assert!(!sub.enabled);
    }

    #[test]
    fn open_with_submenu_carries_the_discovered_apps_plus_other() {
        // #324: the submenu holds the normalized registered-app labels in
        // order (#323's builder output) plus the trailing `Other…` picker
        // row; children carry the indexed dispatch commands.
        let apps = ["TextEdit (default)".to_string(), "BBEdit".to_string()];
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            ExplorerMenuFlags {
                open_with_available: true,
                ..Default::default()
            },
            false,
            &apps,
        );
        let sub = d.submenus().find(|s| s.label == "Open With").unwrap();
        assert!(sub.enabled);
        let labels: Vec<&str> = sub.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            ["TextEdit (default)", "BBEdit", OPEN_WITH_OTHER_LABEL]
        );
        assert_eq!(sub.items[0].command, ExplorerMenuAction::OpenWithApp(0));
        assert_eq!(sub.items[1].command, ExplorerMenuAction::OpenWithApp(1));
        assert_eq!(sub.items[2].command, ExplorerMenuAction::OpenWithOther);
        // With no discovery results the submenu still presents `Other…`.
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            ExplorerMenuFlags {
                open_with_available: true,
                ..Default::default()
            },
            false,
            &[],
        );
        let sub = d.submenus().find(|s| s.label == "Open With").unwrap();
        assert_eq!(sub.items.len(), 1);
        assert_eq!(sub.items[0].label, OPEN_WITH_OTHER_LABEL);
        // The row-only background menu never carries the submenu.
        let d = build_explorer_menu_default(
            ExplorerSurface::DirectoryTab,
            &target(),
            Default::default(),
            true,
            &apps,
        );
        assert!(d.submenus().next().is_none());
    }

    #[test]
    fn get_info_enables_with_the_capability_and_any_selection() {
        let flags = ExplorerMenuFlags {
            get_info_available: true,
            ..Default::default()
        };
        let d = build_explorer_menu_default(ExplorerSurface::Sidebar, &target(), flags, false, &[]);
        assert!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::GetInfo)
                .unwrap()
                .enabled
        );
        // #331: multi-selections keep Get Info enabled (summary card).
        let mut multi = target();
        multi.selection_count = 2;
        let d = build_explorer_menu_default(ExplorerSurface::Sidebar, &multi, flags, false, &[]);
        assert!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::GetInfo)
                .unwrap()
                .enabled
        );
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            ExplorerMenuFlags::default(),
            false,
            &[],
        );
        assert!(
            !d.items()
                .find(|i| i.command == ExplorerMenuAction::GetInfo)
                .unwrap()
                .enabled
        );
    }

    #[test]
    fn primary_hints_match_the_canonical_labels() {
        let d = build_explorer_menu_default(
            ExplorerSurface::DirectoryTab,
            &target(),
            Default::default(),
            false,
            &[],
        );
        let expect = [
            (ExplorerMenuAction::ShowInFinder, Some("⌥⌘R")),
            (ExplorerMenuAction::CopyPath, Some("⌥⌘C")),
            (ExplorerMenuAction::Open, Some("⌘↓")),
            // #374: a single regular file renames with Enter.
            (ExplorerMenuAction::Rename, Some("↩")),
            (ExplorerMenuAction::Duplicate, Some("⌘D")),
            (ExplorerMenuAction::QuickLook, Some("Space")),
            (ExplorerMenuAction::GetInfo, Some("⌘I")),
            (ExplorerMenuAction::MoveToTrash, Some("⌫")),
        ];
        for (action, hint) in expect {
            assert_eq!(
                d.items()
                    .find(|i| i.command == action)
                    .unwrap()
                    .shortcut
                    .as_deref(),
                hint,
                "{action:?}"
            );
        }
    }

    #[test]
    fn rename_hints_enter_only_on_single_regular_files() {
        // #374: folders and multi-selections carry no Rename hint; a single
        // regular file shows ↩ (Enter starts the in-row rename).
        let hint = |t: &ExplorerTarget| {
            build_explorer_menu_default(ExplorerSurface::Sidebar, t, Default::default(), false, &[])
                .items()
                .find(|i| i.command == ExplorerMenuAction::Rename)
                .unwrap()
                .shortcut
                .clone()
        };
        let mut folder = target();
        folder.folder = true;
        assert_eq!(hint(&folder), None);
        let mut multi = target();
        multi.selection_count = 2;
        assert_eq!(hint(&multi), None);
        let mut folder_multi = target();
        folder_multi.folder = true;
        folder_multi.selection_count = 3;
        assert_eq!(hint(&folder_multi), None);
        assert_eq!(hint(&target()), Some("↩".to_owned()));
    }

    #[test]
    fn open_hints_cmd_down_and_f2_never_appears() {
        // #374: Open carries the ⌘↓ binding and F2 is retired everywhere.
        for target in [
            target(),
            {
                let mut t = target();
                t.folder = true;
                t
            },
            {
                let mut t = target();
                t.selection_count = 2;
                t
            },
        ] {
            let d = build_explorer_menu_default(
                ExplorerSurface::DirectoryTab,
                &target,
                Default::default(),
                false,
                &[],
            );
            let open = d
                .items()
                .find(|i| i.command == ExplorerMenuAction::Open)
                .unwrap();
            assert_eq!(open.shortcut.as_deref(), Some("⌘↓"));
            for item in d.items() {
                assert_ne!(item.shortcut.as_deref(), Some("F2"), "{:?}", item.command);
            }
        }
    }

    #[test]
    fn secondary_section_holds_applicable_extras_below_a_separator() {
        let flags = ExplorerMenuFlags {
            clipboard_occupied: true,
            undo_available: true,
            ..Default::default()
        };
        let mut t = target();
        t.folder = true;
        let d = build_explorer_menu_default(ExplorerSurface::Sidebar, &t, flags, false, &[]);
        let all = actions(&d);
        assert!(all.contains(&ExplorerMenuAction::NewFile));
        assert!(all.contains(&ExplorerMenuAction::NewFolder));
        assert!(all.contains(&ExplorerMenuAction::Pin));
        assert!(all.contains(&ExplorerMenuAction::MoveToFolder));
        assert!(all.contains(&ExplorerMenuAction::Copy));
        assert!(all.contains(&ExplorerMenuAction::Cut));
        assert!(all.contains(&ExplorerMenuAction::Paste));
        assert!(all.contains(&ExplorerMenuAction::TerminalHere));
        assert!(all.contains(&ExplorerMenuAction::Undo));
        // Not applicable: workspace-root removal on a plain row.
        assert!(!all.contains(&ExplorerMenuAction::RemoveFromWorkspace));
        // A separator sits between primary and secondary sections.
        let items = &d.entries;
        let sep_count = items
            .iter()
            .filter(|e| matches!(e, MenuEntry::Separator))
            .count();
        assert!(sep_count >= 6);
    }

    #[test]
    fn favorite_toggle_labels_align_and_apply_to_every_entry() {
        // #270: canonical labels match the star toggle's tooltips on both
        // surfaces, files and folders alike; workspace roots never toggle.
        assert_eq!(label(ExplorerMenuAction::Pin), "Add to Favorites");
        assert_eq!(label(ExplorerMenuAction::Unpin), "Remove from Favorites");
        let unpinned = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            Default::default(),
            false,
            &[],
        );
        let pin = unpinned
            .items()
            .find(|i| i.command == ExplorerMenuAction::Pin)
            .expect("files get the favorite toggle");
        assert_eq!(pin.label, "Add to Favorites");
        let tab = build_explorer_menu_default(
            ExplorerSurface::DirectoryTab,
            &target(),
            Default::default(),
            false,
            &[],
        );
        assert!(actions(&tab).contains(&ExplorerMenuAction::Pin));
        let mut t = target();
        t.folder = true;
        t.pinned = true;
        for surface in [ExplorerSurface::Sidebar, ExplorerSurface::DirectoryTab] {
            let d = build_explorer_menu_default(surface, &t, Default::default(), false, &[]);
            let item = d
                .items()
                .find(|i| i.command == ExplorerMenuAction::Unpin)
                .expect("pinned targets get Remove from Favorites");
            assert_eq!(item.label, "Remove from Favorites");
        }
        // A missing-on-disk favorite stays removable via the menu.
        let mut gone = target();
        gone.exists = false;
        gone.pinned = true;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &gone,
            Default::default(),
            false,
            &[],
        );
        assert!(actions(&d).contains(&ExplorerMenuAction::Unpin));
        // A missing, unpinned path offers no toggle.
        let mut gone_unpinned = target();
        gone_unpinned.exists = false;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &gone_unpinned,
            Default::default(),
            false,
            &[],
        );
        assert!(!actions(&d).contains(&ExplorerMenuAction::Pin));
        // Workspace roots never toggle favorites.
        let mut root = target();
        root.folder = true;
        root.workspace_root = true;
        let root_menu = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &root,
            Default::default(),
            false,
            &[],
        );
        assert!(!actions(&root_menu).contains(&ExplorerMenuAction::Pin));
        assert!(actions(&root_menu).contains(&ExplorerMenuAction::RemoveFromWorkspace));
    }

    #[test]
    fn destructive_actions_disable_on_protected_or_unwritable_targets() {
        for mut t in [target(), target()] {
            t.workspace_root = true;
            let d = build_explorer_menu_default(
                ExplorerSurface::Sidebar,
                &t,
                Default::default(),
                false,
                &[],
            );
            for action in [ExplorerMenuAction::MoveToTrash, ExplorerMenuAction::Cut] {
                assert!(!d.items().find(|i| i.command == action).unwrap().enabled);
            }
        }
        let mut fs = target();
        fs.filesystem_root = true;
        fs.parent_writable = true;
        let d = build_explorer_menu_default(
            ExplorerSurface::DirectoryTab,
            &fs,
            Default::default(),
            false,
            &[],
        );
        for action in [
            ExplorerMenuAction::Rename,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::MoveToTrash,
        ] {
            assert!(
                !d.items().find(|i| i.command == action).unwrap().enabled,
                "{action:?}"
            );
        }
        let mut ro = target();
        ro.parent_writable = false;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &ro,
            Default::default(),
            false,
            &[],
        );
        for action in [
            ExplorerMenuAction::Rename,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::MoveToTrash,
        ] {
            assert!(
                !d.items().find(|i| i.command == action).unwrap().enabled,
                "{action:?}"
            );
        }
    }

    #[test]
    fn fixed_locations_refuse_destructive_actions_alone_or_in_a_selection() {
        let mut fixed = target();
        fixed.folder = true;
        fixed.fixed_location = true;
        for members in [vec![fixed.clone()], vec![target(), fixed]] {
            let d = build_explorer_menu_multi(
                ExplorerSurface::Sidebar,
                &members,
                ExplorerMenuFlags::default(),
                &[],
                &mut |_, _| None,
            );
            for action in [
                ExplorerMenuAction::Rename,
                ExplorerMenuAction::MoveToTrash,
                ExplorerMenuAction::MoveToFolder,
                ExplorerMenuAction::Cut,
            ] {
                let item = d.items().find(|i| i.command == action).unwrap();
                assert!(!item.enabled, "{action:?}");
            }
            let all: Vec<_> = d.items().map(|i| i.command).collect();
            assert!(!all.contains(&ExplorerMenuAction::RemoveFromWorkspace));
            assert!(all.contains(&ExplorerMenuAction::NewFolder));
        }
    }

    #[test]
    fn missing_targets_disable_read_and_write_entries_but_stay_visible() {
        let mut t = target();
        t.exists = false;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &t,
            Default::default(),
            false,
            &[],
        );
        for action in [
            ExplorerMenuAction::Open,
            ExplorerMenuAction::ShowInFinder,
            ExplorerMenuAction::CopyPath,
            ExplorerMenuAction::Rename,
            ExplorerMenuAction::QuickLook,
            ExplorerMenuAction::MoveToTrash,
        ] {
            assert!(
                !d.items().find(|i| i.command == action).unwrap().enabled,
                "{action:?}"
            );
        }
        for action in [ExplorerMenuAction::Open, ExplorerMenuAction::MoveToTrash] {
            assert!(d.items().any(|i| i.command == action), "{action:?} hidden");
        }
    }

    #[test]
    fn copy_name_enables_on_any_selection_only_when_available() {
        let enabled = ExplorerMenuFlags {
            copy_name_available: true,
            ..Default::default()
        };
        let d =
            build_explorer_menu_default(ExplorerSurface::Sidebar, &target(), enabled, false, &[]);
        assert!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::CopyName)
                .unwrap()
                .enabled
        );
        // A multi-selection still copies: names join with newlines.
        let mut multi = target();
        multi.selection_count = 3;
        let d =
            build_explorer_menu_default(ExplorerSurface::DirectoryTab, &multi, enabled, false, &[]);
        assert!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::CopyName)
                .unwrap()
                .enabled
        );
        // Empty selection and the capability flag both disable the item,
        // keeping it visible.
        let mut none = target();
        none.selection_count = 0;
        let d = build_explorer_menu_default(ExplorerSurface::Sidebar, &none, enabled, false, &[]);
        let item = d
            .items()
            .find(|i| i.command == ExplorerMenuAction::CopyName)
            .unwrap();
        assert!(item.label == "Copy Name" && !item.enabled);
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &target(),
            Default::default(),
            false,
            &[],
        );
        let item = d
            .items()
            .find(|i| i.command == ExplorerMenuAction::CopyName)
            .unwrap();
        assert!(!item.enabled);
    }

    #[test]
    fn multi_selection_disables_rename_and_quick_look_but_keeps_them_visible() {
        let mut t = target();
        t.selection_count = 3;
        let d = build_explorer_menu_default(
            ExplorerSurface::DirectoryTab,
            &t,
            Default::default(),
            false,
            &[],
        );
        for action in [ExplorerMenuAction::Rename, ExplorerMenuAction::QuickLook] {
            let item = d.items().find(|i| i.command == action).unwrap();
            assert!(!item.enabled, "{action:?}");
        }
        // Copy Path still applies to a multi-selection.
        assert!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::CopyPath)
                .unwrap()
                .enabled
        );
    }

    #[test]
    fn both_surfaces_receive_identical_menus_for_identical_inputs() {
        let t = target();
        let flags = ExplorerMenuFlags {
            clipboard_occupied: true,
            undo_available: true,
            ..Default::default()
        };
        let sidebar = build_explorer_menu_default(ExplorerSurface::Sidebar, &t, flags, false, &[]);
        let tab = build_explorer_menu_default(ExplorerSurface::DirectoryTab, &t, flags, false, &[]);
        // Same ten primaries with the same enablement; only the pin entry's
        // applicability may differ, and a plain file has none on either.
        assert_eq!(actions(&sidebar)[..10], actions(&tab)[..10]);
        assert_eq!(
            sidebar
                .items()
                .map(|i| (i.label.as_str(), i.enabled))
                .collect::<Vec<_>>()[..10],
            tab.items()
                .map(|i| (i.label.as_str(), i.enabled))
                .collect::<Vec<_>>()[..10]
        );
    }

    #[test]
    fn resolver_overrides_default_hints() {
        let d = build_explorer_menu(
            ExplorerSurface::Sidebar,
            &target(),
            Default::default(),
            false,
            &[],
            &mut |action, hint| match action {
                ExplorerMenuAction::Duplicate => Some("live ⌘D".to_string()),
                _ => hint.map(str::to_string),
            },
        );
        assert_eq!(
            d.items()
                .find(|i| i.command == ExplorerMenuAction::Duplicate)
                .unwrap()
                .shortcut
                .as_deref(),
            Some("live ⌘D")
        );
    }

    #[test]
    fn target_from_path_reports_root_and_writability() {
        // Pure helper the pane uses to probe the filesystem once.
        let t = ExplorerTarget::for_path(Path::new("/"), false, false, false);
        assert!(t.filesystem_root);
        let t = ExplorerTarget::for_path(Path::new("/definitely/missing/xyz"), false, false, false);
        assert!(!t.exists);
    }

    #[test]
    fn background_mode_presents_only_the_background_subset_on_both_surfaces() {
        // #310: empty-space clicks get the same descriptor builder in
        // background mode — the background-applicable subset only, with
        // row-only canonical actions absent, identically on both surfaces.
        let flags = ExplorerMenuFlags {
            clipboard_occupied: true,
            undo_available: true,
            open_with_available: true,
            copy_name_available: true,
            get_info_available: true,
            ..Default::default()
        };
        let mut t = target();
        t.folder = true;
        let expected = [
            ExplorerMenuAction::NewFile,
            ExplorerMenuAction::NewFolder,
            ExplorerMenuAction::Paste,
            ExplorerMenuAction::CopyPath,
            ExplorerMenuAction::CopyPosixPath,
            ExplorerMenuAction::ShowInFinder,
            // #464: the Share Sheet rides the Show in Finder group.
            ExplorerMenuAction::Share,
            ExplorerMenuAction::TerminalHere,
            ExplorerMenuAction::Undo,
        ];
        for surface in [ExplorerSurface::Sidebar, ExplorerSurface::DirectoryTab] {
            let d = build_explorer_menu_default(surface, &t, flags, true, &[]);
            assert_eq!(actions(&d), expected, "{surface:?}");
        }
    }

    #[test]
    fn background_mode_omits_every_row_only_action() {
        let flags = ExplorerMenuFlags {
            clipboard_occupied: true,
            undo_available: true,
            ..Default::default()
        };
        let mut t = target();
        t.folder = true;
        t.pinned = true;
        t.workspace_root = true;
        let d = build_explorer_menu_default(ExplorerSurface::Sidebar, &t, flags, true, &[]);
        let all = actions(&d);
        for action in [
            ExplorerMenuAction::Open,
            ExplorerMenuAction::OpenWith,
            ExplorerMenuAction::CopyName,
            ExplorerMenuAction::Rename,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::QuickLook,
            ExplorerMenuAction::GetInfo,
            ExplorerMenuAction::MoveToTrash,
            ExplorerMenuAction::Pin,
            ExplorerMenuAction::Unpin,
            ExplorerMenuAction::RemoveFromWorkspace,
            ExplorerMenuAction::MoveToFolder,
            ExplorerMenuAction::Copy,
            ExplorerMenuAction::Cut,
        ] {
            assert!(!all.contains(&action), "{action:?} must be absent");
        }
    }

    #[test]
    fn background_entries_follow_applicability_flags() {
        // No clipboard, no undo: Paste and Undo are absent entirely.
        let mut t = target();
        t.folder = true;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &t,
            Default::default(),
            true,
            &[],
        );
        let all = actions(&d);
        assert!(!all.contains(&ExplorerMenuAction::Paste));
        assert!(!all.contains(&ExplorerMenuAction::Undo));
        // New File / New Folder stay visible but disabled when the folder
        // target is missing or unwritable.
        let mut ro = target();
        ro.folder = true;
        ro.parent_writable = false;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &ro,
            Default::default(),
            true,
            &[],
        );
        for action in [ExplorerMenuAction::NewFile, ExplorerMenuAction::NewFolder] {
            let item = d.items().find(|i| i.command == action).unwrap();
            assert!(!item.enabled, "{action:?} must stay visible but disabled");
        }
        // A missing folder disables the read entries too.
        let mut gone = target();
        gone.folder = true;
        gone.exists = false;
        let d = build_explorer_menu_default(
            ExplorerSurface::Sidebar,
            &gone,
            Default::default(),
            true,
            &[],
        );
        for action in [
            ExplorerMenuAction::NewFile,
            ExplorerMenuAction::NewFolder,
            ExplorerMenuAction::CopyPath,
            ExplorerMenuAction::CopyPosixPath,
            ExplorerMenuAction::ShowInFinder,
            ExplorerMenuAction::TerminalHere,
        ] {
            let item = d.items().find(|i| i.command == action).unwrap();
            assert!(!item.enabled, "{action:?}");
        }
        // With clipboard and undo available on a writable folder, the whole
        // subset is present and enabled.
        let flags = ExplorerMenuFlags {
            clipboard_occupied: true,
            undo_available: true,
            ..Default::default()
        };
        let d = build_explorer_menu_default(ExplorerSurface::DirectoryTab, &t, flags, true, &[]);
        for item in d.items() {
            assert!(item.enabled, "{:?}", item.command);
        }
    }

    fn multi(members: &[ExplorerTarget]) -> MenuDescriptor<ExplorerMenuAction> {
        build_explorer_menu_multi(
            ExplorerSurface::DirectoryTab,
            members,
            ExplorerMenuFlags {
                open_with_available: true,
                copy_name_available: true,
                get_info_available: true,
                ..Default::default()
            },
            &[],
            &mut |_, hint| hint.map(str::to_string),
        )
    }

    fn enabled(d: &MenuDescriptor<ExplorerMenuAction>, action: ExplorerMenuAction) -> bool {
        d.items().find(|i| i.command == action).unwrap().enabled
    }

    #[test]
    fn multi_open_with_enables_only_on_all_regular_file_selections() {
        // #332: an all-existing-regular-file selection enables Open With.
        let header_enabled = |d: &MenuDescriptor<ExplorerMenuAction>| {
            d.submenus()
                .find(|s| s.label == "Open With")
                .unwrap()
                .enabled
        };
        let files = vec![target(), target()];
        assert!(header_enabled(&multi(&files)));
        // A folder member greys it out.
        let mut f = target();
        f.folder = true;
        let mixed = vec![target(), f];
        let d = multi(&mixed);
        let header = d.submenus().find(|s| s.label == "Open With").unwrap();
        assert!(!header.enabled && header.label == "Open With");
        // A missing member greys it out too.
        let mut gone = target();
        gone.exists = false;
        let d = multi(&[target(), gone]);
        assert!(!header_enabled(&d));
    }

    #[test]
    fn multi_rename_and_quick_look_stay_visible_but_disabled() {
        // #332: 2+ members keep the canonical slots but grey the single-only
        // actions.
        let d = multi(&[target(), target(), target()]);
        for action in [ExplorerMenuAction::Rename, ExplorerMenuAction::QuickLook] {
            let item = d.items().find(|i| i.command == action).unwrap();
            assert!(!item.enabled, "{action:?} must stay visible but disabled");
        }
        // A single-member slice (the collapsed transition) re-enables both.
        let d = multi(&[target()]);
        for action in [ExplorerMenuAction::Rename, ExplorerMenuAction::QuickLook] {
            assert!(enabled(&d, action), "{action:?}");
        }
    }

    #[test]
    fn multi_protected_members_disable_destructive_and_move_copy_batch_actions() {
        // #332: one workspace root or filesystem root anywhere in the slice
        // disables Move to Trash, Duplicate, Move to Folder and Cut; reads
        // and copies stay available.
        let mut root = target();
        root.workspace_root = true;
        let mut fs = target();
        fs.filesystem_root = true;
        for protected_member in [root, fs] {
            let d = multi(&[target(), protected_member]);
            for action in [
                ExplorerMenuAction::MoveToTrash,
                ExplorerMenuAction::Duplicate,
                ExplorerMenuAction::MoveToFolder,
                ExplorerMenuAction::Cut,
            ] {
                assert!(
                    !enabled(&d, action),
                    "{action:?} must disable with a protected member"
                );
            }
            for action in [
                ExplorerMenuAction::Open,
                ExplorerMenuAction::ShowInFinder,
                ExplorerMenuAction::CopyPath,
                ExplorerMenuAction::CopyName,
                ExplorerMenuAction::Copy,
            ] {
                assert!(
                    enabled(&d, action),
                    "{action:?} must stay enabled alongside a protected member"
                );
            }
        }
    }

    #[test]
    fn multi_missing_or_unwritable_members_disable_batch_actions() {
        // #332: a missing member or one in an unwritable parent disables the
        // destructive batch actions.
        let mut gone = target();
        gone.exists = false;
        let d = multi(&[target(), gone]);
        for action in [
            ExplorerMenuAction::MoveToTrash,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::MoveToFolder,
            ExplorerMenuAction::Cut,
            ExplorerMenuAction::Open,
        ] {
            assert!(!enabled(&d, action), "{action:?}");
        }
        let mut ro = target();
        ro.parent_writable = false;
        let d = multi(&[target(), ro]);
        for action in [
            ExplorerMenuAction::MoveToTrash,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::Cut,
        ] {
            assert!(!enabled(&d, action), "{action:?}");
        }
    }

    #[test]
    fn multi_batch_actions_enable_on_a_clean_selection() {
        // #332: with every member existing, unprotected and writable, the
        // whole applicability set stays enabled.
        let d = multi(&[target(), target()]);
        for action in [
            ExplorerMenuAction::MoveToTrash,
            ExplorerMenuAction::Duplicate,
            ExplorerMenuAction::MoveToFolder,
            ExplorerMenuAction::Cut,
            ExplorerMenuAction::Copy,
        ] {
            assert!(enabled(&d, action), "{action:?}");
        }
    }

    #[test]
    fn secondary_click_transition_decides_preserve_vs_collapse_slice() {
        // #332: the descriptor sees the full slice only when the clicked row
        // was already selected (#304's transition). Preserve → multi slice
        // (Rename greyed); Replace → single slice (Rename live).
        let clicked = target();
        let members = vec![target(), target(), clicked.clone()];
        let current = std::path::Path::new("/tmp/clicked")
            .to_string_lossy()
            .into_owned();
        let preserve = crate::secondary_click::selection_transition(Some(&current), "/tmp/clicked")
            == crate::secondary_click::SelectionTransition::Preserve;
        assert!(preserve, "secondary click inside the selection preserves");
        let d = if preserve {
            multi(&members)
        } else {
            multi(std::slice::from_ref(&clicked))
        };
        assert!(!enabled(&d, ExplorerMenuAction::Rename));
        // An unselected row replaces the selection first: single slice.
        let replace = crate::secondary_click::selection_transition(Some(&current), "/tmp/other")
            == crate::secondary_click::SelectionTransition::Preserve;
        assert!(!replace);
        let d = multi(std::slice::from_ref(&clicked));
        assert!(enabled(&d, ExplorerMenuAction::Rename));
    }

    #[test]
    fn multi_hides_favorite_and_workspace_root_entries_and_aggregation_is_any_all() {
        // #332: Pin/Unpin and Remove from Workspace act on one row only.
        let mut root = target();
        root.workspace_root = true;
        let mut f = target();
        f.folder = true;
        let d = multi(&[target(), root, f]);
        let all: Vec<_> = actions(&d);
        assert!(!all.contains(&ExplorerMenuAction::Pin));
        assert!(!all.contains(&ExplorerMenuAction::Unpin));
        assert!(!all.contains(&ExplorerMenuAction::RemoveFromWorkspace));
        // Aggregation: any-folder/all-exists drives Open and Copy Name.
        let mut gone = target();
        gone.exists = false;
        let d = multi(&[target(), gone]);
        assert!(!enabled(&d, ExplorerMenuAction::Open));
        assert!(enabled(&d, ExplorerMenuAction::CopyName));
        // Empty slice: every row action visible but disabled.
        let d = multi(&[]);
        assert!(
            !d.items()
                .find(|i| i.command == ExplorerMenuAction::Open)
                .unwrap()
                .enabled
        );
    }
}
