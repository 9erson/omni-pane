use super::*;

/// One page of Helvetica text with a script, an attachment annotation and a
/// hidden-less link.
fn fixture(font: &str, content: &str) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => font,
    });
    let script = doc.add_object(dictionary! {
        "S" => "JavaScript", "JS" => Object::string_literal("app.alert(1)"),
    });
    let file = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "FileAttachment",
        "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
    });
    let link = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link",
        "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
        "A" => script,
    });
    let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        "Annots" => vec![file.into(), link.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let root = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages, "OpenAction" => script,
    });
    doc.trailer.set("Root", root);
    let info = doc.add_object(dictionary! {
        "Title" => Object::string_literal("A & B"),
        "CreationDate" => Object::string_literal("D:20240102030405+01'00'"),
    });
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

const TEXT: &str = "BT /F1 12 Tf 72 700 Td (It's archived) Tj ET";

#[test]
fn strips_scripts_embeds_the_font_and_passes_the_checklist() {
    // macOS ships the system Helvetica/Arial mapping; failing to find it
    // is a broken host, not a legitimate skip.
    let Some(_) = system_font("Helvetica") else {
        panic!("system Helvetica (Arial) missing on this Mac");
    };
    let input = fixture("Helvetica", TEXT);
    assert!(verify(&input).is_err());
    let (out, report) = convert(&input, &|| Ok(())).unwrap();
    assert_eq!(verify(&out), Ok(()));
    assert_eq!(report.annotations, 1);
    assert!(report.actions >= 2, "{report:?}");
    assert_eq!(report.fonts, ["Helvetica (from Arial)"]);
    assert!(!out.windows(9).any(|w| w == b"app.alert"));
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("A &amp; B"));
    assert!(text.contains("2024-01-02T03:04:05+01:00"));
}

#[test]
fn refuses_what_it_cannot_make_conform() {
    let missing = convert(&fixture("Proprietary-Sans", TEXT), &|| Ok(()));
    assert_eq!(
        missing.unwrap_err(),
        "Cannot embed Proprietary-Sans: no matching font on this Mac"
    );
    // macOS ships Courier.
    assert!(system_font("Courier").is_some(), "system Courier missing");
    let cmyk = convert(&fixture("Courier", "0 0 0 1 k 0 0 9 9 re f"), &|| Ok(()));
    assert!(cmyk.unwrap_err().contains("CMYK"));
    assert!(convert(b"%PDF-1.7 /Encrypt", &|| Ok(())).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn colorsync_accepts_the_generated_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("srgb.icc");
    std::fs::write(&path, srgb_profile()).unwrap();
    let out = std::process::Command::new("/usr/bin/sips")
        .arg("--verify")
        .arg(&path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success() && !text.contains("Error"), "{text}");
}

#[test]
fn hidden_annotations_are_removed_not_revealed() {
    // macOS ships the system Helvetica/Arial mapping; failing to find it
    // is a broken host, not a legitimate skip.
    let Some(_) = system_font("Helvetica") else {
        panic!("system Helvetica (Arial) missing on this Mac");
    };
    let mut doc = Document::load_mem(&fixture("Helvetica", TEXT)).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let appearance = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), 9.into(), 9.into()] },
        Vec::new(),
    ));
    let annots: Vec<Object> = [2i64, 32 | 4, 4]
        .into_iter()
        .map(|flags| {
            doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Stamp", "F" => flags,
                "Rect" => vec![0.into(), 0.into(), 9.into(), 9.into()],
                "AP" => dictionary! { "N" => appearance },
            })
            .into()
        })
        .collect();
    doc.get_dictionary_mut(page).unwrap().set("Annots", annots);
    let mut input = Vec::new();
    doc.save_to(&mut input).unwrap();

    let (out, report) = convert(&input, &|| Ok(())).unwrap();
    assert_eq!(report.hidden, 2, "{report:?}");
    assert!(report.message().contains("Removed 2 hidden annotations"));
    let out = Document::load_mem(&out).unwrap();
    let page = *out.get_pages().get(&1).unwrap();
    let kept = out.get_dictionary(page).unwrap().get(b"Annots").unwrap();
    assert_eq!(kept.as_array().unwrap().len(), 1);
}

#[test]
fn a_title_cut_mid_character_keeps_what_reads() {
    let title = lopdf::Object::String(
        vec![0xfe, 0xff, 0, b'A', 0xd8, 0x3d],
        lopdf::StringFormat::Literal,
    );
    assert_eq!(super::text_of(&title).as_deref(), Some("A\u{fffd}"));
}
