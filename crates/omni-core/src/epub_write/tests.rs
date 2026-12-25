use std::io::Read;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::pager::{ChapterContent, epub_book, epub_chapter_content};

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 1, 2, 3, 4];

fn meta(title: &str, author: &str, language: &str) -> Metadata {
    Metadata {
        title: title.into(),
        author: author.into(),
        language: language.into(),
    }
}

fn saved(bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

fn plain(path: &Path, member: &str) -> String {
    match epub_chapter_content(path, member, &AtomicBool::new(false)).unwrap() {
        ChapterContent::Available { plain, .. } => plain,
        ChapterContent::Unavailable => panic!("{member} unavailable"),
    }
}

#[test]
fn markdown_book_reopens_with_chapters_toc_metadata_and_cover() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pic.png"), PNG).unwrap();
    let md = "# One\n\nHello 漢字 🎉 & <b>raw</b>\n\n![a](pic.png)\n\n![remote](http://x/y.png)\n\n# Two\n\nWorld\n";
    let source = markdown_source(md, Some(dir.path()));
    assert_eq!(source.images.len(), 1);
    let cover = Image::new("c", PNG.to_vec()).unwrap();
    let bytes = write_epub(&source, &meta("My Book", "Ann", "ja"), Some(&cover)).unwrap();

    let mut zip = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    {
        let mut first = zip.by_index(0).unwrap();
        assert_eq!(first.name(), "mimetype");
        assert_eq!(first.compression(), zip::CompressionMethod::Stored);
        let mut text = String::new();
        first.read_to_string(&mut text).unwrap();
        assert_eq!(text, "application/epub+zip");
    }
    for name in zip.file_names().map(str::to_owned).collect::<Vec<_>>() {
        if name.ends_with(".xhtml") || name.ends_with(".opf") || name.ends_with(".xml") {
            let mut text = String::new();
            zip.by_name(&name)
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            let text = text.replace("<!DOCTYPE html>", "");
            roxmltree::Document::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
    assert!(zip.by_name("OEBPS/images/cover.png").is_ok());

    let (_dir, path) = saved(&bytes);
    let book = epub_book(&path, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some("My Book"));
    assert_eq!(book.authors, ["Ann"]);
    assert_eq!(book.language.as_deref(), Some("ja"));
    assert_eq!(book.unsafe_links, 0);
    let titles: Vec<_> = book.toc.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Cover", "One", "Two"]);
    assert_eq!(book.chapters.len(), 3);
    let first = plain(&path, &book.chapters[1].path);
    assert!(first.contains("Hello 漢字 🎉 & <b>raw</b>"), "{first}");
    assert!(plain(&path, &book.chapters[2].path).contains("World"));
}

#[test]
fn one_top_heading_splits_at_the_second_level() {
    let source = markdown_source("# Book\n\nIntro\n\n## A\n\nx\n\n## B\n\ny\n", None);
    let titles: Vec<_> = chapters(&source.pieces, "t")
        .into_iter()
        .map(|c| c.title)
        .collect();
    assert_eq!(titles, ["Book", "A", "B"]);
}

#[test]
fn text_and_html_sources_keep_their_words() {
    let text = text_source("one\ntwo\n\n<three>\n");
    assert_eq!(text.pieces[0].xhtml, "<p>one<br />\ntwo</p>\n");
    assert_eq!(text.pieces[1].xhtml, "<p>&lt;three&gt;</p>\n");
    let html = html_source(
        "<html><head><title>T &amp; U</title></head><body><h1>Head</h1><p>Body<br></p></body></html>",
        None,
    );
    assert_eq!(html.metadata.title, "T & U");
    assert_eq!(html.pieces[0].heading, Some((1, "Head".into())));
}

#[test]
fn pictures_outside_the_source_folder_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let inner = dir.path().join("in");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(dir.path().join("secret.png"), PNG).unwrap();
    let source = markdown_source("![alt](../secret.png)", Some(&inner));
    assert!(source.images.is_empty());
    assert_eq!(source.pieces[0].xhtml, "<p>alt</p>\n");
}

#[test]
fn an_empty_source_makes_no_book() {
    assert!(write_epub(&Source::default(), &Metadata::default(), None).is_err());
}

#[test]
fn fictionbook_parses_and_reopens() {
    let data = base64::engine::general_purpose::STANDARD.encode(PNG);
    let fb2 = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
<description><title-info><book-title>Saga</book-title><author><first-name>A</first-name><last-name>B</last-name></author><lang>fr</lang>
<coverpage><image l:href="#c"/></coverpage></title-info></description>
<body><section><title><p>First</p></title><p>An <emphasis>old</emphasis> tale</p></section>
<section><title><p>Second</p></title><p>More</p></section></body>
<binary id="c" content-type="image/png">{data}</binary></FictionBook>"##
    );
    let source = crate::fb2::parse(fb2.as_bytes()).unwrap();
    assert_eq!(source.metadata, meta("Saga", "A B", "fr"));
    assert!(source.cover.is_some());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saga.fb2");
    std::fs::write(&path, fb2).unwrap();
    let book = epub_book(&path, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(book.title.as_deref(), Some("Saga"));
    let titles: Vec<_> = book.toc.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Cover", "First", "Second"]);
    assert!(plain(&path, &book.chapters[1].path).contains("old"));
}

#[test]
fn fictionbook_in_windows_1251_decodes() {
    let mut bytes =
        b"<?xml version=\"1.0\" encoding=\"windows-1251\"?><FictionBook><body><section><p>"
            .to_vec();
    bytes.extend([0xcf, 0xf0, 0xe8]);
    bytes.extend(b"</p></section></body></FictionBook>");
    let source = crate::fb2::parse(&bytes).unwrap();
    assert_eq!(source.pieces[0].xhtml, "<p>При</p>\n");
}

#[test]
fn legacy_ebook_routes_need_calibre() {
    use crate::convert::{FormatId, OperationKind, SourceInfo, available_targets_for_source};
    use crate::tools::{Tool, ToolCapabilities, ToolId};
    let calibre = ToolCapabilities::with([(ToolId::Calibre, Tool::default())]);
    for name in ["a.mobi", "a.azw3", "a.pdb", "a.lrf"] {
        let info = SourceInfo::from_path_hint(Path::new(name)).unwrap();
        let targets = |caps: &ToolCapabilities| {
            available_targets_for_source(&info, OperationKind::Convert, caps)
        };
        let without = targets(&ToolCapabilities::default());
        assert!(!without.is_empty() && without.iter().all(|t| !t.is_available()));
        let with = targets(&calibre);
        for target in [
            FormatId::Epub,
            FormatId::Pdf,
            FormatId::PlainText,
            FormatId::Html,
        ] {
            assert!(
                with.iter().any(|t| t.target == target && t.is_available()),
                "{name} {target:?}"
            );
        }
    }
}
