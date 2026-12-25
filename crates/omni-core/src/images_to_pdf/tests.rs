use super::*;
use lopdf::Document;
use std::path::PathBuf;

fn layout(page: PageSize, orientation: Orientation, margin: Margin) -> Layout {
    Layout {
        page,
        orientation,
        margin,
    }
}

/// A 40×20 JPEG, optionally tagged with an EXIF orientation.
fn jpeg(dir: &Path, name: &str, orientation: Option<u16>) -> PathBuf {
    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(40, 20, image::Rgb([200, 30, 30]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    if let Some(orientation) = orientation {
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        exif.extend(orientation.to_be_bytes());
        exif.extend([0; 6]);
        let mut segment = vec![0xff, 0xe1];
        segment.extend((exif.len() as u16 + 2).to_be_bytes());
        segment.extend(exif);
        bytes.splice(2..2, segment);
    }
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// Each page's size, content stream and image stream.
fn pages(pdf: &[u8]) -> Vec<((f32, f32), String, lopdf::Stream)> {
    let doc = Document::load_mem(pdf).unwrap();
    doc.get_pages()
        .into_values()
        .map(|id| {
            let page = doc.get_dictionary(id).unwrap();
            let media = page.get(b"MediaBox").unwrap().as_array().unwrap();
            let size = (media[2].as_float().unwrap(), media[3].as_float().unwrap());
            let content = String::from_utf8(doc.get_page_content(id)).unwrap();
            let image = page
                .get(b"Resources")
                .and_then(Object::as_dict)
                .and_then(|r| r.get(b"XObject"))
                .and_then(Object::as_dict)
                .and_then(|x| x.get(b"Im0"))
                .and_then(Object::as_reference)
                .unwrap();
            let image = doc.get_object(image).unwrap().as_stream().unwrap().clone();
            (size, content, image)
        })
        .collect()
}

#[test]
fn fit_pages_are_the_image_plus_margins() {
    let placed = layout(PageSize::Fit, Orientation::Auto, Margin::Small).place(400.0, 200.0);
    assert_eq!(placed.page, (436.0, 236.0));
    assert_eq!((placed.x, placed.y), (18.0, 18.0));
    assert_eq!((placed.width, placed.height), (400.0, 200.0));
}

#[test]
fn paper_follows_the_image_unless_told_otherwise() {
    let auto = layout(PageSize::Letter, Orientation::Auto, Margin::Large);
    assert_eq!(auto.place(400.0, 200.0).page, (792.0, 612.0));
    assert_eq!(auto.place(200.0, 400.0).page, (612.0, 792.0));
    let portrait = layout(PageSize::Letter, Orientation::Portrait, Margin::Large);
    let placed = portrait.place(400.0, 200.0);
    assert_eq!(placed.page, (612.0, 792.0));
    assert_eq!((placed.width, placed.height), (468.0, 234.0));
    assert_eq!((placed.x, placed.y), (72.0, 279.0));
    let a4 = layout(PageSize::A4, Orientation::Landscape, Margin::None);
    assert_eq!(a4.place(200.0, 400.0).page, (841.89, 595.28));
}

#[test]
fn every_exif_orientation_lands_the_stored_corner_where_it_shows() {
    let placed = Placement {
        page: (100.0, 100.0),
        x: 0.0,
        y: 0.0,
        width: 10.0,
        height: 20.0,
    };
    // Where the stored top-left pixel (unit point 0,1) is drawn.
    let corner = |o| {
        let [_, _, c, d, e, f] = placed.matrix(o);
        (c + e, d + f)
    };
    let shown = [
        (0.0, 20.0),
        (10.0, 20.0),
        (10.0, 0.0),
        (0.0, 0.0),
        (0.0, 20.0),
        (10.0, 20.0),
        (10.0, 0.0),
        (0.0, 0.0),
    ];
    for (index, expected) in shown.into_iter().enumerate() {
        assert_eq!(
            corner(index as u8 + 1),
            expected,
            "orientation {}",
            index + 1
        );
    }
}

#[test]
fn a_jpeg_keeps_its_scan_loses_its_metadata_and_is_turned_by_its_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let path = jpeg(dir.path(), "turned.jpg", Some(6));
    let pdf = write(&[&path], &Layout::default(), &|| false).unwrap();
    let pages = pages(&pdf);
    let (size, content, image) = &pages[0];
    assert_eq!(*size, (20.0, 40.0));
    let original = std::fs::read(&path).unwrap();
    let (clean, removed) =
        crate::media_transforms::strip_jpeg_metadata_lossless(&original).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(image.content, clean);
    assert!(!image.content.windows(4).any(|w| w == b"Exif"));
    assert_eq!(
        image.dict.get(b"Filter").unwrap().as_name().unwrap(),
        b"DCTDecode"
    );
    assert!(content.starts_with("q 0.0000 -40.0000 20.0000 0.0000 0.0000 40.0000 cm"));
}

#[test]
fn transparency_flattens_onto_white_and_order_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let clear = dir.path().join("clear.png");
    image::RgbaImage::from_pixel(3, 5, image::Rgba([0, 0, 0, 0]))
        .save(&clear)
        .unwrap();
    let photo = jpeg(dir.path(), "photo.jpg", None);
    let pdf = write(&[&clear, &photo], &Layout::default(), &|| false).unwrap();
    let mut pages = pages(&pdf);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].0, (3.0, 5.0));
    assert_eq!(pages[1].0, (40.0, 20.0));
    pages[0].2.decompress().ok();
    assert_eq!(pages[0].2.content, vec![255; 3 * 5 * 3]);
}

