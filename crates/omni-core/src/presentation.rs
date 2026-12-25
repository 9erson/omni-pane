//! GPUI-free maths behind the presentation tools (#462): the 100% scale
//! definition, the viewer canvas colour, slideshow stepping and slide
//! placement, and the loupe's sampling rectangle.

use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::Path;

/// Resolution assumed for an image that records none.
pub const DEFAULT_DPI: f64 = 72.0;
/// Screen points per inch assumed when the display reports no physical size.
pub const DEFAULT_SCREEN_PPI: f64 = 72.0;

/// What "100%" means.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ScaleDefinition {
    /// One image pixel covers one screen pixel.
    #[default]
    Pixel,
    /// An image is as large on screen as on its printout.
    Print,
}

impl ScaleDefinition {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pixel => "1 image pixel = 1 screen pixel",
            Self::Print => "Size on screen = size on printout",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Pixel => Self::Print,
            Self::Print => Self::Pixel,
        }
    }
}

/// The display a viewer is drawn on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayMetrics {
    /// Device pixels per logical point.
    pub backing_scale: f64,
    /// Logical points per physical inch.
    pub points_per_inch: f64,
}

impl Default for DisplayMetrics {
    fn default() -> Self {
        Self {
            backing_scale: 1.0,
            points_per_inch: DEFAULT_SCREEN_PPI,
        }
    }
}

