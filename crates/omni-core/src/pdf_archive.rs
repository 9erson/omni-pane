//! `Export as PDF/A-2b…` (#596). The document is rewritten and then checked by
//! [`verify`]; anything that cannot be made to pass refuses with the reason.
//! The checks are structural, not a full ISO 19005-2 validation.

mod fonts;
mod icc;
mod verify;

pub use fonts::system_font;
pub use icc::srgb_profile;
pub use verify::verify;

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

/// Resolves a base font name (such as `Helvetica-Bold`) to a TrueType file and
/// the family it stands for.
pub type FontResolver<'a> = dyn Fn(&str) -> Option<(String, Vec<u8>)> + 'a;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub actions: usize,
    pub annotations: usize,
    pub hidden: usize,
    pub attachments: usize,
    pub fonts: Vec<String>,
    pub signed: bool,
}

impl Report {
    pub fn message(&self) -> String {
        let mut parts = Vec::new();
        for (count, what) in [
            (self.actions, "JavaScript or dynamic actions"),
            (self.annotations, "multimedia or file annotations"),
            (self.hidden, "hidden annotations"),
            (self.attachments, "attached files"),
        ] {
            if count > 0 {
                parts.push(format!("Removed {count} {what}"));
            }
        }
        if !self.fonts.is_empty() {
            parts.push(format!("Embedded {}", self.fonts.join(", ")));
        }
        if self.signed {
            parts.push("Signatures no longer validate on the copy".into());
        }
        parts.push("Attached sRGB OutputIntent".into());
        parts.push("Passed built-in PDF/A-2b structural checks, not a full ISO validation".into());
        parts.join(" · ")
    }
}

const ACTIONS: &[&[u8]] = &[
    b"JavaScript",
    b"Launch",
    b"Sound",
    b"Movie",
    b"ResetForm",
    b"ImportData",
    b"SetState",
    b"NoOp",
    b"Rendition",
    b"Trans",
    b"GoTo3DView",
    b"SetOCGState",
    b"Hide",
];
const ANNOTATIONS: &[&[u8]] = &[
    b"Sound",
    b"Movie",
    b"Screen",
    b"3D",
    b"RichMedia",
    b"FileAttachment",
];

pub(crate) fn name_of<'a>(dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dict.get(key).and_then(Object::as_name).ok()
}

pub(crate) fn forbidden_action(dict: &Dictionary) -> bool {
    match name_of(dict, b"S") {
        Some(b"Named") => !matches!(
            name_of(dict, b"N"),
            Some(b"NextPage" | b"PrevPage" | b"FirstPage" | b"LastPage")
        ),
        Some(kind) => ACTIONS.contains(&kind),
        None => false,
    }
}

pub(crate) fn forbidden_annotation(dict: &Dictionary) -> bool {
    name_of(dict, b"Subtype").is_some_and(|s| ANNOTATIONS.contains(&s))
        && (name_of(dict, b"Type") == Some(b"Annot") || dict.has(b"Rect"))
}

/// Every dictionary in `object`, direct children included.
pub(crate) fn walk(object: &Object, visit: &mut dyn FnMut(&Dictionary)) {
    match object {
        Object::Dictionary(dict) => {
            visit(dict);
            dict.iter().for_each(|(_, v)| walk(v, visit));
        }
        Object::Stream(stream) => {
            visit(&stream.dict);
            stream.dict.iter().for_each(|(_, v)| walk(v, visit));
        }
        Object::Array(items) => items.iter().for_each(|v| walk(v, visit)),
        _ => {}
    }
}

fn walk_mut(object: &mut Object, visit: &mut dyn FnMut(&mut Dictionary)) {
    match object {
        Object::Dictionary(dict) => {
            visit(dict);
            dict.iter_mut().for_each(|(_, v)| walk_mut(v, visit));
        }
        Object::Stream(stream) => {
            visit(&mut stream.dict);
            stream.dict.iter_mut().for_each(|(_, v)| walk_mut(v, visit));
        }
        Object::Array(items) => items.iter_mut().for_each(|v| walk_mut(v, visit)),
        _ => {}
    }
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    doc.dereference(object).map_or(object, |(_, o)| o)
}

