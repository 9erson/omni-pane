//! GPS-only removal, keyword writes and structured grouping over hand-built
//! fixtures that carry coordinates everywhere the formats allow.

use omni_core::image_keywords::{read_keywords, write_keywords};
use omni_core::image_location::{position, remove_location};
use omni_core::metadata_groups::group_rows;
use std::io::{Cursor, Write};

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// One IFD entry's type and value bytes, little-endian.
enum Value {
    Ascii(&'static str),
    Short(u16),
    Rational(Vec<(u32, u32)>),
    Long(u32),
    Bytes(Vec<u8>),
}

fn latitude() -> Value {
    Value::Rational(vec![(37, 1), (46, 1), (290117, 9973)])
}

/// The raw bytes of the latitude triple, to search outputs for.
fn latitude_bytes() -> Vec<u8> {
    [37u32, 1, 46, 1, 290117, 9973]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect()
}

fn ifd(out: &mut Vec<u8>, entries: &[(u16, Value)]) -> usize {
    let at = out.len();
    out.extend((entries.len() as u16).to_le_bytes());
    let data_at = at + 2 + entries.len() * 12 + 4;
    let mut data: Vec<u8> = Vec::new();
    for (tag, value) in entries {
        let (kind, count, bytes): (u16, usize, Vec<u8>) = match value {
            Value::Ascii(text) => {
                let mut bytes = text.as_bytes().to_vec();
                bytes.push(0);
                (2, bytes.len(), bytes)
            }
            Value::Short(v) => (3, 1, v.to_le_bytes().to_vec()),
            Value::Long(v) => (4, 1, v.to_le_bytes().to_vec()),
            Value::Rational(parts) => (
                5,
                parts.len(),
                parts
                    .iter()
                    .flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()].concat())
                    .collect(),
            ),
            Value::Bytes(bytes) => (1, bytes.len(), bytes.clone()),
        };
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend((count as u32).to_le_bytes());
        if bytes.len() <= 4 {
            let mut inline = bytes.clone();
            inline.resize(4, 0);
            out.extend(inline);
        } else {
            out.extend(((data_at + data.len()) as u32).to_le_bytes());
            data.extend(&bytes);
        }
    }
    out.extend([0; 4]);
    out.extend(data);
    at
}

fn patch_long(tiff: &mut [u8], ifd: usize, tag: u16, value: u32) {
    let count = u16::from_le_bytes([tiff[ifd], tiff[ifd + 1]]) as usize;
    let entry = (0..count)
        .map(|i| ifd + 2 + i * 12)
        .find(|&e| u16::from_le_bytes([tiff[e], tiff[e + 1]]) == tag)
        .unwrap();
    tiff[entry + 8..entry + 12].copy_from_slice(&value.to_le_bytes());
}

/// An EXIF block with camera fields, GPS and, optionally, a JPEG thumbnail.
fn exif_block(thumbnail: Option<&[u8]>) -> Vec<u8> {
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    let first = ifd(
        &mut tiff,
        &[
            (0x010F, Value::Ascii("Canon")),
            (0x0110, Value::Ascii("EOS Test")),
            (0x8769, Value::Long(0)),
            (0x8825, Value::Long(0)),
        ],
    );
    let exif = ifd(
        &mut tiff,
        &[
            (0x829A, Value::Rational(vec![(1, 250)])),
            (0x8827, Value::Short(400)),
        ],
    );
    let gps = ifd(
        &mut tiff,
        &[
            (1, Value::Ascii("N")),
            (2, latitude()),
            (3, Value::Ascii("W")),
            (4, Value::Rational(vec![(122, 1), (25, 1), (911, 100)])),
            (5, Value::Bytes(vec![0])),
            (6, Value::Rational(vec![(1234, 10)])),
        ],
    );
    patch_long(&mut tiff, first, 0x8769, exif as u32);
    patch_long(&mut tiff, first, 0x8825, gps as u32);
    if let Some(thumbnail) = thumbnail {
        let second = ifd(
            &mut tiff,
            &[(0x0201, Value::Long(0)), (0x0202, Value::Long(0))],
        );
        let at = tiff.len() as u32;
        patch_long(&mut tiff, second, 0x0201, at);
        patch_long(&mut tiff, second, 0x0202, thumbnail.len() as u32);
        tiff.extend(thumbnail);
        let next = first + 2 + 4 * 12;
        tiff[next..next + 4].copy_from_slice(&(second as u32).to_le_bytes());
    }
    tiff
}

