use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use super::*;
use crate::jobs::JobStage;

fn package(path: &Path, members: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, text) in members {
        let method = match *name {
            "mimetype" => zip::CompressionMethod::Stored,
            _ => zip::CompressionMethod::Deflated,
        };
        let options = zip::write::SimpleFileOptions::default().compression_method(method);
        zip.start_file(*name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.set_comment("kept");
    zip.finish().unwrap();
}

/// Name and compressed bytes of every member, in order.
fn members(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|index| {
            let mut entry = zip.by_index_raw(index).unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (entry.name().to_owned(), bytes)
        })
        .collect()
}

fn text(path: &Path, name: &str) -> String {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut out = String::new();
    zip.by_name(name).unwrap().read_to_string(&mut out).unwrap();
    out
}

fn changed(before: &Path, after: &Path) -> Vec<String> {
    let (before, after) = (members(before), members(after));
    assert_eq!(
        before.iter().map(|m| &m.0).collect::<Vec<_>>(),
        after.iter().map(|m| &m.0).collect::<Vec<_>>()
    );
    before
        .into_iter()
        .zip(after)
        .filter(|(a, b)| a.1 != b.1)
        .map(|(a, _)| a.0)
        .collect()
}

fn patch(fields: &[(EditField, &str)]) -> MetadataPatch {
    let mut patch = MetadataPatch::default();
    for (field, value) in fields {
        patch.set(*field, value);
    }
    patch
}

fn strip(scope: StripScope) -> MetadataPatch {
    MetadataPatch {
        strip: Some(scope),
        ..Default::default()
    }
}

fn staged(source: &Path, patch: &MetadataPatch) -> Result<(JobStage, PathBuf), String> {
    let stage = JobStage::beside(source).unwrap();
    let staged = stage_edited(source, patch, native_image_writer(), &stage)?;
    Ok((stage, staged))
}

fn read(path: &Path) -> std::collections::BTreeMap<EditField, String> {
    read_editable(path, native_image_writer()).unwrap()
}

const CORE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>Old</dc:title><dc:creator>Ann</dc:creator><cp:lastModifiedBy>Ann</cp:lastModifiedBy><dcterms:created xsi:type="dcterms:W3CDTF">2020-01-01T00:00:00Z</dcterms:created></cp:coreProperties>"#;
const APP: &str = r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Word</Application><Company>Acme</Company></Properties>"#;
const META: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>Old</dc:title><meta:initial-creator>Ann</meta:initial-creator><meta:keyword>one</meta:keyword><meta:keyword>two</meta:keyword><meta:document-statistic meta:page-count="1"/></office:meta></office:document-meta>"#;
const CONTAINER: &str = r#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OPS/content.opf"/></rootfiles></container>"#;
const OPF: &str = r##"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="id">urn:x</dc:identifier><dc:title>Old</dc:title><dc:language>en</dc:language><dc:creator id="a1">Ann</dc:creator><dc:creator id="a2">Bea</dc:creator><meta refines="#a2" property="role">edt</meta></metadata><manifest/><spine/></package>"##;

fn office(dir: &Path, extension: &str) -> PathBuf {
    let path = dir.join(format!("a.{extension}"));
    package(
        &path,
        &[
            ("[Content_Types].xml", "<Types/>"),
            ("docProps/core.xml", CORE),
            ("docProps/app.xml", APP),
            ("body/content.xml", "<body>text</body>"),
            ("media/image1.png", "not really a png"),
        ],
    );
    path
}

fn open_document(dir: &Path, extension: &str) -> PathBuf {
    let path = dir.join(format!("a.{extension}"));
    package(
        &path,
        &[
            ("mimetype", "application/vnd.oasis.opendocument.text"),
            ("content.xml", "<body>text</body>"),
            ("meta.xml", META),
            ("Pictures/a.png", "pixels"),
        ],
    );
    path
}

fn epub(dir: &Path) -> PathBuf {
    let path = dir.join("a.epub");
    package(
        &path,
        &[
            ("mimetype", "application/epub+zip"),
            ("META-INF/container.xml", CONTAINER),
            ("OPS/content.opf", OPF),
            ("OPS/chapter.xhtml", "<html/>"),
        ],
    );
    path
}

