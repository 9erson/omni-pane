use super::*;
use crate::pdf_selection::SelectionRect;
use lopdf::{Stream, dictionary};

/// Evenly spaced lines, joined by the generated break PDFium reports.
fn layout(lines: &[&str]) -> PageTextLayout {
    let mut layout = PageTextLayout::default();
    for (line, text) in lines.iter().enumerate() {
        for (i, ch) in text.chars().chain("\r\n".chars()).enumerate() {
            let index = layout.text.len();
            layout.text.push(ch);
            let rect = SelectionRect::new(i as f32 * 0.005, line as f32 * 0.1, 0.005, 0.05);
            layout.chars.push(CharBox { index, rect, line });
        }
    }
    layout
}

fn found(builtin: Builtin, text: &str) -> Vec<String> {
    Matcher::new(&[builtin], "", false)
        .unwrap()
        .find(&layout(&[text]))
        .unwrap()
        .into_iter()
        .map(|hit| hit.text)
        .collect()
}

#[test]
fn builtins_match_their_fixtures_and_reject_near_misses() {
    assert_eq!(
        found(Builtin::Email, "to Ann.O+x@mail.example.co, or b@c"),
        ["Ann.O+x@mail.example.co"]
    );
    assert_eq!(
        found(
            Builtin::Phone,
            "(212) 555-0187 / 212.555.0188 / +44 20 7946 0958 / 2125550189 / 12-34"
        ),
        [
            "(212) 555-0187",
            "212.555.0188",
            "+44 20 7946 0958",
            "2125550189"
        ]
    );
    assert_eq!(
        found(Builtin::Ssn, "SSN 078-05-1120, order 1078-05-11200"),
        ["078-05-1120"]
    );
    assert_eq!(
        found(
            Builtin::CreditCard,
            "4111 1111 1111 1111 and 4111 1111 1111 1112 and 378282246310005"
        ),
        ["4111 1111 1111 1111", "378282246310005"]
    );
    assert_eq!(
        found(
            Builtin::Ipv4,
            "host 10.0.0.255. not 1.2.3.4.5 nor 999.1.1.1"
        ),
        ["10.0.0.255"]
    );
    assert!(luhn("5555-5555-5555-4444"));
    assert!(!luhn("5555-5555-5555-4445"));
}

#[test]
fn hits_carry_regions_context_and_custom_queries() {
    let page = layout(&["Client: Jane Doe", "mail jane@x.org now"]);
    let matcher = Matcher::new(&[Builtin::Email], "jane  doe", false).unwrap();
    let hits = matcher.find(&page).unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].text, "Jane Doe");
    assert!(hits[1].context.contains("mail jane@x.org now"));
    let (x, y, w, _) = hits[0].marks[0].rect;
    assert!((x - 0.04).abs() < 1e-3 && y < 0.001 && (w - 0.04).abs() < 1e-3);

    // A match across lines gets one region per line.
    let split = Matcher::new(&[], "doe mail", false).unwrap();
    assert_eq!(split.find(&page).unwrap()[0].marks.len(), 2);
    // Overlapping queries merge into one hit.
    let both = Matcher::new(&[Builtin::Email], "x.org now", false).unwrap();
    assert_eq!(both.find(&page).unwrap()[0].text, "jane@x.org now");
    let regex = Matcher::new(&[], r"j\w+@", true).unwrap();
    assert_eq!(regex.find(&page).unwrap()[0].text, "jane@");

    assert!(Matcher::new(&[], "(", true).is_err());
    assert!(Matcher::new(&[], "  ", false).is_err());
    assert!(Matcher::new(&[], "", false).is_err());
    assert!(Matcher::new(&[], &"a".repeat(300), false).is_err());
    let flood = "a ".repeat(MAX_HITS + 1);
    let all = Matcher::new(&[], "a", false).unwrap();
    assert!(all.find(&layout(&[&flood])).is_err());
}

fn document(content: &str, extra: impl FnOnce(&mut Document)) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let stream = doc.add_object(Stream::new(Default::default(), content.into()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => stream,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    extra(&mut doc);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn places(bytes: &[u8], text: &str) -> Vec<&'static str> {
    verify_redacted_bytes(bytes, &[text.to_owned()], &["Jane Doe".to_owned()])
        .unwrap()
        .into_iter()
        .map(|leak| leak.place)
        .collect()
}

#[test]
fn a_clean_file_passes_and_every_hiding_place_is_caught() {
    let clean = document("BT (nothing here) Tj ET", |_| {});
    assert!(places(&clean, "nothing here").is_empty());

    assert_eq!(places(&clean, "JANE\r\nDOE"), ["the text layer"]);
    let kerned = document("BT [(Ja) -20 (ne D) 3 (oe)] TJ ET", |_| {});
    assert_eq!(places(&kerned, ""), ["page content"]);

    let compressed = document("", |doc| {
        let mut stream = Stream::new(Default::default(), b"x Jane Doe x".repeat(20));
        stream.compress().unwrap();
        assert!(stream.dict.has(b"Filter"));
        doc.add_object(stream);
    });
    assert_eq!(places(&compressed, ""), ["a data stream"]);

    let info = document("", |doc| {
        let utf16: Vec<u8> = "\u{feff}Jane Doe"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        let info = doc.add_object(dictionary! {
            "Author" => Object::String(utf16, lopdf::StringFormat::Hexadecimal),
        });
        doc.trailer.set("Info", info);
    });
    assert_eq!(places(&info, ""), ["document data"]);

    let mut history = clean.clone();
    history.extend_from_slice(b"\nstartxref\n0\n%%EOF\n");
    assert!(verify_redacted_bytes(&history, &[], &["Jane".into()]).is_err());
    assert!(verify_redacted_bytes(b"not a pdf", &[], &["Jane".into()]).is_err());
    let opaque = document("", |doc| {
        let mut stream = Stream::new(dictionary! { "Filter" => "Crypt" }, vec![1, 2, 3]);
        stream.allows_compression = false;
        doc.add_object(stream);
    });
    assert!(verify_redacted_bytes(&opaque, &[], &["Jane".into()]).is_err());
}

#[test]
fn a_card_followed_or_preceded_by_other_digits_is_still_found() {
    for text in [
        "4111 1111 1111 1111 12/27",
        "4111 1111 1111 1111 123",
        "card 4111-1111-1111-1111 2027",
        "item 7 4111 1111 1111 1111",
    ] {
        let hits = found(Builtin::CreditCard, text);
        assert!(
            hits.iter()
                .any(|hit| hit.replace('-', " ").contains("4111 1111 1111 1111")),
            "{text}: {hits:?}"
        );
    }
    assert!(found(Builtin::CreditCard, "41111111111111112").is_empty());
}