fn positive(value: f64, fallback: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

/// Logical points one image pixel covers at 100%. `dpi` is the image's
/// recorded resolution, used by the printout definition.
pub fn image_points_per_pixel(
    definition: ScaleDefinition,
    display: DisplayMetrics,
    dpi: Option<f64>,
) -> f64 {
    match definition {
        ScaleDefinition::Pixel => 1.0 / positive(display.backing_scale, 1.0),
        ScaleDefinition::Print => {
            positive(display.points_per_inch, DEFAULT_SCREEN_PPI)
                / positive(dpi.unwrap_or(DEFAULT_DPI), DEFAULT_DPI)
        }
    }
}

/// Logical points one PDF point (1/72 in) covers at 100%. Pages are vector,
/// so the pixel definition leaves them at one point per point.
pub fn pdf_points_per_point(definition: ScaleDefinition, display: DisplayMetrics) -> f64 {
    match definition {
        ScaleDefinition::Pixel => 1.0,
        ScaleDefinition::Print => {
            positive(display.points_per_inch, DEFAULT_SCREEN_PPI) / DEFAULT_DPI
        }
    }
}

/// Logical points per physical inch of the display `display_id`, which is
/// `point_width` logical points wide.
#[cfg(target_os = "macos")]
pub fn screen_points_per_inch(display_id: u32, point_width: f64) -> Option<f64> {
    let millimetres = objc2_core_graphics::CGDisplayScreenSize(display_id).width;
    let ppi = point_width / (millimetres / 25.4);
    // Projectors and virtual displays report nonsense; refuse it.
    (millimetres > 0.0 && (50.0..=400.0).contains(&ppi)).then_some(ppi)
}

#[cfg(not(target_os = "macos"))]
pub fn screen_points_per_inch(_: u32, _: f64) -> Option<f64> {
    None
}

/// Header bytes read while looking for a recorded resolution.
const DPI_HEAD_BYTES: u64 = 256 * 1024;

/// The resolution `path` records: EXIF/TIFF tags first, then PNG `pHYs`,
/// JPEG JFIF density or the JPEG 2000 resolution box (which macOS ignores,
/// #628). `None` when it records none.
pub fn image_dpi(path: &Path) -> Option<f64> {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(DPI_HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    dpi_from_bytes(&head)
}

pub fn dpi_from_bytes(bytes: &[u8]) -> Option<f64> {
    exif_dpi(bytes)
        .or_else(|| png_dpi(bytes))
        .or_else(|| jfif_dpi(bytes))
        .or_else(|| jp2_dpi(bytes))
        .filter(|dpi| (1.0..=10_000.0).contains(dpi))
}

fn exif_dpi(bytes: &[u8]) -> Option<f64> {
    use exif::{In, Tag, Value};
    let exif = exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .ok()?;
    let x = match &exif.get_field(Tag::XResolution, In::PRIMARY)?.value {
        Value::Rational(values) => values.first()?.to_f64(),
        _ => return None,
    };
    match exif
        .get_field(Tag::ResolutionUnit, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
    {
        Some(3) => Some(x * 2.54),
        // 2 is inches, the TIFF default.
        Some(2) | None => Some(x),
        _ => None,
    }
}

fn png_dpi(bytes: &[u8]) -> Option<f64> {
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    loop {
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let kind = rest.get(4..8)?;
        if kind == b"IDAT" {
            return None;
        }
        if kind == b"pHYs" {
            let data = rest.get(8..17)?;
            let per_metre = u32::from_be_bytes(data[..4].try_into().ok()?);
            return (data[8] == 1).then(|| (f64::from(per_metre) * 0.0254).round());
        }
        rest = rest.get(length.checked_add(12)?..)?;
    }
}

fn jfif_dpi(bytes: &[u8]) -> Option<f64> {
    if bytes.get(..4)? != [0xFF, 0xD8, 0xFF, 0xE0] || bytes.get(6..11)? != b"JFIF\0" {
        return None;
    }
    let density = f64::from(u16::from_be_bytes(bytes.get(14..16)?.try_into().ok()?));
    match bytes.get(13)? {
        1 => Some(density),
        2 => Some(density * 2.54),
        _ => None,
    }
}

/// The `jp2h` / `res ` box: the display resolution `resd`, else the capture
/// resolution `resc`. Each is `numerator / denominator * 10^exponent` pixels
/// per metre, vertical first.
fn jp2_dpi(bytes: &[u8]) -> Option<f64> {
    /// The payload of the first `name` box in `bytes`.
    fn find<'a>(mut bytes: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
        loop {
            let header = bytes.get(..8)?;
            let length = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
            if length < 8 {
                return None;
            }
            if &header[4..] == name {
                return bytes.get(8..length);
            }
            bytes = bytes.get(length..)?;
        }
    }
    if !bytes.starts_with(b"\0\0\0\x0cjP  ") {
        return None;
    }
    let res = find(find(bytes, b"jp2h")?, b"res ")?;
    let value = find(res, b"resd")
        .or_else(|| find(res, b"resc"))?
        .get(..10)?;
    let part = |i: usize| f64::from(u16::from_be_bytes([value[i], value[i + 1]]));
    let per_metre = part(4) / part(6) * 10f64.powi(i32::from(value[9] as i8));
    per_metre.is_finite().then(|| (per_metre * 0.0254).round())
}

/// The Viewer Canvas Background preference: the theme's own surface or a
/// neutral tone. Separate from the transparency backdrop behind alpha.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CanvasBackground {
    #[default]
    System,
    White,
    LightGray,
    DarkGray,
    Black,
}

impl CanvasBackground {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System default",
            Self::White => "White",
            Self::LightGray => "Light gray",
            Self::DarkGray => "Dark gray",
            Self::Black => "Black",
        }
    }

    /// `0xRRGGBB`, or `None` for the theme's own surface.
    pub fn rgb(self) -> Option<u32> {
        match self {
            Self::System => None,
            Self::White => Some(0xffffff),
            Self::LightGray => Some(0xd6d3d1),
            Self::DarkGray => Some(0x44403c),
            Self::Black => Some(0x000000),
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::System => Self::White,
            Self::White => Self::LightGray,
            Self::LightGray => Self::DarkGray,
            Self::DarkGray => Self::Black,
            Self::Black => Self::System,
        }
    }
}

/// A place in the slideshow: which item (tab or file) and which of its pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlidePosition {
    pub item: usize,
    pub page: usize,
}

/// Page of an item entered backwards before its page count is known; clamp
/// with [`SlidePosition::clamped`] once it is.
pub const LAST_PAGE: usize = usize::MAX;

impl SlidePosition {
    /// The following slide: the next page, else the first page of the next
    /// item, wrapping.
    pub fn next(self, items: usize, pages: usize) -> Self {
        if self.page.saturating_add(1) < pages {
            Self {
                page: self.page + 1,
                ..self
            }
        } else {
            Self {
                item: (self.item + 1) % items.max(1),
                page: 0,
            }
        }
    }