fn strip(doc: &mut Document, report: &mut Report) -> Result<(), String> {
    let mut actions = BTreeSet::new();
    let mut annotations = BTreeSet::new();
    for (id, object) in &doc.objects {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        if forbidden_action(dict) {
            actions.insert(*id);
        }
        if forbidden_annotation(dict) {
            annotations.insert(*id);
        }
    }
    let is_action = |v: &Object, ids: &BTreeSet<ObjectId>| match v {
        Object::Reference(id) => ids.contains(id),
        Object::Dictionary(d) => forbidden_action(d),
        _ => false,
    };

    // The name trees that run scripts or carry files.
    let catalog = doc.catalog().map_err(|e| e.to_string())?;
    let names = catalog
        .get(b"Names")
        .ok()
        .and_then(|n| resolve(doc, n).as_dict().ok())
        .cloned();
    if let Some(mut names) = names {
        if names.remove(b"JavaScript").is_some() {
            report.actions += 1;
        }
        if names.remove(b"EmbeddedFiles").is_some() {
            report.attachments += 1;
        }
        names.remove(b"Renditions");
        doc.catalog_mut()
            .map_err(|e| e.to_string())?
            .set("Names", names);
    }
    let catalog = doc.catalog_mut().map_err(|e| e.to_string())?;
    for key in [&b"AF"[..], b"Requirements", b"NeedsRendering", b"Perms"] {
        catalog.remove(key);
    }

    let mut removed = 0;
    for object in doc.objects.values_mut() {
        walk_mut(object, &mut |dict| {
            if dict.remove(b"AA").is_some() {
                removed += 1;
            }
            let widget = name_of(dict, b"Subtype") == Some(b"Widget") || dict.has(b"FT");
            for key in [&b"A"[..], b"OpenAction", b"PA", b"Next"] {
                let Ok(value) = dict.get(key) else { continue };
                let drop = match value {
                    Object::Array(items) => items.iter().any(|v| is_action(v, &actions)),
                    other => is_action(other, &actions),
                };
                // A form widget may not carry any action.
                if drop || (widget && key == b"A") {
                    dict.remove(key);
                    removed += 1;
                }
            }
            for key in [&b"XFA"[..], b"NeedAppearances", b"PresSteps"] {
                dict.remove(key);
            }
            // Graphics state and image keys that archives may not use.
            dict.remove(b"TR");
            if dict.has(b"TR2") {
                dict.set("TR2", "Default");
            }
            if name_of(dict, b"Subtype") == Some(b"Image") {
                if dict.has(b"Interpolate") {
                    dict.set("Interpolate", false);
                }
                dict.remove(b"Alternates");
            }
            dict.remove(b"OPI");
        });
    }
    report.actions += removed;

    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for page in pages {
        let Some(list) = doc
            .get_dictionary(page)
            .ok()
            .and_then(|p| p.get(b"Annots").ok())
            .and_then(|a| resolve(doc, a).as_array().ok())
            .cloned()
        else {
            continue;
        };
        let mut kept = Vec::new();
        for mut entry in list {
            let dict = resolve(doc, &entry).as_dict().ok().cloned();
            let Some(mut dict) = dict else { continue };
            let gone = matches!(&entry, Object::Reference(id) if annotations.contains(id));
            if gone || forbidden_annotation(&dict) {
                report.annotations += 1;
                continue;
            }
            // Archives forbid hidden flags; clearing them would reveal it.
            let flags = dict.get(b"F").and_then(Object::as_i64).unwrap_or(0);
            if name_of(&dict, b"Subtype") != Some(b"Popup") && flags & (2 | 32) != 0 {
                report.hidden += 1;
                continue;
            }
            if name_of(&dict, b"Subtype") != Some(b"Popup") {
                // Printable and never hidden.
                dict.set("F", (flags | 4) & !(1 | 2 | 32 | 256));
                match &entry {
                    Object::Reference(id) => {
                        doc.objects.insert(*id, dict.into());
                    }
                    _ => entry = dict.into(),
                }
            }
            kept.push(entry);
        }
        doc.get_dictionary_mut(page)
            .map_err(|e| e.to_string())?
            .set("Annots", kept);
    }

    // Optional content needs a named default configuration without auto state.
    let properties = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"OCProperties").ok())
        .and_then(|p| resolve(doc, p).as_dict().ok())
        .cloned();
    if let Some(mut properties) = properties {
        let config = properties
            .get(b"D")
            .ok()
            .and_then(|d| resolve(doc, d).as_dict().ok())
            .cloned();
        if let Some(mut config) = config {
            config.remove(b"AS");
            if !config.has(b"Name") {
                config.set("Name", Object::string_literal("Default"));
            }
            properties.set("D", config);
            properties.remove(b"Configs");
            doc.catalog_mut()
                .map_err(|e| e.to_string())?
                .set("OCProperties", properties);
        }
    }

    // LZW is not allowed; keep the data under Flate.
    for object in doc.objects.values_mut() {
        if let Object::Stream(stream) = object
            && verify::uses_filter(&stream.dict, b"LZWDecode")
        {
            let data = stream
                .decompressed_content_with_limit(256 << 20)
                .map_err(|_| "Cannot re-encode an LZW stream")?;
            stream.dict.remove(b"Filter");
            stream.dict.remove(b"DecodeParms");
            stream.set_content(data);
            stream.compress().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// A PDF text string as Unicode.
fn text_of(object: &Object) -> Option<String> {
    let Object::String(bytes, _) = object else {
        return None;
    };
    let text = match bytes.strip_prefix(&[0xFE, 0xFF]) {
        Some(utf16) => String::from_utf16_lossy(
            &utf16
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        ),
        None => bytes.iter().map(|&b| char::from(b)).collect(),
    };
    Some(text.trim_end_matches('\0').to_owned())
}

fn text_string(text: &str) -> Object {
    if text.is_ascii() {
        Object::string_literal(text)
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

/// `D:YYYYMMDDHHmmSS+HH'mm'` as XMP writes it, with its PDF form.
fn date(pdf: &str) -> Option<(String, String)> {
    let digits = pdf.strip_prefix("D:").unwrap_or(pdf);
    let stamp = digits.get(..14)?;
    let time = chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok()?;
    let zone = &digits[14..];
    let offset = match zone.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let number: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let hours: u32 = number.get(..2)?.parse().ok()?;
            let minutes: u32 = number.get(2..4).map_or(Some(0), |m| m.parse().ok())?;
            (hours < 24 && minutes < 60).then_some((sign, hours, minutes))?
        }
        _ => ('+', 0, 0),
    };
    let (sign, hours, minutes) = offset;
    Some((
        format!(
            "{}{sign}{hours:02}:{minutes:02}",
            time.format("%Y-%m-%dT%H:%M:%S")
        ),
        format!("D:{stamp}{sign}{hours:02}'{minutes:02}'"),
    ))
}

fn escape(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Rewrite `/Info` and write the XMP packet that says the same.
fn metadata(doc: &mut Document) -> Result<(), String> {
    let old = doc
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|i| resolve(doc, i).as_dict().ok())
        .cloned()
        .unwrap_or_default();
    let mut info = Dictionary::new();
    let mut xmp = String::new();
    for (key, element) in [
        (&b"Title"[..], "dc:title"),
        (b"Author", "dc:creator"),
        (b"Subject", "dc:description"),
        (b"Keywords", "pdf:Keywords"),
        (b"Creator", "xmp:CreatorTool"),
        (b"Producer", "pdf:Producer"),
    ] {
        let Some(value) = old.get(key).ok().map(|v| resolve(doc, v)).and_then(text_of) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        info.set(key, text_string(&value));
        let value = escape(&value);
        xmp.push_str(&match element {
            "dc:title" | "dc:description" => format!(
                "<{element}><rdf:Alt><rdf:li xml:lang=\"x-default\">{value}</rdf:li></rdf:Alt></{element}>\n"
            ),
            "dc:creator" => {
                format!("<{element}><rdf:Seq><rdf:li>{value}</rdf:li></rdf:Seq></{element}>\n")
            }
            _ => format!("<{element}>{value}</{element}>\n"),
        });
    }
    for (key, element) in [
        (&b"CreationDate"[..], "xmp:CreateDate"),
        (b"ModDate", "xmp:ModifyDate"),
    ] {
        if let Some((iso, pdf)) = old.get(key).ok().and_then(text_of).and_then(|d| date(&d)) {
            info.set(key, Object::string_literal(pdf));
            xmp.push_str(&format!("<{element}>{iso}</{element}>\n"));
        }
    }
    let packet = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
         <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" \
         xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n\
         <pdfaid:part>2</pdfaid:part>\n<pdfaid:conformance>B</pdfaid:conformance>\n{xmp}\
         </rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>"
    );
    // Only the document's own packet is known to conform.
    for object in doc.objects.values_mut() {
        walk_mut(object, &mut |dict| {
            dict.remove(b"Metadata");
        });
    }
    let stream = Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        packet.into_bytes(),
    )
    .with_compression(false);
    let stream = doc.add_object(stream);
    doc.catalog_mut()
        .map_err(|e| e.to_string())?
        .set("Metadata", stream);
    if info.is_empty() {
        doc.trailer.remove(b"Info");
    } else {
        let info = doc.add_object(info);
        doc.trailer.set("Info", info);
    }
    Ok(())
}

