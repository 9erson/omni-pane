//! Round trips through the real ImageIO writers and a CoreGraphics read of
//! the written PDFs (no Pdfium: it is not thread-safe).

use super::encode::{self, Frame, Sequence, Tag};
use super::source::{self, FrameRequest};
use super::*;
use crate::image_edit::ImageEdits;
use image::{Rgba, RgbaImage};
use objc2_core_foundation::{CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_image_io::CGImageSource;

type Properties = CFRetained<CFDictionary<CFString, CFType>>;

fn image_source(bytes: &[u8]) -> CFRetained<CGImageSource> {
    unsafe { CGImageSource::with_data(&CFData::from_bytes(bytes), None) }.expect("readable")
}

fn frame_properties(bytes: &[u8], index: usize) -> Properties {
    let properties = unsafe { image_source(bytes).properties_at_index(index, None) }.unwrap();
    unsafe { CFRetained::cast_unchecked(properties) }
}

fn entry(properties: &Properties, key: &str) -> Option<CFRetained<CFType>> {
    properties.get(&CFString::from_str(key))
}

fn number(properties: &Properties, key: &str) -> Option<f64> {
    entry(properties, key)?
        .downcast::<CFNumber>()
        .ok()?
        .as_f64()
}

fn text(properties: &Properties, key: &str) -> Option<String> {
    Some(
        entry(properties, key)?
            .downcast::<CFString>()
            .ok()?
            .to_string(),
    )
}

fn decode(bytes: &[u8], index: usize) -> RgbaImage {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decode.bin");
    std::fs::write(&path, bytes).unwrap();
    crate::media_transforms::decode_native_image_frame(&path, index, None)
        .unwrap()
        .into_rgba8()
}

fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(width, height, Rgba(color))
}

fn encode(pixels: RgbaImage, settings: ExportSettings) -> Vec<u8> {
    encode::encode(Sequence::still(pixels), settings, &Tag::default())
        .unwrap_or_else(|e| panic!("{}: {e}", settings.format.label()))
}

fn close(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| a.abs_diff(e) <= tolerance)
}

#[test]
fn every_offered_format_writes_at_every_depth() {
    let offered = encode::available();
    for expected in [
        ExportFormat::Png,
        ExportFormat::Jpeg,
        ExportFormat::Tiff,
        ExportFormat::WebP,
        ExportFormat::Pdf,
    ] {
        assert!(offered.contains(&expected), "{expected:?}");
    }
    eprintln!("offered: {offered:?}");
    for format in offered.iter().copied().filter(|f| *f != ExportFormat::Pdf) {
        for &depth in format.depths() {
            let settings = ExportSettings {
                depth,
                ..ExportSettings::for_format(format)
            };
            let bytes = encode(solid(64, 64, [180, 90, 40, 255]), settings);
            let label = format!("{} {depth}-bit", format.label());
            if format == ExportFormat::WebP {
                let back = image::load_from_memory(&bytes).unwrap().into_rgba8();
                assert_eq!(back.dimensions(), (64, 64), "{label}");
                continue;
            }
            let properties = frame_properties(&bytes, 0);
            let side = format
                .icon_sizes()
                .map_or(64, |sizes| icon_side(sizes, 64, 64));
            assert_eq!(
                number(&properties, "PixelWidth"),
                Some(f64::from(side)),
                "{label}"
            );
            assert_eq!(
                number(&properties, "Depth"),
                Some(f64::from(depth)),
                "{label}"
            );
        }
    }
}

#[test]
fn quality_changes_the_size_of_lossy_targets() {
    let noise = RgbaImage::from_fn(96, 96, |x, y| {
        let v = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503);
        Rgba([(v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8, 255])
    });
    for format in encode::available().into_iter().filter(|f| f.has_quality()) {
        let at = |quality| {
            let settings = ExportSettings {
                quality,
                ..ExportSettings::for_format(format)
            };
            encode(noise.clone(), settings).len()
        };
        assert!(at(20) < at(95), "{format:?}");
    }
}

