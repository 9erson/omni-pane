use super::*;
use image::{ImageFormat, Rgba};
use std::io::Cursor;

fn setup(area: Area, scale: u32, format: ExportFormat) -> CaptureSetup {
    CaptureSetup {
        format,
        quality: 80,
        area,
        scale,
        window: (100, 50),
    }
}

#[test]
fn the_form_picks_format_area_scale_and_window() {
    let values: OptionValues = [("area", "full"), ("scale", "1"), ("window", "mobile")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), OptionValue::Choice(v.into())))
        .collect();
    let chosen = CaptureSetup::from_values(FormatId::WebP, &values);
    assert_eq!(chosen.format, ExportFormat::WebP);
    assert_eq!(
        (chosen.area, chosen.scale, chosen.window),
        (Area::FullPage, 1, (390, 844))
    );
    let default = CaptureSetup::from_values(FormatId::Png, &OptionValues::new());
    assert_eq!(
        (default.area, default.scale, default.window),
        (Area::Viewport, 2, (1440, 900))
    );
}

#[test]
fn a_viewport_shot_is_the_window_at_the_scale() {
    let plan = plan(
        (100.0, 900.0),
        (100.0, 50.0),
        &setup(Area::Viewport, 2, ExportFormat::Png),
    )
    .unwrap();
    assert_eq!((plan.width, plan.height), (200, 100));
    assert!(plan.xs.is_empty() && plan.ys.is_empty());
}

#[test]
fn a_full_page_is_covered_and_ends_at_its_end() {
    let plan = plan(
        (100.0, 120.0),
        (100.0, 50.0),
        &setup(Area::FullPage, 1, ExportFormat::Png),
    )
    .unwrap();
    assert_eq!((plan.width, plan.height), (100, 120));
    assert_eq!(plan.xs, [0.0]);
    assert_eq!(plan.ys, [0.0, 50.0, 70.0]);
}

#[test]
fn an_oversized_page_is_refused_by_the_cap_and_the_format() {
    let full = setup(Area::FullPage, 2, ExportFormat::Png);
    // 2000 × 25000 px is exactly the cap; one row more is over it.
    assert!(plan((1000.0, 12_500.0), (1000.0, 500.0), &full).is_ok());
    let error = plan((1000.0, 12_501.0), (1000.0, 500.0), &full).unwrap_err();
    assert!(error.contains("50-megapixel"), "{error}");
    let webp = setup(Area::FullPage, 1, ExportFormat::WebP);
    let error = plan((100.0, 16_384.0), (100.0, 50.0), &webp).unwrap_err();
    assert!(error.contains("WebP"), "{error}");
}

fn tile(x: f64, y: f64, size: u32, shade: u8) -> Tile {
    let mut bytes = Vec::new();
    RgbaImage::from_pixel(size, size, Rgba([shade, 0, 0, 255]))
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Tiff)
        .unwrap();
    Tile {
        x,
        y,
        width: 10.0,
        height: 10.0,
        bytes,
    }
}

#[test]
fn shots_are_resized_to_the_scale_and_pasted_in_place() {
    let plan = Plan {
        width: 10,
        height: 15,
        xs: vec![0.0],
        ys: vec![0.0, 5.0],
    };
    // Shot at twice the asked density.
    let out = compose(
        &plan,
        1,
        vec![tile(0.0, 0.0, 20, 10), tile(0.0, 5.0, 20, 200)],
    )
    .unwrap();
    assert_eq!(out.dimensions(), (10, 15));
    assert_eq!(out.get_pixel(0, 4).0[0], 10);
    assert_eq!(out.get_pixel(9, 14).0[0], 200);
}

#[cfg(target_os = "macos")]
#[test]
fn every_target_encodes_to_its_own_format() {
    for option in targets(false) {
        let setup = CaptureSetup::from_values(option.target, &OptionValues::new());
        let bytes = encode(RgbaImage::from_pixel(8, 8, Rgba([9, 9, 9, 255])), &setup)
            .unwrap_or_else(|e| panic!("{}: {e}", option.route_id));
        let guessed = image::guess_format(&bytes).unwrap();
        let expected = match option.target {
            FormatId::Jpeg => ImageFormat::Jpeg,
            FormatId::WebP => ImageFormat::WebP,
            _ => ImageFormat::Png,
        };
        assert_eq!(guessed, expected);
    }
}
