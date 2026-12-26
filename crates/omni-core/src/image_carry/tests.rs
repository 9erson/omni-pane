use super::*;
use exif::{In, Rational, Tag, Value, experimental::Writer};
use image::{ExtendedColorType::Rgb8, ImageEncoder};
use std::io::Cursor;

const PACKET: &[u8] = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="6"><tiff:Orientation>6</tiff:Orientation></rdf:Description></rdf:RDF></x:xmpmeta>"#;

fn field(tag: Tag, value: Value) -> exif::Field {
    exif::Field {
        tag,
        ifd_num: In::PRIMARY,
        value,
    }
}

fn ascii(text: &str) -> Value {
    Value::Ascii(vec![text.as_bytes().to_vec()])
}

/// A sideways camera block: 300 dpi, GPS and a thumbnail.
fn camera_exif(little: bool, strips: Option<&[&[u8]]>) -> Vec<u8> {
    let whole = |n| Value::Rational(vec![Rational::from((n, 1))]);
    let mut fields = vec![
        field(Tag::Make, ascii("Omni Camera")),
        field(Tag::Orientation, Value::Short(vec![6])),
        field(Tag::XResolution, whole(300)),
        field(Tag::YResolution, whole(300)),
        field(Tag::ResolutionUnit, Value::Short(vec![2])),
        field(Tag::DateTimeOriginal, ascii("2026:01:02 03:04:05")),
        field(Tag::PixelXDimension, Value::Long(vec![40])),
        field(Tag::PixelYDimension, Value::Long(vec![20])),
        field(Tag::GPSLatitudeRef, ascii("N")),
    ];
    if strips.is_some() {
        fields.push(field(Tag::ImageWidth, Value::Long(vec![40])));
        fields.push(field(Tag::ImageLength, Value::Long(vec![20])));
    }
    let mut writer = Writer::new();
    fields.iter().for_each(|f| writer.push_field(f));
    match strips {
        Some(strips) => writer.set_strips(strips, In::PRIMARY),
        None => writer.set_jpeg(b"\xFF\xD8old pixels\xFF\xD9", In::THUMBNAIL),
    }
    let mut out = Cursor::new(Vec::new());
    writer.write(&mut out, little).unwrap();
    out.into_inner()
}

fn encoded(format: image::ImageFormat, width: u32, height: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height)
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

fn read(bytes: &[u8]) -> exif::Exif {
    exif::Reader::new()
        .read_from_container(&mut Cursor::new(bytes))
        .unwrap()
}

/// The camera block survived, corrected for upright 20 × 40 pixels.
fn assert_settled(bytes: &[u8]) {
    let exif = read(bytes);
    let text = |tag| {
        exif.get_field(tag, In::PRIMARY)
            .map(|f| f.display_value().to_string())
    };
    assert_eq!(text(Tag::Make).as_deref(), Some("\"Omni Camera\""));
    assert_eq!(
        text(Tag::DateTimeOriginal).as_deref(),
        Some("2026-01-02 03:04:05")
    );
    assert_eq!(text(Tag::GPSLatitudeRef).as_deref(), Some("N"));
    assert_eq!(text(Tag::PixelXDimension).as_deref(), Some("20"));
    assert_eq!(text(Tag::PixelYDimension).as_deref(), Some("40"));
    assert_eq!(orientation(bytes), 1);
    assert_eq!(crate::presentation::dpi_from_bytes(bytes), Some(300.0));
    assert_eq!(dimensions(bytes), Some((20, 40)));
    assert!(image::load_from_memory(bytes).is_ok());
    assert!(
        exif.get_field(Tag::JPEGInterchangeFormat, In::THUMBNAIL)
            .is_none()
    );
    assert_eq!(memchr::memmem::find(bytes, b"old pixels"), None);
}

fn camera_jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
    encoder.set_exif_metadata(camera_exif(false, None)).unwrap();
    encoder
        .write_image(&[9; 40 * 20 * 3], 40, 20, Rgb8)
        .unwrap();
    let mut extra = jpeg_segment(0xE1, &[XMP_HEADER, PACKET].concat()).unwrap();
    let iim = iim_bytes(&[Dataset {
        record: 2,
        number: 120,
        value: b"A caption".to_vec(),
    }]);
    let block = [
        photoshop_resource(0x0404, &iim),
        photoshop_resource(0x040C, b"old pixels"),
    ];
    extra.extend(jpeg_segment(0xED, &[PHOTOSHOP_HEADER, &block.concat()].concat()).unwrap());
    extra.extend(jpeg_segment(0xFE, b"A comment").unwrap());
    let at = bytes.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
    bytes.splice(at..at, extra);
    bytes
}

