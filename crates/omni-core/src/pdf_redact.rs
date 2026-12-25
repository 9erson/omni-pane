//! Pure, GPUI-free redaction model (#445): the pending redaction mark, its
//! validation, the overlap test the worker's scrub uses to decide which
//! page objects die, and the region/page counts the confirmation dialog
//! names before anything is destroyed.
//!
//! Redaction marks live in the same normalized page space (`0.0..=1.0`,
//! `y` from the top) as the canvas shapes (#443) and signature placements
//! (#444), so every conversion reuses [`crate::pdf_markup`]'s helpers and
//! the marks ride page moves, rotations and undo exactly like the other
//! baked markup. Nothing here touches pdfium: the worker side
//! (`omni_pane::pdf::redact`) applies the marks through the staged-write
//! pipeline.

use crate::pdf_markup::markup_bounds_in_points;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, content::Content, dictionary};
use std::collections::HashSet;

/// One pending redaction mark (#445): a rectangular region of one page,
/// normalized `(x, y, w, h)` from the top left. Before its confirmed save
/// the mark is session-only state — an undoable preview — and the save
/// turns it into destroyed content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RedactionMark {
    pub rect: (f64, f64, f64, f64),
}

// Every coordinate enters through `RedactionMark::new`, which rejects
// non-finite values and clamps into the page, so the derived `PartialEq`
// never compares NaNs.
impl Eq for RedactionMark {}

/// The smallest redaction region the mark gesture accepts, in normalized
/// page units — a click is not a redaction, and a sliver would not cover
/// the text it means to destroy.
pub const MIN_REDACTION_EXTENT: f64 = 0.005;

/// The most redaction marks one page may carry (#445), mirroring the
/// per-page caps of the other baked markup.
pub const MAX_REDACTIONS_PER_PAGE: usize = 1024;

impl RedactionMark {
    /// Validate a drag rectangle: finite, big enough on both axes, and
    /// clamped into the page. Out-of-page drags clamp; degenerate or
    /// non-finite ones refuse.
    pub fn new(rect: (f64, f64, f64, f64)) -> Option<Self> {
        let (x, y, w, h) = rect;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return None;
        }
        let x = x.clamp(0., 1.);
        let y = y.clamp(0., 1.);
        let w = w.min(1. - x);
        let h = h.min(1. - y);
        if w < MIN_REDACTION_EXTENT || h < MIN_REDACTION_EXTENT {
            return None;
        }
        Some(Self { rect: (x, y, w, h) })
    }

    /// A mark for one selected text line: the same checks as [`Self::new`],
    /// but a line thinner than the minimum grows to it, because a selected
    /// character must never be silently left out.
    pub fn from_text_line(rect: (f64, f64, f64, f64)) -> Option<Self> {
        let (x, y, w, h) = rect;
        let min = MIN_REDACTION_EXTENT * 1.01;
        let grow = |at: f64, len: f64| {
            if len < min {
                ((at - (min - len) / 2.).clamp(0., 1. - min), min)
            } else {
                (at, len)
            }
        };
        let (x, w) = grow(x, w);
        let (y, h) = grow(y, h);
        Self::new((x, y, w, h))
    }

    /// The same region after the page turns `quarter_turns` clockwise.
    pub fn rotated(self, quarter_turns: i32) -> Self {
        let (mut x, mut y, mut w, mut h) = self.rect;
        for _ in 0..quarter_turns.rem_euclid(4) {
            (x, y, w, h) = (1. - y - h, x, h, w);
        }
        Self {
            rect: (x.max(0.), y.max(0.), w, h),
        }
    }

    /// The normalized bounds `(x0, y0, x1, y1)` from the top left.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        (
            self.rect.0,
            self.rect.1,
            self.rect.0 + self.rect.2,
            self.rect.1 + self.rect.3,
        )
    }

    /// Whether a normalized page point falls inside the mark (with a
    /// tolerance), for selection hit-testing.
    pub fn hit(&self, point: (f64, f64), tolerance: f64) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        point.0 >= x0 - tolerance
            && point.0 <= x1 + tolerance
            && point.1 >= y0 - tolerance
            && point.1 <= y1 + tolerance
    }

    /// The mark as an unrotated PDF-point rectangle `(l, b, r, t)` inside
    /// the page's visible box, undoing the page's rotation — the frame the
    /// worker scrubs and bakes in.
    pub fn points_in(
        &self,
        visible: (f64, f64, f64, f64),
        quarters: u8,
    ) -> Option<(f64, f64, f64, f64)> {
        let (x, y, w, h) = self.rect;
        markup_bounds_in_points((x as f32, y as f32, w as f32, h as f32), visible, quarters)
    }
}

