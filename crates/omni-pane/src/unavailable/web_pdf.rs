//! Export as PDF and page capture where there is no web view. The commands are
//! withheld; what still reaches a job fails with the reason.

use std::path::PathBuf;

use omni_core::capture::website::WebsitePage;
use omni_core::convert::FormatId;
use omni_core::jobs::{ConcurrencyClass, Job, JobKind};
use omni_core::web_pdf::PageSetup;

use crate::convert_sheet::ConvertSource;

/// A page shown in a tab, which there never is.
#[derive(Clone)]
pub(crate) enum LivePage {}

/// Which tab an Export as PDF row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize)]
pub(crate) enum Surface {
    Page,
    Html,
    Markdown,
    Text,
}

#[allow(dead_code)]
pub(crate) struct Document {
    pub(crate) html: Vec<u8>,
    pub(crate) utf8: bool,
    pub(crate) root: Option<PathBuf>,
    pub(crate) setup: Option<PageSetup>,
}

#[allow(dead_code)]
pub(crate) enum Input {
    Document(Box<dyn Fn() -> Result<Document, String> + Send + Sync>),
    Website(WebsitePage),
}

pub(crate) fn page_source(_: &str, page: LivePage) -> ConvertSource {
    match page {}
}

pub(crate) fn input(_: FormatId, _: PathBuf, _: Option<(String, String)>, _: bool) -> Input {
    Input::Document(Box::new(|| Err(omni_core::web_pdf::UNAVAILABLE.into())))
}

pub(crate) fn job(
    title: String,
    source: PathBuf,
    _: PathBuf,
    _: PageSetup,
    _: Input,
    _: Option<LivePage>,
    _: gpui::BackgroundExecutor,
) -> (Job, std::future::Ready<()>) {
    (
        refused(title, source, omni_core::web_pdf::UNAVAILABLE),
        std::future::ready(()),
    )
}

/// A job that only says why it cannot run.
pub(crate) fn refused(title: String, source: PathBuf, reason: &'static str) -> Job {
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        title,
        vec![source],
        move |_, _| Err(reason.into()),
    )
}
