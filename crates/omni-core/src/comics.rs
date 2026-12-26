//! `.cbz` (ZIP) and `.cbr` (RAR) comic archives (#635): an ordered page list,
//! page-at-a-time reads that never extract to disk, and PDF or PNG export.
//! The source archive is only ever read.

use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, bail, ensure};
use image::DynamicImage;

use crate::pager::archive::{is_rar, is_zip, rar_error, rar_split, safe};

pub const MAX_PAGES: usize = 2_000;
const MAX_ENTRIES: usize = 4_000;
pub const MAX_PAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_PIXELS: u64 = 64_000_000;
/// Pages a PDF export keeps in memory at once.
const MAX_PDF_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComicKind {
    Zip,
    Rar,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comic {
    /// Chosen by content: a `.cbr` that is really a ZIP reads fine.
    pub kind: ComicKind,
    /// Image members in reading order.
    pub pages: Vec<String>,
}

/// `CBZ` or `CBR` for a comic extension whose bytes are a ZIP or RAR.
pub fn comic_label(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    let label = if ext.eq_ignore_ascii_case("cbz") {
        "CBZ"
    } else if ext.eq_ignore_ascii_case("cbr") {
        "CBR"
    } else {
        return None;
    };
    sniff(path).ok().map(|_| label)
}

fn sniff(path: &Path) -> Result<ComicKind> {
    let mut head = Vec::new();
    File::open(path)?.take(64).read_to_end(&mut head)?;
    if is_zip(&head) {
        Ok(ComicKind::Zip)
    } else if is_rar(&head) {
        ensure!(!rar_split(&head), "Split comic archives are not supported");
        Ok(ComicKind::Rar)
    } else {
        bail!("Not a ZIP or RAR comic archive")
    }
}

fn is_page(name: &str) -> bool {
    let leaf = name.rsplit('/').next().unwrap_or(name);
    !leaf.starts_with('.')
        && !name.starts_with("__MACOSX/")
        && leaf.rsplit_once('.').is_some_and(|(_, ext)| {
            ["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

/// Digit runs compare as numbers, so `p2` comes before `p10`.
fn natural_key(name: &str) -> Vec<(String, u128)> {
    let mut key = Vec::new();
    let mut chars = name.chars().peekable();
    while chars.peek().is_some() {
        let mut text = String::new();
        while let Some(c) = chars.next_if(|c| !c.is_ascii_digit()) {
            text.extend(c.to_lowercase());
        }
        let mut number = 0u128;
        while let Some(c) = chars.next_if(char::is_ascii_digit) {
            number = number
                .saturating_mul(10)
                .saturating_add(u128::from(c as u8 - b'0'));
        }
        key.push((text, number));
    }
    key
}

#[derive(Default)]
struct Listing {
    pages: Vec<String>,
    entries: usize,
    total: u64,
}

impl Listing {
    fn add(&mut self, name: &str, size: u64, readable: bool) -> Result<()> {
        self.entries += 1;
        ensure!(
            self.entries <= MAX_ENTRIES,
            "Over {MAX_ENTRIES} entries in this archive"
        );
        self.total = self.total.saturating_add(size);
        ensure!(
            self.total <= MAX_TOTAL_BYTES,
            "Comic is over 2 GiB unpacked"
        );
        if !readable || !safe(name) || !is_page(name) {
            return Ok(());
        }
        ensure!(size <= MAX_PAGE_BYTES, "A page is over 32 MiB: {name}");
        ensure!(self.pages.len() < MAX_PAGES, "Over {MAX_PAGES} pages");
        self.pages.push(name.to_owned());
        Ok(())
    }
}

fn zip_archive(path: &Path) -> Result<zip::ZipArchive<File>> {
    let mut file = File::open(path)?;
    file.rewind()?;
    Ok(zip::ZipArchive::new(file)?)
}

fn list(path: &Path) -> Result<Comic> {
    let kind = sniff(path)?;
    let mut listing = Listing::default();
    match kind {
        ComicKind::Zip => {
            let mut zip = zip_archive(path)?;
            ensure!(zip.len() <= MAX_ENTRIES, "Over {MAX_ENTRIES} entries");
            for i in 0..zip.len() {
                let entry = zip.by_index_raw(i)?;
                let readable = entry.is_file() && !entry.encrypted();
                listing.add(entry.name(), entry.size(), readable)?;
            }
        }
        ComicKind::Rar => {
            for entry in unrar::Archive::new(path)
                .open_for_listing()
                .map_err(rar_error)?
            {
                let entry = entry.map_err(rar_error)?;
                ensure!(!entry.is_split(), "Split comic archives are not supported");
                let readable = !entry.is_directory() && !entry.is_encrypted();
                listing.add(
                    &entry.filename.to_string_lossy(),
                    entry.unpacked_size,
                    readable,
                )?;
            }
        }
    }
    let mut pages = listing.pages;
    ensure!(!pages.is_empty(), "No readable pages in this comic");
    pages.sort_by_cached_key(|name| natural_key(name));
    pages.dedup();
    Ok(Comic { kind, pages })
}

type Cached = (PathBuf, u64, Option<std::time::SystemTime>, Comic);

/// The page list, remembered while the file is unchanged.
pub fn open(path: &Path) -> Result<Comic> {
    static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());
    let meta = std::fs::metadata(path)?;
    let (len, modified) = (meta.len(), meta.modified().ok());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((.., comic)) = cache
        .iter()
        .find(|c| c.0 == path && c.1 == len && c.2 == modified)
    {
        return Ok(comic.clone());
    }
    let comic = list(path)?;
    cache.retain(|c| c.0 != path);
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((path.to_owned(), len, modified, comic.clone()));
    Ok(comic)
}

/// The bytes of one page, checked to be an image.
pub fn read_page(path: &Path, index: usize) -> Result<Vec<u8>> {
    let comic = open(path)?;
    let name = comic
        .pages
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("No page {}", index + 1))?;
    let bytes = match comic.kind {
        ComicKind::Zip => {
            let mut zip = zip_archive(path)?;
            let entry = zip.by_name(name)?;
            let mut bytes = Vec::new();
            entry.take(MAX_PAGE_BYTES + 1).read_to_end(&mut bytes)?;
            bytes
        }
        ComicKind::Rar => {
            let mut archive = unrar::Archive::new(path)
                .open_for_processing()
                .map_err(rar_error)?;
            loop {
                let Some(cursor) = archive.read_header().map_err(rar_error)? else {
                    bail!("Page disappeared from the archive");
                };
                if cursor.entry().filename.to_string_lossy() == name.as_str() {
                    ensure!(
                        cursor.entry().unpacked_size <= MAX_PAGE_BYTES,
                        "A page is over 32 MiB"
                    );
                    break cursor.read().map_err(rar_error)?.0;
                }
                archive = cursor.skip().map_err(rar_error)?;
            }
        }
    };
    ensure!(
        bytes.len() as u64 <= MAX_PAGE_BYTES,
        "A page is over 32 MiB"
    );
    ensure!(
        image::guess_format(&bytes).is_ok(),
        "Page {} is not an image",
        index + 1
    );
    Ok(bytes)
}

fn dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let (width, height) = reader.into_dimensions()?;
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "A page has too many pixels"
    );
    Ok((width, height))
}

/// Decode one page, shrunk to fit `max_dim` when given.
pub fn decode_page(path: &Path, index: usize, max_dim: Option<u32>) -> Result<DynamicImage> {
    let bytes = read_page(path, index)?;
    dimensions(&bytes)?;
    let image = image::load_from_memory(&bytes)?;
    Ok(match max_dim {
        Some(max) if image.width() > max || image.height() > max => image.thumbnail(max, max),
        _ => image,
    })
}

/// One PDF image object for a page: JPEG bytes pass through untouched,
/// everything else is stored as compressed RGB.
fn pdf_image(bytes: Vec<u8>) -> Result<(u32, u32, lopdf::Stream)> {
    use lopdf::dictionary;
    let (width, height) = dimensions(&bytes)?;
    let jpeg_color = (image::guess_format(&bytes).ok() == Some(image::ImageFormat::Jpeg))
        .then(|| {
            use image::ImageDecoder as _;
            let decoder =
                image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes)).ok()?;
            match decoder.original_color_type() {
                image::ExtendedColorType::L8 => Some("DeviceGray"),
                image::ExtendedColorType::Rgb8 => Some("DeviceRGB"),
                _ => None,
            }
        })
        .flatten();
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(width),
        "Height" => i64::from(height),
        "BitsPerComponent" => 8,
    };
    let stream = if let Some(color) = jpeg_color {
        dict.set("ColorSpace", color);
        dict.set("Filter", "DCTDecode");
        lopdf::Stream::new(dict, bytes).with_compression(false)
    } else {
        // Transparency flattens onto white paper.
        let rgba = image::load_from_memory(&bytes)?.into_rgba8();
        let rgb: Vec<u8> = rgba
            .pixels()
            .flat_map(|p| {
                let a = u32::from(p[3]);
                [0, 1, 2].map(|i| ((u32::from(p[i]) * a + 255 * (255 - a)) / 255) as u8)
            })
            .collect();
        dict.set("ColorSpace", "DeviceRGB");
        let mut stream = lopdf::Stream::new(dict, rgb);
        stream.compress()?;
        stream
    };
    Ok((width, height, stream))
}

