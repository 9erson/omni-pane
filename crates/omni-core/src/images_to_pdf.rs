//! Images to PDF (#591): page layout plus one page per image (every page of a
//! multi-page TIFF). JPEGs that need no pixel change are embedded byte for byte
//! as `/DCTDecode` streams; EXIF orientation is applied by the placement
//! matrix. Everything else is stored losslessly as RGB over white paper.

use crate::convert::{OptionValue, OptionValues};
use crate::image_reps::ImageRepSlot;
use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use std::path::Path;

#[cfg(test)]
mod tests;

/// The page dimension limit PDF viewers honor, in points.
const MAX_PAGE_POINTS: f64 = 14_400.0;
/// The most image data one PDF holds.
const MAX_PDF_BYTES: usize = 512 * 1024 * 1024;
/// An SVG is rasterized so its long side has at least this many pixels.
const SVG_PIXELS: u32 = 2400;

/// Extensions [`write`] accepts.
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "tif", "tiff", "bmp", "heic", "heif", "avif", "svg",
];

pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|s| s.eq_ignore_ascii_case(e)))
}

/// Whether a selection offers `Combine Selected Images to PDF…`.
pub fn combinable(paths: &[std::path::PathBuf]) -> bool {
    paths.len() >= 2 && paths.iter().all(|p| is_supported(p) && !p.is_dir())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageSize {
    /// The page is the image, one point per pixel, plus margins.
    #[default]
    Fit,
    Letter,
    A4,
    A3,
    A5,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Margin {
    #[default]
    None,
    Small,
    Medium,
    Large,
}

impl Margin {
    pub fn points(self) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Small => 18.0,
            Self::Medium => 36.0,
            Self::Large => 72.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub page: PageSize,
    pub orientation: Orientation,
    pub margin: Margin,
}

impl Layout {
    pub fn from_values(values: &OptionValues) -> Self {
        let text = |key| match values.get(key) {
            Some(OptionValue::Choice(v)) => v.as_str(),
            _ => "",
        };
        Self {
            page: match text("page_size") {
                "letter" => PageSize::Letter,
                "a4" => PageSize::A4,
                "a3" => PageSize::A3,
                "a5" => PageSize::A5,
                _ => PageSize::Fit,
            },
            orientation: match text("orientation") {
                "portrait" => Orientation::Portrait,
                "landscape" => Orientation::Landscape,
                _ => Orientation::Auto,
            },
            margin: match text("margins") {
                "small" => Margin::Small,
                "medium" => Margin::Medium,
                "large" => Margin::Large,
                _ => Margin::None,
            },
        }
    }

    /// The page for an upright image of `width`×`height` points, and where the
    /// image sits on it.
    pub fn place(&self, width: f64, height: f64) -> Placement {
        let margin = self.margin.points();
        let paper = match self.page {
            PageSize::Fit => None,
            PageSize::Letter => Some(crate::web_pdf::PaperSize::Letter),
            PageSize::A4 => Some(crate::web_pdf::PaperSize::A4),
            PageSize::A3 => Some(crate::web_pdf::PaperSize::A3),
            PageSize::A5 => Some(crate::web_pdf::PaperSize::A5),
        };
        let (mut page_w, mut page_h) = match paper {
            Some(paper) => paper.points(),
            None => {
                let room = MAX_PAGE_POINTS - 2.0 * margin;
                let shrink = (room / width.max(height)).min(1.0);
                (
                    width * shrink + 2.0 * margin,
                    height * shrink + 2.0 * margin,
                )
            }
        };
        let landscape = match self.orientation {
            Orientation::Auto if paper.is_none() => page_w > page_h,
            Orientation::Auto => width > height,
            Orientation::Portrait => false,
            Orientation::Landscape => true,
        };
        if landscape != (page_w > page_h) && page_w != page_h {
            std::mem::swap(&mut page_w, &mut page_h);
        }
        let (box_w, box_h) = (page_w - 2.0 * margin, page_h - 2.0 * margin);
        let scale = (box_w / width).min(box_h / height);
        let (w, h) = (width * scale, height * scale);
        Placement {
            page: (page_w, page_h),
            x: (page_w - w) / 2.0,
            y: (page_h - h) / 2.0,
            width: w,
            height: h,
        }
    }
}

/// Points, origin bottom left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub page: (f64, f64),
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Placement {
    /// The `cm` matrix that draws stored pixels upright in this rectangle, for
    /// an EXIF orientation of 1 to 8.
    pub fn matrix(&self, orientation: u8) -> [f64; 6] {
        let Self {
            x,
            y,
            width: w,
            height: h,
            ..
        } = *self;
        match orientation {
            2 => [-w, 0.0, 0.0, h, x + w, y],
            3 => [-w, 0.0, 0.0, -h, x + w, y + h],
            4 => [w, 0.0, 0.0, -h, x, y + h],
            5 => [0.0, -h, -w, 0.0, x + w, y + h],
            6 => [0.0, -h, w, 0.0, x, y + h],
            7 => [0.0, h, w, 0.0, x, y],
            8 => [0.0, h, -w, 0.0, x + w, y],
            _ => [w, 0.0, 0.0, h, x, y],
        }
    }
}

/// One image object ready to place.
struct Picture {
    stream: Stream,
    profile: Option<Vec<u8>>,
    orientation: u8,
    /// Upright size in points before layout.
    size: (f64, f64),
}

pub(crate) fn image_dictionary(width: u32, height: u32, space: &str) -> lopdf::Dictionary {
    dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(width),
        "Height" => i64::from(height),
        "BitsPerComponent" => 8,
        "ColorSpace" => space,
    }
}

/// The file's own bytes as an image stream, for gray and RGB JPEGs.
fn passthrough(path: &Path) -> Option<Picture> {
    use image::ImageDecoder as _;
    let bytes = std::fs::read(path).ok()?;
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes)).ok()?;
    let (space, components) = match decoder.original_color_type() {
        image::ExtendedColorType::L8 => ("DeviceGray", 1),
        image::ExtendedColorType::Rgb8 => ("DeviceRGB", 3),
        _ => return None,
    };
    let (width, height) = decoder.dimensions();
    // PDF readers ignore a profile inside the JPEG, so it is declared outside.
    let profile = decoder.icc_profile().ok().flatten().filter(|p| {
        p.get(16..20)
            == Some(if components == 1 {
                b"GRAY".as_slice()
            } else {
                b"RGB ".as_slice()
            })
    });
    let orientation = crate::media_transforms::exif_orientation(path);
    let (w, h) = (f64::from(width), f64::from(height));
    // Location and camera data must not travel inside the PDF. Orientation
    // and profile were read above.
    let bytes = crate::media_transforms::strip_jpeg_metadata_lossless(&bytes).ok()?;
    let mut dict = image_dictionary(width, height, space);
    dict.set("Filter", "DCTDecode");
    Some(Picture {
        stream: Stream::new(dict, bytes).with_compression(false),
        profile,
        orientation,
        size: if orientation >= 5 { (h, w) } else { (w, h) },
    })
}

