//! The one answer to "is this command offered?" (#692).
//!
//! [`offered`] is the only place that combines the registry's scope, the
//! facts about the tab's file and the view's own answer. The command gate
//! calls it with the workspace's facts; a viewer's context menu calls it,
//! through [`menu`], with the snapshot the view was given, so opening a menu
//! never reads the workspace.

use std::{cell::RefCell, path::Path, path::PathBuf, rc::Rc};

use omni_core::{MediaState, Resource, Tab, ViewerKind};

use crate::command_registry::{FilesGate, GatePathFacts, TabQuery, command_applies};
use crate::commands::Command;
use crate::score_source::ScoreGate;
use crate::viewer_shell::ViewerMenuBuilder;

/// Facts the rows acting on a file need beyond the tab itself.
pub(crate) struct FileRows<'a> {
    pub(crate) convert_source: Option<&'a omni_core::convert::SourceInfo>,
    /// The multi-selection, read only by the rows that follow one.
    pub(crate) selection: &'a dyn Fn() -> Vec<PathBuf>,
}

/// Whether `command` is offered for the tab `query` describes, given the
/// view's own answer.
pub(crate) fn offered(
    query: &TabQuery<'_>,
    rows: &FileRows<'_>,
    view_offers: bool,
    command: &Command,
) -> bool {
    view_offers && file_offers(query, rows, command)
}

/// The rows that act on the file rather than on one viewer, then the
/// registry's scope.
fn file_offers(query: &TabQuery<'_>, rows: &FileRows<'_>, command: &Command) -> bool {
    let media_path = || match query.tab.map(|tab| &tab.resource) {
        Some(Resource::Media { path, .. }) => Some(path.clone()),
        _ => None,
    };
    let batch_offers = || {
        crate::convert_sheet::batch_rows(&(rows.selection)())
            .iter()
            .any(|(_, offered)| offered == command)
    };
    match command {
        Command::Convert => {
            if !rows
                .convert_source
                .is_some_and(omni_core::convert::supports_convert)
            {
                return false;
            }
        }
        Command::Optimize => {
            if !rows
                .convert_source
                .is_some_and(omni_core::convert::supports_optimize)
            {
                return false;
            }
        }
        Command::ExportEpub
        | Command::ExportSvgPdf
        | Command::OptimizeSvg
        | Command::TraceImage
        | Command::ExportDrawingSvg
        | Command::ExportDrawingPdf
        | Command::ExportDrawingPng
        | Command::ExportMesh
        | Command::ExportFont
        | Command::SubsetFont
        | Command::ExportSlidesMarkdown
        | Command::ExportSlidesText
        | Command::ExportSlidesMedia
        | Command::ExportSlidesPdf
        | Command::ExportSlidesImages => {
            if !rows.convert_source.is_some_and(|info| {
                crate::convert_sheet::vector_command_offers(info.format, *command)
            }) {
                return false;
            }
        }
        // #643: these also follow a multi-selection.
        Command::GenerateThumbnail | Command::CreateContactSheet => {
            let mut paths = (rows.selection)();
            if paths.is_empty() {
                paths.extend(media_path());
            }
            return omni_core::thumbnail::applicable(&paths);
        }
        Command::WatermarkImage => {
            if !rows
                .convert_source
                .is_some_and(omni_core::convert::supports_watermark)
                && !batch_offers()
            {
                return false;
            }
        }
        Command::BatchConvert
        | Command::BatchOptimize
        | Command::CompressSelectedPdfs
        | Command::MergeSheets
        | Command::BatesNumberPdfs
        | Command::CombineImagesToPdf
        | Command::MergeSelectedPdfs
        | Command::ComparePdfs
        | Command::RunPdfPipeline => {
            if !batch_offers() {
                return false;
            }
        }
        Command::MergeAudio => {
            let audio_tab = query
                .tab
                .and_then(Tab::viewer)
                .is_some_and(|(kind, _)| kind == ViewerKind::Audio);
            if !audio_tab
                && (rows.selection)()
                    .iter()
                    .filter(|path| crate::audio_join::is_audio(path))
                    .count()
                    < 2
            {
                return false;
            }
        }
        // The selection's taggable files, else the tab's own.
        Command::EditAudioMetadata => {
            let taggable = omni_core::audio_tags::is_taggable;
            return (rows.selection)().iter().any(|path| taggable(path))
                || query
                    .tab
                    .and_then(Tab::viewer)
                    .is_some_and(|(kind, path)| kind == ViewerKind::Audio && taggable(path));
        }
        Command::EditMetadata => {
            let selected = (rows.selection)();
            if selected.len() >= 2
                && selected
                    .iter()
                    .all(|p| omni_core::metadata_io::EditTarget::of(p).is_some())
            {
                return true;
            }
        }
        // Offered only for a multi-selection, which the gate checks.
        Command::ExportSelectionMetadata(_) => return true,
        _ => {}
    }
    command_applies(query, command)
}

/// The facts the workspace hands a view for its context menu.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileFacts {
    pub(crate) selection: Vec<PathBuf>,
    /// The tab's path as the gate resolves it: `Some(None)` for an unsaved
    /// import. `None` until the workspace has published.
    pub(crate) active_path: Option<Option<PathBuf>>,
    pub(crate) path_facts: Option<GatePathFacts>,
}

/// The cell the workspace writes a view's [`FileFacts`] into.
pub(crate) type SharedFacts = Rc<RefCell<FileFacts>>;

/// The registry rows a viewer's menu shows and the gate offers for its file.
/// `shows` picks which rows the menu carries, never when they apply; `view`
/// is the view's own answer.
pub(crate) fn menu(
    path: &Path,
    kind: ViewerKind,
    score: ScoreGate,
    facts: &SharedFacts,
    shows: impl Fn(&Command) -> bool,
    view: impl Fn(&Command) -> bool,
) -> ViewerMenuBuilder {
    let resource = Resource::Media {
        path: path.to_owned(),
        state: MediaState::for_kind(kind),
    };
    let files = FilesGate {
        score,
        ..Default::default()
    };
    let convert_source = omni_core::convert::SourceInfo::from_path_hint(path);
    build(resource, path, files, convert_source, facts, shows, view)
}

/// The menu of an archive's listing, which is a plain file tab.
pub(crate) fn archive_menu(
    path: &Path,
    listing: bool,
    shows: impl Fn(&Command) -> bool,
    view: impl Fn(&Command) -> bool,
) -> ViewerMenuBuilder {
    let files = FilesGate {
        archive_listing: listing,
        ..Default::default()
    };
    let resource = Resource::File(path.to_owned());
    build(
        resource,
        path,
        files,
        None,
        &Default::default(),
        shows,
        view,
    )
}

fn build(
    resource: Resource,
    path: &Path,
    files: FilesGate,
    convert_source: Option<omni_core::convert::SourceInfo>,
    facts: &SharedFacts,
    shows: impl Fn(&Command) -> bool,
    view: impl Fn(&Command) -> bool,
) -> ViewerMenuBuilder {
    let facts = facts.borrow();
    let tab = Tab {
        resource,
        pinned: false,
        preview: false,
    };
    let query = TabQuery {
        tab: Some(&tab),
        active_path: match &facts.active_path {
            Some(published) => published.as_deref(),
            None => Some(path),
        },
        files,
        path_facts: facts.path_facts.as_ref(),
        ..Default::default()
    };
    let selection = || facts.selection.clone();
    let rows = FileRows {
        convert_source: convert_source.as_ref(),
        selection: &selection,
    };
    ViewerMenuBuilder::registry(|command| {
        shows(command) && offered(&query, &rows, view(command), command)
    })
}
