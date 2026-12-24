//! #629: PNG optimization, lossy WebP and icon bundles through the execution
//! seam the jobs use.

use super::exec::{SvgSize, execute_image, set_svg_rasterizer};
use super::{
    FormatId, OperationKind, OptionValue, OptionValues, SourceInfo, available_targets_for_source,
};
use crate::image_reps::{parse_icns_representations, parse_ico_representations};
use crate::media_transforms::{MediaPreset, apply_preset, presets_for, size_delta_summary};
use crate::tools::ToolCapabilities;
use std::path::{Path, PathBuf};

/// Smooth gradient with a little noise: compressible, but not trivially.
fn photo(width: u32, height: u32) -> image::RgbaImage {
    image::RgbaImage::from_fn(width, height, |x, y| {
        let noise = (x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)) % 13;
        image::Rgba([
            (x * 255 / width) as u8,
            (y * 255 / height) as u8,
            (100 + noise) as u8,
            255,
        ])
    })
}

fn save(dir: &Path, name: &str, pixels: &image::RgbaImage) -> PathBuf {
    let path = dir.join(name);
    pixels.save(&path).unwrap();
    path
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

fn values(pairs: &[(&str, OptionValue)]) -> OptionValues {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn defaults(source: &Path, operation: OperationKind, target: FormatId) -> OptionValues {
    let info = SourceInfo::from_path_hint(source).unwrap();
    available_targets_for_source(&info, operation, &ToolCapabilities::default())
        .into_iter()
        .find(|t| t.target == target)
        .unwrap_or_else(|| panic!("no {operation:?} route to {target:?}"))
        .schema
        .defaults(&info)
}

#[test]
fn optimizing_a_png_shrinks_it_without_changing_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let pixels = photo(200, 150);
    let source = save(dir.path(), "a.png", &pixels);
    let original = std::fs::read(&source).unwrap();
    let out = dir.path().join("out.png");
    let options = defaults(&source, OperationKind::Optimize, FormatId::Png);
    execute_image(&source, &out, FormatId::Png, &options).unwrap();
    assert!(len(&out) < len(&source));
    assert_eq!(image::open(&out).unwrap().to_rgba8(), pixels);
    assert_eq!(std::fs::read(&source).unwrap(), original);
}

#[test]
fn quantizing_a_png_limits_colors_and_shrinks_further() {
    let dir = tempfile::tempdir().unwrap();
    let source = save(dir.path(), "a.png", &photo(200, 150));
    let mut options = defaults(&source, OperationKind::Optimize, FormatId::Png);
    let lossless = dir.path().join("lossless.png");
    execute_image(&source, &lossless, FormatId::Png, &options).unwrap();
    options.insert("quantize".into(), OptionValue::Bool(true));
    options.insert("colors".into(), OptionValue::Int(32));
    let lossy = dir.path().join("lossy.png");
    execute_image(&source, &lossy, FormatId::Png, &options).unwrap();
    assert!(len(&lossy) < len(&lossless));
    let decoded = image::open(&lossy).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (200, 150));
    let colors: std::collections::HashSet<[u8; 4]> = decoded.pixels().map(|p| p.0).collect();
    assert!(colors.len() <= 32, "{}", colors.len());
}

#[test]
fn lossy_webp_is_smaller_than_lossless() {
    let dir = tempfile::tempdir().unwrap();
    let source = save(dir.path(), "a.webp", &photo(200, 150));
    let lossy = dir.path().join("lossy.webp");
    let options = defaults(&source, OperationKind::Optimize, FormatId::WebP);
    execute_image(&source, &lossy, FormatId::WebP, &options).unwrap();
    let lossless = dir.path().join("lossless.webp");
    let exact = values(&[("lossless", OptionValue::Bool(true))]);
    execute_image(&source, &lossless, FormatId::WebP, &exact).unwrap();
    assert!(len(&lossy) < len(&lossless));
    assert_eq!(image::image_dimensions(&lossy).unwrap(), (200, 150));
    image::open(&lossy).unwrap();
    assert_eq!(image::open(&lossless).unwrap().to_rgba8(), photo(200, 150));
}

