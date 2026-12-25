//! Page numbers, headers, footers and Bates numbering (#603): six zones of
//! text with tokens, mirrored on facing pages.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use lopdf::{Document, ObjectId};

use super::font::{FontChoice, Fonts};
use super::write;
use crate::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};

/// Longest zone template, in characters.
const MAX_TEMPLATE_CHARS: usize = 200;

/// Zones run top left, top centre, top right, then the bottom three.
pub const ZONES: [&str; 6] = [
    "Top left",
    "Top center",
    "Top right",
    "Bottom left",
    "Bottom center",
    "Bottom right",
];

#[derive(Clone, Debug, PartialEq)]
pub struct HeaderFooter {
    pub zones: [String; 6],
    /// Swap left and right on even pages, so spreads mirror.
    pub facing: bool,
    /// Points from the side and from the top or bottom edge.
    pub margin: (f32, f32),
    /// Number of the first stamped page.
    pub start: u32,
    pub skip_first: bool,
    /// A page range; blank for every page.
    pub pages: String,
    pub font: FontChoice,
    pub size: f32,
    pub color: [u8; 3],
    pub filename: String,
    pub date: String,
}

impl HeaderFooter {
    /// Zero-based pages that get stamped.
    pub fn selected(&self, page_count: usize) -> Result<Vec<usize>, String> {
        if self.zones.iter().all(|z| z.trim().is_empty()) {
            return Err("Fill in at least one header or footer zone".into());
        }
        if self
            .zones
            .iter()
            .any(|z| z.chars().count() > MAX_TEMPLATE_CHARS)
        {
            return Err(format!(
                "A zone holds up to {MAX_TEMPLATE_CHARS} characters"
            ));
        }
        let mut pages = super::select_pages(&self.pages, page_count)?;
        if self.skip_first {
            pages.retain(|&p| p != 0);
        }
        Ok(pages)
    }
}

fn roman(mut n: u32) -> String {
    if n == 0 || n > 3999 {
        return n.to_string();
    }
    let mut out = String::new();
    for (value, symbol) in [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ] {
        while n >= value {
            out.push_str(symbol);
            n -= value;
        }
    }
    out
}

/// The number, width-padded, for `{n}` or `{n:06}`.
fn counter(token: &str, n: u32) -> Option<String> {
    if token == "n" {
        return Some(n.to_string());
    }
    let width: usize = token.strip_prefix("n:0")?.parse().ok()?;
    (1..=20).contains(&width).then(|| format!("{n:0width$}"))
}

/// `template` with its tokens filled; anything else in braces stays.
pub fn expand(template: &str, n: u32, total: u32, filename: &str, date: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let Some(close) = rest.find('}') else {
            break;
        };
        let token = &rest[1..close];
        let value = match token {
            "total" => Some(total.to_string()),
            "roman" => Some(roman(n).to_ascii_lowercase()),
            "ROMAN" => Some(roman(n)),
            "filename" => Some(filename.to_owned()),
            "date" => Some(date.to_owned()),
            _ => counter(token, n),
        };
        match value {
            Some(value) => {
                out.push_str(&value);
                rest = &rest[close + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The zone drawn at `zone` on a zero-based `page`.
fn placed_zone(zone: usize, page: usize, facing: bool) -> usize {
    if facing && page % 2 == 1 {
        zone - zone % 3 + (2 - zone % 3)
    } else {
        zone
    }
}

pub(super) fn stamp(
    doc: &mut Document,
    targets: &[(usize, ObjectId)],
    page_count: usize,
    spec: &HeaderFooter,
) -> Result<(), String> {
    let selected = spec.selected(page_count)?;
    let total = spec
        .start
        .saturating_add(selected.len() as u32)
        .saturating_sub(1);
    let size = f64::from(spec.size.clamp(4., 200.));
    let [r, g, b] = spec.color.map(|c| f64::from(c) / 255.);
    let (side, edge) = (f64::from(spec.margin.0), f64::from(spec.margin.1));
    let mut fonts = Fonts::default();
    for &(index, page) in targets {
        let position = selected.binary_search(&index).unwrap_or(0);
        let number = spec.start.saturating_add(position as u32);
        let (width, height) = write::frame(doc, page).visual_size();
        let mut ops = format!("{r:.3} {g:.3} {b:.3} rg\n");
        for (zone, template) in spec.zones.iter().enumerate() {
            let text = expand(template.trim(), number, total, &spec.filename, &spec.date);
            if text.is_empty() {
                continue;
            }
            let run = fonts.shape(doc, spec.font, &text)?;
            let at = placed_zone(zone, index, spec.facing);
            let (w, h) = (run.width(size), run.height(size));
            let x = match at % 3 {
                0 => side,
                1 => (width - w) / 2.,
                _ => width - side - w,
            };
            let y = if at < 3 { height - edge - h } else { edge };
            ops.push_str(&run.draw(&fonts, x, y, size));
        }
        write::attach(doc, page, &ops, false, &[("Font", fonts.resources())])?;
    }
    fonts.embed(doc)
}

/// First number of each file when one sequence runs through them in order.
/// A file that cannot be numbered takes none.
pub fn bates_starts(
    spec: &HeaderFooter,
    page_counts: &[Result<usize, String>],
) -> Vec<Result<u32, String>> {
    let mut next = spec.start;
    page_counts
        .iter()
        .map(|count| {
            let used = spec.selected(count.clone()?)?.len();
            let start = next;
            next = u32::try_from(used)
                .ok()
                .and_then(|used| next.checked_add(used))
                .ok_or("The Bates sequence is too long")?;
            Ok(start)
        })
        .collect()
}

fn page_count(path: &Path) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(super::load(&bytes)?.get_pages().len())
}

/// One job writing a numbered `-bates` sibling per file, the sequence running
/// on through `paths` in order.
pub fn bates_job(paths: Vec<PathBuf>, spec: HeaderFooter) -> Job {
    let starts: OnceLock<Vec<Result<u32, String>>> = OnceLock::new();
    let all = paths.clone();
    Job::new(
        JobKind::BatchConvert,
        ConcurrencyClass::CpuBounded,
        "Bates Numbering",
        paths,
        move |ctx, source| {
            // Fixed for the whole job, so a retry reuses its numbers.
            let starts = starts.get_or_init(|| {
                let counts: Vec<_> = all.iter().map(|p| page_count(p)).collect();
                bates_starts(&spec, &counts)
            });
            let index = all
                .iter()
                .position(|p| p == source)
                .ok_or("Not part of this batch")?;
            let stem = source
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("Missing file name")?;
            let spec = HeaderFooter {
                start: starts[index].clone()?,
                filename: stem.to_owned(),
                ..spec.clone()
            };
            let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
            let output = super::apply(&bytes, &super::Rewrite::HeaderFooter(spec))?;
            let wanted = source.with_file_name(format!("{stem}-bates.pdf"));
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file(&format!("{stem}-bates.pdf"));
            std::fs::write(&staged, output).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
            Ok(())
        },
    )
}