/// Whether a page object's bounding box `(l, b, r, t)` in PDF points
/// intersects any redaction rectangle. `pad` grows each redaction rect by
/// that many points on every side before the test, so a text object whose
/// tight bounds sit a hair outside the dragged region still dies — a
/// redaction that leaves a surviving glyph edge is a leak. Partial overlap
/// is enough: any object a redaction touches is scrubbed whole.
pub fn object_intersects_redactions(
    object: (f64, f64, f64, f64),
    redactions: &[(f64, f64, f64, f64)],
    pad: f64,
) -> bool {
    let (ol, ob, or_, ot) = object;
    if !(ol.is_finite() && ob.is_finite() && or_.is_finite() && ot.is_finite()) {
        return false;
    }
    redactions.iter().any(|&(l, b, r, t)| {
        let (l, b, r, t) = (l - pad, b - pad, r + pad, t + pad);
        ol < r && or_ > l && ob < t && ot > b
    })
}

/// How many redaction regions across how many pages a pending set carries,
/// in `(regions, pages)` — the numbers the confirmation dialog names.
/// `pages` counts only pages that carry at least one mark.
pub fn confirmation_summary(marks_per_page: &[usize]) -> (usize, usize) {
    let regions: usize = marks_per_page.iter().sum();
    let pages = marks_per_page.iter().filter(|&&n| n > 0).count();
    (regions, pages)
}

/// A decoded image, row by row from the top: one gray byte per pixel, or
/// three RGB bytes.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub gray: bool,
    pub pixels: Vec<u8>,
}

/// What the object pass leaves for one redacted page: the regions in PDF
/// points, and the pixels of every partly covered image, in draw order.
#[derive(Clone, Debug)]
pub struct PageScrub {
    pub page: u32,
    pub rects: Vec<(f64, f64, f64, f64)>,
    pub images: Vec<DecodedImage>,
}

const REFUSE_IMAGE: &str = "An image under a mark cannot be redacted safely · nothing was written";

