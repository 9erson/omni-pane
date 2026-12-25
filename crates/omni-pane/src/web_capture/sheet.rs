//! Capture Website URL… (#642) on top of `ConvertSheet`. The address lives
//! only in the open sheet and its job: no presets, chains or history keep it.

use gpui::{Context, Focusable as _, Window};
use omni_core::capture::website::{Output, file_stem, from_values, targets};
use omni_core::convert::{self, FormatId, OperationKind, OptionValues, RouteProvider, SourceInfo};

use crate::Workspace;
use crate::convert_sheet::{ConvertSheet, ConvertSource};
use crate::web_pdf::Input;

/// Where the capture lands: Downloads, else the home folder.
fn folder() -> std::path::PathBuf {
    let downloads = crate::home().join("Downloads");
    if downloads.is_dir() {
        downloads
    } else {
        crate::home()
    }
}

impl ConvertSheet {
    pub(crate) fn is_website(&self) -> bool {
        self.targets
            .iter()
            .any(|t| t.provider == RouteProvider::Website)
    }

    /// Show what is wrong with a typed address or size, and name the output
    /// after the host. An empty address already reads as required.
    pub(crate) fn check_website(&mut self) {
        let Some(target) = self.selected_target.filter(|_| self.is_website()) else {
            return;
        };
        match from_values(target, &self.values) {
            Ok(capture) => {
                let stem = file_stem(&capture.page.url);
                // The extension is replaced; it keeps the host's dots whole.
                self.source.base_path.set_file_name(format!("{stem}.html"));
            }
            Err(error) => {
                if !self.errors.iter().any(|e| e.key == error.key) {
                    self.errors.push(error);
                }
            }
        }
        self.preview_name = Some(convert::preview_suffixed_name(
            &self.source.base_path,
            self.operation,
            target,
            None,
        ));
    }
}

impl Workspace {
    pub(crate) fn open_website_capture_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = targets();
        if let Some(reason) = targets.first().and_then(|t| t.availability.reason()) {
            let reason = reason.to_owned();
            self.report_toast(reason, cx);
            return;
        }
        let source = ConvertSource {
            info: SourceInfo::new(FormatId::Html),
            display_name: "Website".into(),
            base_path: folder().join("Website.html"),
            editor_snapshot: None,
            prefill: Default::default(),
            page: None,
        };
        self.present_convert_sheet(OperationKind::Convert, source, targets, None, window, cx);
        if let Some(crate::commands::Overlay::Convert(sheet)) = self.overlay()
            && let Some(url) = sheet.field_inputs.get("url")
        {
            url.primary.focus_handle(cx).focus(window, cx);
        }
    }

    /// Submit the sheet's capture as a managed job.
    pub(crate) fn run_website_capture(
        &mut self,
        target: FormatId,
        values: &OptionValues,
        base: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(capture) = from_values(target, values) else {
            return;
        };
        let wanted = convert::wanted_output_path(&base, OperationKind::Convert, target);
        let title = format!("Capture Website to {}", target.label());
        let input = Input::Website(capture.page);
        let executor = cx.background_executor().clone();
        let job = match capture.output {
            Output::Pdf(setup) => {
                let (job, served) =
                    crate::web_pdf::job(title, base, wanted, setup, input, None, executor);
                cx.spawn(async move |_, _| served.await).detach();
                job
            }
            Output::Image(setup) => {
                let (job, served) =
                    crate::web_capture::job(title, base, wanted, setup, input, None, executor);
                cx.spawn(async move |_, _| served.await).detach();
                job
            }
        };
        self.submit_convert_job(job, window, cx);
    }
}