fn xmp_packet() -> Vec<u8> {
    br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" exif:GPSLatitude="37,46.4998N" photoshop:City="Xanadu" photoshop:Credit="Keep Me"><exif:GPSLongitude>122,25.1518W</exif:GPSLongitude><dc:subject><rdf:Bag><rdf:li>harbor</rdf:li></rdf:Bag></dc:subject></rdf:Description></rdf:RDF></x:xmpmeta>"#.to_vec()
}

fn iim(datasets: &[(u8, u8, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (record, number, value) in datasets {
        out.extend([0x1C, *record, *number]);
        out.extend((value.len() as u16).to_be_bytes());
        out.extend(value.as_bytes());
    }
    out
}

fn photoshop() -> Vec<u8> {
    let stream = iim(&[
        (2, 25, "harbor"),
        (2, 90, "Xanadu"),
        (2, 101, "Atlantis"),
        (2, 116, "Ann Author"),
    ]);
    let mut out = b"Photoshop 3.0\x008BIM\x04\x04\0\0".to_vec();
    out.extend((stream.len() as u32).to_be_bytes());
    out.extend(&stream);
    if stream.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend((payload.len() as u16 + 2).to_be_bytes());
    out.extend(payload);
    out
}

fn plain(format: image::ImageFormat) -> Vec<u8> {
    let image = image::RgbImage::from_fn(16, 12, |x, y| image::Rgb([x as u8 * 9, y as u8 * 7, 5]));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn with_segments(jpeg: &[u8], segments: &[Vec<u8>]) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    out.extend(segments.concat());
    out.extend(&jpeg[2..]);
    out
}

/// A JPEG with location in EXIF, the thumbnail's EXIF, XMP, IPTC and in a
/// second appended frame.
fn geotagged_jpeg() -> Vec<u8> {
    let base = plain(image::ImageFormat::Jpeg);
    let exif = |thumbnail: Option<&[u8]>| {
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend(exif_block(thumbnail));
        segment(0xE1, &payload)
    };
    let thumbnail = with_segments(&base, &[exif(None)]);
    let mut xmp = XMP_HEADER.to_vec();
    xmp.extend(xmp_packet());
    let mut out = with_segments(
        &base,
        &[
            exif(Some(&thumbnail)),
            segment(0xE1, &xmp),
            segment(0xED, &photoshop()),
        ],
    );
    out.extend(&thumbnail);
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn assert_no_location(bytes: &[u8]) {
    for needle in [
        &latitude_bytes()[..],
        b"37,46.4998N",
        b"122,25.1518W",
        b"Xanadu",
        b"Atlantis",
        b"GPSL",
    ] {
        assert!(
            !contains(bytes, needle),
            "left {:?}",
            String::from_utf8_lossy(needle)
        );
    }
    assert_eq!(position(bytes), None);
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) {
        assert!(!exif.fields().any(|f| f.tag.context() == exif::Context::Gps));
    }
}

fn assert_camera_kept(bytes: &[u8]) {
    let exif = exif::Reader::new()
        .read_from_container(&mut Cursor::new(bytes))
        .unwrap();
    let show = |tag| {
        exif.get_field(tag, exif::In::PRIMARY)
            .unwrap()
            .display_value()
            .to_string()
    };
    assert_eq!(show(exif::Tag::Make), "\"Canon\"");
    assert_eq!(show(exif::Tag::Model), "\"EOS Test\"");
    assert_eq!(show(exif::Tag::ExposureTime), "1/250");
    assert_eq!(show(exif::Tag::PhotographicSensitivity), "400");
}

#[test]
fn position_reads_signed_degrees_and_altitude() {
    let at = position(&geotagged_jpeg()).unwrap();
    assert!((at.latitude - 37.774747).abs() < 1e-6, "{at:?}");
    assert!((at.longitude + 122.419197).abs() < 1e-6, "{at:?}");
    assert_eq!(at.altitude, Some(123.4));
    assert!(at.maps_url().contains("ll=37.774747,-122.419197"));
}

#[test]
fn jpeg_loses_every_location_copy_and_keeps_camera_fields_and_pixels() {
    let source = geotagged_jpeg();
    let out = remove_location(&source).unwrap();
    assert_no_location(&out);
    assert_camera_kept(&out);
    // Same length, so thumbnail, MPF and maker-note offsets still hold.
    assert_eq!(out.len(), source.len());
    assert_eq!(
        image::load_from_memory(&out).unwrap().into_rgb8(),
        image::load_from_memory(&source).unwrap().into_rgb8()
    );
    assert!(contains(&out, b"Keep Me"));
    assert!(contains(&out, b"Ann Author"));
    assert_eq!(read_keywords(&out), ["harbor"]);
    assert_eq!(remove_location(&out).unwrap(), out);
}

#[test]
fn a_motion_photo_is_refused_rather_than_half_cleaned() {
    let mut source = geotagged_jpeg();
    source.extend(b"\0\0\0\x18ftypmp42....");
    assert!(remove_location(&source).unwrap_err().contains("video"));
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend(crc.finalize().to_be_bytes());
    out
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn png_cleans_exif_compressed_xmp_raw_profiles_and_gps_text() {
    let base = plain(image::ImageFormat::Png);
    let mut xmp = b"XML:com.adobe.xmp\0\x01\0\0\0".to_vec();
    xmp.extend(zlib(&xmp_packet()));
    let mut raw = b"Exif\0\0".to_vec();
    raw.extend(exif_block(None));
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let mut profile = b"Raw profile type exif\0\0".to_vec();
    profile.extend(zlib(format!("\nexif\n{}\n{hex}\n", raw.len()).as_bytes()));
    let mut source = base[..33].to_vec();
    source.extend(png_chunk(b"eXIf", &exif_block(None)));
    source.extend(png_chunk(b"iTXt", &xmp));
    source.extend(png_chunk(b"zTXt", &profile));
    source.extend(png_chunk(b"tEXt", b"exif:GPSLatitude\x0037/1"));
    source.extend(&base[33..]);

    let out = remove_location(&source).unwrap();
    assert_no_location(&out);
    assert_camera_kept(&out);
    assert!(image::load_from_memory(&out).is_ok());
    // Inflate every compressed chunk and search that too.
    let mut pos = 8;
    while pos + 12 <= out.len() {
        let len = u32::from_be_bytes(out[pos..pos + 4].try_into().unwrap()) as usize;
        let data = &out[pos + 8..pos + 8 + len];
        if let Some(at) = data.windows(2).position(|w| w == [0x78, 0x9C]) {
            let mut text = Vec::new();
            std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&data[at..]), &mut text)
                .unwrap();
            assert_no_location(&text);
            let hex_latitude: String = latitude_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert!(!contains(&text, hex_latitude.as_bytes()));
        }
        pos += 12 + len;
    }
}

/// A TIFF file with camera tags, GPS, a GeoTIFF tiepoint and XMP.
fn geotagged_tiff() -> Vec<u8> {
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    let first = ifd(
        &mut tiff,
        &[
            (0x0100, Value::Short(1)),
            (0x0101, Value::Short(1)),
            (0x0102, Value::Short(8)),
            (0x0103, Value::Short(1)),
            (0x0106, Value::Short(1)),
            (0x010F, Value::Ascii("Canon")),
            (0x0110, Value::Ascii("EOS Test")),
            (0x0111, Value::Long(0)),
            (0x0116, Value::Short(1)),
            (0x0117, Value::Long(1)),
            (700, Value::Bytes(xmp_packet())),
            (0x8482, Value::Rational(vec![(777777, 7), (888888, 7)])),
            (0x8769, Value::Long(0)),
            (0x8825, Value::Long(0)),
        ],
    );
    let exif = ifd(
        &mut tiff,
        &[
            (0x829A, Value::Rational(vec![(1, 250)])),
            (0x8827, Value::Short(400)),
        ],
    );
    let gps = ifd(&mut tiff, &[(1, Value::Ascii("N")), (2, latitude())]);
    let pixel = tiff.len() as u32;
    tiff.push(200);
    patch_long(&mut tiff, first, 0x0111, pixel);
    patch_long(&mut tiff, first, 0x8769, exif as u32);
    patch_long(&mut tiff, first, 0x8825, gps as u32);
    tiff
}

#[test]
fn tiff_loses_gps_geotiff_and_xmp_location() {
    let source = geotagged_tiff();
    let out = remove_location(&source).unwrap();
    assert_no_location(&out);
    assert_camera_kept(&out);
    assert!(!contains(&out, &777777u32.to_le_bytes()));
    assert_eq!(
        image::load_from_memory(&out).unwrap().into_luma8().as_raw(),
        &[200]
    );
}

fn webp_with(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut out = plain(image::ImageFormat::WebP);
    for (kind, data) in chunks {
        out.extend(*kind);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out
}

#[test]
fn webp_loses_exif_and_xmp_location() {
    let source = webp_with(&[(b"EXIF", exif_block(None)), (b"XMP ", xmp_packet())]);
    let out = remove_location(&source).unwrap();
    assert_no_location(&out);
    assert!(contains(&out, b"Canon"));
    assert!(image::load_from_memory(&out).is_ok());
}

#[test]
fn formats_that_would_need_re_encoding_are_refused() {
    let out = remove_location(&plain(image::ImageFormat::Gif));
    assert!(out.unwrap_err().contains("without re-encoding"));
    assert!(write_keywords(&plain(image::ImageFormat::Bmp), &["a".into()]).is_err());
}

#[test]
fn keywords_round_trip_without_touching_pixels() {
    let words: Vec<String> = vec!["sea".into(), "Überfahrt <1>".into()];
    for source in [
        plain(image::ImageFormat::Jpeg),
        plain(image::ImageFormat::Png),
        plain(image::ImageFormat::Tiff),
        plain(image::ImageFormat::WebP),
        geotagged_jpeg(),
        geotagged_tiff(),
    ] {
        let out = write_keywords(&source, &words).unwrap();
        let mut read = read_keywords(&out);
        read.sort();
        assert_eq!(read, ["sea", "Überfahrt <1>"]);
        assert_eq!(
            image::load_from_memory(&out).unwrap().into_rgba8(),
            image::load_from_memory(&source).unwrap().into_rgba8()
        );
        let emptied = write_keywords(&out, &[]).unwrap();
        assert!(read_keywords(&emptied).is_empty());
        assert!(!contains(&emptied, b"<rdf:li>sea"));
    }
}

#[test]
fn keyword_writes_keep_location_and_camera_metadata() {
    let out = write_keywords(&geotagged_jpeg(), &["new".into()]).unwrap();
    assert_camera_kept(&out);
    assert!(position(&out).is_some());
    assert!(contains(&out, b"Ann Author"));
    assert!(!contains(&out, b"harbor"));
}

#[test]
fn an_mpf_index_still_points_at_the_second_frame_after_a_keyword_write() {
    let base = plain(image::ImageFormat::Jpeg);
    // Header, one IFD with the MP entry table, two 16-byte records.
    let mut index = b"II*\0\x08\0\0\0".to_vec();
    ifd(&mut index, &[(0xB002, Value::Bytes(vec![0; 32]))]);
    let table = index.len() - 32;
    let mut payload = b"MPF\0".to_vec();
    payload.extend(&index);
    let mut source = with_segments(&base, &[segment(0xE2, &payload)]);
    let header = 2 + 4 + 4;
    let second = (source.len() - header) as u32;
    let first_size = source.len() as u32;
    source.extend(&base);
    for (at, value) in [(4, first_size), (16 + 8, second)] {
        source[header + table + at..header + table + at + 4].copy_from_slice(&value.to_le_bytes());
    }

    let out = write_keywords(&source, &["x".into()]).unwrap();
    let header = out.windows(4).position(|w| w == b"MPF\0").unwrap() + 4;
    let read = |at: usize| {
        u32::from_le_bytes(out[header + table + at..][..4].try_into().unwrap()) as usize
    };
    assert_eq!(&out[header + read(24)..], &base[..]);
    assert_eq!(read(4), out.len() - base.len());
}

#[test]
fn groups_head_each_metadata_family() {
    let rows = group_rows(&geotagged_jpeg());
    let headings: Vec<&str> = rows
        .iter()
        .filter(|(_, v)| v.is_empty())
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(headings, ["EXIF", "TIFF", "XMP", "IPTC", "JFIF", "GPS"]);
    let has = |k: &str, v: &str| rows.iter().any(|(a, b)| a == k && b.contains(v));
    assert!(has("Make", "Canon"));
    assert!(has("ExposureTime", "1/250"));
    assert!(has("City", "Xanadu"));
    assert!(has("Latitude", "37.774747"));
    assert!(has("Altitude", "123.4 m"));
    let png = group_rows(&plain(image::ImageFormat::Png));
    assert!(png.contains(&("PNG".into(), String::new())));
    assert!(png.contains(&("Color type".into(), "RGB".into())));
}

fn pdf_bytes(metadata: bool) -> Vec<u8> {
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages };
    if metadata {
        let id = doc.add_object(Object::Stream(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp_packet(),
        )));
        catalog.set("Metadata", id);
    }
    let root = doc.add_object(catalog);
    doc.trailer.set("Root", root);
    let info = doc.add_object(dictionary! { "Title" => Object::string_literal("Kept") });
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn pdf_keywords_round_trip_in_info_and_xmp() {
    use omni_core::pdf_keywords::{read_keywords, write_keywords};
    for metadata in [false, true] {
        let out = write_keywords(&pdf_bytes(metadata), &["tax".into(), "été".into()]).unwrap();
        let mut read = read_keywords(&out);
        read.sort();
        assert_eq!(read, ["tax", "été"]);
        assert!(contains(&out, b"Kept"));
        assert!(!contains(&out, b"<rdf:li>harbor"));
        assert!(read_keywords(&write_keywords(&out, &[]).unwrap()).is_empty());
    }
}

#[test]
fn pdf_security_rows_name_the_level_and_each_action() {
    use omni_core::pdf_permissions::{PermissionPlan, security_rows};
    let value = |rows: &[(String, String)], key: &str| {
        rows.iter().find(|(k, _)| k == key).unwrap().1.clone()
    };
    let open = security_rows(&pdf_bytes(false));
    assert_eq!(value(&open, "Encryption"), "None");
    assert_eq!(value(&open, "Printing"), "Allowed");

    for password in ["", "open"] {
        let plan = PermissionPlan::new(
            password.into(),
            "owner".into(),
            [true, false, false, false, true],
        )
        .unwrap();
        let locked = plan.apply(&pdf_bytes(false), None).unwrap();
        let rows = security_rows(&locked);
        assert_eq!(value(&rows, "Encryption"), "AES 256-bit", "{password:?}");
        assert_eq!(value(&rows, "Printing"), "Allowed");
        assert_eq!(value(&rows, "Copying"), "Locked");
        assert_eq!(value(&rows, "Annotating"), "Locked");
        assert_eq!(value(&rows, "Assembly"), "Locked");
        assert_eq!(value(&rows, "Form filling"), "Allowed");
        assert!(omni_core::pdf_keywords::write_keywords(&locked, &["a".into()]).is_err());
    }
}

/// Apple's own readers judge the results: `sips` writes the HEIC fixture and
/// the Spotlight importer reads keywords and coordinates back.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::process::Command;

    fn spotlight(path: &std::path::Path) -> String {
        let out = Command::new("/usr/bin/mdimport")
            .args(["-t", "-d3"])
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    }

    #[test]
    fn spotlight_reads_written_keywords_and_no_removed_location() {
        let dir = tempfile::tempdir().unwrap();
        for (name, source) in [
            ("a.jpg", geotagged_jpeg()),
            ("a.png", plain(image::ImageFormat::Png)),
            ("a.tiff", geotagged_tiff()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                write_keywords(&source, &["zebrafish".into()]).unwrap(),
            )
            .unwrap();
            let report = spotlight(&path);
            assert!(report.contains("zebrafish"), "{name}: {report}");
        }
        let path = dir.path().join("geo.jpg");
        std::fs::write(&path, geotagged_jpeg()).unwrap();
        assert!(spotlight(&path).contains("kMDItemLatitude"));
        std::fs::write(&path, remove_location(&geotagged_jpeg()).unwrap()).unwrap();
        let report = spotlight(&path);
        assert!(!report.contains("kMDItemLatitude"), "{report}");
        assert!(!report.contains("Xanadu"), "{report}");
        assert!(report.contains("EOS Test"), "{report}");
    }

    #[test]
    fn heic_loses_its_location_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (jpeg, heic) = (dir.path().join("a.jpg"), dir.path().join("a.heic"));
        std::fs::write(&jpeg, geotagged_jpeg()).unwrap();
        let made = Command::new("/usr/bin/sips")
            .args(["-s", "format", "heic"])
            .arg(&jpeg)
            .arg("--out")
            .arg(&heic)
            .output()
            .unwrap();
        assert!(made.status.success());
        let source = std::fs::read(&heic).unwrap();
        assert!(position(&source).is_some(), "sips kept the GPS fields");
        let out = remove_location(&source).unwrap();
        assert_eq!(out.len(), source.len());
        assert_eq!(position(&out), None);
        std::fs::write(&heic, &out).unwrap();
        let report = spotlight(&heic);
        assert!(!report.contains("kMDItemLatitude"), "{report}");
        assert!(!report.contains("Xanadu"), "{report}");
        assert!(report.contains("EOS Test"), "{report}");
    }
}
