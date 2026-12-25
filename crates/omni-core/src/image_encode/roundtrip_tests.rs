//! Real `CGImageDestination` writes through the conversion path, read back
//! with `CGImageSource`.

use image::{Rgba, RgbaImage};
use objc2_core_foundation::{CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_image_io::CGImageSource;

use crate::convert::{FormatId, OptionValue, OptionValues, exec};

type Properties = CFRetained<CFDictionary<CFString, CFType>>;

fn properties(bytes: &[u8]) -> Properties {
    let source = unsafe { CGImageSource::with_data(&CFData::from_bytes(bytes), None) }.unwrap();
    let properties = unsafe { source.properties_at_index(0, None) }.expect("decodable");
    unsafe { CFRetained::cast_unchecked(properties) }
}

fn number(properties: &Properties, key: &str) -> Option<f64> {
    properties
        .get(&CFString::from_str(key))?
        .downcast::<CFNumber>()
        .ok()?
        .as_f64()
}

fn text(properties: &Properties, key: &str) -> String {
    properties
        .get(&CFString::from_str(key))
        .and_then(|v| v.downcast::<CFString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn nested(properties: &Properties, key: &str) -> Option<Properties> {
    let inner = properties
        .get(&CFString::from_str(key))?
        .downcast::<CFDictionary>()
        .ok()?;
    Some(unsafe { CFRetained::cast_unchecked(inner) })
}

fn convert(target: FormatId, values: &[(&str, OptionValue)]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.png");
    RgbaImage::from_pixel(32, 16, Rgba([200, 40, 20, 255]))
        .save_with_format(&source, image::ImageFormat::Png)
        .unwrap();
    let before = std::fs::read(&source).unwrap();
    let out = dir.path().join(format!("out.{}", target.extension()));
    let values: OptionValues = values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect();
    exec::execute_image(&source, &out, target, &values)
        .unwrap_or_else(|e| panic!("{}: {e}", target.label()));
    assert_eq!(std::fs::read(&source).unwrap(), before);
    std::fs::read(out).unwrap()
}

fn choice(value: &str) -> OptionValue {
    OptionValue::Choice(value.into())
}

/// The first pixel, colour-matched to sRGB by ImageIO.
fn decoded_pixel(bytes: &[u8]) -> [u8; 4] {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decode.bin");
    std::fs::write(&path, bytes).unwrap();
    let pixels = crate::media_transforms::decode_native_image(&path, None).unwrap();
    pixels.into_rgba8().get_pixel(0, 0).0
}

/// The density in the `resd`/`resc` box: `n / d * 10^e` pixels per metre.
fn jp2_dpi(bytes: &[u8]) -> f64 {
    let at = bytes
        .windows(4)
        .position(|w| w == b"resd" || w == b"resc")
        .expect("resolution box")
        + 4;
    let part = |i: usize| f64::from(u16::from_be_bytes([bytes[at + i], bytes[at + i + 1]]));
    part(0) / part(2) * 10f64.powi(bytes[at + 8].into()) * 0.0254
}

const PROFILED: [FormatId; 6] = [
    FormatId::Png,
    FormatId::Jpeg,
    FormatId::Tiff,
    FormatId::Heic,
    FormatId::Avif,
    FormatId::Jpeg2000,
];

#[test]
fn every_profiled_target_keeps_dpi_and_the_requested_colour_space() {
    for target in PROFILED {
        for (space, model, profile) in [
            ("p3", "RGB", "P3"),
            ("gray", "Gray", "Gray"),
            ("srgb", "RGB", "sRGB"),
        ] {
            let bytes = convert(
                target,
                &[
                    ("dpi", OptionValue::Int(300)),
                    ("color_space", choice(space)),
                ],
            );
            let props = properties(&bytes);
            let label = format!("{} {space}", target.label());
            assert_eq!(number(&props, "PixelWidth"), Some(32.0), "{label}");
            // ImageIO reads every JPEG 2000 back as 72 DPI, so that one is
            // checked in the file itself.
            let dpi = if target == FormatId::Jpeg2000 {
                jp2_dpi(&bytes)
            } else {
                number(&props, "DPIWidth").unwrap_or_default()
            };
            assert!((dpi - 300.0).abs() < 1.0, "{label} dpi {dpi}");
            let recorded = crate::presentation::dpi_from_bytes(&bytes).unwrap_or_default();
            assert!((recorded - 300.0).abs() < 1.0, "{label} read as {recorded}");
            assert_eq!(text(&props, "ColorModel"), model, "{label}");
            let name = text(&props, "ProfileName");
            assert!(name.contains(profile), "{label} profile {name:?}");
            // A wrong or missing profile shows up as a colour shift.
            if space != "gray" {
                let [r, g, b, _] = decoded_pixel(&bytes);
                assert!(
                    r.abs_diff(200) <= 6 && g.abs_diff(40) <= 6 && b.abs_diff(20) <= 6,
                    "{label} decodes to {r} {g} {b}"
                );
            }
        }
    }
}

#[test]
fn tiff_compression_is_the_one_asked_for() {
    for (choice_id, code) in [("none", 1.0), ("lzw", 5.0), ("deflate", 8.0)] {
        let bytes = convert(FormatId::Tiff, &[("tiff_compression", choice(choice_id))]);
        let tiff = nested(&properties(&bytes), "{TIFF}").expect("TIFF dictionary");
        assert_eq!(number(&tiff, "Compression"), Some(code), "{choice_id}");
    }
}

#[test]
fn progressive_jpeg_writes_a_progressive_scan() {
    let sof2 = |bytes: &[u8]| bytes.windows(2).any(|w| w == [0xff, 0xc2]);
    let on = convert(FormatId::Jpeg, &[("progressive", OptionValue::Bool(true))]);
    assert!(sof2(&on));
    let off = convert(FormatId::Jpeg, &[("dpi", OptionValue::Int(72))]);
    assert!(!sof2(&off));
}

#[test]
fn gif_carries_a_display_p3_profile_and_keeps_its_colour() {
    let bytes = convert(FormatId::Gif, &[("color_space", choice("p3"))]);
    let name = text(&properties(&bytes), "ProfileName");
    assert!(name.contains("P3"), "{name:?}");
    let [r, g, b, _] = decoded_pixel(&bytes);
    assert!(
        r.abs_diff(200) <= 6 && g.abs_diff(40) <= 6 && b.abs_diff(20) <= 6,
        "decodes to {r} {g} {b}"
    );
}

#[test]
fn gif_is_written_and_decodable() {
    let bytes = convert(FormatId::Gif, &[]);
    assert!(bytes.starts_with(b"GIF8"));
    assert_eq!(number(&properties(&bytes), "PixelHeight"), Some(16.0));
}
