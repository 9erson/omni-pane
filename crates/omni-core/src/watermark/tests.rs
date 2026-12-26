use super::*;
use crate::convert::OptionValue;

const BASE: [u8; 4] = [10, 20, 30, 255];

fn canvas() -> RgbaImage {
    RgbaImage::from_pixel(100, 80, Rgba(BASE))
}

fn logo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logo.png");
    RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 255]))
        .save(&path)
        .unwrap();
    (dir, path)
}

fn spec(path: &Path, placement: Placement) -> WatermarkSpec {
    WatermarkSpec {
        mark: Mark::Image {
            path: path.to_path_buf(),
            scale: 0.1,
        },
        placement,
        opacity: 1.0,
        rotation_deg: 0.0,
        margin_px: Some(5),
    }
}

/// Bounding box of every pixel the mark touched.
fn touched(image: &RgbaImage) -> (u32, u32, u32, u32) {
    let hits: Vec<(u32, u32)> = image
        .enumerate_pixels()
        .filter(|(_, _, p)| p.0 != BASE)
        .map(|(x, y, _)| (x, y))
        .collect();
    (
        hits.iter().map(|h| h.0).min().unwrap(),
        hits.iter().map(|h| h.1).min().unwrap(),
        hits.iter().map(|h| h.0).max().unwrap() + 1,
        hits.iter().map(|h| h.1).max().unwrap() + 1,
    )
}

#[test]
fn every_anchor_lands_at_its_margin() {
    let (_dir, path) = logo();
    let xs = [5, 45, 85];
    let ys = [5, 35, 65];
    for (index, anchor) in Anchor::ALL.into_iter().enumerate() {
        let mut image = canvas();
        apply(&mut image, &spec(&path, Placement::Anchor(anchor))).unwrap();
        let (x, y) = (xs[index % 3], ys[index / 3]);
        assert_eq!(touched(&image), (x, y, x + 10, y + 10), "{anchor:?}");
        assert_eq!(image.get_pixel(x + 5, y + 5).0, [255, 0, 0, 255]);
    }
}

#[test]
fn opacity_blends_over_the_source() {
    let (_dir, path) = logo();
    let mut mark = spec(&path, Placement::Anchor(Anchor::Center));
    mark.opacity = 0.5;
    let mut image = canvas();
    apply(&mut image, &mark).unwrap();
    let [r, g, b, a] = image.get_pixel(50, 40).0;
    assert!(r.abs_diff(133) <= 1 && g.abs_diff(10) <= 1 && b.abs_diff(15) <= 1);
    assert_eq!(a, 255);
}

#[test]
fn a_transparent_canvas_takes_the_mark_alpha() {
    let (_dir, path) = logo();
    let mut mark = spec(&path, Placement::Anchor(Anchor::TopLeft));
    mark.opacity = 0.5;
    let mut image = RgbaImage::new(100, 80);
    apply(&mut image, &mark).unwrap();
    assert!(image.get_pixel(8, 8).0[3].abs_diff(128) <= 1);
    assert_eq!(image.get_pixel(50, 40).0[3], 0);
}

#[test]
fn tiling_repeats_across_the_image_in_staggered_rows() {
    let (_dir, path) = logo();
    let mut image = canvas();
    apply(&mut image, &spec(&path, Placement::Tile { spacing: 10 })).unwrap();
    // Row one starts at y = 5, row two at y = 25, shifted by half a step.
    for (x, y) in [(2, 7), (22, 7), (82, 7), (12, 27), (92, 27), (2, 47)] {
        assert_eq!(image.get_pixel(x, y).0, [255, 0, 0, 255], "{x},{y}");
    }
    assert_eq!(image.get_pixel(12, 7).0, BASE);
    assert_eq!(image.get_pixel(2, 27).0, BASE);
}

#[test]
fn rotation_grows_the_footprint() {
    let (_dir, path) = logo();
    let mut mark = spec(&path, Placement::Anchor(Anchor::Center));
    mark.rotation_deg = 45.0;
    let mut image = canvas();
    apply(&mut image, &mark).unwrap();
    let (x0, y0, x1, y1) = touched(&image);
    assert!(x1 - x0 >= 14 && y1 - y0 >= 14, "{:?}", (x0, y0, x1, y1));
    assert_eq!(image.get_pixel(50, 40).0, [255, 0, 0, 255]);
}