#[test]
fn compress_preset_shrinks_webp_and_png() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.webp", "a.png"] {
        let source = save(dir.path(), name, &photo(200, 150));
        let original = std::fs::read(&source).unwrap();
        let presets = presets_for(&crate::media_transforms::MediaSource::StaticRaster {
            format: crate::media_transforms::source_format_for(&source).unwrap(),
        });
        assert!(presets.contains(&MediaPreset::Compress), "{name}");
        let out = dir.path().join(format!("small-{name}"));
        apply_preset(&source, &out, MediaPreset::Compress).unwrap();
        assert!(len(&out) < len(&source), "{name}");
        image::open(&out).unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }
}

#[test]
fn size_delta_is_reported_in_both_directions() {
    assert_eq!(
        size_delta_summary(2000, 1000),
        "2.0 KB → 1.0 KB, 50% smaller"
    );
    assert_eq!(
        size_delta_summary(1000, 1500),
        "1.0 KB → 1.5 KB, 50% larger"
    );
    assert_eq!(size_delta_summary(900, 900), "900 B → 900 B, same size");
}

const ICO_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];
const ICNS_SIZES: [u32; 7] = [16, 32, 64, 128, 256, 512, 1024];

fn sizes(reps: Vec<crate::image_reps::ImageRepresentation>) -> Vec<u32> {
    reps.iter()
        .map(|r| {
            assert_eq!(r.width, r.height);
            r.width
        })
        .collect()
}

#[test]
fn icon_bundles_carry_every_requested_size() {
    let dir = tempfile::tempdir().unwrap();
    let source = save(dir.path(), "wide.png", &photo(120, 60));
    let ico = dir.path().join("a.ico");
    let options = defaults(&source, OperationKind::Convert, FormatId::Ico);
    execute_image(&source, &ico, FormatId::Ico, &options).unwrap();
    let bytes = std::fs::read(&ico).unwrap();
    assert_eq!(sizes(parse_ico_representations(&bytes)), ICO_SIZES);
    // A wide source is letterboxed with transparency, not stretched.
    let largest = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(largest.dimensions(), (256, 256));
    assert_eq!(largest.get_pixel(128, 0)[3], 0);
    assert_eq!(largest.get_pixel(128, 128)[3], 255);

    let icns = dir.path().join("a.icns");
    let options = defaults(&source, OperationKind::Convert, FormatId::Icns);
    execute_image(&source, &icns, FormatId::Icns, &options).unwrap();
    let bytes = std::fs::read(&icns).unwrap();
    assert_eq!(sizes(parse_icns_representations(&bytes)), ICNS_SIZES);
}

#[test]
fn icon_sizes_can_be_chosen_but_not_all_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let source = save(dir.path(), "a.png", &photo(64, 64));
    let mut options = defaults(&source, OperationKind::Convert, FormatId::Ico);
    options.insert("size_48".into(), OptionValue::Bool(false));
    let ico = dir.path().join("a.ico");
    execute_image(&source, &ico, FormatId::Ico, &options).unwrap();
    let reps = parse_ico_representations(&std::fs::read(&ico).unwrap());
    assert_eq!(sizes(reps), [16, 32, 64, 128, 256]);
    for size in ICO_SIZES {
        options.insert(format!("size_{size}"), OptionValue::Bool(false));
    }
    let none = dir.path().join("none.ico");
    assert!(execute_image(&source, &none, FormatId::Ico, &options).is_err());
    assert!(!none.exists());
}

#[test]
fn svg_is_rasterized_at_the_largest_icon_size() {
    set_svg_rasterizer(|_, size| {
        let SvgSize::AtLeast(min_side) = size else {
            return Err("unexpected size".into());
        };
        Ok(image::RgbaImage::from_pixel(
            min_side.max(1),
            min_side.max(1),
            image::Rgba([255, 0, 0, 255]),
        ))
    });
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.svg");
    std::fs::write(&source, "<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
    for (target, expected) in [
        (FormatId::Ico, ICO_SIZES.to_vec()),
        (FormatId::Icns, ICNS_SIZES.to_vec()),
    ] {
        let out = dir.path().join(format!("a.{}", target.extension()));
        let options = defaults(&source, OperationKind::Convert, target);
        execute_image(&source, &out, target, &options).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let reps = match target {
            FormatId::Ico => parse_ico_representations(&bytes),
            _ => parse_icns_representations(&bytes),
        };
        assert_eq!(sizes(reps), expected);
    }
}
