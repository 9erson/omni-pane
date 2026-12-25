//! PDF pages to PNG, JPEG, WebP or multi-page TIFF at a chosen DPI (#587).
//! The caller supplies the renderer; pages are drawn and encoded one at a time
//! into a stage, and published only once all of them exist.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use image::RgbaImage;

use crate::convert::{OptionValue, OptionValues};
use crate::jobs::{Collision, JobContext, JobItemOutcome, JobStage, publish_no_clobber};

/// Longest side and total pixels of one rendered page.
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 16_777_216;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterFormat {
    Png,
    Jpeg,
    WebP,
    Tiff,
}

impl RasterFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
            Self::Tiff => "tiff",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterOptions {
    pub format: RasterFormat,
    pub dpi: u32,
    pub quality: u8,
    /// Write into a new `<stem>-pages/` folder.
    pub folder: bool,
    /// Blank is every page.
    pub page_range: String,
}

impl RasterOptions {
    pub fn from_values(format: RasterFormat, values: &OptionValues) -> Self {
        let int = |key| values.get(key).and_then(OptionValue::as_int);
        let dpi = match values.get("dpi").and_then(OptionValue::as_choice) {
            Some("custom") => int("custom_dpi").unwrap_or(144),
            Some(preset) => preset.parse().unwrap_or(144),
            None => 144,
        };
        Self {
            format,
            dpi: dpi.clamp(18, 1200) as u32,
            quality: int("quality").unwrap_or(90).clamp(50, 100) as u8,
            folder: values.get("folder").and_then(OptionValue::as_bool) == Some(true),
            page_range: values
                .get("page_range")
                .and_then(OptionValue::as_text)
                .unwrap_or_default()
                .to_owned(),
        }
    }
}

/// The pages of one open document.
pub trait PageSource {
    /// Every page's size in points.
    fn page_sizes(&self) -> Result<Vec<(f32, f32)>, String>;
    fn render(&self, page: u32, width: u32, height: u32) -> Result<RgbaImage, String>;
}

/// Zero-based pages of `range`; blank is all of them.
pub fn selected_pages(range: &str, total: usize) -> Result<Vec<u32>, String> {
    if range.trim().is_empty() {
        Ok((0..total as u32).collect())
    } else {
        crate::pdf_export::page_indices_within(range, total, total)
    }
}

/// Pixel size of a page at `dpi`, refused beyond the per-page safety cap.
pub fn pixel_size(points: (f32, f32), dpi: u32) -> Result<(u32, u32), String> {
    let side = |v: f32| (f64::from(v) * f64::from(dpi) / 72.0).round().max(1.0) as u64;
    let (w, h) = (side(points.0), side(points.1));
    if w > u64::from(MAX_SIDE) || h > u64::from(MAX_SIDE) || w * h > MAX_PIXELS {
        return Err(format!("is too large at {dpi} DPI; choose a lower DPI"));
    }
    Ok((w as u32, h as u32))
}

fn encode(image: RgbaImage, options: &RasterOptions, path: &Path) -> Result<(), String> {
    let mut out = BufWriter::new(fs::File::create(path).map_err(|e| e.to_string())?);
    let image = image::DynamicImage::ImageRgba8(image);
    match options.format {
        RasterFormat::Png => {
            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
            image
                .write_with_encoder(PngEncoder::new_with_quality(
                    &mut out,
                    CompressionType::Default,
                    FilterType::Up,
                ))
                .map_err(|e| e.to_string())?
        }
        RasterFormat::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, options.quality)
                .encode_image(&image.into_rgb8())
                .map_err(|e| e.to_string())?
        }
        RasterFormat::WebP => {
            let rgb = image.into_rgb8();
            let data = webp::Encoder::from_rgb(&rgb, rgb.width(), rgb.height())
                .encode_simple(false, f32::from(options.quality))
                .map_err(|_| "Cannot encode WebP".to_owned())?;
            std::io::Write::write_all(&mut out, &data).map_err(|e| e.to_string())?;
        }
        RasterFormat::Tiff => return Err("TIFF pages share one file".into()),
    }
    std::io::Write::flush(&mut out).map_err(|e| e.to_string())
}