#[test]
fn every_package_format_changes_only_its_metadata_part() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (office(dir.path(), "docx"), "docProps/core.xml"),
        (office(dir.path(), "xlsx"), "docProps/core.xml"),
        (office(dir.path(), "pptx"), "docProps/core.xml"),
        (open_document(dir.path(), "odt"), "meta.xml"),
        (open_document(dir.path(), "ods"), "meta.xml"),
        (open_document(dir.path(), "odp"), "meta.xml"),
        (epub(dir.path()), "OPS/content.opf"),
    ];
    for (source, part) in cases {
        let before = std::fs::read(&source).unwrap();
        let (_stage, out) = staged(
            &source,
            &patch(&[
                (EditField::Title, "New <&> title"),
                (EditField::Description, "Line one\nline two"),
                (EditField::Keywords, "red, green"),
            ]),
        )
        .unwrap();
        assert_eq!(changed(&source, &out), [part], "{source:?}");
        let values = read(&out);
        assert_eq!(values[&EditField::Title], "New <&> title");
        assert_eq!(values[&EditField::Description], "Line one\nline two");
        assert_eq!(values[&EditField::Keywords], "red, green");
        assert_eq!(
            values[&EditField::Author],
            read(&source)[&EditField::Author]
        );
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }
}

#[test]
fn untouched_elements_keep_their_exact_markup() {
    let dir = tempfile::tempdir().unwrap();
    let source = office(dir.path(), "docx");
    let (_stage, out) = staged(&source, &patch(&[(EditField::Title, "New")])).unwrap();
    assert_eq!(
        text(&out, "docProps/core.xml"),
        CORE.replace(">Old<", ">New<")
    );
    let zip = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
    assert_eq!(zip.comment(), b"kept");
}

#[test]
fn a_blank_value_clears_the_element() {
    let dir = tempfile::tempdir().unwrap();
    let source = office(dir.path(), "docx");
    let (_stage, out) = staged(&source, &patch(&[(EditField::Author, " ")])).unwrap();
    assert!(!text(&out, "docProps/core.xml").contains("dc:creator"));
}

#[test]
fn stripping_packages_keeps_only_what_the_format_requires() {
    let dir = tempfile::tempdir().unwrap();
    let docx = office(dir.path(), "docx");
    let (_a, out) = staged(&docx, &strip(StripScope::AllPersonal)).unwrap();
    assert!(read(&out).is_empty());
    assert!(!text(&out, "docProps/core.xml").contains("2020"));
    let app = text(&out, "docProps/app.xml");
    assert!(app.contains("Word") && !app.contains("Acme"));
    assert_eq!(
        changed(&docx, &out),
        ["docProps/core.xml", "docProps/app.xml"]
    );

    let odt = open_document(dir.path(), "odt");
    let (_b, out) = staged(&odt, &strip(StripScope::AllPersonal)).unwrap();
    assert!(read(&out).is_empty());
    assert!(text(&out, "meta.xml").contains("document-statistic"));

    let book = epub(dir.path());
    let (_c, out) = staged(&book, &strip(StripScope::AllPersonal)).unwrap();
    let opf = text(&out, "OPS/content.opf");
    for kept in ["urn:x", "Old", ">en<"] {
        assert!(opf.contains(kept), "{opf}");
    }
    assert!(!opf.contains("Ann") && !opf.contains("Bea") && !opf.contains("refines"));
}

#[test]
fn stripping_empties_custom_properties_and_drops_thumbnails() {
    let dir = tempfile::tempdir().unwrap();
    let docx = dir.path().join("a.docx");
    package(
        &docx,
        &[
            (
                "[Content_Types].xml",
                r#"<Types><Override PartName="/docProps/thumbnail.jpeg" ContentType="image/jpeg"/><Override PartName="/docProps/core.xml" ContentType="x"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<Relationships><Relationship Id="t" Target="docProps/thumbnail.jpeg"/><Relationship Id="c" Target="docProps/core.xml"/></Relationships>"#,
            ),
            ("docProps/core.xml", CORE),
            (
                "docProps/custom.xml",
                r#"<Properties><property name="Client"><v>SecretClient</v></property></Properties>"#,
            ),
            ("docProps/thumbnail.jpeg", "first page"),
            ("word/document.xml", "<d/>"),
        ],
    );
    let (_stage, out) = staged(&docx, &strip(StripScope::AllPersonal)).unwrap();
    let names: Vec<_> = members(&out).into_iter().map(|m| m.0).collect();
    assert!(!names.iter().any(|n| n.contains("thumbnail")), "{names:?}");
    assert!(!text(&out, "docProps/custom.xml").contains("SecretClient"));
    for part in ["_rels/.rels", "[Content_Types].xml"] {
        let xml = text(&out, part);
        assert!(
            !xml.contains("thumbnail") && xml.contains("core.xml"),
            "{xml}"
        );
    }

    let odt = dir.path().join("a.odt");
    package(
        &odt,
        &[
            ("mimetype", "application/vnd.oasis.opendocument.text"),
            ("meta.xml", META),
            ("Thumbnails/thumbnail.png", "first page"),
            (
                "META-INF/manifest.xml",
                r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><manifest:file-entry manifest:full-path="Thumbnails/thumbnail.png"/><manifest:file-entry manifest:full-path="meta.xml"/></manifest:manifest>"#,
            ),
        ],
    );
    let (_stage, out) = staged(&odt, &strip(StripScope::AllPersonal)).unwrap();
    assert!(!members(&out).iter().any(|m| m.0.starts_with("Thumbnails/")));
    let manifest = text(&out, "META-INF/manifest.xml");
    assert!(!manifest.contains("Thumbnails") && manifest.contains("meta.xml"));
}

