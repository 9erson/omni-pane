//! The PDF steps of a pipeline (#605): each takes a document's bytes and
//! returns the next, so a chain of them writes nothing until its last step.

use std::sync::Arc;

use super::{Corner, NumberAt, pdf};
use crate::convert::Secret;
use crate::pdf_assembly::{Assembly, Source};
use crate::pdf_compress::{self, Settings};
use crate::pdf_flatten::FlattenMode;
use crate::pdf_permissions::PermissionPlan;
use crate::pdf_split::{self, SplitMode};
use crate::pdf_stamp::{self, FontChoice, HeaderFooter, Rewrite, Watermark};
use crate::watermark::{Anchor, Mark, Placement, WatermarkSpec};

/// Flattening needs PDFium, which the app owns; it supplies this.
pub type PdfFlattener =
    Arc<dyn Fn(&[u8], FlattenMode) -> Result<Vec<u8>, String> + Send + Sync + 'static>;

/// A validated PDF step. Split yields several documents, so it is only ever
/// last and runs through [`split`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PdfAction {
    Watermark {
        text: String,
        corner: Corner,
    },
    Number {
        text: String,
        at: NumberAt,
        start: u32,
        /// One sequence running through every file of the batch.
        bates: bool,
    },
    Flatten(FlattenMode),
    Strip,
    Compress(Settings),
    /// Printing, copying, annotations, assembly and forms.
    Protect([bool; 5]),
    Split(SplitMode),
}

/// What a step may need from the run.
pub(super) struct StepContext<'a> {
    pub file_name: &'a str,
    /// Pages the batch's earlier files take in a Bates sequence.
    pub bates_offset: u32,
    pub password: Option<&'a Secret>,
    pub flatten: Option<&'a PdfFlattener>,
    pub check: &'a dyn Fn() -> Result<(), String>,
}

fn stamp_watermark(bytes: &[u8], text: &str, corner: Corner) -> Result<Vec<u8>, String> {
    let anchor = match corner {
        Corner::TopLeft => Anchor::TopLeft,
        Corner::TopRight => Anchor::TopRight,
        Corner::BottomLeft => Anchor::BottomLeft,
        Corner::BottomRight => Anchor::BottomRight,
    };
    let spec = Watermark::from_raster(&WatermarkSpec {
        mark: Mark::Text {
            content: text.to_owned(),
            font_size: Some(36),
            color: [128, 128, 128],
        },
        placement: Placement::Anchor(anchor),
        opacity: 0.8,
        rotation_deg: 0.0,
        margin_px: None,
    });
    pdf_stamp::apply(bytes, &Rewrite::Watermark(spec))
}

fn number(
    bytes: &[u8],
    text: &str,
    at: NumberAt,
    start: u32,
    file_name: &str,
) -> Result<Vec<u8>, String> {
    let mut zones: [String; 6] = Default::default();
    zones[at.zone()] = text.to_owned();
    let spec = HeaderFooter {
        zones,
        facing: false,
        margin: (36., 24.),
        start,
        skip_first: false,
        pages: String::new(),
        font: FontChoice::default(),
        size: 10.,
        color: [0, 0, 0],
        filename: file_name.to_owned(),
        date: String::new(),
    };
    pdf_stamp::apply(bytes, &Rewrite::HeaderFooter(spec))
}

fn protect(bytes: &[u8], allowed: [bool; 5], password: &Secret) -> Result<Vec<u8>, String> {
    // Restrictions need an owner password that differs from the open one. It
    // is thrown away: nothing asked for it and nothing may store it.
    let owner = if allowed == [true; 5] {
        String::new()
    } else {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| "Cannot write PDF security settings")?;
        random.iter().map(|b| format!("{b:02x}")).collect()
    };
    let plan = PermissionPlan::new(password.reveal().to_owned(), owner, allowed)?;
    Ok(plan.apply(bytes, None)?)
}

/// `bytes` with one step applied.
pub(super) fn apply(
    bytes: Vec<u8>,
    action: &PdfAction,
    cx: &StepContext<'_>,
) -> Result<Vec<u8>, String> {
    match action {
        PdfAction::Watermark { text, corner } => stamp_watermark(&bytes, text, *corner),
        PdfAction::Number {
            text,
            at,
            start,
            bates,
        } => {
            let start = start.saturating_add(if *bates { cx.bates_offset } else { 0 });
            number(&bytes, text, *at, start, cx.file_name)
        }
        PdfAction::Flatten(mode) => {
            let flatten = cx.flatten.ok_or("Flatten runs only inside Omni Pane")?;
            flatten(&bytes, *mode)
        }
        PdfAction::Strip => crate::pdf_metadata::strip(&bytes),
        PdfAction::Compress(settings) => {
            Ok(pdf_compress::compress(&bytes, settings, &mut |_| (cx.check)())?.bytes)
        }
        PdfAction::Protect(allowed) => {
            let password = cx.password.ok_or("Enter a password")?;
            protect(&bytes, *allowed, password)
        }
        PdfAction::Split(_) => Err("Split must be the last step".into()),
    }
}

/// The named parts of a final Split step.
pub(super) fn split(
    bytes: &[u8],
    mode: &SplitMode,
    stem: &str,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<(String, Vec<u8>)>, pdf::Losses), String> {
    let source = Source::load(bytes)?;
    let (parts, _) = pdf_split::plan_parts(&source, mode, stem, check)?;
    let parts = parts
        .into_iter()
        .map(|part| {
            check()?;
            let mut assembly = Assembly::default();
            assembly.append(&source, &part.pages, None)?;
            Ok((part.name, assembly.finish()?))
        })
        .collect::<Result<_, String>>()?;
    Ok((parts, source.losses().into_iter().collect()))
}

pub(super) fn page_count(bytes: &[u8]) -> Option<u32> {
    let doc = lopdf::Document::load_mem(bytes).ok()?;
    u32::try_from(doc.get_pages().len()).ok()
}

/// A finished document must reopen with pages, or be the protected copy asked
/// for.
pub(super) fn verify(bytes: &[u8], protected: bool) -> Result<(), String> {
    let failed = || "Could not verify the finished PDF · nothing was written".to_owned();
    let doc = lopdf::Document::load_mem(bytes).map_err(|_| failed())?;
    let sealed = doc.is_encrypted() || doc.was_encrypted() || doc.encryption_state.is_some();
    let readable = sealed || !doc.get_pages().is_empty();
    if readable && sealed == protected {
        Ok(())
    } else {
        Err(failed())
    }
}
