use super::*;
use crate::convert::SourceInfo;
use image::{Rgba, RgbaImage};

fn png(path: &Path, w: u32, h: u32, color: [u8; 4]) {
    RgbaImage::from_pixel(w, h, Rgba(color)).save(path).unwrap();
}

fn options(fit: FitMode, format: ThumbFormat) -> ThumbnailOptions {
    ThumbnailOptions {
        width: 40,
        height: 40,
        fit,
        format,
        ..ThumbnailOptions::default()
    }
}

struct NoEngines;
impl crate::tools::ToolProbe for NoEngines {
    fn locate(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn query(&self, _: crate::tools::ToolId, _: &Path, _: &[&str]) -> Option<String> {
        None
    }
}

fn no_office() -> ToolRegistry {
    ToolRegistry::new(NoEngines)
}

struct FakePdf(u32);
impl PdfPages for FakePdf {
    fn page_count(&self, _: &Path) -> Result<u32, String> {
        Ok(self.0)
    }
    fn render(&self, _: &Path, page: u32, _: u32) -> Result<RgbaImage, String> {
        Ok(RgbaImage::from_pixel(20, 10, Rgba([page as u8, 0, 0, 255])))
    }
}

#[test]
fn pdf_and_video_jobs_run_one_at_a_time() {
    for name in ["a.pdf", "a.mp4"] {
        assert_eq!(
            class_for(&["a.png".into(), name.into()]),
            crate::jobs::ConcurrencyClass::HeavyExclusive,
            "{name}"
        );
    }
    assert_eq!(
        class_for(&["a.png".into()]),
        crate::jobs::ConcurrencyClass::CpuBounded
    );
}

#[test]
fn every_fit_mode_writes_its_dimensions_in_every_format() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("wide.png");
    png(&source, 200, 100, [200, 30, 30, 255]);
    let original = std::fs::read(&source).unwrap();
    for (fit, expected) in [
        (FitMode::Max, (40, 20)),
        (FitMode::Crop, (40, 40)),
        (FitMode::Scale, (40, 40)),
        (FitMode::Pad { color: [0, 0, 0] }, (40, 40)),
    ] {
        for format in [ThumbFormat::Png, ThumbFormat::Jpeg, ThumbFormat::WebP] {
            let out = dir.path().join("out");
            let opts = options(fit, format);
            let bytes = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap();
            std::fs::write(&out, bytes).unwrap();
            let decoded = image::ImageReader::open(&out)
                .unwrap()
                .with_guessed_format()
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                expected,
                "{fit:?} {format:?}"
            );
        }
    }
    assert_eq!(std::fs::read(&source).unwrap(), original);
}

#[test]
fn exif_is_stripped_by_default_and_kept_on_request() {
    use image::{ImageDecoder, ImageEncoder};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tagged.jpg");
    // A minimal little-endian TIFF block: one IFD entry, Orientation = 1.
    let exif = vec![
        b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
    ];
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
    encoder.set_exif_metadata(exif).unwrap();
    encoder
        .write_image(&[9u8; 8 * 8 * 3], 8, 8, image::ExtendedColorType::Rgb8)
        .unwrap();
    std::fs::write(&source, bytes).unwrap();
    let exif_of = |bytes: Vec<u8>| {
        image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap()
            .exif_metadata()
            .unwrap()
    };
    let mut opts = options(FitMode::Max, ThumbFormat::Jpeg);
    assert!(opts.strip_metadata);
    let stripped = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap();
    assert_eq!(exif_of(stripped), None);
    opts.strip_metadata = false;
    let kept = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap();
    assert!(exif_of(kept).is_some());
}

#[test]
fn a_pdf_thumbnail_takes_the_chosen_page_and_refuses_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("doc.pdf");
    std::fs::write(&source, b"%PDF").unwrap();
    let mut opts = options(FitMode::Scale, ThumbFormat::Png);
    opts.page = 3;
    let bytes =
        render_thumbnail(&source, &opts, Some(&FakePdf(5)), &no_office(), &|| false).unwrap();
    assert_eq!(
        image::load_from_memory(&bytes).unwrap().to_rgba8()[(0, 0)][0],
        2
    );
    opts.page = 6;
    let error =
        render_thumbnail(&source, &opts, Some(&FakePdf(5)), &no_office(), &|| false).unwrap_err();
    assert!(error.contains("5 pages"), "{error}");
}

fn sheet(columns: u32, max_tiles: u32) -> ContactSheetOptions {
    ContactSheetOptions {
        columns,
        tile_width: 100,
        tile_height: 80,
        padding: 10,
        labels: false,
        max_tiles,
        ..ContactSheetOptions::default()
    }
}