#[test]
fn svg_pages_keep_the_drawing_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.svg");
    std::fs::write(
        &path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><image href="https://example.com/x.png" width="9" height="9"/></svg>"##,
    )
    .unwrap();
    let pdf = write(&[&path], &Layout::default(), &|| false).unwrap();
    let pages = pages(&pdf);
    assert_eq!(pages[0].0, (100.0, 50.0));
    let width = pages[0].2.dict.get(b"Width").unwrap().as_i64().unwrap();
    assert_eq!(width, 2400);
}

#[cfg(target_os = "macos")]
#[test]
fn every_tiff_page_becomes_a_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.tiff");
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = tiff::encoder::TiffEncoder::new(file).unwrap();
    for (w, h) in [(4, 2), (2, 6), (3, 3)] {
        encoder
            .write_image::<tiff::encoder::colortype::RGB8>(w, h, &vec![9; (w * h * 3) as usize])
            .unwrap();
    }
    drop(encoder);
    let pdf = write(&[&path], &Layout::default(), &|| false).unwrap();
    let sizes: Vec<_> = pages(&pdf).into_iter().map(|p| p.0).collect();
    assert_eq!(sizes, [(4.0, 2.0), (2.0, 6.0), (3.0, 3.0)]);
}

#[test]
fn over_cap_images_and_cancellation_refuse() {
    let dir = tempfile::tempdir().unwrap();
    // A PNG header claiming 10000×6000: refused before any pixel is read.
    let huge = dir.path().join("huge.png");
    image::GrayImage::new(10_000, 6_000).save(&huge).unwrap();
    let error = write(&[&huge], &Layout::default(), &|| false).unwrap_err();
    assert_eq!(
        error,
        format!("huge.png: {}", crate::image_encode::TOO_LARGE)
    );
    let photo = jpeg(dir.path(), "photo.jpg", None);
    let error = write(&[&photo], &Layout::default(), &|| true).unwrap_err();
    assert_eq!(error, "Cancelled");
}

/// Phones append further pictures, with their own location, after the image.
#[test]
fn nothing_after_the_end_of_a_jpeg_travels_into_the_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let path = jpeg(dir.path(), "phone.jpg", None);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend(b"\xff\xd8\xff\xe1\x00\x10Exif-GPS-secret\xff\xd9");
    std::fs::write(&path, bytes).unwrap();
    let pdf = write(&[&path], &Layout::default(), &|| false).unwrap();
    assert!(!pdf.windows(10).any(|w| w == b"GPS-secret"));
    assert!(pages(&pdf)[0].2.content.ends_with(&[0xff, 0xd9]));
}
