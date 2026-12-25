use lopdf::{Document, Object, Stream, dictionary, text_string};

use super::*;
use crate::metadata_io::StripScope;

/// Two pages carrying /Info, XMP, /PieceInfo, an annotation author and an
/// existing outline entry.
fn fixture() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let note = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Text",
        "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
        "T" => Object::string_literal("SecretAuthor"),
    });
    let kids: Vec<ObjectId> = (0..2)
        .map(|_| {
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Annots" => vec![note.into()],
                "PieceInfo" => dictionary! {
                    "App" => dictionary! { "Private" => Object::string_literal("SecretPiece") },
                },
            })
        })
        .collect();
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 2,
            "Kids" => kids.iter().map(|&id| id.into()).collect::<Vec<Object>>(),
        }
        .into(),
    );
    let outlines = doc.new_object_id();
    let chapter = doc.add_object(dictionary! {
        "Title" => text_string("Chapter"), "Parent" => outlines,
        "Dest" => vec![kids[0].into(), "Fit".into()],
    });
    doc.objects.insert(
        outlines,
        dictionary! { "Type" => "Outlines", "First" => chapter, "Last" => chapter, "Count" => 1 }
            .into(),
    );
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" pdf:Producer="SecretProducer"><dc:creator><rdf:Seq><rdf:li>SecretAuthor</rdf:li></rdf:Seq></dc:creator></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let metadata = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        xmp.as_bytes().to_vec(),
    ));
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages, "Metadata" => metadata, "Outlines" => outlines,
    });
    let info = doc.add_object(dictionary! {
        "Title" => text_string("Old title"),
        "Author" => text_string("SecretAuthor"),
        "Creator" => text_string("SecretCreator"),
        "Company" => text_string("SecretCompany"),
    });
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn xmp_of(bytes: &[u8]) -> DocumentProperties {
    xmp::document_properties(&packet(&Document::load_mem(bytes).unwrap()).unwrap())
}

#[test]
fn edit_writes_info_and_xmp_the_same() {
    let mut patch = MetadataPatch::default();
    patch.set(EditField::Title, "Plan <2> & é");
    patch.set(EditField::Subject, "Budget");
    patch.set(EditField::Keywords, "a; b");
    patch.set(EditField::Creator, "");
    let out = edit(&fixture(), &patch).unwrap();
    let values = read(&out).unwrap();
    assert_eq!(values[&EditField::Title], "Plan <2> & é");
    assert_eq!(values[&EditField::Author], "SecretAuthor");
    assert_eq!(values[&EditField::Producer], "SecretProducer");
    assert!(!values.contains_key(&EditField::Creator));
    let held = xmp_of(&out);
    assert_eq!(held.title, "Plan <2> & é");
    assert_eq!(held.author, "SecretAuthor");
    assert_eq!(held.subject, "Budget");
    assert_eq!(held.keywords, ["a", "b"]);
    assert_eq!(held.creator, "");
    assert_eq!(held.producer, "SecretProducer");
}

#[test]
fn edit_creates_info_and_xmp_when_absent() {
    let bare = strip(&fixture()).unwrap();
    let mut patch = MetadataPatch::default();
    patch.set(EditField::Author, "Ann");
    let out = edit(&bare, &patch).unwrap();
    assert_eq!(read(&out).unwrap()[&EditField::Author], "Ann");
    assert_eq!(xmp_of(&out).author, "Ann");
}

#[test]
fn strip_leaves_no_personal_string_or_earlier_revision() {
    // An incremental update keeps the old bytes in the file.
    let mut updated = fixture();
    updated.extend_from_slice(b"\n% SecretRevision\n");
    let out = strip(&updated).unwrap();
    for needle in [
        "Secret",
        "Old title",
        "PieceInfo",
        "/Metadata",
        "xmpmeta",
        "/Info",
        "/Prev",
    ] {
        assert!(
            !out.windows(needle.len()).any(|w| w == needle.as_bytes()),
            "{needle} survived"
        );
    }
    assert_eq!(Document::load_mem(&out).unwrap().get_pages().len(), 2);
    assert_eq!(out.windows(5).filter(|w| w == b"%%EOF").count(), 1);
}

#[test]
fn a_strip_patch_still_applies_the_typed_fields() {
    let mut patch = MetadataPatch {
        strip: Some(StripScope::AllPersonal),
        ..Default::default()
    };
    patch.set(EditField::Title, "Clean");
    let out = edit(&fixture(), &patch).unwrap();
    let values = read(&out).unwrap();
    assert_eq!(
        values.into_iter().collect::<Vec<_>>(),
        [(EditField::Title, "Clean".to_owned())]
    );
}

fn titles(bytes: &[u8]) -> Vec<String> {
    let doc = Document::load_mem(bytes).unwrap();
    let root = doc.catalog().unwrap().get(b"Outlines").unwrap();
    let root = doc.get_dictionary(root.as_reference().unwrap()).unwrap();
    let mut next = root.get(b"First").and_then(Object::as_reference).ok();
    let mut titles = Vec::new();
    while let Some(id) = next {
        let item = doc.get_dictionary(id).unwrap();
        titles.push(decode_text_string(item.get(b"Title").unwrap()).unwrap());
        next = item.get(b"Next").and_then(Object::as_reference).ok();
    }
    assert_eq!(
        root.get(b"Count").unwrap().as_i64().unwrap(),
        titles.len() as i64
    );
    titles
}

#[test]
fn outlines_keep_existing_entries_and_do_not_repeat() {
    let marks = [(1, "Later".to_owned()), (0, "Start".to_owned())];
    let (out, added) = write_outlines(&fixture(), &marks).unwrap();
    assert_eq!(added, 2);
    assert_eq!(titles(&out), ["Chapter", "Start", "Later"]);
    let (again, added) = write_outlines(&out, &marks).unwrap();
    assert_eq!(added, 0);
    assert_eq!(titles(&again), ["Chapter", "Start", "Later"]);
}

#[test]
fn outlines_are_created_when_missing_and_refuse_a_page_past_the_end() {
    let mut doc = Document::load_mem(&fixture()).unwrap();
    doc.catalog_mut().unwrap().remove(b"Outlines");
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let (out, _) = write_outlines(&bytes, &[(1, "Two".into())]).unwrap();
    assert_eq!(titles(&out), ["Two"]);
    assert!(write_outlines(&bytes, &[(9, "Nine".into())]).is_err());
}

#[test]
fn a_protected_pdf_is_refused() {
    let plan = crate::pdf_permissions::PermissionPlan::new(
        String::new(),
        "owner".into(),
        [false, false, false, false, false],
    )
    .unwrap();
    let locked = plan.apply(&fixture(), None).unwrap();
    for result in [
        strip(&locked).map(drop),
        read(&locked).map(drop),
        write_outlines(&locked, &[(0, "A".into())]).map(drop),
    ] {
        assert!(result.unwrap_err().starts_with("Protected PDF"));
    }
}
