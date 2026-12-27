//! What the macOS bundle tells Finder it can open, checked against what the
//! app does with such a file.

use std::io::Write;
use std::path::Path;

use omni_core::viewer::{FileRoute, ViewerKind, file_route};
use plist::{Dictionary, Value};

const EDITOR: &str = "Editor";
const VIEWER: &str = "Viewer";

fn property_list() -> Dictionary {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/Info.plist");
    Value::from_file(path)
        .expect("Info.plist parses")
        .into_dictionary()
        .expect("Info.plist is a dictionary")
}

fn dictionaries<'a>(list: &'a Dictionary, key: &str) -> Vec<&'a Dictionary> {
    list[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_dictionary().unwrap())
        .collect()
}

fn strings<'a>(entry: &'a Dictionary, key: &str) -> Vec<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_string).collect())
        .unwrap_or_default()
}

fn zipped(members: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in members {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn every_declared_type_is_an_alternate_handler() {
    let list = property_list();
    for entry in dictionaries(&list, "CFBundleDocumentTypes") {
        let name = entry["CFBundleTypeName"].as_string().unwrap();
        assert_eq!(
            entry["LSHandlerRank"].as_string(),
            Some("Alternate"),
            "{name}"
        );
        let role = entry["CFBundleTypeRole"].as_string().unwrap();
        assert!([EDITOR, VIEWER].contains(&role), "{name}: {role}");
    }
}

#[test]
fn private_keys_and_unopenable_packages_are_not_claimed() {
    let list = property_list();
    let entries = dictionaries(&list, "CFBundleDocumentTypes");
    let types: Vec<&str> = entries
        .iter()
        .flat_map(|e| strings(e, "LSItemContentTypes"))
        .collect();
    assert!(types.contains(&"com.apple.iwork.keynote.sffkey"));
    for package in [
        "com.apple.iwork.keynote.key",
        "com.apple.rtfd",
        "com.apple.package",
    ] {
        assert!(!types.contains(&package), "{package}");
    }
    for entry in entries {
        assert!(!strings(entry, "CFBundleTypeExtensions").contains(&"key"));
    }
    for import in dictionaries(&list, "UTImportedTypeDeclarations") {
        let tags = import["UTTypeTagSpecification"].as_dictionary().unwrap();
        assert!(!strings(tags, "public.filename-extension").contains(&"key"));
    }
    assert!(types.contains(&"public.data") && types.contains(&"public.folder"));
}

/// `kind` is the content type the file is declared by, or `None` for an
/// extension-based entry.
#[test]
fn representative_files_are_declared_and_open_where_promised() {
    use FileRoute::{Editor, Paged, Viewer};
    use ViewerKind as K;

    let docx = zipped(&[("[Content_Types].xml", ""), ("word/document.xml", "")]);
    let xlsx = zipped(&[("[Content_Types].xml", ""), ("xl/workbook.xml", "")]);
    let macros = xlsx.clone();
    let pptx = zipped(&[("[Content_Types].xml", ""), ("ppt/presentation.xml", "")]);
    let odt = zipped(&[("mimetype", "application/vnd.oasis.opendocument.text")]);
    let epub = zipped(&[("mimetype", "application/epub+zip")]);
    let zip = zipped(&[("a.txt", "a")]);
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    let text = |s: &str| s.as_bytes().to_vec();

    #[rustfmt::skip]
    let rows: Vec<(&str, Option<&str>, &str, Vec<u8>, FileRoute)> = vec![
        ("txt", Some("public.plain-text"), EDITOR, text("a"), Editor),
        ("md", Some("net.daringfireball.markdown"), EDITOR, text("# a"), Viewer(K::Markdown)),
        ("json", Some("public.json"), EDITOR, text("{}"), Editor),
        ("py", Some("public.python-script"), EDITOR, text("a = 1"), Editor),
        ("rs", Some("org.rust-lang.rust-source"), EDITOR, text("fn a() {}"), Editor),
        ("ts", None, EDITOR, text("let a = 1;"), Editor),
        ("html", Some("public.html"), EDITOR, text("<p>a</p>"), Viewer(K::Html)),
        ("png", Some("public.png"), EDITOR, png, Viewer(K::Image)),
        ("svg", Some("public.svg-image"), EDITOR, text("<svg/>"), Viewer(K::Image)),
        ("heic", Some("public.heic"), VIEWER, text("\0\0\0\x18ftypheic\0\0\0\0"), Viewer(K::Image)),
        ("dng", Some("com.adobe.raw-image"), VIEWER, text("II*\0"), Viewer(K::Image)),
        ("dxf", None, VIEWER, text("0\nSECTION\n"), Viewer(K::Image)),
        ("pdf", Some("com.adobe.pdf"), EDITOR, text("%PDF-1.7\n"), Viewer(K::Pdf)),
        ("csv", Some("public.comma-separated-values-text"), EDITOR, text("a,b"), Viewer(K::Sheet)),
        ("tsv", Some("public.tab-separated-values-text"), EDITOR, text("a\tb"), Viewer(K::Sheet)),
        ("xlsx", Some("org.openxmlformats.spreadsheetml.sheet"), EDITOR, xlsx, Viewer(K::Sheet)),
        ("xlsm", Some("org.openxmlformats.spreadsheetml.sheet.macroenabled"), VIEWER, macros, Viewer(K::Sheet)),
        ("docx", Some("org.openxmlformats.wordprocessingml.document"), EDITOR, docx, Viewer(K::Doc)),
        ("odt", Some("org.oasis-open.opendocument.text"), EDITOR, odt, Viewer(K::Doc)),
        ("rtf", Some("public.rtf"), EDITOR, text("{\\rtf1 a}"), Viewer(K::Doc)),
        ("pptx", Some("org.openxmlformats.presentationml.presentation"), VIEWER, pptx, Viewer(K::Slides)),
        ("wav", Some("com.microsoft.waveform-audio"), EDITOR, text("RIFF\0\0\0\0WAVEfmt "), Viewer(K::Audio)),
        ("mp3", Some("public.mp3"), EDITOR, text("ID3\x03\0\0\0\0\0\0"), Viewer(K::Audio)),
        ("aac", Some("public.aac-audio"), VIEWER, b"\xFF\xF1\x50\x80".to_vec(), Viewer(K::Audio)),
        ("mp4", Some("public.mpeg-4"), VIEWER, text("\0\0\0\x18ftypisom\0\0\0\0"), Viewer(K::Video)),
        ("mkv", None, VIEWER, b"\x1A\x45\xDF\xA3matroska".to_vec(), Viewer(K::Video)),
        ("epub", Some("org.idpf.epub-container"), VIEWER, epub, Viewer(K::Epub)),
        ("fb2", None, VIEWER, text("<FictionBook/>"), Viewer(K::Epub)),
        ("cbz", None, VIEWER, zip.clone(), Viewer(K::Image)),
        ("ttf", Some("public.truetype-ttf-font"), VIEWER, b"\0\x01\0\0".to_vec(), Viewer(K::Font)),
        ("woff", None, VIEWER, text("wOFF"), Viewer(K::Font)),
        ("obj", Some("public.geometry-definition-format"), EDITOR, text("v 0 0 0"), Viewer(K::Model3d)),
        ("glb", Some("org.khronos.glb"), VIEWER, text("glTF\x02\0\0\0"), Viewer(K::Model3d)),
        ("musicxml", Some("com.recordare.musicxml.uncompressed"), EDITOR, text("<score-partwise/>"), Viewer(K::Score)),
        ("zip", Some("public.zip-archive"), VIEWER, zip, Paged),
        ("sqlite3", None, VIEWER, text("SQLite format 3\0"), Paged),
    ];

    let list = property_list();
    let entries = dictionaries(&list, "CFBundleDocumentTypes");
    let imports = dictionaries(&list, "UTImportedTypeDeclarations");
    let folder = tempfile::tempdir().unwrap();
    for (extension, kind, role, content, route) in rows {
        let (key, value) = match kind {
            Some(kind) => ("LSItemContentTypes", kind),
            None => ("CFBundleTypeExtensions", extension),
        };
        let entry = entries
            .iter()
            .find(|e| strings(e, key).contains(&value))
            .unwrap_or_else(|| panic!(".{extension}: {value} is not declared"));
        assert_eq!(
            entry["CFBundleTypeRole"].as_string(),
            Some(role),
            ".{extension}"
        );
        // An imported type must name the extension it stands for.
        if let Some(import) = imports
            .iter()
            .find(|i| i["UTTypeIdentifier"].as_string() == kind)
        {
            let tags = import["UTTypeTagSpecification"].as_dictionary().unwrap();
            assert!(strings(tags, "public.filename-extension").contains(&extension));
        }
        let path = folder.path().join(format!("fixture.{extension}"));
        std::fs::write(&path, content).unwrap();
        assert_eq!(file_route(&path), route, ".{extension}");
    }
}