#[cfg(target_os = "macos")]
#[test]
fn text_is_drawn_in_its_color_where_anchored() {
    let mut image = RgbaImage::from_pixel(400, 200, Rgba(BASE));
    let mark = WatermarkSpec {
        mark: Mark::Text {
            content: "HHHH".into(),
            font_size: Some(40),
            color: [0, 255, 0],
        },
        placement: Placement::Anchor(Anchor::BottomRight),
        opacity: 1.0,
        rotation_deg: 0.0,
        margin_px: Some(4),
    };
    apply(&mut image, &mark).unwrap();
    let (x0, y0, x1, y1) = touched(&image);
    assert!(x0 > 200 && y0 > 100 && x1 <= 396 && y1 <= 196);
    assert!(image.pixels().any(|p| p.0 == [0, 255, 0, 255]));
}

#[test]
fn empty_text_and_a_missing_logo_are_refused() {
    let mut values = OptionValues::new();
    assert_eq!(spec_from_values(&values), None);
    values.insert("wm_type".into(), OptionValue::Choice("text".into()));
    assert_eq!(bounds_errors(&values).unwrap().key, "wm_text");
    values.insert("wm_type".into(), OptionValue::Choice("image".into()));
    assert_eq!(bounds_errors(&values).unwrap().key, "wm_logo");
    let mut image = canvas();
    assert!(apply(&mut image, &spec_from_values(&values).unwrap()).is_err());
}

#[test]
fn every_watermarkable_format_gets_a_marked_copy_and_keeps_its_original() {
    use crate::convert::{
        BatchRequest, BatchSource, FormatId, OperationKind, OutputPolicy, plan_batch,
    };
    let dir = tempfile::tempdir().unwrap();
    let (_logo_dir, logo) = logo();
    let mut formats = vec![
        ("a.png", FormatId::Png),
        ("a.jpg", FormatId::Jpeg),
        ("a.webp", FormatId::WebP),
        ("a.tiff", FormatId::Tiff),
    ];
    if cfg!(target_os = "macos") {
        formats.push(("a.heic", FormatId::Heic));
    }
    let base = dir.path().join("base.png");
    RgbaImage::from_pixel(100, 80, Rgba([0, 0, 255, 255]))
        .save(&base)
        .unwrap();
    let mut values = OptionValues::new();
    values.insert("wm_type".into(), OptionValue::Choice("image".into()));
    values.insert(
        "wm_logo".into(),
        OptionValue::Text(logo.display().to_string()),
    );
    values.insert("wm_logo_width".into(), OptionValue::Int(20));
    values.insert("wm_position".into(), OptionValue::Choice("center".into()));
    values.insert("wm_opacity".into(), OptionValue::Int(100));
    let mut sources = Vec::new();
    for (name, format) in &formats {
        let path = dir.path().join(name);
        crate::convert::exec::execute_image(&base, &path, *format, &Default::default()).unwrap();
        sources.push(BatchSource::probe(&path));
    }
    let request = BatchRequest {
        operation: OperationKind::Watermark,
        target: None,
        values,
        output: OutputPolicy::Sibling,
    };
    let plan = plan_batch(&sources, &request, &Default::default());
    assert_eq!(plan.runnable(), formats.len());
    for (item, (_, format)) in plan.items.iter().zip(&formats) {
        let crate::convert::ItemPlan::Run { wanted, values, .. } = &item.plan else {
            panic!("skipped");
        };
        let original = std::fs::read(&item.source).unwrap();
        crate::convert::exec::execute_image(&item.source, wanted, *format, values).unwrap();
        let [r, _, b, _] = load(wanted).unwrap().get_pixel(50, 40).0;
        assert!(r > 200 && b < 60, "{format:?}: {r} {b}");
        assert_eq!(std::fs::read(&item.source).unwrap(), original);
    }
}

#[test]
fn a_misnamed_oversized_image_is_refused_by_the_pixel_cap() {
    let dir = tempfile::tempdir().unwrap();
    // A PNG header declaring 10000x10000, under a JPEG name.
    let path = dir.path().join("huge.jpg");
    let mut ihdr = Vec::new();
    ihdr.extend(10_000u32.to_be_bytes());
    ihdr.extend(10_000u32.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(crate::image_container::png_chunk(b"IHDR", &ihdr));
    bytes.extend(crate::image_container::png_chunk(b"IDAT", &[]));
    bytes.extend(crate::image_container::png_chunk(b"IEND", &[]));
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(load(&path).unwrap_err(), crate::image_encode::TOO_LARGE);
}

#[cfg(target_os = "macos")]
#[test]
fn an_icns_only_the_system_decodes_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("icon.icns");
    let mut png = std::io::Cursor::new(Vec::new());
    RgbaImage::from_pixel(128, 128, Rgba([9, 9, 9, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let mut bytes = b"icns".to_vec();
    bytes.extend((png.len() as u32 + 16).to_be_bytes());
    bytes.extend(b"ic07");
    bytes.extend((png.len() as u32 + 8).to_be_bytes());
    bytes.extend(png);
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(load(&path).unwrap().dimensions(), (128, 128));
}
