//! `Export Metadata as JSON…` and `Export Selection Metadata as CSV / JSON…`
//! (#644): name a new file, then `omni_core::metadata_io` writes it as a job.

use std::path::{Path, PathBuf};

use gpui::{App, Context, Window};
use omni_core::metadata_io::{self, ExportShape, ManifestFormat};

use crate::Workspace;

impl Workspace {
    /// A selection manifest needs two or more files.
    pub(crate) fn selection_metadata_offered(&self, tab: omni_core::Id, cx: &App) -> bool {
        self.multi_selection_for(tab, cx).len() >= 2
    }

    /// The report for one file: the menu's target, else the active tab's.
    pub(crate) fn export_metadata(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from_tab = explicit.is_none();
        let id = self.state.current();
        let path = match explicit {
            Some(targets) => targets.into_iter().next(),
            None => self.path(id).cloned(),
        };
        let Some(path) = path.filter(|p| p.is_file()) else {
            self.report_toast("Open or select a saved file first", cx);
            return;
        };
        if from_tab && self.is_import(id) {
            self.report_toast("Save this tab first, then export its metadata", cx);
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let suggested = format!("{name}.metadata.json");
        self.export_metadata_as(vec![path], ExportShape::Document, suggested, window, cx);
    }

    pub(crate) fn export_selection_metadata(
        &mut self,
        json: bool,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
        if paths.len() < 2 {
            self.report_toast("Select two or more files first", cx);
            return;
        }
        let format = if json {
            ManifestFormat::Json
        } else {
            ManifestFormat::Csv
        };
        let suggested = format!("metadata.{}", format.extension());
        self.export_metadata_as(paths, ExportShape::Manifest(format), suggested, window, cx);
    }

    fn export_metadata_as(
        &mut self,
        sources: Vec<PathBuf>,
        shape: ExportShape,
        suggested: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let directory = sources[0].parent().unwrap_or(Path::new(".")).to_path_buf();
        let answer = crate::file_dialog::new_path(cx, &directory, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(wanted))) = answer.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let job = metadata_io::job(sources, shape, wanted);
                this.jobs.update(cx, |jobs, cx| jobs.submit(job, cx));
            });
        })
        .detach();
    }
}
