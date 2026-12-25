//! What pdfium finds on a page, as `omni_core::pdf_layout` input (#593).

use std::sync::Arc;

use omni_core::jobs::JobContext;
use omni_core::pdf_layout::{PageGeometry, Rect, TextSpan};

use super::super::thumbs::on_engine;
use super::*;

const MAX_CHARS: usize = 200_000;

/// The geometry of `pages`, one engine request per page.
pub(super) fn read(
    ctx: &JobContext,
    bytes: &Arc<Vec<u8>>,
    pages: &[u32],
) -> Result<Vec<PageGeometry>, String> {
    pages
        .iter()
        .enumerate()
        .map(|(done, &index)| {
            ctx.check()?;
            ctx.step(format!("Reading page {} of {}", done + 1, pages.len()));
            ctx.fraction(done as f32 / pages.len() as f32);
            let bytes = bytes.clone();
            on_engine(move |pdfium| page(&super::open(pdfium, &bytes)?, index))
        })
        .collect()
}

fn page(doc: &PdfDocument<'_>, index: u32) -> Result<PageGeometry, String> {
    let unreadable = || format!("Cannot read page {}", index + 1);
    let page = u16::try_from(index)
        .ok()
        .and_then(|i| doc.pages().get(i).ok())
        .ok_or_else(unreadable)?;
    let (width, height) = (page.width().value, page.height().value);
    let ref_cfg = PdfRenderConfig::new().set_fixed_size(10_000, 10_000);
    // Rotation and crop applied, origin at the top left.
    let place = |rect: PdfRect| {
        let n = normalize_segment_rect(&page, rect, &ref_cfg);
        Rect::new(
            n.x * width,
            n.y * height,
            (n.x + n.w) * width,
            (n.y + n.h) * height,
        )
    };
    // Cropped-off and off-page content is not part of the document, and
    // `place` would clamp it onto the page edge.
    let visible = bounds_of(&page);
    let mut geometry = PageGeometry {
        width,
        height,
        ..PageGeometry::default()
    };
    geometry.spans = spans(&page.text().map_err(|_| unreadable())?, &place, visible)?;
    for object in page.objects().iter() {
        if !object.bounds().is_ok_and(|b| on_page(visible, b.to_rect())) {
            continue;
        }
        if let Some(path) = object.as_path_object() {
            let Ok(bounds) = object.bounds() else {
                continue;
            };
            let r = place(bounds.to_rect());
            let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
            if (h <= 2.0 && w > 8.0) || (w <= 2.0 && h > 8.0) {
                geometry.rules.push(r);
            } else if path.is_stroked().unwrap_or(false) && path.segments().len() <= 6 {
                // A stroked box draws its four edges.
                geometry.rules.extend([
                    Rect::new(r.x0, r.y0, r.x1, r.y0 + 0.5),
                    Rect::new(r.x0, r.y1 - 0.5, r.x1, r.y1),
                    Rect::new(r.x0, r.y0, r.x0 + 0.5, r.y1),
                    Rect::new(r.x1 - 0.5, r.y0, r.x1, r.y1),
                ]);
            }
        } else if object.as_image_object().is_some()
            && let Ok(bounds) = object.bounds()
        {
            geometry.images.push(place(bounds.to_rect()));
        }
    }
    for link in page.links().iter() {
        if let Some(PdfAction::Uri(action)) = link.action()
            && let (Ok(uri), Ok(rect)) = (action.uri(), link.rect())
            && on_page(visible, rect)
        {
            geometry.links.push((place(rect), uri));
        }
    }
    Ok(geometry)
}

/// The part of the page a viewer shows: the media box within the crop box.
pub(super) fn bounds_of(page: &PdfPage<'_>) -> Option<PdfRect> {
    page.boundaries().bounding().ok().map(|b| b.bounds)
}

/// Whether the centre of `rect` is on the visible page.
pub(super) fn on_page(visible: Option<PdfRect>, rect: PdfRect) -> bool {
    let x = (rect.left().value + rect.right().value) / 2.0;
    let y = (rect.bottom().value + rect.top().value) / 2.0;
    visible.is_none_or(|v| {
        (v.left().value..=v.right().value).contains(&x)
            && (v.bottom().value..=v.top().value).contains(&y)
    })
}

fn spans(
    text: &PdfPageText<'_>,
    place: &dyn Fn(PdfRect) -> Rect,
    visible: Option<PdfRect>,
) -> Result<Vec<TextSpan>, String> {
    let chars = text.chars();
    if chars.len() > MAX_CHARS {
        return Err("A page has too much text to reconstruct".into());
    }
    let mut spans: Vec<TextSpan> = Vec::new();
    let mut spaced = false;
    for c in chars.iter() {
        let Some(mut ch) = c.unicode_char() else {
            continue;
        };
        // pdfium marks an end-of-line hyphen with a control character.
        if matches!(ch, '\u{2}' | '\u{ad}' | '\u{fffe}') {
            ch = '-';
        }
        if ch.is_whitespace() || ch.is_control() {
            spaced |= ch.is_whitespace();
            continue;
        }
        let Ok(bounds) = c.loose_bounds() else {
            continue;
        };
        if !on_page(visible, bounds) {
            continue;
        }
        let rect = place(bounds);
        let size = c.scaled_font_size().value;
        let name = c.font_name().to_ascii_lowercase();
        let named = |words: &[&str]| words.iter().any(|w| name.contains(w));
        let bold = named(&["bold", "black", "heavy"]);
        let italic = c.font_is_italic() || named(&["italic", "oblique"]);
        let mono = c.font_is_fixed_pitch() || named(&["courier", "mono", "consolas", "menlo"]);
        let joins = spans.last().is_some_and(|last| {
            (last.size - size).abs() < 0.5
                && (last.bold, last.italic, last.mono) == (bold, italic, mono)
                && ((last.rect.y0 + last.rect.y1) - (rect.y0 + rect.y1)).abs() < size
                && rect.x0 >= last.rect.x0
                && rect.x0 - last.rect.x1 <= size * 0.9
        });
        if joins && let Some(last) = spans.last_mut() {
            if spaced {
                last.text.push(' ');
            }
            last.text.push(ch);
            last.rect.x1 = last.rect.x1.max(rect.x1);
            last.rect.y0 = last.rect.y0.min(rect.y0);
            last.rect.y1 = last.rect.y1.max(rect.y1);
        } else {
            spans.push(TextSpan {
                text: ch.to_string(),
                rect,
                size,
                bold,
                italic,
                mono,
            });
        }
        spaced = false;
    }
    Ok(spans)
}