/// The byte-level half of the scrub (#445). Partly covered images are
/// replaced by copies with the covered pixels blacked out, document-level
/// text is stripped, and everything no longer used is deleted. Removing an
/// object from a page's content does not remove its data while a resource
/// dictionary still names it — page trees commonly share one — so each page
/// and form gets its own dictionary naming only what it draws.
pub fn finish_redaction(bytes: &[u8], pages: &[PageScrub]) -> Result<Vec<u8>, String> {
    let fail = |_| "Cannot clean the redacted PDF · nothing was written".to_owned();
    let mut doc = Document::load_mem(bytes).map_err(fail)?;
    let ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    // Objects that must not survive into the written file.
    let mut replaced = Vec::new();
    for scrub in pages {
        let id = *ids
            .get(scrub.page as usize)
            .ok_or_else(|| "Page index out of bounds".to_owned())?;
        rewrite_images(&mut doc, id, scrub, &mut replaced)?;
    }
    strip_document_text(&mut doc)?;
    // The markup model could repeat words the redaction removes.
    crate::pdf_markup_record::strip(&mut doc);
    let mut visited = HashSet::new();
    let mut rebuilt = Vec::new();
    for &id in &ids {
        let resources = inherited_resources(&doc, id);
        let content = doc.get_page_content(id);
        let pruned = prune(&mut doc, &resources, &content, &mut visited)?;
        rebuilt.push((id, pruned));
    }
    for (id, resources) in rebuilt {
        let page = doc.get_dictionary_mut(id).map_err(fail)?;
        page.set("Resources", resources);
    }
    // The shared dictionaries on the page tree nodes are now dead weight.
    for object in doc.objects.values_mut() {
        if let Ok(dict) = object.as_dict_mut()
            && dict.has_type(b"Pages")
        {
            dict.remove(b"Resources");
        }
    }
    doc.prune_objects();
    if replaced.iter().any(|id| doc.objects.contains_key(id)) {
        return Err(
            "An image under a mark is also used elsewhere in this document · nothing was written"
                .to_owned(),
        );
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the redacted PDF".to_owned())?;
    Ok(out)
}

/// A PDF matrix `[a b c d e f]`.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1., 0., 0., 1., 0., 0.];

/// `first` then `then`.
fn concat(first: Matrix, then: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = first;
    let [g, h, i, j, k, l] = then;
    [
        a * g + b * i,
        a * h + b * j,
        c * g + d * i,
        c * h + d * j,
        e * g + f * i + k,
        e * h + f * j + l,
    ]
}

fn apply(m: Matrix, x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// The bounding box of the four corners of `rect` under `m`.
fn transformed(m: Matrix, rect: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let (l, b, r, t) = rect;
    let corners = [(l, b), (l, t), (r, b), (r, t)].map(|(x, y)| apply(m, x, y));
    corners.iter().fold(
        (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
        |(l, b, r, t), &(x, y)| (l.min(x), b.min(y), r.max(x), t.max(y)),
    )
}

fn invert(m: Matrix) -> Option<Matrix> {
    let [a, b, c, d, e, f] = m;
    let det = a * d - b * c;
    (det.is_finite() && det.abs() > 1e-9).then(|| {
        [
            d / det,
            -b / det,
            -c / det,
            a / det,
            (c * f - d * e) / det,
            (b * e - a * f) / det,
        ]
    })
}

/// The pixel columns and rows `(x0, y0, x1, y1)`, rounded outward, that
/// `rect` covers of a `width` × `height` image placed by `ctm`. An image
/// fills the unit square with its first row at the top.
fn covered_pixels(
    ctm: Matrix,
    rect: (f64, f64, f64, f64),
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let (l, b, r, t) = transformed(invert(ctm)?, rect);
    let (w, h) = (f64::from(width), f64::from(height));
    // A hair of float noise must not add a whole column.
    let down = |v: f64, size: f64| (v * size + 1e-6).floor().clamp(0., size) as u32;
    let up = |v: f64, size: f64| (v * size - 1e-6).ceil().clamp(0., size) as u32;
    Some((down(l, w), down(1. - t, h), up(r, w), up(1. - b, h)))
}

fn number(object: &Object) -> Option<f64> {
    object.as_float().ok().map(f64::from)
}

fn matrix_of(operands: &[Object]) -> Option<Matrix> {
    let mut m = IDENTITY;
    if operands.len() != 6 {
        return None;
    }
    for (slot, operand) in m.iter_mut().zip(operands) {
        *slot = number(operand)?;
    }
    Some(m)
}

fn xobject(doc: &Document, resources: &Dictionary, name: &[u8]) -> Option<ObjectId> {
    resolve_dict(doc, resources.get(b"XObject").ok()?)?
        .get(name)
        .ok()?
        .as_reference()
        .ok()
}

fn subtype<'a>(doc: &'a Document, id: ObjectId) -> Option<&'a [u8]> {
    let stream = doc.get_object(id).ok()?.as_stream().ok()?;
    stream.dict.get(b"Subtype").ok()?.as_name().ok()
}

/// Decode a Form XObject stream strictly (fail closed): `lopdf` swallows
/// zlib errors inside `decompress_zlib`, so single plain `FlateDecode`
/// streams decode directly through `flate2` and any error returns
/// `REFUSE_IMAGE`.
fn decode_form_stream(stream: &Stream) -> Result<Vec<u8>, String> {
    let refuse = || REFUSE_IMAGE.to_owned();
    if !stream.dict.has(b"Filter") {
        return Ok(stream.content.clone());
    }
    let filters = stream.filters().map_err(|_| refuse())?;
    if !stream.dict.has(b"DecodeParms") && matches!(filters.as_slice(), [b"FlateDecode" | b"Fl"]) {
        use std::io::Read as _;
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(stream.content.as_slice())
            .read_to_end(&mut out)
            .map_err(|_| refuse())?;
        return Ok(out);
    }
    let out = stream.decompressed_content().map_err(|_| refuse())?;
    if out.is_empty()
        && !stream.content.is_empty()
        && filters.iter().any(|f| matches!(*f, b"FlateDecode" | b"Fl"))
    {
        return Err(refuse());
    }
    Ok(out)
}

/// Whether a form draws an image (directly or nested) inside `rects`.
fn form_draws_image(
    doc: &Document,
    id: ObjectId,
    outer: Matrix,
    inherited: &Dictionary,
    rects: &[(f64, f64, f64, f64)],
    depth: u8,
) -> Result<bool, String> {
    let refuse = || REFUSE_IMAGE.to_owned();
    if depth > 16 {
        return Err(refuse());
    }
    let stream = doc
        .get_object(id)
        .and_then(Object::as_stream)
        .map_err(|_| refuse())?;
    let own = stream
        .dict
        .get(b"Resources")
        .ok()
        .and_then(|r| resolve_dict(doc, r))
        .unwrap_or(inherited);
    let placed = stream
        .dict
        .get(b"Matrix")
        .ok()
        .and_then(|m| matrix_of(m.as_array().ok()?))
        .unwrap_or(IDENTITY);
    let mut ctm = concat(placed, outer);
    let mut stack = Vec::new();
    let body = decode_form_stream(stream)?;
    for op in Content::decode(&body).map_err(|_| refuse())?.operations {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" => ctm = concat(matrix_of(&op.operands).ok_or_else(refuse)?, ctm),
            "BI" => {
                if touches(transformed(ctm, (0., 0., 1., 1.)), rects) {
                    return Ok(true);
                }
            }
            "Do" => {
                let name = op.operands.first().and_then(|o| o.as_name().ok());
                let Some(child) = name.and_then(|n| xobject(doc, own, n)) else {
                    continue;
                };
                match subtype(doc, child) {
                    Some(b"Image") if touches(transformed(ctm, (0., 0., 1., 1.)), rects) => {
                        return Ok(true);
                    }
                    Some(b"Form") if form_draws_image(doc, child, ctm, own, rects, depth + 1)? => {
                        return Ok(true);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(false)
}

fn touches(bbox: (f64, f64, f64, f64), rects: &[(f64, f64, f64, f64)]) -> bool {
    object_intersects_redactions(bbox, rects, 0.)
}

/// Point every partly covered image draw on one page at a blacked-out copy.
fn rewrite_images(
    doc: &mut Document,
    page: ObjectId,
    scrub: &PageScrub,
    replaced: &mut Vec<ObjectId>,
) -> Result<(), String> {
    let refuse = || REFUSE_IMAGE.to_owned();
    let mut resources = inherited_resources(doc, page);
    let mut names = resources
        .get(b"XObject")
        .ok()
        .and_then(|x| resolve_dict(doc, x))
        .cloned()
        .unwrap_or_default();
    let mut content = Content::decode(&doc.get_page_content(page)).map_err(|_| refuse())?;
    let mut images = scrub.images.iter();
    let mut ctm = IDENTITY;
    let mut stack = Vec::new();
    let mut changed = false;
    for op in &mut content.operations {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" => ctm = concat(matrix_of(&op.operands).ok_or_else(refuse)?, ctm),
            // Inline image data sits in the content stream itself.
            "BI" if touches(transformed(ctm, (0., 0., 1., 1.)), &scrub.rects) => {
                return Err(refuse());
            }
            "Do" => {
                let name = op.operands.first().and_then(|o| o.as_name().ok());
                let Some(id) = name.and_then(|n| xobject(doc, &resources, n)) else {
                    continue;
                };
                if subtype(doc, id) == Some(b"Form") {
                    if form_draws_image(doc, id, ctm, &resources, &scrub.rects, 0)? {
                        return Err(refuse());
                    }
                    continue;
                }
                if !touches(transformed(ctm, (0., 0., 1., 1.)), &scrub.rects) {
                    continue;
                }
                let image = images.next().ok_or_else(refuse)?;
                let copy = blacked_copy(doc, id, image, ctm, &scrub.rects, replaced)?;
                let mut fresh = format!("Rdx{}", copy.0).into_bytes();
                while names.has(&fresh) {
                    fresh.push(b'x');
                }
                names.set(fresh.clone(), copy);
                op.operands = vec![Object::Name(fresh)];
                changed = true;
            }
            _ => {}
        }
    }
    // Every image the object pass saw must have been found here.
    if images.next().is_some() {
        return Err(refuse());
    }
    if !changed {
        return Ok(());
    }
    resources.set("XObject", names);
    let data = encode_content(&content)?;
    let stream = doc.add_object(Stream::new(Dictionary::new(), data));
    let dict = doc.get_dictionary_mut(page).map_err(|_| refuse())?;
    dict.set("Contents", stream);
    dict.set("Resources", resources);
    Ok(())
}

/// Re-encoding would mangle inline image data, so a stream holding one is
/// refused rather than rewritten.
fn encode_content(content: &Content) -> Result<Vec<u8>, String> {
    if content.operations.iter().any(|op| op.operator == "BI") {
        return Err(REFUSE_IMAGE.to_owned());
    }
    content
        .encode()
        .map_err(|_| "Cannot rewrite the page content · nothing was written".to_owned())
}

fn flate(dictionary: Dictionary, data: &[u8]) -> Result<Stream, String> {
    let mut stream = Stream::new(dictionary, data.to_vec());
    stream.compress().map_err(|_| REFUSE_IMAGE.to_owned())?;
    Ok(stream)
}

/// A new image object holding `image` with the covered pixels blacked out.
/// The dictionary is built from scratch, so alternates, metadata and other
/// side copies of the original are left behind.
fn blacked_copy(
    doc: &mut Document,
    original: ObjectId,
    image: &DecodedImage,
    ctm: Matrix,
    rects: &[(f64, f64, f64, f64)],
    replaced: &mut Vec<ObjectId>,
) -> Result<ObjectId, String> {
    let refuse = || REFUSE_IMAGE.to_owned();
    let dict = doc
        .get_object(original)
        .and_then(Object::as_stream)
        .map_err(|_| refuse())?
        .dict
        .clone();
    let size = |key: &[u8]| dict.get(key).and_then(Object::as_i64).ok();
    // Stencils and separate masks do not describe plain pixels.
    if size(b"Width") != Some(i64::from(image.width))
        || size(b"Height") != Some(i64::from(image.height))
        || dict
            .get(b"ImageMask")
            .and_then(Object::as_bool)
            .unwrap_or(false)
        || dict.has(b"Mask")
        || size(b"SMaskInData").unwrap_or(0) != 0
    {
        return Err(refuse());
    }
    let channels = if image.gray { 1 } else { 3 };
    let (w, h) = (image.width as usize, image.height as usize);
    if image.pixels.len() != w * h * channels {
        return Err(refuse());
    }
    let mut regions = Vec::new();
    for &rect in rects {
        regions.push(covered_pixels(ctm, rect, image.width, image.height).ok_or_else(refuse)?);
    }
    let mut pixels = image.pixels.clone();
    for &(x0, y0, x1, y1) in &regions {
        for y in y0..y1 {
            let row = y as usize * w * channels;
            pixels[row + x0 as usize * channels..row + x1 as usize * channels].fill(0);
        }
    }
    let mut fresh = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(image.width),
        "Height" => i64::from(image.height),
        "ColorSpace" => if image.gray { "DeviceGray" } else { "DeviceRGB" },
        "BitsPerComponent" => 8,
    };
    if let Ok(interpolate) = dict.get(b"Interpolate") {
        fresh.set("Interpolate", interpolate.clone());
    }
    if let Ok(mask) = dict.get(b"SMask") {
        let id = mask.as_reference().map_err(|_| refuse())?;
        let copy = opaque_mask(doc, id, ctm, rects)?;
        fresh.set("SMask", copy);
        replaced.push(id);
    }
    if let Ok(alternates) = dict.get(b"Alternates") {
        if let Ok(id) = alternates.as_reference() {
            replaced.push(id);
        }
        if let Ok((_, Object::Array(items))) = doc.dereference(alternates) {
            for item in items {
                if let Ok(id) = item.as_reference() {
                    replaced.push(id);
                }
                if let Ok((_, Object::Dictionary(alt_dict))) = doc.dereference(item)
                    && let Ok(img_ref) = alt_dict.get(b"Image")
                    && let Ok(id) = img_ref.as_reference()
                {
                    replaced.push(id);
                }
            }
        }
    }
    replaced.push(original);
    Ok(doc.add_object(flate(fresh, &pixels)?))
}

/// The soft mask with the covered samples forced opaque, so its own shape
/// cannot outline what was removed. Only plain 8-bit gray masks are read.
fn opaque_mask(
    doc: &mut Document,
    id: ObjectId,
    ctm: Matrix,
    rects: &[(f64, f64, f64, f64)],
) -> Result<ObjectId, String> {
    let refuse = || REFUSE_IMAGE.to_owned();
    let stream = doc
        .get_object(id)
        .and_then(Object::as_stream)
        .map_err(|_| refuse())?;
    let dict = &stream.dict;
    let size = |key: &[u8]| dict.get(key).and_then(Object::as_i64).ok();
    let (Some(width), Some(height)) = (size(b"Width"), size(b"Height")) else {
        return Err(refuse());
    };
    let plain = size(b"BitsPerComponent") == Some(8)
        && dict.get(b"ColorSpace").and_then(Object::as_name).ok() == Some(b"DeviceGray".as_slice())
        && !dict.has(b"Matte")
        && !dict.has(b"Decode")
        && !dict.has(b"DecodeParms");
    if !plain {
        return Err(refuse());
    }
    let mut samples = if dict.has(b"Filter") {
        stream.decompressed_content().map_err(|_| refuse())?
    } else {
        stream.content.clone()
    };
    let (width, height) = (
        u32::try_from(width).map_err(|_| refuse())?,
        u32::try_from(height).map_err(|_| refuse())?,
    );
    let w = width as usize;
    if samples.len() != w * height as usize {
        return Err(refuse());
    }
    for &rect in rects {
        let (x0, y0, x1, y1) = covered_pixels(ctm, rect, width, height).ok_or_else(refuse)?;
        for y in y0..y1 {
            let row = y as usize * w;
            samples[row + x0 as usize..row + x1 as usize].fill(255);
        }
    }
    let fresh = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(width),
        "Height" => i64::from(height),
        "ColorSpace" => "DeviceGray",
        "BitsPerComponent" => 8,
    };
    Ok(doc.add_object(flate(fresh, &samples)?))
}

/// Keys that carry text about the page rather than on it.
const DOCUMENT_TEXT_KEYS: [&[u8]; 8] = [
    b"Metadata",
    b"ActualText",
    b"Alt",
    b"E",
    b"PieceInfo",
    b"Thumb",
    b"StructParent",
    b"StructParents",
];

fn strip_keys(object: &mut Object, depth: u8) {
    if depth > 32 {
        return;
    }
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        Object::Array(items) => {
            for item in items {
                strip_keys(item, depth + 1);
            }
            return;
        }
        _ => return,
    };
    for key in DOCUMENT_TEXT_KEYS {
        dict.remove(key);
    }
    for (_, value) in dict.iter_mut() {
        strip_keys(value, depth + 1);
    }
}

/// Drop every place a document repeats page text outside the page: the
/// properties dictionary, XMP, bookmarks, the structure tree and the
/// replacement or alternate text of marked content. Removed outright,
/// because matching removed words against them would miss split glyphs.
fn strip_document_text(doc: &mut Document) -> Result<(), String> {
    let fail = || "Cannot clean the redacted PDF · nothing was written".to_owned();
    doc.trailer.remove(b"Info");
    let root = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| fail())?;
    let catalog = doc.get_dictionary_mut(root).map_err(|_| fail())?;
    for key in [
        b"Outlines".as_slice(),
        b"StructTreeRoot",
        b"MarkInfo",
        b"PageMode",
    ] {
        catalog.remove(key);
    }
    for object in doc.objects.values_mut() {
        strip_keys(object, 0);
    }
    // Inline marked-content properties live inside content streams.
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for page in pages {
        if let Some(data) = stripped_content(&doc.get_page_content(page))? {
            let stream = doc.add_object(Stream::new(Dictionary::new(), data));
            doc.get_dictionary_mut(page)
                .map_err(|_| fail())?
                .set("Contents", stream);
        }
    }
    let forms: Vec<ObjectId> = doc
        .objects
        .keys()
        .copied()
        .filter(|&id| subtype(doc, id) == Some(b"Form"))
        .collect();
    for id in forms {
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        let body = decode_form_stream(stream)?;
        if let Some(data) = stripped_content(&body)?
            && let Ok(stream) = doc.get_object_mut(id).and_then(Object::as_stream_mut)
        {
            stream.set_plain_content(data);
        }
    }
    Ok(())
}