#[test]
fn a_jpeg_with_appended_pictures_is_reported_before_a_strip() {
    let dir = tempfile::tempdir().unwrap();
    let one = [0xFF, 0xD8, 0xFF, 0xD9];
    let plain = dir.path().join("plain.jpg");
    std::fs::write(&plain, one).unwrap();
    assert!(!strip_drops_images(&plain));
    let gain = dir.path().join("hdr.jpg");
    std::fs::write(&gain, [&one[..], &[0xFF, 0xD8, 0xFF, 0xD9]].concat()).unwrap();
    assert!(strip_drops_images(&gain));
}

#[test]
fn epub_authors_reuse_elements_and_drop_orphaned_refinements() {
    let dir = tempfile::tempdir().unwrap();
    let book = epub(dir.path());
    assert_eq!(read(&book)[&EditField::Author], "Ann; Bea");
    let (_a, out) = staged(&book, &patch(&[(EditField::Author, "Cal")])).unwrap();
    let opf = text(&out, "OPS/content.opf");
    assert!(
        opf.contains(r#"<dc:creator id="a1">Cal</dc:creator>"#),
        "{opf}"
    );
    assert!(!opf.contains("Bea") && !opf.contains("refines"));
    let (_b, out) = staged(&book, &patch(&[(EditField::Publisher, "Press")])).unwrap();
    assert_eq!(read(&out)[&EditField::Publisher], "Press");
}

#[test]
fn refusals_leave_nothing_to_publish() {
    let dir = tempfile::tempdir().unwrap();
    let book = epub(dir.path());
    assert!(staged(&book, &patch(&[(EditField::Title, "")])).is_err());
    assert!(staged(&book, &strip(StripScope::GpsOnly)).is_err());
    assert!(staged(&book, &patch(&[(EditField::DateTaken, "2020-01-01 00:00")])).is_err());

    let signed = dir.path().join("signed.docx");
    package(
        &signed,
        &[
            ("docProps/core.xml", CORE),
            ("_xmlsignatures/sig1.xml", "<s/>"),
        ],
    );
    let error = staged(&signed, &patch(&[(EditField::Title, "x")]))
        .err()
        .unwrap();
    assert!(error.contains("signed"), "{error}");

    let bare = dir.path().join("bare.docx");
    package(&bare, &[("word/document.xml", "<d/>")]);
    assert!(staged(&bare, &patch(&[(EditField::Title, "x")])).is_err());

    let junk = dir.path().join("junk.jpg");
    std::fs::write(&junk, b"not an image").unwrap();
    assert!(staged(&junk, &patch(&[(EditField::Title, "x")])).is_err());
}

/// Real ImageIO over fixtures carrying camera, author and position tags.
#[cfg(target_os = "macos")]
mod imageio {
    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL};
    use objc2_image_io::{CGImageDestination, CGImageSource};

    use super::*;

    fn dict(rows: &[(&str, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
        let keys: Vec<_> = rows.iter().map(|r| CFString::from_str(r.0)).collect();
        let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
        let values: Vec<&CFType> = rows.iter().map(|r| r.1).collect();
        CFDictionary::from_slices(&keys, &values)
    }

    fn fixture(dir: &Path, extension: &str, orientation: i32) -> PathBuf {
        let uti = match extension {
            "jpg" => "public.jpeg",
            "png" => "public.png",
            "tiff" => "public.tiff",
            _ => "public.heic",
        };
        let plain = dir.join("pixels.png");
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 * 3, y as u8 * 5, 120]))
            .save(&plain)
            .unwrap();
        let path = dir.join(format!("a.{extension}"));
        let text = CFString::from_str;
        let number = CFNumber::new_f64;
        let exif = dict(&[
            ("DateTimeOriginal", &text("2020:01:02 03:04:05")),
            ("FNumber", &number(2.8)),
            ("LensModel", &text("RF50")),
            ("UserComment", &text("secret")),
        ]);
        let tiff = dict(&[
            ("Make", &text("Canon")),
            ("Model", &text("R5")),
            ("Artist", &text("Ann")),
            ("Copyright", &text("(c) Ann")),
        ]);
        let gps = dict(&[
            ("Latitude", &number(12.5)),
            ("LatitudeRef", &text("N")),
            ("Longitude", &number(7.25)),
            ("LongitudeRef", &text("E")),
        ]);
        let maker = dict(&[("1", &number(14.0))]);
        let orientation = CFNumber::new_i32(orientation);
        let properties = dict(&[
            ("{Exif}", exif.as_opaque()),
            ("{TIFF}", tiff.as_opaque()),
            ("{GPS}", gps.as_opaque()),
            ("{MakerApple}", maker.as_opaque()),
            ("Orientation", &orientation),
        ]);
        unsafe {
            let source =
                CGImageSource::with_url(&CFURL::from_file_path(&plain).unwrap(), None).unwrap();
            let pixels = source.image_at_index(0, None).unwrap();
            let url = CFURL::from_file_path(&path).unwrap();
            let destination = CGImageDestination::with_url(&url, &text(uti), 1, None).unwrap();
            destination.add_image(&pixels, Some(properties.as_opaque()));
            assert!(destination.finalize());
        }
        path
    }

    fn pixels(path: &Path) -> Vec<u8> {
        unsafe {
            let source =
                CGImageSource::with_url(&CFURL::from_file_path(path).unwrap(), None).unwrap();
            let image = source.image_at_index(0, None).unwrap();
            let provider = objc2_core_graphics::CGImage::data_provider(Some(&image)).unwrap();
            objc2_core_graphics::CGDataProvider::data(Some(&provider))
                .unwrap()
                .to_vec()
        }
    }

    /// The compressed scan of a JPEG: everything from the first SOS on.
    fn scan(path: &Path) -> Vec<u8> {
        let bytes = std::fs::read(path).unwrap();
        let (segments, end) = crate::image_container::jpeg_image(&bytes, 0).unwrap();
        let start = segments.iter().find(|s| s.marker == 0xDA).unwrap().start;
        bytes[start..end].to_vec()
    }

    fn rows(path: &Path) -> String {
        format!(
            "{:?}",
            crate::metadata_groups::group_rows(&std::fs::read(path).unwrap())
        )
    }

    const FORMATS: [&str; 4] = ["jpg", "png", "tiff", "heic"];

    #[test]
    fn edits_replace_only_the_named_tags_without_recompressing() {
        for extension in FORMATS {
            let dir = tempfile::tempdir().unwrap();
            let source = fixture(dir.path(), extension, 6);
            let edit = patch(&[
                (EditField::Title, "Harbour"),
                (EditField::Description, "Boats"),
                (EditField::Author, "Bob; Cy"),
                (EditField::Copyright, "(c) Bob"),
                (EditField::Keywords, "sea, boat"),
                (EditField::DateTaken, "2021-02-03 04:05:06"),
            ]);
            let (_stage, out) =
                staged(&source, &edit).unwrap_or_else(|e| panic!("{extension}: {e}"));
            let values = read(&out);
            assert_eq!(values[&EditField::Title], "Harbour", "{extension}");
            assert_eq!(values[&EditField::Author], "Bob; Cy", "{extension}");
            assert_eq!(values[&EditField::Copyright], "(c) Bob", "{extension}");
            assert_eq!(values[&EditField::Keywords], "sea, boat", "{extension}");
            assert_eq!(pixels(&source), pixels(&out), "{extension}");
            assert_eq!(
                crate::media_transforms::exif_orientation(&out),
                6,
                "{extension}"
            );
            if extension == "jpg" {
                assert_eq!(scan(&source), scan(&out));
            }
            let held = rows(&out);
            for kept in ["Canon", "R5", "RF50"] {
                assert!(held.contains(kept), "{extension} lost {kept}: {held}");
            }
            assert!(
                crate::image_location::position(&std::fs::read(&out).unwrap()).is_some(),
                "{extension}"
            );

            let (_stage, cleared) = staged(
                &out,
                &patch(&[(EditField::Author, ""), (EditField::Title, "")]),
            )
            .unwrap_or_else(|e| panic!("{extension}: {e}"));
            let values = read(&cleared);
            assert!(!values.contains_key(&EditField::Author), "{extension}");
            assert!(!values.contains_key(&EditField::Title), "{extension}");
            assert_eq!(values[&EditField::Copyright], "(c) Bob", "{extension}");
        }
    }

    #[test]
    fn gps_only_strip_keeps_camera_copyright_and_pixels() {
        for extension in FORMATS {
            let dir = tempfile::tempdir().unwrap();
            let source = fixture(dir.path(), extension, 6);
            assert!(
                crate::image_location::position(&std::fs::read(&source).unwrap()).is_some(),
                "{extension} fixture has no position"
            );
            let (_stage, out) = staged(&source, &strip(StripScope::GpsOnly))
                .unwrap_or_else(|e| panic!("{extension}: {e}"));
            assert_eq!(pixels(&source), pixels(&out), "{extension}");
            assert!(crate::image_location::position(&std::fs::read(&out).unwrap()).is_none());
            let held = rows(&out);
            for kept in ["Canon", "R5", "RF50"] {
                assert!(held.contains(kept), "{extension} lost {kept}: {held}");
            }
            assert_eq!(read(&out)[&EditField::Copyright], "(c) Ann", "{extension}");
        }
    }

    #[test]
    fn stripping_everything_removes_author_camera_and_position() {
        for extension in FORMATS {
            for orientation in [1, 6] {
                let dir = tempfile::tempdir().unwrap();
                let source = fixture(dir.path(), extension, orientation);
                let mut all = patch(&[(EditField::Copyright, "(c) New")]);
                all.strip = Some(StripScope::AllPersonal);
                for patch in [strip(StripScope::AllPersonal), all] {
                    let (_stage, out) = staged(&source, &patch)
                        .unwrap_or_else(|e| panic!("{extension} {orientation}: {e}"));
                    assert_eq!(pixels(&source), pixels(&out), "{extension}");
                    let bytes = std::fs::read(&out).unwrap();
                    for gone in ["secret", "Canon", "RF50", "Ann"] {
                        assert!(
                            memchr::memmem::find(&bytes, gone.as_bytes()).is_none(),
                            "{extension} kept {gone}"
                        );
                    }
                    assert!(crate::image_location::position(&bytes).is_none());
                    assert_eq!(
                        crate::media_transforms::exif_orientation(&out),
                        orientation as u8,
                        "{extension}"
                    );
                    assert_eq!(
                        read(&out).get(&EditField::Copyright),
                        patch.fields.get(&EditField::Copyright).map(|_| {
                            static NEW: std::sync::LazyLock<String> =
                                std::sync::LazyLock::new(|| "(c) New".into());
                            &*NEW
                        }),
                        "{extension}"
                    );
                }
            }
        }
    }

    #[test]
    fn png_text_the_editor_does_not_name_survives() {
        let dir = tempfile::tempdir().unwrap();
        let source = fixture(dir.path(), "png", 1);
        let bytes = std::fs::read(&source).unwrap();
        let chunk = crate::image_container::png_chunk(b"tEXt", b"Recipe\0keep me");
        let at = bytes.len() - 12;
        std::fs::write(&source, [&bytes[..at], &chunk, &bytes[at..]].concat()).unwrap();
        let (_stage, out) = staged(&source, &patch(&[(EditField::Title, "T")])).unwrap();
        let written = std::fs::read(&out).unwrap();
        assert!(memchr::memmem::find(&written, b"keep me").is_some());
    }

    #[test]
    fn webp_strips_chunks_and_refuses_field_edits() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.webp");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(&source)
            .unwrap();
        let mut bytes = std::fs::read(&source).unwrap();
        bytes.extend(b"XMP \x06\0\0\0secret");
        let size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&source, &bytes).unwrap();
        let (_stage, out) = staged(&source, &strip(StripScope::AllPersonal)).unwrap();
        assert!(memchr::memmem::find(&std::fs::read(&out).unwrap(), b"secret").is_none());
        assert_eq!(pixels(&source), pixels(&out));
        assert!(staged(&source, &patch(&[(EditField::Title, "x")])).is_err());
    }
}