fn output_intent(doc: &mut Document) -> Result<(), String> {
    let mut profile = Stream::new(dictionary! { "N" => 3 }, srgb_profile());
    profile.compress().map_err(|e| e.to_string())?;
    let profile = doc.add_object(profile);
    let intent = doc.add_object(dictionary! {
        "Type" => "OutputIntent",
        "S" => "GTS_PDFA1",
        "OutputConditionIdentifier" => Object::string_literal("sRGB IEC61966-2.1"),
        "Info" => Object::string_literal("sRGB IEC61966-2.1"),
        "DestOutputProfile" => profile,
    });
    doc.catalog_mut()
        .map_err(|e| e.to_string())?
        .set("OutputIntents", vec![intent.into()]);
    Ok(())
}

/// The archival copy of `input`, already verified.
pub fn convert(
    input: &[u8],
    fonts: &FontResolver<'_>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Report), String> {
    let mut doc = crate::pdf_extract::load_unprotected(input)?;
    let mut report = Report {
        signed: crate::pdf_keywords::is_signed(input),
        ..Report::default()
    };
    check()?;
    strip(&mut doc, &mut report)?;
    check()?;
    report.fonts = fonts::embed(&mut doc, fonts)?;
    check()?;
    metadata(&mut doc)?;
    output_intent(&mut doc)?;
    doc.version = "1.7".into();
    doc.binary_mark = vec![0xE2, 0xE3, 0xCF, 0xD3];
    let id = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(input);
        Object::String(digest[..16].to_vec(), StringFormat::Hexadecimal)
    };
    doc.trailer.set("ID", vec![id.clone(), id]);
    for key in [
        &b"Type"[..],
        b"W",
        b"Index",
        b"Filter",
        b"DecodeParms",
        b"Length",
        b"Prev",
        b"XRefStm",
    ] {
        doc.trailer.remove(key);
    }
    doc.prune_objects();
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    check()?;
    verify(&out)
        .map_err(|problems| format!("Cannot make this PDF/A-2b: {}", problems.join("; ")))?;
    Ok((out, report))
}

#[cfg(test)]
mod tests;
