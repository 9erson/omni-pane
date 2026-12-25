use std::io::Write;

use super::*;

fn png(width: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, 4, image::Rgba([10, 20, 30, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn jpeg(width: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(width, 4, image::Rgb([200, 20, 30]))
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

fn cbz(path: &Path, members: &[(&str, Vec<u8>)]) {
    let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, bytes) in members {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

/// A minimal stored RAR 4 archive; no RAR writer exists to build one.
fn cbr(path: &Path, members: &[(&str, Vec<u8>)]) {
    fn block(out: &mut Vec<u8>, kind: u8, flags: u16, body: &[u8]) {
        let mut head = vec![kind];
        head.extend(flags.to_le_bytes());
        head.extend((7 + body.len() as u16).to_le_bytes());
        head.extend(body);
        out.extend((crc32fast::hash(&head) as u16).to_le_bytes());
        out.extend(head);
    }
    let mut out = b"Rar!\x1a\x07\x00".to_vec();
    block(&mut out, 0x73, 0, &[0; 6]);
    for (name, data) in members {
        let mut body = Vec::new();
        body.extend((data.len() as u32).to_le_bytes());
        body.extend((data.len() as u32).to_le_bytes());
        body.push(3);
        body.extend(crc32fast::hash(data).to_le_bytes());
        body.extend(0x5821_0000u32.to_le_bytes());
        body.push(20);
        body.push(0x30);
        body.extend((name.len() as u16).to_le_bytes());
        body.extend(0o100644u32.to_le_bytes());
        body.extend(name.as_bytes());
        block(&mut out, 0x74, 0x8000, &body);
        out.extend(data);
    }
    block(&mut out, 0x7b, 0x4000, &[]);
    std::fs::write(path, out).unwrap();
}

fn members() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("p10.png", png(10)),
        ("p2.jpg", jpeg(2)),
        ("notes.txt", b"hi".to_vec()),
        ("__MACOSX/p1.png", png(1)),
        ("../evil.png", png(3)),
    ]
}

#[test]
fn zip_and_rar_comics_list_and_read_pages_in_natural_order() {
    let dir = tempfile::tempdir().unwrap();
    for (name, build) in [
        ("a.cbz", cbz as fn(&Path, &[(&str, Vec<u8>)])),
        ("a.cbr", cbr),
    ] {
        let path = dir.path().join(name);
        build(&path, &members());
        let before = std::fs::read(&path).unwrap();
        assert_eq!(open(&path).unwrap().pages, ["p2.jpg", "p10.png"], "{name}");
        assert_eq!(decode_page(&path, 0, None).unwrap().width(), 2);
        assert_eq!(decode_page(&path, 1, Some(5)).unwrap().width(), 5);
        assert!(comic_label(&path).is_some());

        let pdf = export_pdf(&path, &mut |_, _| Ok(())).unwrap();
        assert_eq!(
            lopdf::Document::load_mem(&pdf).unwrap().get_pages().len(),
            2
        );

        std::fs::write(dir.path().join("a-001.png"), b"mine").unwrap();
        let out = export_pngs(&path, dir.path(), "a", None, &mut |_, _| Ok(())).unwrap();
        assert_eq!(image::open(&out[1]).unwrap().width(), 10);
        assert_eq!(
            std::fs::read(dir.path().join("a-001.png")).unwrap(),
            b"mine"
        );
        for file in out {
            std::fs::remove_file(file).unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), before, "source untouched");
    }
}

#[test]
fn hostile_or_empty_comics_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.cbz");
    cbz(&path, &[("readme.txt", b"no".to_vec())]);
    assert!(open(&path).is_err());
    cbz(&path, &[("a.png", b"not an image".to_vec())]);
    assert!(read_page(&path, 0).is_err());
    assert!(
        Listing::default()
            .add("big.png", MAX_PAGE_BYTES + 1, true)
            .is_err()
    );
    let mut full = Listing {
        total: MAX_TOTAL_BYTES,
        ..Listing::default()
    };
    assert!(full.add("a.png", 1, true).is_err());
    std::fs::write(&path, b"plain").unwrap();
    assert_eq!(comic_label(&path), None);
}
