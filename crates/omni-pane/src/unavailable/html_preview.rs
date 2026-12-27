//! HTML previews where there is no web view: the source editor is the only
//! view, and [`crate::live_preview`] never starts one.

use crate::Workspace;
use gpui::{Context, Window};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HtmlLoad {}

impl HtmlLoad {
    pub(crate) fn new(_: &Path, _: bool, _: &str) -> Option<Self> {
        None
    }
}

pub(crate) enum HtmlSurface {}

impl HtmlSurface {
    pub(crate) fn element(&self) -> gpui::Div {
        match *self {}
    }

    pub(crate) fn scroll_to_heading(&self, _: usize, _: &mut Context<Workspace>) {
        match *self {}
    }
}

impl Workspace {
    pub(crate) fn sync_html_surfaces(&mut self, _: &mut Window, _: &mut Context<Self>) {}
}
