//! Page screenshots where there is no web view; see [`crate::web_pdf`].

use std::path::PathBuf;

use gpui::{Context, Window};
use omni_core::capture::{CaptureSetup, UNAVAILABLE};
use omni_core::jobs::Job;

use crate::Workspace;
use crate::web_pdf::{Input, LivePage};

#[path = "../web_capture/sheet.rs"]
mod sheet;

impl Workspace {
    pub(crate) fn open_capture_sheet(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.report_toast(UNAVAILABLE, cx);
    }
}

pub(crate) fn job(
    title: String,
    source: PathBuf,
    _: PathBuf,
    _: CaptureSetup,
    _: Input,
    _: Option<LivePage>,
    _: gpui::BackgroundExecutor,
) -> (Job, std::future::Ready<()>) {
    (
        crate::web_pdf::refused(title, source, UNAVAILABLE),
        std::future::ready(()),
    )
}