#[test]
fn the_grid_is_columns_by_rows_with_padding_around_every_tile() {
    let layout = plan_sheet(7, &sheet(3, 100)).unwrap();
    assert_eq!((layout.columns, layout.rows, layout.tiles), (3, 3, 7));
    assert_eq!((layout.width, layout.height), (340, 280));
    assert_eq!(layout.origin(4), (120, 100));
    assert_eq!(layout.notice(), None);
    // Fewer files than columns leaves no empty column.
    assert_eq!(plan_sheet(2, &sheet(5, 100)).unwrap().width, 230);
}

#[test]
fn max_tiles_truncates_with_a_notice() {
    let layout = plan_sheet(30, &sheet(4, 8)).unwrap();
    assert_eq!((layout.tiles, layout.rows), (8, 2));
    assert_eq!(
        layout.notice().unwrap(),
        "Showing 8 of 30: limited to 8 tiles"
    );
}

#[test]
fn the_50_megapixel_cap_drops_rows_and_refuses_an_impossible_row() {
    let mut opts = sheet(4, 500);
    (opts.tile_width, opts.tile_height, opts.padding) = (1000, 1000, 0);
    let layout = plan_sheet(100, &opts).unwrap();
    assert_eq!((layout.rows, layout.tiles), (12, 48));
    assert!(u64::from(layout.width) * u64::from(layout.height) <= 50_000_000);
    assert_eq!(
        layout.notice().unwrap(),
        "Showing 48 of 100: limited to 50 megapixels"
    );
    opts.columns = 20;
    opts.tile_width = 4000;
    assert!(plan_sheet(100, &opts).is_err());
}

#[test]
fn tiles_are_composed_in_order_on_the_background() {
    let opts = sheet(2, 10);
    let layout = plan_sheet(2, &opts).unwrap();
    let tiles = [[255, 0, 0, 255], [0, 255, 0, 255]]
        .map(|c| (RgbaImage::from_pixel(100, 80, Rgba(c)), None));
    let out = compose(&layout, &opts, &tiles).unwrap();
    assert_eq!(out.dimensions(), (230, 100));
    assert_eq!(out[(0, 0)].0, Background::Dark.rgba());
    assert_eq!(out[(15, 15)].0, [255, 0, 0, 255]);
    assert_eq!(out[(125, 15)].0, [0, 255, 0, 255]);
}

#[test]
fn a_multi_page_pdf_expands_and_a_selection_takes_one_tile_each() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("doc.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    let image = dir.path().join("a.png");
    png(&image, 10, 10, [1, 2, 3, 255]);
    let broken = dir.path().join("broken.png");
    std::fs::write(&broken, b"nope").unwrap();

    let pages = build_sheet(
        &[pdf.clone()],
        &sheet(4, 6),
        Some(&FakePdf(9)),
        &no_office(),
        &|| false,
    )
    .unwrap();
    assert_eq!((pages.layout.tiles, pages.layout.requested), (6, 9));
    let again = build_sheet(
        &[pdf.clone()],
        &sheet(4, 6),
        Some(&FakePdf(9)),
        &no_office(),
        &|| false,
    )
    .unwrap();
    assert_eq!(pages.bytes, again.bytes, "deterministic");

    let mixed = build_sheet(
        &[image, pdf, broken],
        &sheet(4, 6),
        Some(&FakePdf(9)),
        &no_office(),
        &|| false,
    )
    .unwrap();
    assert_eq!(mixed.layout.tiles, 2);
    assert_eq!(mixed.failed.len(), 1);
    assert!(mixed.message().contains("1 file could not be read"));
}

#[test]
fn form_values_become_options() {
    let kinds = [MediaKind::Image, MediaKind::Pdf, MediaKind::Video];
    let target = &targets(OperationKind::Thumbnail, &kinds, false)[1];
    assert_eq!(target.target, FormatId::Jpeg);
    let mut values = target.schema.defaults(&SourceInfo::new(FormatId::Png));
    let opts = ThumbnailOptions::from_values(target.target, &values);
    assert_eq!((opts.width, opts.height, opts.page), (400, 300, 1));
    assert!(opts.strip_metadata);
    assert_eq!(opts.timestamp_ms, None);
    values.insert("frame_ms".into(), OptionValue::Int(1500));
    values.insert("fit".into(), OptionValue::Choice("pad".into()));
    let opts = ThumbnailOptions::from_values(target.target, &values);
    assert_eq!(opts.timestamp_ms, Some(1500));
    assert!(matches!(opts.fit, FitMode::Pad { .. }));
    // Page and time rows only appear for sources that have them.
    let image = &targets(OperationKind::Thumbnail, &[MediaKind::Image], false)[0];
    assert!(
        image
            .schema
            .fields
            .iter()
            .all(|f| f.key != "page" && f.key != "frame_ms")
    );
}

