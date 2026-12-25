use super::*;
use lopdf::dictionary;

fn run(bytes: &[u8], settings: &Settings) -> Compressed {
    compress(bytes, settings, &mut |_| Ok(())).unwrap()
}

/// A smooth gradient with grain: compresses like a photograph.
pub(crate) fn photo(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 7u32;
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let grain = (seed >> 27) as u8;
            [
                (x % 200) as u8 + grain,
                (y % 200) as u8 + grain,
                ((x + y) % 200) as u8 + grain,
            ]
        })
        .collect()
}

pub(crate) fn image_stream(width: u32, height: u32, filter: &str, data: Vec<u8>) -> Stream {
    let mut dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image",
        "Width" => i64::from(width), "Height" => i64::from(height),
        "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
    };
    if !filter.is_empty() {
        dict.set("Filter", filter);
    }
    Stream::new(dict, data).with_compression(false)
}

/// Each page draws its own image object at `points` square, plus a line of
/// text, and the outline bookmarks the first page.
pub(crate) fn document(images: Vec<Stream>, points: i64) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::new();
    for image in images {
        let image = doc.add_object(image);
        let text = format!(
            "q {points} 0 0 {points} 0 0 cm /Im Do Q BT /F 12 Tf 10 10 Td (Searchable words) Tj ET"
        );
        let content = doc.add_object(Stream::new(dictionary! {}, text.into_bytes()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F" => font },
                "XObject" => dictionary! { "Im" => image },
            },
        });
        kids.push(Object::Reference(page));
    }
    let first = kids[0].clone();
    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );
    let outlines = doc.new_object_id();
    let item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Chapter One"), "Parent" => outlines,
        "Dest" => vec![first, "Fit".into()],
    });
    doc.objects.insert(
        outlines,
        Object::Dictionary(
            dictionary! { "Type" => "Outlines", "First" => item, "Last" => item, "Count" => 1 },
        ),
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id, "Outlines" => outlines,
    });
    let info = doc.add_object(dictionary! { "Title" => Object::string_literal("Secret") });
    doc.trailer.set("Root", catalog);
    doc.trailer.set("Info", info);
    // An orphan left behind by an earlier save.
    doc.add_object(Stream::new(dictionary! {}, photo(100, 100)).with_compression(false));
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn images(bytes: &[u8]) -> Vec<(i64, Vec<u8>, Vec<u8>)> {
    let doc = Document::load_mem(bytes).unwrap();
    doc.objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|s| is_image(s))
        .map(|s| {
            (
                s.dict.get(b"Width").unwrap().as_i64().unwrap(),
                s.dict
                    .get(b"ColorSpace")
                    .unwrap()
                    .as_name()
                    .unwrap()
                    .to_vec(),
                s.content.clone(),
            )
        })
        .collect()
}

fn assert_intact(bytes: &[u8], pages: usize) {
    let doc = Document::load_mem(bytes).unwrap();
    assert_eq!(doc.get_pages().len(), pages);
    let first = *doc.get_pages().keys().next().unwrap();
    assert!(
        doc.extract_text(&[first])
            .unwrap()
            .contains("Searchable words")
    );
    assert_eq!(doc.get_toc().unwrap().toc[0].title, "Chapter One");
}

#[test]
fn presets_shrink_image_heavy_files_strictly_in_order() {
    // 1200 px drawn four inches wide: 300 DPI.
    let input = document(vec![image_stream(1200, 1200, "", photo(1200, 1200))], 288);
    let size = |preset: Preset| {
        let done = run(&input, &preset.settings());
        assert!(done.reduced);
        assert_intact(&done.bytes, 1);
        done.bytes.len()
    };
    let (less, recommended, extreme) = (
        size(Preset::Less),
        size(Preset::Recommended),
        size(Preset::Extreme),
    );
    assert!(less < input.len());
    assert!(
        recommended < less && extreme < recommended,
        "{less} {recommended} {extreme}"
    );
    let widths = |preset: Preset| images(&run(&input, &preset.settings()).bytes)[0].0;
    assert_eq!(widths(Preset::Less), 1200);
    assert_eq!(widths(Preset::Recommended), 600);
    assert_eq!(widths(Preset::Extreme), 288);
}

#[test]
fn custom_settings_convert_to_grayscale_and_strip_metadata() {
    let input = document(vec![image_stream(400, 400, "", photo(400, 400))], 288);
    let values: OptionValues = [
        ("preset", OptionValue::Choice("custom".into())),
        ("dpi", OptionValue::Int(50)),
        ("jpeg_quality", OptionValue::Int(40)),
        ("grayscale", OptionValue::Bool(true)),
        ("strip_metadata", OptionValue::Bool(true)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let settings = Settings::from_values(&values);
    assert_eq!((settings.dpi, settings.quality), (50, 40));
    let done = run(&input, &settings);
    let held = images(&done.bytes);
    assert_eq!((held[0].0, &held[0].1[..]), (200, &b"DeviceGray"[..]));
    assert!(
        !Document::load_mem(&done.bytes)
            .unwrap()
            .trailer
            .has(b"Info")
    );
    assert_intact(&done.bytes, 1);
}

#[test]
fn repeated_images_are_stored_once_and_orphans_dropped() {
    let image = image_stream(300, 300, "", photo(300, 300));
    let input = document(vec![image.clone(), image.clone(), image], 288);
    let done = run(&input, &Preset::Less.settings());
    assert_eq!(images(&done.bytes).len(), 1);
    assert!(done.bytes.len() < input.len() / 3);
    assert_intact(&done.bytes, 3);
}

#[test]
fn an_already_small_image_is_never_inflated() {
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 20)
        .write_image(&photo(300, 300), 300, 300, ExtendedColorType::Rgb8)
        .unwrap();
    let input = document(vec![image_stream(300, 300, "DCTDecode", jpeg.clone())], 288);
    let done = run(&input, &Preset::Less.settings());
    assert_eq!(images(&done.bytes)[0].2, jpeg);

    // Compressing the result again finds nothing and hands back the input.
    let again = run(&done.bytes, &Preset::Less.settings());
    assert!(!again.reduced);
    assert_eq!(again.bytes, done.bytes);
}

#[test]
fn protected_and_unreadable_files_are_refused_and_cancel_stops() {
    let input = document(vec![image_stream(8, 8, "", photo(8, 8))], 72);
    let nothing = &mut |_| Ok(());
    let settings = Preset::Recommended.settings();
    let err = compress(b"not a pdf", &settings, nothing).unwrap_err();
    assert!(err.contains("Cannot read"), "{err}");
    let locked =
        crate::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&input, None)
            .unwrap();
    let err = compress(&locked, &settings, nothing).unwrap_err();
    assert!(err.contains("Protected"), "{err}");
    let err = compress(&input, &settings, &mut |_| Err("Cancelled".into())).unwrap_err();
    assert_eq!(err, "Cancelled");
}
