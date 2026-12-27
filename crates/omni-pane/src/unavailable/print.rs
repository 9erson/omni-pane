//! Printing where there is no AppKit print panel: no tab can be printed.

use std::path::PathBuf;

use gpui::{Context, Window};

pub(crate) enum PrintTarget {}

pub(crate) fn print_target(_: Option<&omni_core::Tab>) -> Option<PrintTarget> {
    None
}

/// What [`crate::pdf`] would hand to a print panel.
#[allow(dead_code)]
pub(crate) enum PdfSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

impl crate::Workspace {
    pub(crate) fn print_tab(&mut self, target: PrintTarget, _: &mut Window, _: &mut Context<Self>) {
        match target {}
    }
}