#[test]
fn frames_are_sampled_evenly_and_labelled_with_their_time() {
    assert_eq!(sample_times(10_000, 4), [1250, 3750, 6250, 8750]);
    assert_eq!(timestamp_label(75_300), "1:15.3");
}

/// A deck whose authoring app stored a preview picture.
fn deck(path: &Path, preview: Option<[u8; 3]>) {
    let mut jpeg = Vec::new();
    if let Some(color) = preview {
        image::RgbImage::from_pixel(64, 48, image::Rgb(color))
            .write_to(&mut Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
    }
    let mut members: Vec<(&str, &[u8])> = vec![("ppt/presentation.xml", b"<p/>")];
    if preview.is_some() {
        members.push(("docProps/thumbnail.jpeg", &jpeg));
    }
    std::fs::write(path, crate::slides::fixtures::package(&members)).unwrap();
}

#[test]
fn presentations_are_thumbnail_sources_and_a_private_key_is_not() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.pptx", "a.ppsx", "a.odp", "a.ppt"] {
        assert_eq!(
            MediaKind::of(Path::new(name)),
            Some(MediaKind::Presentation),
            "{name}"
        );
    }
    let keynote = dir.path().join("talk.key");
    deck(&keynote, None);
    assert_eq!(MediaKind::of(&keynote), Some(MediaKind::Presentation));
    let pem = dir.path().join("server.key");
    std::fs::write(&pem, "-----BEGIN PRIVATE KEY-----").unwrap();
    assert_eq!(MediaKind::of(&pem), None);
}

#[test]
fn without_libreoffice_the_stored_preview_stands_in_for_slide_one_only() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("talk.pptx");
    deck(&source, Some([200, 10, 10]));
    let original = std::fs::read(&source).unwrap();
    let mut opts = options(FitMode::Crop, ThumbFormat::Png);
    let bytes = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap();
    let out = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(out.dimensions(), (40, 40));
    assert!(out[(20, 20)][0] > 180 && out[(20, 20)][1] < 40);
    opts.page = 2;
    let error = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap_err();
    assert!(error.contains("LibreOffice"), "{error}");
    deck(&source, None);
    opts.page = 1;
    let error = render_thumbnail(&source, &opts, None, &no_office(), &|| false).unwrap_err();
    assert!(error.contains("LibreOffice"), "{error}");
    deck(&source, Some([200, 10, 10]));
    assert_eq!(std::fs::read(&source).unwrap(), original);
    // One deck's sheet needs every slide; a selection takes each preview.
    let error = match build_sheet(
        std::slice::from_ref(&source),
        &sheet(2, 9),
        None,
        &no_office(),
        &|| false,
    ) {
        Ok(_) => panic!("a lone deck needs a renderer"),
        Err(error) => error,
    };
    assert!(error.contains("LibreOffice"), "{error}");
    let both = [source.clone(), source];
    let made = build_sheet(&both, &sheet(2, 9), None, &no_office(), &|| false).unwrap();
    assert_eq!(made.layout.tiles, 2);
}

#[cfg(unix)]
#[test]
fn libreoffice_renders_the_chosen_slide_and_a_sheet_of_all_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("three.pdf");
    std::fs::write(&pdf, crate::slides::fixtures::pdf_of(3)).unwrap();
    let tools = crate::slides::tests::fake_office(&dir, &pdf);
    let source = dir.path().join("talk.pptx");
    deck(&source, Some([200, 10, 10]));
    let mut opts = options(FitMode::Scale, ThumbFormat::Png);
    opts.page = 3;
    let bytes = render_thumbnail(&source, &opts, Some(&FakePdf(3)), &tools, &|| false).unwrap();
    // The fake renderer colours a page by its index.
    assert_eq!(
        image::load_from_memory(&bytes).unwrap().to_rgb8()[(0, 0)][0],
        2
    );
    opts.page = 4;
    let error = render_thumbnail(&source, &opts, Some(&FakePdf(3)), &tools, &|| false).unwrap_err();
    assert!(error.contains("3 slides"), "{error}");
    let made = build_sheet(&[source], &sheet(2, 9), Some(&FakePdf(3)), &tools, &|| {
        false
    })
    .unwrap();
    assert_eq!((made.layout.tiles, made.layout.rows), (3, 2));
}
