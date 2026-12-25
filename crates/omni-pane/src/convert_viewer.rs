//! Runs the registry's viewer exports (#625) with the encoders each viewer
//! already uses.

use gpui::{Context, Window};
use omni_core::convert::{FormatId, OptionValue, OptionValues, TargetOption};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};

use crate::Workspace;
use crate::commands::Command;
use crate::viewer_commands::{EpubCommand, ViewerCommand};

impl Workspace {
    pub(crate) fn run_viewer_convert(
        &mut self,
        source: (FormatId, std::path::PathBuf),
        opt: &TargetOption,
        values: &OptionValues,
        wanted: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (format, path) = source;
        let (target, id) = (opt.target, self.state.current());
        if format == FormatId::Pdf {
            // The open document exports its own pages, with its own progress.
            let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(&id) else {
                return;
            };
            let view = view.clone();
            let range = values
                .get("page_range")
                .and_then(OptionValue::as_text)
                .unwrap_or_default()
                .to_owned();
            self.convert_sheet_cancel(window, cx);
            view.update(cx, |view, cx| view.export_pages(target, &range, window, cx));
            return;
        }
        if target == FormatId::Pdf {
            let view = self.views.get(&id);
            let doc = view.and_then(|v| v.as_doc()).cloned();
            let grid = view.and_then(|v| v.as_sheet()).cloned();
            self.convert_sheet_cancel(window, cx);
            if let Some(view) = doc {
                view.update(cx, |view, cx| view.export_pdf(Some(wanted), window, cx));
            } else if let Some(view) = grid {
                view.update(cx, |view, cx| view.export_pdf(Some(wanted), cx));
            }
            return;
        }
        // The active worksheet and its header row; other files use the first.
        let (sheet, header) = self
            .views
            .get(&id)
            .and_then(|v| v.as_sheet())
            .map_or((0, true), |view| view.read(cx).export_target());
        let title = format!("Convert to {}", target.label());
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::CpuBounded,
            title,
            vec![path],
            move |ctx, source| {
                ctx.check()?;
                let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                let staged = stage.file(&crate::name(&wanted));
                if format == FormatId::Docx {
                    crate::docx::convert_file(source, target, &staged)
                } else {
                    crate::xlsx::convert_file(source, target, sheet, header, &staged)
                }
                .map_err(|e| format!("{e:#}"))?;
                ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                Ok(())
            },
        );
        self.submit_convert_job(job, window, cx);
    }

    /// EPUB → PDF with `Text Only`: the reader's built-in paginator, which
    /// asks for the destination itself.
    pub(crate) fn run_text_only_epub_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.convert_sheet_cancel(window, cx);
        self.run(
            Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
            window,
            cx,
        );
    }
}