/// The content without `ActualText`, `Alt` and `E` in its marked-content
/// properties, or `None` when it had none.
fn stripped_content(body: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let fail = || "Cannot read the page content · nothing was written".to_owned();
    let mentions = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    if !(mentions(b"BDC") || mentions(b"DP")) {
        return Ok(None);
    }
    let mut content = Content::decode(body).map_err(|_| fail())?;
    let mut changed = false;
    for op in &mut content.operations {
        if !matches!(op.operator.as_str(), "BDC" | "DP") {
            continue;
        }
        for operand in &mut op.operands {
            if let Object::Dictionary(dict) = operand {
                for key in [b"ActualText".as_slice(), b"Alt", b"E"] {
                    changed |= dict.remove(key).is_some();
                }
            }
        }
    }
    if changed {
        encode_content(&content).map(Some)
    } else {
        Ok(None)
    }
}

fn resolve_dict<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    doc.dereference(object).ok()?.1.as_dict().ok()
}

/// A page's effective resources: its own, else the nearest ancestor's.
fn inherited_resources(doc: &Document, page: ObjectId) -> Dictionary {
    let mut node = doc.get_dictionary(page).ok();
    for _ in 0..64 {
        let Some(dict) = node else { break };
        if let Some(found) = dict
            .get(b"Resources")
            .ok()
            .and_then(|r| resolve_dict(doc, r))
        {
            return found.clone();
        }
        node = dict.get(b"Parent").ok().and_then(|p| resolve_dict(doc, p));
    }
    Dictionary::new()
}

