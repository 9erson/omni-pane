use super::fixtures::{odp, package, pdf_of, pptx};
use super::*;
use crate::convert::FormatId;
use std::io::Read;
use std::path::PathBuf;

fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn pptx_and_odp_yield_ordered_titles_text_notes_and_media() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("a.pptx", pptx()), ("a.odp", odp())] {
        let deck = read_deck(&file(&dir, name, &bytes)).unwrap();
        assert_eq!(deck.slides.len(), 2, "{name}");
        let intro = &deck.slides[0];
        assert_eq!(intro.title, "Intro");
        assert_eq!(intro.body, ["First point", "Second & last"]);
        assert_eq!(intro.notes, ["Say hello"]);
        assert_eq!(intro.media, 1);
        assert_eq!(deck.slides[1].title, "Numbers");
        assert!(deck.slides[1].body.is_empty());
        assert_eq!(deck.media.len(), 1);
    }
}

#[test]
fn text_exports_carry_titles_body_and_notes() {
    let dir = tempfile::tempdir().unwrap();
    let deck = read_deck(&file(&dir, "a.pptx", &pptx())).unwrap();
    assert_eq!(
        to_markdown(&deck),
        "## Slide 1: Intro\n\nFirst point\n\nSecond & last\n\n### Speaker notes\n\nSay hello\n\n## Slide 2: Numbers (hidden)\n\n"
    );
    assert_eq!(
        to_text(&deck),
        "Slide 1: Intro\n\nFirst point\nSecond & last\n\nSpeaker notes:\nSay hello\n\nSlide 2: Numbers (hidden)\n\n\n"
    );
}

#[test]
fn media_zip_holds_the_original_bytes_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let source = file(&dir, "a.odp", &odp());
    let out = dir.path().join("media.zip");
    assert_eq!(export_media_zip(&source, &out, &|| false).unwrap(), 1);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&out).unwrap()).unwrap();
    let mut bytes = Vec::new();
    zip.by_name("image1.png")
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, b"picture bytes");
    assert!(export_media_zip(&source, &out, &|| false).is_err());
    let bare = file(&dir, "b.odp", &package(&[("content.xml", EMPTY_ODP)]));
    assert!(export_media_zip(&bare, &dir.path().join("b.zip"), &|| false).is_err());
    assert!(!dir.path().join("b.zip").exists());
}

const EMPTY_ODP: &[u8] = b"<d><presentation/></d>";

#[test]
fn hostile_packages_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    // A small file that inflates past the per-part cap.
    let mut bomb = b"<d><presentation>".to_vec();
    bomb.resize(MAX_XML_BYTES as usize + 1, b' ');
    let cases: [(&str, Vec<u8>); 5] = [
        ("bomb.odp", package(&[("content.xml", &bomb)])),
        (
            "dtd.odp",
            package(&[(
                "content.xml",
                b"<!DOCTYPE d [<!ENTITY a \"aaaa\">]><d><presentation>&a;</presentation></d>",
            )]),
        ),
        ("text.pptx", b"not a zip".to_vec()),
        ("other.pptx", package(&[("readme", b"hi")])),
        (
            "locked.pptx",
            vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
        ),
    ];
    for (name, bytes) in cases {
        assert!(read_deck(&file(&dir, name, &bytes)).is_err(), "{name}");
    }
}

fn one_slide(shapes: &str) -> Vec<u8> {
    const NS: &str = r#"xmlns:p="urn:p" xmlns:a="urn:a" xmlns:r="urn:r""#;
    let presentation = format!(
        r#"<p:presentation {NS}><p:sldIdLst><p:sldId id="256" r:id="r1"/></p:sldIdLst></p:presentation>"#
    );
    let rels = r#"<Relationships><Relationship Id="r1" Type="t/slide" Target="slides/slide1.xml"/></Relationships>"#;
    let slide = format!(r#"<p:sld {NS}>{shapes}</p:sld>"#);
    package(&[
        ("ppt/presentation.xml", presentation.as_bytes()),
        ("ppt/_rels/presentation.xml.rels", rels.as_bytes()),
        ("ppt/slides/slide1.xml", slide.as_bytes()),
    ])
}

#[test]
fn nested_and_oversized_titles_stay_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let ph = r#"<p:ph type="title"/>"#;
    let nested = format!(
        "<p:sp>{ph}<p:sp>{ph}<a:p><a:t>Once</a:t><a:p><a:t>!</a:t></a:p></a:p></p:sp></p:sp>"
    );
    let deck = read_deck(&file(&dir, "nested.pptx", &one_slide(&nested))).unwrap();
    assert_eq!(deck.slides[0].title, "Once!");

    let huge = format!(
        "<p:sp>{ph}<a:p><a:t>{}</a:t></a:p></p:sp>",
        "x".repeat(9 * 1024 * 1024)
    );
    let error = read_deck(&file(&dir, "huge.pptx", &one_slide(&huge))).unwrap_err();
    assert!(error.contains("more text"), "{error}");
}

