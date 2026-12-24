use std::path::Path;
use std::sync::Mutex;

use image::{Rgba, RgbaImage};

use super::*;
use crate::convert::{FormatId, OptionValue, OptionValues, exec};

fn size(mode: FitMode, source: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    fit_plan(source, target, mode).unwrap().canvas
}

#[test]
fn fit_modes_give_exact_output_sizes_for_landscape_and_portrait() {
    let pad = FitMode::Pad { color: [0, 0, 0] };
    for (source, max) in [((400, 200), (100, 50)), ((200, 400), (50, 100))] {
        assert_eq!(size(FitMode::Max, source, (100, 100)), max);
        for mode in [FitMode::Crop, FitMode::Scale, pad] {
            assert_eq!(size(mode, source, (100, 100)), (100, 100));
        }
    }
    // Max never enlarges; Pad and Crop fill the box.
    assert_eq!(size(FitMode::Max, (40, 20), (100, 100)), (40, 20));
    let padded = fit_plan((40, 20), (100, 100), pad).unwrap();
    assert_eq!((padded.scaled, padded.offset), ((100, 50), (0, 25)));
    // Crop takes the centred source window of the box's aspect ratio.
    let crop = fit_plan((400, 200), (100, 100), FitMode::Crop).unwrap();
    assert_eq!(crop.window, (100, 0, 200, 200));
    // An extreme aspect ratio never needs an oversized intermediate.
    let thin = fit_plan((10_000, 1), (100, 100), FitMode::Crop).unwrap();
    assert_eq!(thin.scaled, (100, 100));
}

#[test]
fn fit_refuses_empty_and_oversized_boxes() {
    assert!(fit_plan((10, 10), (0, 10), FitMode::Scale).is_err());
    assert!(fit_plan((10, 10), (10_000, 10_000), FitMode::Scale).is_err());
    // 50 MP exactly is allowed.
    assert!(fit_plan((10, 10), (10_000, 5_000), FitMode::Scale).is_ok());
}

#[test]
fn pad_writes_the_bar_colour_and_keeps_source_transparency() {
    let source = RgbaImage::from_fn(4, 2, |x, _| {
        if x < 2 {
            Rgba([255, 0, 0, 255])
        } else {
            Rgba([0, 0, 0, 0])
        }
    });
    let out = apply_fit(source, (4, 4), FitMode::Pad { color: [0, 0, 255] }).unwrap();
    assert_eq!(out.dimensions(), (4, 4));
    assert_eq!(out.get_pixel(0, 0).0, [0, 0, 255, 255]);
    assert_eq!(out.get_pixel(3, 3).0, [0, 0, 255, 255]);
    assert_eq!(out.get_pixel(0, 1).0, [255, 0, 0, 255]);
    assert_eq!(out.get_pixel(3, 1).0, [0, 0, 0, 0]);
}

#[derive(Default)]
struct Fake(Mutex<Vec<(EncodeOptions, (u32, u32), [u8; 4])>>);

impl ImageEncoder for Fake {
    fn encode(&self, pixels: RgbaImage, options: &EncodeOptions) -> Result<Vec<u8>, String> {
        let first = pixels.get_pixel(0, 0).0;
        self.0
            .lock()
            .unwrap()
            .push((*options, pixels.dimensions(), first));
        Ok(b"encoded".to_vec())
    }
}

fn clear_png(path: &Path) {
    RgbaImage::new(8, 4)
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

#[test]
fn chosen_options_reach_the_injected_encoder() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.png");
    clear_png(&source);
    let fake = Fake::default();
    let mut values = OptionValues::new();
    values.insert("quality".into(), OptionValue::Int(40));
    values.insert("progressive".into(), OptionValue::Bool(true));
    values.insert("dpi".into(), OptionValue::Int(300));
    values.insert("color_space".into(), OptionValue::Choice("p3".into()));
    values.insert("matte".into(), OptionValue::ColorHex("#102030".into()));
    values.insert("fit".into(), OptionValue::Choice("scale".into()));
    values.insert(
        "fit_size".into(),
        OptionValue::Dimensions {
            width: 6,
            height: 6,
            lock_aspect: false,
        },
    );
    let out = dir.path().join("a.jpg");
    exec::execute_image_with(&source, &out, FormatId::Jpeg, &values, Some(&fake)).unwrap();

    assert_eq!(std::fs::read(&out).unwrap(), b"encoded");
    let (options, dimensions, pixel) = fake.0.lock().unwrap()[0];
    assert_eq!(dimensions, (6, 6));
    assert_eq!(pixel, [0x10, 0x20, 0x30, 255]);
    assert_eq!(options.quality, 40);
    assert!(options.progressive);
    assert_eq!(options.dpi, Some(300));
    assert_eq!(options.color_space, ColorSpace::DisplayP3);
}

#[test]
fn native_only_targets_say_what_they_need_without_an_encoder() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.png");
    clear_png(&source);
    let out = dir.path().join("a.heic");
    let error = exec::execute_image_with(&source, &out, FormatId::Heic, &OptionValues::new(), None)
        .unwrap_err();
    assert!(error.contains("ImageIO"), "{error}");
    assert!(!out.exists());
}
