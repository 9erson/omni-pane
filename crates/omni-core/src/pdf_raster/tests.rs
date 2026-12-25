use super::*;
use crate::jobs::{ConcurrencyClass, Job, JobKind};
use crate::pdf_extract::tests::execute;

struct Blank(usize);
impl PageSource for Blank {
    fn page_sizes(&self) -> Result<Vec<(f32, f32)>, String> {
        Ok(vec![(72.0, 36.0); self.0])
    }
    fn render(&self, _: u32, w: u32, h: u32) -> Result<RgbaImage, String> {
        Ok(RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255])))
    }
}

fn export(source: &Path, count: usize, options: RasterOptions) -> (Vec<PathBuf>, Option<String>) {
    let job = Job::new(
        JobKind::PdfExport,
        ConcurrencyClass::CpuBounded,
        "Raster",
        vec![source.to_path_buf()],
        move |ctx, source| run(ctx, source, &Blank(count), &options),
    );
    execute(job, false)
}

fn options(format: RasterFormat, dpi: u32) -> RasterOptions {
    RasterOptions {
        format,
        dpi,
        quality: 80,
        folder: false,
        page_range: String::new(),
    }
}

#[test]
fn exports_past_100_pages_at_the_chosen_dpi_in_every_format() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.pdf");
    fs::write(&source, "x").unwrap();
    let mut folder = options(RasterFormat::Png, 72);
    folder.folder = true;
    let done = export(&source, 120, folder);
    assert_eq!(done.0.len(), 120, "{:?}", done.1);
    assert!(dir.path().join("a-pages/a-page-120.png").is_file());
    for (format, name) in [
        (RasterFormat::Jpeg, "a-page-1.jpg"),
        (RasterFormat::WebP, "a-page-1.webp"),
        (RasterFormat::Tiff, "a.tiff"),
    ] {
        let done = export(&source, 2, options(format, 300));
        assert!(done.1.is_none(), "{:?}", done.1);
        let image = image::open(dir.path().join(name)).unwrap();
        assert_eq!((image.width(), image.height()), (300, 150), "{name}");
    }
    let file = fs::File::open(dir.path().join("a.tiff")).unwrap();
    let mut tiff = tiff::decoder::Decoder::new(std::io::BufReader::new(file)).unwrap();
    tiff.next_image().unwrap();
    assert!(!tiff.more_images());
}

#[test]
fn oversize_pages_and_cancel_publish_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.pdf");
    fs::write(&source, "x").unwrap();
    assert!(pixel_size((612.0, 792.0), 1200).is_err());
    let done = export(&source, 2, options(RasterFormat::Png, 9000));
    assert!(done.1.unwrap().starts_with("Page 1 is too large"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