    /// The preceding slide, entering an earlier item on its last page.
    /// `pages_of` answers `None` for an item not loaded yet.
    pub fn previous(self, items: usize, pages_of: impl Fn(usize) -> Option<usize>) -> Self {
        if self.page > 0 {
            return Self {
                page: self.page - 1,
                ..self
            };
        }
        let items = items.max(1);
        let item = (self.item + items - 1) % items;
        Self {
            item,
            page: pages_of(item).map_or(LAST_PAGE, |pages| pages.saturating_sub(1)),
        }
    }

    pub fn clamped(self, pages: usize) -> Self {
        Self {
            page: self.page.min(pages.saturating_sub(1)),
            ..self
        }
    }
}

/// How a slide is sized on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlideSize {
    /// As large as the screen allows, aspect preserved.
    #[default]
    Fit,
    /// 100% under the scale definition; overflow is panned.
    Actual,
}

impl SlideSize {
    pub fn toggled(self) -> Self {
        match self {
            Self::Fit => Self::Actual,
            Self::Actual => Self::Fit,
        }
    }
}

/// `(x, y, width, height)` of a slide of `natural` points in `view`. `pan`
/// moves an overflowing slide and never reveals space past its edges.
pub fn slide_rect(
    natural: (f64, f64),
    view: (f64, f64),
    size: SlideSize,
    pan: (f64, f64),
) -> (f64, f64, f64, f64) {
    let (nw, nh) = (positive(natural.0, 1.0), positive(natural.1, 1.0));
    let (vw, vh) = (positive(view.0, 1.0), positive(view.1, 1.0));
    let scale = match size {
        SlideSize::Fit => (vw / nw).min(vh / nh),
        SlideSize::Actual => 1.0,
    };
    let (w, h) = (nw * scale, nh * scale);
    let place = |extent: f64, available: f64, pan: f64| {
        let slack = ((extent - available) / 2.0).max(0.0);
        (available - extent) / 2.0 + pan.clamp(-slack, slack)
    };
    (place(w, vw, pan.0), place(h, vh, pan.1), w, h)
}

/// Side of the square loupe lens, in points.
pub const LOUPE_SIZE: f64 = 220.0;
/// How much the lens enlarges what is on screen.
pub const LOUPE_MAGNIFICATION: f64 = 3.0;

/// What the lens shows: a source-pixel rectangle and where inside the lens
/// (in points) it lands. Near an edge the rest of the lens stays empty.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeSample {
    pub source: (u32, u32, u32, u32),
    pub dest: (f64, f64, f64, f64),
}