/// Every page as one PDF, a page per image at one point per pixel.
pub fn export_pdf(
    path: &Path,
    check: &mut dyn FnMut(usize, usize) -> Result<()>,
) -> Result<Vec<u8>> {
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};
    let count = open(path)?.pages.len();
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids = Vec::with_capacity(count);
    let mut held = 0u64;
    for index in 0..count {
        check(index, count)?;
        let (width, height, image) = pdf_image(read_page(path, index)?)?;
        held += image.content.len() as u64;
        ensure!(held <= MAX_PDF_BYTES, "The PDF would be over 512 MiB");
        let image_id = doc.add_object(image);
        // PDF readers need not accept pages over 14400 points.
        let scale = (14_400.0 / width.max(height) as f32).min(1.0);
        let (w, h) = (width as f32 * scale, height as f32 * scale);
        let content = Content {
            operations: vec![
                Operation::new("q", vec![]),
                Operation::new(
                    "cm",
                    vec![w.into(), 0.into(), 0.into(), h.into(), 0.into(), 0.into()],
                ),
                Operation::new("Do", vec![Object::Name(b"Page".to_vec())]),
                Operation::new("Q", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode()?));
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
            "Contents" => content_id,
            "Resources" => dictionary! { "XObject" => dictionary! { "Page" => image_id } },
        });
        kids.push(Object::Reference(page));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Count" => count as i64,
            "Kids" => kids,
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