#[test]
fn a_jpeg_keeps_its_metadata_upright_and_without_the_old_thumbnail() {
    let saved = encoded(image::ImageFormat::Jpeg, 20, 40);
    let out = carry_metadata(&camera_jpeg(), saved, None);
    assert_settled(&out);
    for kept in [&b"A caption"[..], b"A comment", b"tiff:Orientation=\"1\""] {
        assert!(memchr::memmem::find(&out, kept).is_some());
    }
    assert!(memchr::memmem::find(&out, b"<tiff:Orientation>1<").is_some());
}

#[test]
fn a_chosen_resolution_wins_over_the_recorded_one() {
    let saved = encoded(image::ImageFormat::Jpeg, 20, 40);
    let out = carry_metadata(&camera_jpeg(), saved, Some(150));
    assert_eq!(crate::presentation::dpi_from_bytes(&out), Some(150.0));
}

#[test]
fn a_jfif_density_survives_without_exif() {
    let plain = encoded(image::ImageFormat::Jpeg, 40, 20);
    let source = crate::image_edit::jpeg_set_dpi(&plain, 240).unwrap();
    let out = carry_metadata(&source, encoded(image::ImageFormat::Jpeg, 20, 40), None);
    assert_eq!(crate::presentation::dpi_from_bytes(&out), Some(240.0));
}

#[test]
fn a_png_keeps_text_resolution_and_exif() {
    let source = crate::image_edit::png_set_dpi(&encoded(image::ImageFormat::Png, 40, 20), 300);
    let mut source = source.unwrap();
    let mut extra = png_chunk(b"tEXt", b"Author\0Someone");
    extra.extend(png_chunk(b"eXIf", &camera_exif(true, None)));
    source.splice(33..33, extra);
    let out = carry_metadata(&source, encoded(image::ImageFormat::Png, 20, 40), None);
    assert_settled(&out);
    assert!(memchr::memmem::find(&out, b"Author\0Someone").is_some());
}

#[test]
fn a_png_resolution_chunk_has_a_valid_checksum() {
    let out = crate::image_edit::png_set_dpi(&encoded(image::ImageFormat::Png, 4, 4), 300).unwrap();
    let chunk = &png_chunks(&out).unwrap().0[1];
    assert_eq!(&chunk.kind, b"pHYs");
    assert_eq!(
        out[chunk.whole.clone()],
        png_chunk(b"pHYs", &out[chunk.data.clone()])
    );
}

#[test]
fn a_webp_keeps_exif_and_xmp() {
    let source = webp_with(
        &encoded(image::ImageFormat::WebP, 40, 20),
        &[
            (*b"EXIF", camera_exif(true, None)),
            (*b"XMP ", PACKET.to_vec()),
        ],
    )
    .unwrap();
    let out = carry_metadata(&source, encoded(image::ImageFormat::WebP, 20, 40), None);
    assert_settled(&out);
    assert!(memchr::memmem::find(&out, b"tiff:Orientation=\"1\"").is_some());
}

#[test]
fn a_tiff_keeps_its_tags_in_either_byte_order() {
    for little in [true, false] {
        let source = camera_exif(little, Some(&[&[0; 40 * 20]]));
        let out = carry_metadata(&source, encoded(image::ImageFormat::Tiff, 20, 40), None);
        assert_settled(&out);
    }
}

#[test]
fn a_bmp_keeps_its_resolution() {
    let mut source = encoded(image::ImageFormat::Bmp, 40, 20);
    source[38..42].copy_from_slice(&11811u32.to_le_bytes());
    let out = carry_metadata(&source, encoded(image::ImageFormat::Bmp, 20, 40), None);
    assert_eq!(out[38..42], 11811u32.to_le_bytes());
    assert_eq!(dimensions(&out), Some((20, 40)));
}

#[test]
fn a_damaged_block_never_leaves_a_stale_orientation() {
    let mut source = camera_jpeg();
    let exif = memchr::memmem::find(&source, EXIF_HEADER).unwrap() + EXIF_HEADER.len();
    // More entries than the block can hold.
    source[exif + 8] = 0xFF;
    let saved = encoded(image::ImageFormat::Jpeg, 20, 40);
    let out = carry_metadata(&source, saved, None);
    assert_eq!(memchr::memmem::find(&out, EXIF_HEADER), None);
    assert_eq!(dimensions(&out), Some((20, 40)));
}
