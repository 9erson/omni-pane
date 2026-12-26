use super::*;
use lopdf::{Stream, content::Operation};

/// `n` pages, page `i` drawing the text `P{i+1}` and its own image of `pad`
/// bytes, all listed in one shared resource dictionary.
pub(crate) fn document(n: usize, pad: usize, outline: &[(&str, usize)]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let root = doc.new_object_id();
    let mut font = Dictionary::new();
    font.set("Type", Object::Name(b"Font".to_vec()));
    font.set("Subtype", Object::Name(b"Type1".to_vec()));
    font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    let font = doc.add_object(font);
    let mut fonts = Dictionary::new();
    fonts.set("F1", font);
    let mut images = Dictionary::new();
    let mut state = 1u32;
    for i in 0..n {
        let noise: Vec<u8> = (0..pad)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (state >> 16) as u8
            })
            .collect();
        let mut image = Dictionary::new();
        image.set("Type", Object::Name(b"XObject".to_vec()));
        image.set("Subtype", Object::Name(b"Image".to_vec()));
        image.set("Width", pad.max(1) as i64);
        image.set("Height", 1);
        image.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        image.set("BitsPerComponent", 8);
        let id = doc.add_object(Stream::new(image, noise).with_compression(false));
        images.set(format!("I{i}"), id);
    }
    let mut resources = Dictionary::new();
    resources.set("Font", fonts);
    resources.set("XObject", images);
    let resources = doc.add_object(resources);
    let mut pages = Vec::new();
    for i in 0..n {
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 24.into()]),
                Operation::new("Td", vec![72.into(), 700.into()]),
                Operation::new("Tj", vec![Object::string_literal(format!("P{}", i + 1))]),
                Operation::new("ET", vec![]),
                Operation::new("Do", vec![Object::Name(format!("I{i}").into_bytes())]),
            ],
        };
        let content = doc.add_object(Stream::new(Dictionary::new(), content.encode().unwrap()));
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", root);
        page.set("Contents", content);
        pages.push(doc.add_object(page));
    }
    let mut tree = Dictionary::new();
    tree.set("Type", Object::Name(b"Pages".to_vec()));
    tree.set("Count", n as i64);
    tree.set(
        "Kids",
        pages.iter().map(|&id| id.into()).collect::<Vec<Object>>(),
    );
    tree.set("Resources", resources);
    tree.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    doc.objects.insert(root, Object::Dictionary(tree));
    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", root);
    let entries: Vec<_> = outline
        .iter()
        .map(|&(title, page)| Bookmark {
            title: title.into(),
            page: Some(page),
            children: Vec::new(),
        })
        .collect();
    if let Some(outlines) = outline::write(&mut doc, &pages, &entries) {
        catalog.set("Outlines", outlines);
    }
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

/// The `P{n}` marker of every page, in order.
pub(crate) fn markers(bytes: &[u8]) -> Vec<String> {
    let doc = Document::load_mem(bytes).unwrap();
    doc.get_pages()
        .into_values()
        .map(|id| {
            let content = Content::decode(&doc.get_page_content(id)).unwrap();
            let text = content.operations.iter().find(|o| o.operator == "Tj");
            String::from_utf8(text.unwrap().operands[0].as_str().unwrap().to_vec()).unwrap()
        })
        .collect()
}

#[test]
fn copies_pages_in_order_with_their_own_images_and_retargeted_outline() {
    let bytes = document(4, 4000, &[("One", 0), ("Three", 2)]);
    let source = Source::load(&bytes).unwrap();
    let mut assembly = Assembly::default();
    assembly.append(&source, &[2, 2, 3], None).unwrap();
    let out = assembly.finish().unwrap();
    assert_eq!(markers(&out), ["P3", "P3", "P4"]);
    // Two of the four images; the shared dictionary does not drag the rest.
    assert!(out.len() < bytes.len() * 3 / 4, "{}", out.len());
    let outline = Source::load(&out).unwrap().outline();
    assert_eq!(outline.len(), 1);
    assert_eq!(
        (outline[0].title.as_str(), outline[0].page),
        ("Three", Some(0))
    );
}

#[test]
fn refuses_protected_corrupt_and_empty_selections() {
    assert_eq!(Source::load(b"nope").err().unwrap(), UNREADABLE);
    // A Standard-security-handler trailer (hand-built, like pdf.rs's
    // locked fixture) is refused before any page is touched.
    let mut enc = Vec::new();
    enc.extend_from_slice(b"%PDF-1.4\n");
    let o1 = enc.len();
    enc.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let o2 = enc.len();
    enc.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
    let o3 = enc.len();
    enc.extend_from_slice(
        b"3 0 obj\n<< /Filter /Standard /V 1 /R 2 /O <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /U <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /P -4 >>\nendobj\n",
    );
    let xref = enc.len();
    enc.extend_from_slice(
        format!(
            "xref\n0 4\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R /Encrypt 3 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    assert_eq!(Source::load(&enc).err().unwrap(), PROTECTED);
    assert!(Assembly::default().finish().is_err());
}

#[test]
fn reordering_keeps_bookmarks_on_their_pages() {
    let out = reorder(&document(3, 0, &[("One", 0)]), &[2, 1, 0]).unwrap();
    assert_eq!(markers(&out), ["P3", "P2", "P1"]);
    assert_eq!(Source::load(&out).unwrap().outline()[0].page, Some(2));
    assert!(reorder(&out, &[0, 0, 1]).is_err());
}

#[test]
fn hidden_layers_stay_hidden_and_other_losses_are_named() {
    let mut doc = Document::load_mem(&document(2, 0, &[])).unwrap();
    let mut layer = Dictionary::new();
    layer.set("Type", Object::Name(b"OCG".to_vec()));
    layer.set("Name", Object::string_literal("secret layer"));
    let layer = doc.add_object(layer);
    let mut off = Dictionary::new();
    off.set("BaseState", Object::Name(b"OFF".to_vec()));
    let mut layers = Dictionary::new();
    layers.set("OCGs", vec![layer.into()]);
    layers.set("D", off);
    let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let catalog = doc.get_dictionary_mut(root).unwrap();
    catalog.set("OCProperties", layers);
    catalog.set("AcroForm", Dictionary::new());
    catalog.set("PageLabels", Dictionary::new());
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    let source = Source::load(&bytes).unwrap();
    assert_eq!(source.losses(), ["form fields", "page labels"]);
    let mut assembly = Assembly::default();
    assembly.append(&source, &[0], None).unwrap();
    assembly.append(&source, &[1], None).unwrap();
    let out = Document::load_mem(&assembly.finish().unwrap()).unwrap();
    let layers = out.catalog().unwrap().get(b"OCProperties").unwrap();
    let layers = layers.as_dict().unwrap();
    let all = layers.get(b"OCGs").unwrap().as_array().unwrap();
    let hidden = layers.get(b"D").unwrap().as_dict().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(hidden.get(b"OFF").unwrap().as_array().unwrap(), all);
}