fn decode_bytes(bytes: &[u8], index: usize) -> Result<DynamicImage> {
    let format = image::guess_format(bytes)
        .map_err(|_| anyhow::anyhow!("Page {} is not an image", index + 1))?;
    let (width, height) =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), format).into_dimensions()?;
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "A page has too many pixels"
    );
    Ok(image::ImageReader::with_format(std::io::Cursor::new(bytes), format).decode()?)
}

fn write_fast_png(image: &DynamicImage, path: &Path) -> Result<()> {
    let file = File::create(path)?;
    let writer = std::io::BufWriter::with_capacity(256 * 1024, file);
    // NoFilter + Fast compression: skips the row-diff filter pass while keeping
    // PNG 100% lossless, so decoded pixels are identical and encoding is much faster.
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        writer,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    );
    image.write_with_encoder(encoder)?;
    Ok(())
}

/// Write pages as `stem-001.png` beside `folder`'s other files without
/// replacing any. `page` limits the export to one page.
pub fn export_pngs(
    path: &Path,
    folder: &Path,
    stem: &str,
    page: Option<usize>,
    check: &mut dyn FnMut(usize, usize) -> Result<()>,
) -> Result<Vec<PathBuf>> {
    let comic = open(path)?;
    let count = comic.pages.len();
    let width = count.to_string().len().max(3);
    let pages: Vec<usize> = match page {
        Some(p) => vec![p],
        None => (0..count).collect(),
    };
    let total = pages.len();
    let stage = crate::jobs::JobStage::new_in(folder)?;
    let mut written = Vec::with_capacity(total);

    if comic.kind == ComicKind::Zip {
        // Open the ZIP once instead of re-opening and re-parsing the central
        // directory for every page, then decode + PNG-encode in parallel.
        let mut zip = zip_archive(path)?;
        let workers = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(total)
            .max(1);
        let mut done = 0usize;
        for chunk in pages.chunks(workers) {
            let mut batch = Vec::with_capacity(chunk.len());
            for &index in chunk {
                check(done + batch.len(), total)?;
                let name = comic
                    .pages
                    .get(index)
                    .ok_or_else(|| anyhow::anyhow!("No page {}", index + 1))?;
                let entry = zip.by_name(name)?;
                let cap = entry.size().min(4 * 1024 * 1024) as usize;
                let mut bytes = Vec::with_capacity(cap);
                entry.take(MAX_PAGE_BYTES + 1).read_to_end(&mut bytes)?;
                ensure!(
                    bytes.len() as u64 <= MAX_PAGE_BYTES,
                    "A page is over 32 MiB"
                );
                let staged = stage.file(&format!("page-{index}.png"));
                batch.push((index, bytes, staged));
            }

            if batch.len() == 1 {
                let (index, bytes, staged) = batch.pop().unwrap();
                let image = decode_bytes(&bytes, index)?;
                write_fast_png(&image, &staged)?;
                let name = format!("{stem}-{:0width$}.png", index + 1);
                written.push(crate::jobs::publish_no_clobber(
                    &staged,
                    &folder.join(name),
                    crate::jobs::Collision::NumberFrom(1),
                )?);
                done += 1;
            } else {
                let results: Vec<Result<(usize, PathBuf)>> = std::thread::scope(|scope| {
                    let handles: Vec<_> = batch
                        .into_iter()
                        .map(|(index, bytes, staged)| {
                            scope.spawn(move || -> Result<(usize, PathBuf)> {
                                let image = decode_bytes(&bytes, index)?;
                                write_fast_png(&image, &staged)?;
                                Ok((index, staged))
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("PNG export worker panicked"))
                            })
                        })
                        .collect()
                });
                for result in results {
                    let (index, staged) = result?;
                    let name = format!("{stem}-{:0width$}.png", index + 1);
                    written.push(crate::jobs::publish_no_clobber(
                        &staged,
                        &folder.join(name),
                        crate::jobs::Collision::NumberFrom(1),
                    )?);
                    done += 1;
                }
            }
        }
        return Ok(written);
    }

    for (done, index) in pages.into_iter().enumerate() {
        check(done, total)?;
        let name = format!("{stem}-{:0width$}.png", index + 1);
        let staged = stage.file(&format!("page-{index}.png"));
        let image = decode_page(path, index, None)?;
        write_fast_png(&image, &staged)?;
        written.push(crate::jobs::publish_no_clobber(
            &staged,
            &folder.join(name),
            crate::jobs::Collision::NumberFrom(1),
        )?);
    }
    Ok(written)
}

#[cfg(test)]
mod tests;