type Tiff = tiff::encoder::TiffEncoder<BufWriter<fs::File>>;

fn add_tiff_page(tiff: &mut Tiff, image: RgbaImage, dpi: u32) -> Result<(), String> {
    use tiff::encoder::{Rational, colortype::RGB8};
    let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
    let mut page = tiff
        .new_image::<RGB8>(rgb.width(), rgb.height())
        .map_err(|e| e.to_string())?;
    page.resolution(tiff::tags::ResolutionUnit::Inch, Rational { n: dpi, d: 1 });
    page.write_data(&rgb).map_err(|e| e.to_string())
}

/// Render the selected pages of `source` and publish them without replacing
/// anything. A cancelled or failed run publishes nothing.
pub fn run(
    ctx: &JobContext,
    source: &Path,
    pages: &dyn PageSource,
    options: &RasterOptions,
) -> Result<(), String> {
    let sizes = pages.page_sizes()?;
    let selected = selected_pages(&options.page_range, sizes.len())?;
    if selected.is_empty() {
        return Err("The PDF has no pages".into());
    }
    // Every page is checked before the first is drawn.
    let pixels = selected
        .iter()
        .map(|&page| {
            pixel_size(sizes[page as usize], options.dpi)
                .map_err(|e| format!("Page {} {e}", page + 1))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let stem = source
        .file_stem()
        .ok_or("Missing file name")?
        .to_string_lossy()
        .into_owned();
    let ext = options.format.extension();
    let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
    let inner = stage.path().join("out");
    fs::create_dir(&inner).map_err(|e| e.to_string())?;
    let mut tiff = if options.format == RasterFormat::Tiff {
        let file =
            fs::File::create(inner.join(format!("{stem}.tiff"))).map_err(|e| e.to_string())?;
        Some(
            Tiff::new(BufWriter::new(file))
                .map_err(|e| e.to_string())?
                .with_compression(tiff::encoder::Compression::Deflate(Default::default())),
        )
    } else {
        None
    };
    let mut names: Vec<PathBuf> = Vec::new();
    for (done, (&page, &(w, h))) in selected.iter().zip(&pixels).enumerate() {
        ctx.check()?;
        ctx.step(format!("Page {} of {}", done + 1, selected.len()));
        ctx.fraction(done as f32 / selected.len() as f32);
        let image = pages.render(page, w, h)?;
        match &mut tiff {
            Some(tiff) => add_tiff_page(tiff, image, options.dpi)?,
            None => {
                let name = format!("{stem}-page-{}.{ext}", page + 1);
                encode(image, options, &inner.join(&name))?;
                names.push(name.into());
            }
        }
    }
    if tiff.take().is_some() {
        names.push(format!("{stem}.tiff").into());
    }
    ctx.check()?;
    let record = |output: PathBuf| {
        ctx.record(JobItemOutcome::Written {
            source: source.to_path_buf(),
            bytes: fs::metadata(&output).map_or(0, |m| m.len()),
            output,
        })
    };
    if options.folder && options.format != RasterFormat::Tiff {
        let folder = crate::pdf_split::publish_folder(
            &inner,
            &source.with_file_name(format!("{stem}-pages")),
        )?;
        names.iter().for_each(|name| record(folder.join(name)));
    } else {
        // Not `ctx.publish`: a late cancel would leave only some pages.
        for name in &names {
            let output = publish_no_clobber(
                &inner.join(name),
                &source.with_file_name(name),
                Collision::NumberFrom(1),
            )
            .map_err(|e| e.to_string())?;
            record(output);
        }
    }
    ctx.completion_message(format!(
        "Exported {} pages at {} DPI",
        selected.len(),
        options.dpi
    ));
    Ok(())
}

#[cfg(test)]
mod tests;