/// `resources` with its XObjects cut down to the ones `content` draws,
/// recursing into drawn forms. A form without resources of its own borrows
/// the caller's, so the names it draws are kept here too.
fn prune(
    doc: &mut Document,
    resources: &Dictionary,
    content: &[u8],
    visited: &mut HashSet<ObjectId>,
) -> Result<Dictionary, String> {
    let fail = || "Cannot read the page content · nothing was written".to_owned();
    let mut out = resources.clone();
    let Some(xobjects) = resources
        .get(b"XObject")
        .ok()
        .and_then(|x| resolve_dict(doc, x))
        .cloned()
    else {
        return Ok(out);
    };
    let mut kept = Dictionary::new();
    let mut queue = drawn_names(content).ok_or_else(fail)?;
    while let Some(name) = queue.pop() {
        if kept.has(&name) {
            continue;
        }
        let Ok(object) = xobjects.get(&name) else {
            continue;
        };
        kept.set(name, object.clone());
        let Ok(id) = object.as_reference() else {
            continue;
        };
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form".as_slice()) {
            continue;
        }
        let body = decode_form_stream(stream)?;
        let own = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|r| resolve_dict(doc, r))
            .cloned();
        match own {
            None => queue.extend(drawn_names(&body).ok_or_else(fail)?),
            Some(own) if visited.insert(id) => {
                let pruned = prune(doc, &own, &body, visited)?;
                if let Ok(stream) = doc.get_object_mut(id).and_then(Object::as_stream_mut) {
                    stream.dict.set("Resources", pruned);
                }
            }
            Some(_) => {}
        }
    }
    out.set("XObject", kept);
    Ok(out)
}