fn raster(pixels: image::RgbaImage, size: (f64, f64)) -> Result<Picture, String> {
    let (width, height) = pixels.dimensions();
    let flat = crate::image_export::flatten(pixels, [255, 255, 255]);
    let raw = flat.as_raw();
    let mut rgb = Vec::with_capacity(raw.len() / 4 * 3);
    for pixel in raw.chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }
    let mut stream = Stream::new(image_dictionary(width, height, "DeviceRGB"), rgb);
    stream.compress().map_err(|e| e.to_string())?;
    Ok(Picture {
        stream,
        profile: None,
        orientation: 1,
        size,
    })
}

fn check_cap(width: u32, height: u32) -> Result<(), String> {
    if crate::media_transforms::exceeds_pixel_cap(width.into(), height.into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    Ok(())
}

/// The slots to read from `path`: every TIFF page, else the one image.
fn slots(path: &Path) -> Result<Vec<Option<ImageRepSlot>>, String> {
    if crate::viewer::detect_image_format(path) != Some("TIFF") {
        return Ok(vec![None]);
    }
    let pages = crate::media_transforms::frame_representations(path, "TIFF");
    let mut slots = Vec::with_capacity(pages.len());
    for page in &pages {
        if let ImageRepSlot::TiffPage {
            total_pages: Some(total),
            ..
        } = page.slot
            && total as usize > pages.len()
        {
            return Err(format!(
                "This TIFF has {total} pages, more than can be read"
            ));
        }
        check_cap(page.width, page.height)?;
        slots.push(Some(page.slot));
    }
    if slots.is_empty() {
        slots.push(None);
    }
    Ok(slots)
}

fn picture(path: &Path, slot: Option<ImageRepSlot>) -> Result<Picture, String> {
    use crate::convert::exec::SvgSize;
    use crate::image_export::source::{FrameRequest, load};
    let format = crate::viewer::detect_image_format(path);
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
    {
        let natural = crate::svg_render::natural_size(path)?;
        let pixels = crate::svg_render::rasterize_rgba(path, SvgSize::AtLeast(SVG_PIXELS))?;
        return raster(pixels, natural);
    }
    if slot.is_none() {
        if let Some((width, height)) = crate::media_transforms::source_dimensions(path) {
            check_cap(width, height)?;
        }
        if format == Some("JPEG")
            && let Some(picture) = passthrough(path)
        {
            return Ok(picture);
        }
    }
    let mut sequence = load(path, &FrameRequest::Still(slot), &Default::default())?;
    let pixels = sequence
        .frames
        .pop()
        .ok_or("The image has no pixels")?
        .pixels;
    let (width, height) = pixels.dimensions();
    check_cap(width, height)?;
    raster(pixels, (width.into(), height.into()))
}

/// Every [`Picture`] of one source, with each source's errors named by its
/// file name (the same messages the sequential path produced).
fn read_pictures(path: &Path) -> Result<Vec<Picture>, String> {
    let named = |e: String| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        format!("{name}: {e}")
    };
    if !is_supported(path) {
        return Err(named("Not a supported image".into()));
    }
    slots(path)
        .map_err(named)?
        .into_iter()
        .map(|slot| picture(path, slot).map_err(named))
        .collect()
}