/// Sample around `cursor`, a fraction of the content's width and height.
/// `displayed` is the content's on-screen size and `source` the sampled
/// raster's pixel size, which may be far larger.
pub fn loupe_sample(
    cursor: (f64, f64),
    displayed: (f64, f64),
    source: (u32, u32),
) -> Option<LoupeSample> {
    if !(0.0..=1.0).contains(&cursor.0) || !(0.0..=1.0).contains(&cursor.1) {
        return None;
    }
    let axis = |at: f64, displayed: f64, source: u32| -> Option<(u32, u32, f64, f64)> {
        if !(displayed > 0.0 && source > 0) {
            return None;
        }
        let per_point = f64::from(source) / displayed;
        // Source pixels spanned by the whole lens.
        let span = LOUPE_SIZE / LOUPE_MAGNIFICATION * per_point;
        let start = at * f64::from(source) - span / 2.0;
        let first = start.floor().max(0.0);
        let last = (start + span).ceil().min(f64::from(source));
        if last <= first {
            return None;
        }
        let points = LOUPE_SIZE / span;
        Some((
            first as u32,
            (last - first) as u32,
            (first - start) * points,
            (last - first) * points,
        ))
    };
    let (x, width, dx, dw) = axis(cursor.0, displayed.0, source.0)?;
    let (y, height, dy, dh) = axis(cursor.1, displayed.1, source.1)?;
    Some(LoupeSample {
        source: (x, y, width, height),
        dest: (dx, dy, dw, dh),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETINA: DisplayMetrics = DisplayMetrics {
        backing_scale: 2.0,
        points_per_inch: 110.0,
    };

    #[test]
    fn pixel_scale_maps_one_image_pixel_to_one_screen_pixel() {
        assert_eq!(
            image_points_per_pixel(ScaleDefinition::Pixel, RETINA, Some(300.0)),
            0.5
        );
        assert_eq!(pdf_points_per_point(ScaleDefinition::Pixel, RETINA), 1.0);
    }

    #[test]
    fn print_scale_matches_the_printed_size() {
        // 600 px at 300 dpi prints 2 in wide: 220 points on a 110 ppi screen.
        let unit = image_points_per_pixel(ScaleDefinition::Print, RETINA, Some(300.0));
        assert!((600.0 * unit - 220.0).abs() < 1e-9);
        // A file without a resolution prints at 72 dpi.
        let unit = image_points_per_pixel(ScaleDefinition::Print, RETINA, None);
        assert!((72.0 * unit - 110.0).abs() < 1e-9);
        // US Letter is 612 points, 8.5 in.
        let unit = pdf_points_per_point(ScaleDefinition::Print, RETINA);
        assert!((612.0 * unit - 935.0).abs() < 1e-9);
    }

    #[test]
    fn dpi_is_read_from_png_and_jpeg_headers() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(2, 2)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        assert_eq!(dpi_from_bytes(&png), None);
        let tagged = crate::image_edit::png_set_dpi(&png, 300).unwrap();
        assert_eq!(dpi_from_bytes(&tagged), Some(300.0));

        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 2)
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let tagged = crate::image_edit::jpeg_set_dpi(&jpeg.into_inner(), 144).unwrap();
        assert_eq!(dpi_from_bytes(&tagged), Some(144.0));
    }

    #[test]
    fn slides_step_through_pages_then_items_and_wrap() {
        let at = |item, page| SlidePosition { item, page };
        assert_eq!(at(0, 0).next(2, 3), at(0, 1));
        assert_eq!(at(0, 2).next(2, 3), at(1, 0));
        assert_eq!(at(1, 0).next(2, 1), at(0, 0));
        assert_eq!(at(1, 0).previous(2, |_| Some(3)), at(0, 2));
        assert_eq!(at(0, 0).previous(2, |_| Some(1)), at(1, 0));
        // An unloaded item is entered at its end, clamped once known.
        assert_eq!(at(1, 0).previous(2, |_| None).clamped(5), at(0, 4));
    }

    #[test]
    fn fit_fills_the_screen_and_actual_pans_only_overflow() {
        assert_eq!(
            slide_rect((100.0, 50.0), (400.0, 400.0), SlideSize::Fit, (0.0, 0.0)),
            (0.0, 100.0, 400.0, 200.0)
        );
        assert_eq!(
            slide_rect(
                (100.0, 50.0),
                (400.0, 400.0),
                SlideSize::Actual,
                (90.0, 90.0)
            ),
            (150.0, 175.0, 100.0, 50.0)
        );
        // 800 wide in 400: panning stops at the slide's edge.
        assert_eq!(
            slide_rect(
                (800.0, 200.0),
                (400.0, 400.0),
                SlideSize::Actual,
                (999.0, 0.0)
            ),
            (0.0, 100.0, 800.0, 200.0)
        );
    }

    #[test]
    fn loupe_samples_real_source_pixels_and_clips_at_edges() {
        // A 4400 px wide raster shown 440 points wide: the lens covers
        // 220/3 points, which is 733.3 source pixels.
        let sample = loupe_sample((0.5, 0.5), (440.0, 440.0), (4400, 4400)).unwrap();
        assert_eq!(sample.source, (1833, 1833, 734, 734));
        // At the left edge half the lens is empty.
        let sample = loupe_sample((0.0, 0.5), (440.0, 440.0), (4400, 4400)).unwrap();
        assert_eq!((sample.source.0, sample.source.2), (0, 367));
        assert!((sample.dest.0 - 110.0).abs() < 1e-9);
        assert_eq!(loupe_sample((1.2, 0.5), (440.0, 440.0), (10, 10)), None);
    }
}