/// The XObject names a content stream draws with `Do`.
fn drawn_names(content: &[u8]) -> Option<Vec<Vec<u8>>> {
    Some(
        Content::decode(content)
            .ok()?
            .operations
            .iter()
            .filter(|op| op.operator == "Do")
            .filter_map(|op| op.operands.first()?.as_name().ok().map(<[u8]>::to_vec))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_validation_refuses_degenerate_and_non_finite_rects() {
        assert!(RedactionMark::new((0.1, 0.1, 0.2, 0.2)).is_some());
        // A click is not a redaction.
        assert!(RedactionMark::new((0.1, 0.1, 0.0, 0.2)).is_none());
        assert!(RedactionMark::new((0.1, 0.1, 0.2, 0.0)).is_none());
        // Below the minimum extent on either axis.
        assert!(RedactionMark::new((0.1, 0.1, MIN_REDACTION_EXTENT / 2., 0.2)).is_none());
        assert!(RedactionMark::new((0.1, 0.1, 0.2, MIN_REDACTION_EXTENT / 2.)).is_none());
        // Non-finite input refuses outright.
        assert!(RedactionMark::new((0.1, f64::NAN, 0.2, 0.2)).is_none());
        assert!(RedactionMark::new((f64::INFINITY, 0.1, 0.2, 0.2)).is_none());
    }

    #[test]
    fn mark_validation_clamps_off_page_drags_into_the_page() {
        // A drag past the right/bottom edges clamps to the page bounds.
        let mark = RedactionMark::new((0.9, 0.9, 0.5, 0.5)).expect("clamped");
        let (x, y, w, h) = mark.rect;
        assert!((x - 0.9).abs() < 1e-9 && (y - 0.9).abs() < 1e-9);
        assert!((w - 0.1).abs() < 1e-9 && (h - 0.1).abs() < 1e-9);
        // Negative origins clamp to the page's top left, keeping the size.
        let mark = RedactionMark::new((-0.2, -0.3, 0.5, 0.5)).expect("clamped");
        assert_eq!(mark.rect, (0., 0., 0.5, 0.5));
        // The clamped rect never leaves the page.
        let (x, y, w, h) = mark.rect;
        assert!(x >= 0. && y >= 0. && x + w <= 1. && y + h <= 1.);
    }

    #[test]
    fn mark_hit_tests_with_tolerance() {
        let mark = RedactionMark::new((0.2, 0.2, 0.3, 0.3)).expect("valid");
        assert!(mark.hit((0.35, 0.35), 0.01));
        assert!(mark.hit((0.19, 0.35), 0.02), "tolerance reaches outside");
        assert!(!mark.hit((0.1, 0.1), 0.01));
    }

    #[test]
    fn object_intersection_is_partial_and_padded() {
        let redactions = [(0.2, 0.2, 0.3, 0.3)];
        // Convert to points on a 612×792 page for the overlap arithmetic.
        let page_w = 612.;
        let page_h = 792.;
        let to_points = |&(x, y, w, h): &(f64, f64, f64, f64)| {
            (
                x * page_w,
                (1. - y - h) * page_h,
                (x + w) * page_w,
                (1. - y) * page_h,
            )
        };
        let rects = [to_points(&redactions[0])];
        // Fully inside.
        let inside = (200., 450., 250., 500.);
        assert!(object_intersects_redactions(inside, &rects, 0.));
        // Reaching a fraction of a point past the redaction's left edge
        // (x = 122.4) counts as overlap (any touch scrubs whole).
        let edge = (0., 450., 123., 500.);
        assert!(object_intersects_redactions(edge, &rects, 0.));
        // Just short of the left edge — outside unpadded, inside a 4pt pad.
        let near = (0., 450., 120., 500.);
        assert!(!object_intersects_redactions(near, &rects, 0.));
        assert!(
            object_intersects_redactions(near, &rects, 4.),
            "pad reaches"
        );
        // Far away never intersects, however large the pad.
        let far = (0., 0., 50., 50.);
        assert!(!object_intersects_redactions(far, &rects, 4.));
        // Non-finite object bounds are skipped, never matched.
        assert!(!object_intersects_redactions(
            (f64::NAN, 0., 1., 1.),
            &rects,
            4.
        ));
    }

    #[test]
    fn confirmation_summary_counts_regions_and_non_empty_pages() {
        assert_eq!(confirmation_summary(&[]), (0, 0));
        assert_eq!(confirmation_summary(&[0, 0]), (0, 0));
        assert_eq!(confirmation_summary(&[2, 0, 3]), (5, 2));
    }

    #[test]
    fn mark_points_in_maps_through_page_rotation() {
        // An unrotated 612×792 page: the top-left-origin rect maps to
        // PDF points with the Y flip and no movement.
        let visible = (0., 0., 612., 792.);
        let mark = RedactionMark::new((0.1, 0.2, 0.3, 0.4)).expect("valid");
        let (l, b, r, t) = mark.points_in(visible, 0).expect("maps");
        assert!((l - 61.2).abs() < 1e-3);
        assert!((r - 244.8).abs() < 1e-3);
        assert!(
            (t - 792. * 0.8).abs() < 1e-3,
            "the 20%-down top edge lands at 80% of the height"
        );
        assert!(
            (b - 792. * 0.4).abs() < 1e-3,
            "the 60%-down bottom edge lands at 40% of the height"
        );
        // A 180°-rotated page flips the x axis only in point space (the y
        // flip is already baked into the normalized space).
        let (l, b, r, t) = mark.points_in(visible, 2).expect("maps");
        assert!(l < r && b < t);
        assert!((r - 612. * 0.9).abs() < 1e-3, "x mirrors");
        assert!((t - 792. * 0.6).abs() < 1e-3, "y unrotates");
        assert!((b - 792. * 0.2).abs() < 1e-3);
    }

    #[test]
    fn pruning_drops_undrawn_xobjects_shared_across_the_page_tree() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let form = |doc: &mut Document, body: &str| {
            doc.add_object(Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form" },
                body.as_bytes().to_vec(),
            ))
        };
        let used = form(&mut doc, "BT (keptbody) Tj ET");
        let unused = form(&mut doc, "BT (removedbody) Tj ET");
        let thumb = doc.add_object(Stream::new(dictionary! {}, b"thumbpixels".to_vec()));
        let content = doc.add_object(Stream::new(dictionary! {}, b"/A Do".to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content, "Thumb" => thumb,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "A" => used, "B" => unused },
                },
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let pruned = finish_redaction(&bytes, &[]).unwrap();
        let has = |needle: &str| pruned.windows(needle.len()).any(|w| w == needle.as_bytes());
        assert!(has("keptbody"));
        assert!(!has("removedbody"), "the undrawn form is gone");
        assert!(!has("thumbpixels"), "the thumbnail is gone");
    }

    /// The pixel window follows the image's placement matrix: scale,
    /// quarter turns and flips, rounded outward.
    #[test]
    fn covered_pixels_follow_the_image_matrix() {
        let rect = (0., 0., 25., 10.);
        // Upright 100×100 placement of a 10×10 image: bottom-left corner
        // is the last rows; 2.5 columns round out to 3.
        let upright = [100., 0., 0., 100., 0., 0.];
        assert_eq!(covered_pixels(upright, rect, 10, 10), Some((0, 9, 3, 10)));
        // Flipped vertically: the same page corner is the first rows.
        let flipped = [100., 0., 0., -100., 0., 100.];
        assert_eq!(covered_pixels(flipped, rect, 10, 10), Some((0, 0, 3, 1)));
        // Turned 90° counter-clockwise: image +x runs up the page.
        let turned = [0., 100., -100., 0., 100., 0.];
        assert_eq!(covered_pixels(turned, rect, 10, 10), Some((0, 0, 1, 3)));
        assert_eq!(covered_pixels([0.; 6], rect, 10, 10), None);
    }

    #[test]
    fn text_line_marks_grow_to_the_minimum_instead_of_vanishing() {
        let mark = RedactionMark::from_text_line((0.5, 0.999, 0.001, 0.001)).expect("kept");
        let (x, y, w, h) = mark.rect;
        assert!(x <= 0.5 && x + w >= 0.501);
        assert!(y <= 0.999 && y + h >= 0.999);
    }

    #[test]
    fn filtered_form_decompression_failure_fails_closed() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let bad_form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "Filter" => "FlateDecode",
            },
            b"not-valid-zlib-bytes".to_vec(),
        ));
        let content = doc.add_object(Stream::new(dictionary! {}, b"/F Do".to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content,
            "Resources" => dictionary! {
                "XObject" => dictionary! { "F" => bad_form },
            },
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let err =
            finish_redaction(&bytes, &[]).expect_err("corrupt filtered form must fail closed");
        assert_eq!(err, REFUSE_IMAGE);

        let scrub = PageScrub {
            page: 0,
            rects: vec![(0., 0., 10., 10.)],
            images: Vec::new(),
        };
        let err = finish_redaction(&bytes, &[scrub])
            .expect_err("form_draws_image must refuse corrupt filtered form");
        assert_eq!(err, REFUSE_IMAGE);
    }

    #[test]
    fn strip_document_text_removes_e_key() {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content,
            "E" => Object::string_literal("expanded-secret"),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let out = finish_redaction(&bytes, &[]).expect("redacted");
        assert!(
            !out.windows(b"expanded-secret".len())
                .any(|w| w == b"expanded-secret"),
            "E expansion text must be stripped"
        );
    }

    #[test]
    fn alternates_direct_array_tracks_indirect_image_refs() {
        let mut doc = Document::with_version("1.5");
        let alt_img = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![128],
        ));
        let original = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "Alternates" => vec![Object::Dictionary(dictionary! {
                    "Image" => alt_img,
                })],
            },
            vec![200],
        ));
        let image = DecodedImage {
            width: 1,
            height: 1,
            gray: true,
            pixels: vec![200],
        };
        let mut replaced = Vec::new();
        let _copy = blacked_copy(
            &mut doc,
            original,
            &image,
            [10., 0., 0., 10., 0., 0.],
            &[(0., 0., 10., 10.)],
            &mut replaced,
        )
        .expect("blacked_copy");
        assert!(replaced.contains(&original));
        assert!(
            replaced.contains(&alt_img),
            "indirect /Image inside direct /Alternates array must be tracked"
        );
    }
}