#[test]
fn transparency_is_kept_or_replaced_by_the_matte() {
    let clear = solid(32, 32, [0, 0, 0, 0]);
    let jpeg = ExportSettings {
        matte: [20, 60, 200],
        ..ExportSettings::for_format(ExportFormat::Jpeg)
    }
    .normalized(SourceFrames::Single);
    let back = decode(&encode(clear.clone(), jpeg), 0);
    assert!(
        close(back.get_pixel(16, 16).0, [20, 60, 200, 255], 4),
        "{back:?}"
    );

    let png = ExportSettings::for_format(ExportFormat::Png);
    assert_eq!(decode(&encode(clear.clone(), png), 0).get_pixel(4, 4)[3], 0);
    let flat = ExportSettings {
        keep_alpha: false,
        matte: [255, 0, 0],
        ..png
    };
    let bytes = encode(clear, flat);
    assert!(
        entry(&frame_properties(&bytes, 0), "HasAlpha").is_none_or(|v| {
            !v.downcast::<objc2_core_foundation::CFBoolean>()
                .unwrap()
                .as_bool()
        })
    );
    assert!(close(
        decode(&bytes, 0).get_pixel(4, 4).0,
        [255, 0, 0, 255],
        2
    ));
}

#[test]
fn profiles_are_embedded_where_possible_and_converted_otherwise() {
    let p3 = crate::image_colorsync::named_space_icc_data("kCGColorSpaceDisplayP3").unwrap();
    let tag = Tag {
        profile: Some(p3),
        dpi: None,
        ..Tag::default()
    };
    for format in encode::available()
        .into_iter()
        .filter(|f| !matches!(f, ExportFormat::Pdf | ExportFormat::WebP))
    {
        let bytes = encode::encode(
            Sequence::still(solid(32, 32, [255, 0, 0, 255])),
            ExportSettings::for_format(format),
            &tag,
        )
        .unwrap();
        let name = text(&frame_properties(&bytes, 0), "ProfileName").unwrap_or_default();
        assert_eq!(
            name.contains("P3"),
            format.embeds_profile(),
            "{format:?} reports {name:?}"
        );
    }
}