#[test]
fn detection_is_content_first_and_leaves_private_keys_alone() {
    use crate::viewer::{FileRoute, ViewerKind, file_route};
    let dir = tempfile::tempdir().unwrap();
    let slides = FileRoute::Viewer(ViewerKind::Slides);
    for (name, bytes) in [
        ("a.pptx", pptx()),
        ("a.odp", odp()),
        ("a.ppsx", pptx()),
        ("misnamed.docx", odp()),
        ("damaged.pptx", b"nope".to_vec()),
        (
            "deck.ppt",
            vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
        ),
        ("deck.key", package(&[("Index/Document.iwa", b"x")])),
    ] {
        assert_eq!(file_route(&file(&dir, name, &bytes)), slides, "{name}");
    }
    let key = file(&dir, "server.key", b"-----BEGIN PRIVATE KEY-----\n");
    assert_eq!(file_route(&key), FileRoute::Editor);
    let pdf = file(&dir, "really.pptx", b"%PDF-1.7\n");
    assert_eq!(file_route(&pdf), FileRoute::Viewer(ViewerKind::Pdf));
}

/// A stand-in `soffice`: copies a prepared PDF (or writes the target name).
#[cfg(unix)]
struct FakeOffice(PathBuf);

#[cfg(unix)]
impl crate::tools::ToolProbe for FakeOffice {
    fn locate(&self, binary: &str) -> Option<PathBuf> {
        (binary == "soffice").then(|| self.0.clone())
    }
    fn query(&self, _: crate::tools::ToolId, _: &std::path::Path, _: &[&str]) -> Option<String> {
        Some("LibreOffice 25.2".into())
    }
}

#[cfg(unix)]
pub(crate) fn fake_office(
    dir: &tempfile::TempDir,
    pdf: &std::path::Path,
) -> crate::tools::ToolRegistry {
    use std::os::unix::fs::PermissionsExt;
    let script = file(
        dir,
        "soffice",
        format!(
            r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    --convert-to) filter="$2"; shift ;;
    --outdir) out="$2"; shift ;;
    -*) ;;
    *) source="$1" ;;
  esac
  shift
done
ext="${{filter%%:*}}"
name=$(basename "$source"); name="${{name%.*}}.$ext"
if [ "$ext" = pdf ]; then cp '{}' "$out/$name"; else echo "$ext" > "$out/$name"; fi
"#,
            pdf.display()
        )
        .as_bytes(),
    );
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::tools::ToolRegistry::new(FakeOffice(script))
}

#[cfg(unix)]
pub(crate) struct FakePages;

#[cfg(unix)]
impl crate::thumbnail::PdfPages for FakePages {
    fn page_count(&self, _: &std::path::Path) -> Result<u32, String> {
        Ok(3)
    }
    fn render(&self, _: &std::path::Path, page: u32, _: u32) -> Result<image::RgbaImage, String> {
        Ok(image::RgbaImage::new(page + 1, 1))
    }
}

#[cfg(unix)]
#[test]
fn libreoffice_renders_the_chosen_slides() {
    use crate::jobs::JobStage;
    let dir = tempfile::tempdir().unwrap();
    let pdf = file(&dir, "three.pdf", &pdf_of(3));
    let tools = fake_office(&dir, &pdf);
    let source = file(&dir, "deck.pptx", &pptx());
    let run = |target, range: &str| {
        let stage = JobStage::new_in(dir.path()).unwrap();
        office::execute(
            &tools,
            Some(&FakePages),
            &source,
            target,
            range,
            &stage,
            &|| false,
        )
        .map(|files| (stage, files))
    };
    let (_stage, made) = run(FormatId::Pdf, "2-3").unwrap();
    assert_eq!(
        lopdf::Document::load(&made[0]).unwrap().get_pages().len(),
        2
    );
    let (_stage, made) = run(FormatId::Png, "1,3").unwrap();
    let names: Vec<_> = made
        .iter()
        .map(|f| f.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(names, ["deck-slide1.png", "deck-slide3.png"]);
    assert_eq!(image::open(&made[1]).unwrap().width(), 3);
    assert_eq!(run(FormatId::Jpeg, "").unwrap().1.len(), 3);
    assert_eq!(
        std::fs::read(&run(FormatId::Odp, "").unwrap().1[0]).unwrap(),
        b"odp\n"
    );
    assert!(run(FormatId::Pdf, "4").is_err());
}