/// The pictures of every source, in order, decoded on parallel threads. Each
/// worker owns a contiguous chunk of sources, so chunk results concatenate
/// back into the selection order.
fn read_all_pictures<P: AsRef<Path> + Sync>(sources: &[P]) -> Vec<Result<Vec<Picture>, String>> {
    let workers = sources
        .len()
        .min(std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get));
    if workers <= 1 {
        return sources.iter().map(|s| read_pictures(s.as_ref())).collect();
    }
    let chunk = sources.len().div_ceil(workers);
    let chunks: Vec<Vec<Result<Vec<Picture>, String>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = sources
            .chunks(chunk)
            .map(|chunk| {
                scope.spawn(move || chunk.iter().map(|s| read_pictures(s.as_ref())).collect())
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("picture worker panicked"))
            .collect()
    });
    chunks.into_iter().flatten().collect()
}

fn add_page(
    document: &mut Document,
    pages: ObjectId,
    layout: &Layout,
    mut picture: Picture,
) -> Result<ObjectId, String> {
    if let Some(profile) = picture.profile.take() {
        let gray = profile.get(16..20) == Some(b"GRAY");
        let (n, alternate) = if gray {
            (1, "DeviceGray")
        } else {
            (3, "DeviceRGB")
        };
        let mut stream = Stream::new(dictionary! { "N" => n, "Alternate" => alternate }, profile);
        stream.compress().map_err(|e| e.to_string())?;
        let id = document.add_object(stream);
        picture
            .stream
            .dict
            .set("ColorSpace", vec!["ICCBased".into(), Object::Reference(id)]);
    }
    let placement = layout.place(picture.size.0, picture.size.1);
    let matrix = placement
        .matrix(picture.orientation)
        .map(|n| format!("{n:.4}"))
        .join(" ");
    let image = document.add_object(picture.stream);
    let content = format!("q {matrix} cm /Im0 Do Q");
    let content = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let (w, h) = (placement.page.0 as f32, placement.page.1 as f32);
    Ok(document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image } },
        "Contents" => content,
    }))
}

/// One PDF of `sources` in order. `cancelled` is asked before every page of
/// the sequential assembly (decodes run on parallel threads ahead of it, so
/// an in-flight batch finishes decoding before it stops). Page assembly stays
/// in selection order, so object numbering and error order are unchanged.
pub fn write<P: AsRef<Path> + Sync>(
    sources: &[P],
    layout: &Layout,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let mut kids: Vec<Object> = Vec::new();
    let mut held = 0;
    for pictures in read_all_pictures(sources) {
        for picture in pictures? {
            if cancelled() {
                return Err("Cancelled".into());
            }
            held += picture.stream.content.len();
            if held > MAX_PDF_BYTES {
                return Err("The PDF would be over 512 MiB".into());
            }
            kids.push(add_page(&mut document, pages, layout, picture)?.into());
        }
    }
    if kids.is_empty() {
        return Err("No images to combine".into());
    }
    let count = kids.len() as i64;
    document.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into(),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}