fn animation() -> Sequence {
    // A square walking over transparency: a writer that fails to clear the
    // canvas between frames leaves a trail.
    let frame = |at: u32, delay_ms| Frame {
        pixels: RgbaImage::from_fn(48, 16, |x, _| {
            if (at * 16..at * 16 + 16).contains(&x) {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        }),
        delay_ms,
    };
    Sequence {
        frames: vec![frame(0, 100), frame(1, 250), frame(2, 400)],
        loop_plays: 3,
    }
}

#[test]
fn animated_targets_keep_order_delays_and_loop_count() {
    let dir = tempfile::tempdir().unwrap();
    for format in [ExportFormat::Gif, ExportFormat::Png] {
        for loop_plays in [0, 1, 3] {
            let settings = ExportSettings {
                all_frames: true,
                ..ExportSettings::for_format(format)
            };
            let sequence = Sequence {
                loop_plays,
                ..animation()
            };
            let bytes = encode::encode(sequence, settings, &Tag::default()).unwrap();
            let path = dir
                .path()
                .join(format!("{loop_plays}.{}", format.extensions()[0]));
            std::fs::write(&path, &bytes).unwrap();
            let back = source::load(&path, &FrameRequest::Animation, &ImageEdits::default())
                .unwrap_or_else(|e| panic!("{format:?} {loop_plays}: {e}"));
            let label = format!("{format:?} plays {loop_plays}");
            assert_eq!(back.loop_plays, loop_plays, "{label}");
            let delays: Vec<u32> = back.frames.iter().map(|f| f.delay_ms).collect();
            assert_eq!(delays, [100, 250, 400], "{label}");
            for (index, frame) in back.frames.iter().enumerate() {
                for slot in 0..3 {
                    let alpha = frame.pixels.get_pixel(slot * 16 + 8, 8)[3];
                    assert_eq!(
                        alpha == 255,
                        slot as usize == index,
                        "{label} frame {index} slot {slot}"
                    );
                }
            }
        }
    }
}

#[test]
fn one_animation_frame_is_a_plain_still() {
    let settings = ExportSettings::for_format(ExportFormat::Gif);
    let bytes = encode::encode(animation(), settings, &Tag::default()).unwrap();
    assert_eq!(unsafe { image_source(&bytes).count() }, 1);
}

fn pages() -> Sequence {
    Sequence {
        frames: vec![
            Frame::still(solid(40, 20, [255, 0, 0, 255])),
            Frame::still(solid(20, 40, [0, 255, 0, 255])),
            Frame::still(solid(30, 30, [0, 0, 255, 255])),
        ],
        loop_plays: 0,
    }
}

#[test]
fn multi_page_tiff_keeps_page_order_through_a_second_export() {
    let settings = ExportSettings {
        all_frames: true,
        ..ExportSettings::for_format(ExportFormat::Tiff)
    };
    let bytes = encode::encode(pages(), settings, &Tag::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pages.tiff");
    std::fs::write(&path, &bytes).unwrap();
    let slots = crate::media_transforms::frame_representations(&path, "TIFF")
        .into_iter()
        .map(|rep| rep.slot)
        .collect();
    let back = source::load(&path, &FrameRequest::Pages(slots), &ImageEdits::default()).unwrap();
    let sizes: Vec<_> = back.frames.iter().map(|f| f.pixels.dimensions()).collect();
    assert_eq!(sizes, [(40, 20), (20, 40), (30, 30)]);
    assert!(close(
        back.frames[1].pixels.get_pixel(5, 5).0,
        [0, 255, 0, 255],
        2
    ));
}

/// Each page's size in points and its center color, as CoreGraphics draws it.
fn read_pdf(bytes: &[u8]) -> Vec<((f64, f64), [u8; 3])> {
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextGetData, CGColorSpace, CGContext, CGDataProvider,
        CGImageAlphaInfo, CGPDFBox, CGPDFDocument, CGPDFPage,
    };
    let provider = CGDataProvider::with_cf_data(Some(&CFData::from_bytes(bytes))).unwrap();
    let document = CGPDFDocument::with_provider(Some(&provider)).expect("a readable PDF");
    let space = CGColorSpace::with_name(Some(&CFString::from_str("kCGColorSpaceSRGB"))).unwrap();
    (1..=CGPDFDocument::number_of_pages(Some(&document)))
        .map(|number| {
            let page = CGPDFDocument::page(Some(&document), number).unwrap();
            let area = CGPDFPage::box_rect(Some(&page), CGPDFBox::MediaBox);
            let (w, h) = (area.size.width as usize, area.size.height as usize);
            let context = unsafe {
                CGBitmapContextCreate(
                    std::ptr::null_mut(),
                    w,
                    h,
                    8,
                    w * 4,
                    Some(&space),
                    CGImageAlphaInfo::PremultipliedLast.0,
                )
            }
            .unwrap();
            CGContext::draw_pdf_page(Some(&context), Some(&page));
            let data = CGBitmapContextGetData(Some(&context)).cast::<u8>();
            let pixels = unsafe { std::slice::from_raw_parts(data, w * h * 4) };
            let at = (h / 2 * w + w / 2) * 4;
            (
                (area.size.width, area.size.height),
                [pixels[at], pixels[at + 1], pixels[at + 2]],
            )
        })
        .collect()
}

#[test]
fn pdf_export_writes_one_page_per_frame_in_order() {
    let all = ExportSettings {
        all_frames: true,
        ..ExportSettings::for_format(ExportFormat::Pdf)
    };
    let bytes = encode::encode(pages(), all, &Tag::default()).unwrap();
    let read = read_pdf(&bytes);
    let sizes: Vec<_> = read.iter().map(|p| p.0).collect();
    assert_eq!(sizes, [(40.0, 20.0), (20.0, 40.0), (30.0, 30.0)]);
    for (page, expected) in read.iter().zip([[255, 0, 0], [0, 255, 0], [0, 0, 255]]) {
        assert!(
            page.1.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= 3),
            "{page:?}"
        );
    }

    let single = ExportSettings::for_format(ExportFormat::Pdf);
    let tag = Tag {
        profile: None,
        dpi: Some(144),
        ..Tag::default()
    };
    let bytes = encode::encode(pages(), single, &tag).unwrap();
    let read = read_pdf(&bytes);
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].0, (20.0, 10.0));
}

#[test]
fn pdf_export_applies_the_matte_and_leaves_the_source_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clear.png");
    solid(32, 32, [0, 0, 0, 0]).save(&path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let sequence = source::load(&path, &FrameRequest::Still(None), &ImageEdits::default()).unwrap();
    let settings = ExportSettings {
        keep_alpha: false,
        matte: [0, 128, 0],
        ..ExportSettings::for_format(ExportFormat::Pdf)
    };
    let bytes = encode::encode(sequence, settings, &Tag::default()).unwrap();
    let out = default_destination(&path, ExportFormat::Pdf);
    publish(&bytes, &out).unwrap();
    let color = read_pdf(&std::fs::read(&out).unwrap())[0].1;
    assert!(color[1].abs_diff(128) <= 3 && color[0] <= 3, "{color:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn seam_decoded_sources_keep_straight_alpha() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("half.tiff");
    solid(8, 8, [200, 100, 40, 128]).save(&path).unwrap();
    let back = source::load(&path, &FrameRequest::Still(None), &ImageEdits::default()).unwrap();
    assert!(
        close(
            back.frames[0].pixels.get_pixel(4, 4).0,
            [200, 100, 40, 128],
            3
        ),
        "{:?}",
        back.frames[0].pixels.get_pixel(4, 4)
    );
}
