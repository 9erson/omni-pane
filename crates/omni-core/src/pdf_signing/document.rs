//! The PDF half: the appended `/Sig` revision, its `/ByteRange`, and finding
//! and checking the signatures a file carries.

use super::{Integrity, SignatureReport, Signer, Transport, cms};
use crate::pdf_markup::markup_bounds_in_points;
use der::DateTime;
use lopdf::{
    Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, StringFormat, dictionary,
};
use std::time::SystemTime;

const FAILED: &str = "Cannot add a signature to this PDF";
/// Room reserved for the signature itself; a timestamp token is larger.
const ROOM: usize = 16 * 1024;
const TIMESTAMPED_ROOM: usize = 48 * 1024;
const PLACEHOLDER: i64 = 9_999_999_999;

/// Where a visible signature goes: a page and a rectangle `(x, y, w, h)`
/// normalized from the top left of the page as displayed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleSignature {
    pub page: u32,
    pub rect: (f64, f64, f64, f64),
}

#[derive(Clone, Debug)]
pub struct SignOptions {
    pub reason: String,
    pub location: String,
    pub visible: Option<VisibleSignature>,
    pub time: SystemTime,
}

fn text(value: &str) -> Object {
    if value.is_ascii() {
        return Object::string_literal(value);
    }
    let utf16: Vec<u8> = "\u{feff}"
        .encode_utf16()
        .chain(value.encode_utf16())
        .flat_map(u16::to_be_bytes)
        .collect();
    Object::String(utf16, StringFormat::Hexadecimal)
}

fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut node = doc.get_dictionary(page).ok()?;
    for _ in 0..64 {
        if let Ok(value) = node.get(key) {
            return doc.dereference(value).ok().map(|(_, v)| v);
        }
        node = doc
            .dereference(node.get(b"Parent").ok()?)
            .ok()?
            .1
            .as_dict()
            .ok()?;
    }
    None
}

/// The widget rectangle and appearance for a visible signature.
fn appearance(
    doc: &Document,
    page: ObjectId,
    rect: (f64, f64, f64, f64),
    lines: &[String],
) -> Result<([f64; 4], Stream), String> {
    let bad = || "Cannot place the signature on that page".to_owned();
    let boxed = |key: &[u8]| {
        let values = inherited(doc, page, key)?.as_array().ok()?;
        let n: Vec<f64> = values
            .iter()
            .filter_map(|v| doc.dereference(v).ok()?.1.as_float().ok().map(f64::from))
            .collect();
        (n.len() == 4).then(|| {
            (
                n[0].min(n[2]),
                n[1].min(n[3]),
                n[0].max(n[2]),
                n[1].max(n[3]),
            )
        })
    };
    let visible = boxed(b"CropBox")
        .or_else(|| boxed(b"MediaBox"))
        .ok_or_else(bad)?;
    let turns = inherited(doc, page, b"Rotate")
        .and_then(|r| r.as_i64().ok())
        .unwrap_or(0)
        .rem_euclid(360)
        / 90;
    let (x, y, w, h) = rect;
    let (l, b, r, t) = markup_bounds_in_points(
        (x as f32, y as f32, w as f32, h as f32),
        visible,
        turns as u8,
    )
    .ok_or_else(bad)?;
    // The box as the reader sees it.
    let (width, height) = if turns % 2 == 1 {
        (t - b, r - l)
    } else {
        (r - l, t - b)
    };
    let size = (height / (lines.len() as f64 + 1.)).clamp(3., 11.);
    let mut content = format!(
        "q 1 1 1 rg 0 0 0 RG 0.75 w 0 0 {width:.2} {height:.2} re B BT 0 0 0 rg /F {size:.2} Tf\n"
    )
    .into_bytes();
    for (i, line) in lines.iter().enumerate() {
        let at = height - size * (i as f64 + 1.2);
        content.extend_from_slice(format!("1 0 0 1 4 {at:.2} Tm (").as_bytes());
        for c in line.chars() {
            // WinAnsi matches Latin-1 for the printable range.
            let byte = u8::try_from(c).ok().filter(|b| *b >= 32).unwrap_or(b'?');
            if matches!(byte, b'(' | b')' | b'\\') {
                content.push(b'\\');
            }
            content.push(byte);
        }
        content.extend_from_slice(b") Tj\n");
    }
    content.extend_from_slice(b"ET Q");
    // Turn the box back so it reads upright on a rotated page.
    let matrix: [i64; 4] = match turns {
        1 => [0, 1, -1, 0],
        2 => [-1, 0, 0, -1],
        3 => [0, -1, 1, 0],
        _ => [1, 0, 0, 1],
    };
    let mut matrix: Vec<Object> = matrix.into_iter().map(Object::from).collect();
    matrix.extend([0.into(), 0.into()]);
    let form = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), (width as f32).into(), (height as f32).into()],
            "Matrix" => matrix,
            "Resources" => dictionary! { "Font" => dictionary! { "F" => dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            } } },
        },
        content,
    );
    Ok(([l, b, r, t], form))
}

/// Clone `id` into the new revision and return it for editing.
fn revise(update: &mut IncrementalDocument, id: ObjectId) -> Result<&mut Object, String> {
    update
        .opt_clone_object_to_new_document(id)
        .map_err(|_| FAILED.to_owned())?;
    update
        .new_document
        .get_object_mut(id)
        .map_err(|_| FAILED.to_owned())
}

/// Append `value` to the array at `key` of the dictionary `owner`, following
/// an indirect array into the new revision.
fn push(
    update: &mut IncrementalDocument,
    owner: ObjectId,
    key: &str,
    value: Object,
) -> Result<(), String> {
    let fail = |_| FAILED.to_owned();
    let dictionary = revise(update, owner)?.as_dict_mut().map_err(fail)?;
    match dictionary.get(key.as_bytes()) {
        Ok(Object::Reference(array)) => {
            let array = *array;
            revise(update, array)?
                .as_array_mut()
                .map_err(fail)?
                .push(value);
        }
        Ok(Object::Array(items)) => {
            let mut items = items.clone();
            items.push(value);
            dictionary.set(key, items);
        }
        _ => dictionary.set(key, vec![value]),
    }
    Ok(())
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|at| at + from)
}

/// Append a signed revision to `input`, leaving every existing byte (and so
/// every earlier signature) as it was. `tsa` is only contacted when given.
pub fn sign(
    input: &[u8],
    signer: &dyn Signer,
    options: &SignOptions,
    tsa: Option<&Transport<'_>>,
) -> Result<Vec<u8>, String> {
    let fail = |_| FAILED.to_owned();
    let previous = Document::load_mem(input).map_err(fail)?;
    if previous.is_encrypted() || previous.was_encrypted() {
        return Err("Remove password protection before signing (Unlock PDF…)".into());
    }
    let pages: Vec<ObjectId> = previous.get_pages().into_values().collect();
    let page_index = options.visible.map_or(0, |v| v.page as usize);
    let page = *pages
        .get(page_index)
        .ok_or_else(|| format!("Page {} is out of range", page_index + 1))?;
    let root = previous
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(fail)?;
    let form = previous
        .catalog()
        .map_err(fail)?
        .get(b"AcroForm")
        .ok()
        .cloned();
    let taken: Vec<Vec<u8>> = previous
        .objects
        .values()
        .filter_map(|o| o.as_dict().ok()?.get(b"T").and_then(Object::as_str).ok())
        .map(<[u8]>::to_vec)
        .collect();
    let field = (1..)
        .map(|n| format!("Signature{n}"))
        .find(|name| !taken.iter().any(|t| t == name.as_bytes()))
        .expect("unbounded range");

    let leaf = signer.certificates().first().ok_or(FAILED)?;
    let who = super::common_name(leaf).unwrap_or_else(|| "Unknown signer".into());
    let when = DateTime::from_system_time(options.time).map_err(fail_der)?;
    let visible = options
        .visible
        .map(|v| {
            let mut lines = vec![
                format!("Digitally signed by {who}"),
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                    when.year(),
                    when.month(),
                    when.day(),
                    when.hour(),
                    when.minutes()
                ),
            ];
            for (label, value) in [("Reason", &options.reason), ("Location", &options.location)] {
                if !value.is_empty() {
                    lines.push(format!("{label}: {value}"));
                }
            }
            appearance(&previous, page, v.rect, &lines)
        })
        .transpose()?;

    let room = if tsa.is_some() {
        TIMESTAMPED_ROOM
    } else {
        ROOM
    };
    let mut update = IncrementalDocument::create_from(input.to_vec(), previous);
    let mut signature = dictionary! {
        "Type" => "Sig",
        "Filter" => "Adobe.PPKLite",
        "SubFilter" => "adbe.pkcs7.detached",
        "ByteRange" => vec![0.into(), PLACEHOLDER.into(), PLACEHOLDER.into(), PLACEHOLDER.into()],
        "Contents" => Object::String(vec![0; room], StringFormat::Hexadecimal),
        "M" => Object::string_literal(format!(
            "D:{:04}{:02}{:02}{:02}{:02}{:02}Z",
            when.year(), when.month(), when.day(), when.hour(), when.minutes(), when.seconds()
        )),
        "Name" => text(&who),
    };
    for (key, value) in [("Reason", &options.reason), ("Location", &options.location)] {
        if !value.is_empty() {
            signature.set(key, text(value));
        }
    }
    let signature = update.new_document.add_object(signature);
    let mut widget = dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
        "T" => Object::string_literal(field), "V" => signature, "P" => page,
        "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        // Printed and locked.
        "F" => 132,
    };
    if let Some(([l, b, r, t], form)) = visible {
        let form = update.new_document.add_object(form);
        widget.set("AP", dictionary! { "N" => form });
        widget.set("Rect", [l, b, r, t].map(Object::Real).to_vec());
    }
    let widget = update.new_document.add_object(widget);
    push(&mut update, page, "Annots", widget.into())?;
    let flags = |form: &mut Dictionary| form.set("SigFlags", 3);
    match form {
        Some(Object::Reference(id)) => {
            flags(revise(&mut update, id)?.as_dict_mut().map_err(fail)?);
            push(&mut update, id, "Fields", widget.into())?;
        }
        other => {
            let mut form = other
                .and_then(|o| o.as_dict().ok().cloned())
                .unwrap_or_default();
            flags(&mut form);
            let fields = form.get(b"Fields").ok().cloned();
            match fields {
                Some(Object::Reference(array)) => revise(&mut update, array)?
                    .as_array_mut()
                    .map_err(fail)?
                    .push(widget.into()),
                other => {
                    let mut items = other
                        .and_then(|o| o.as_array().ok().cloned())
                        .unwrap_or_default();
                    items.push(widget.into());
                    form.set("Fields", items);
                }
            }
            revise(&mut update, root)?
                .as_dict_mut()
                .map_err(fail)?
                .set("AcroForm", form);
        }
    }
    let mut out = Vec::new();
    update.save_to(&mut out).map_err(|_| FAILED.to_owned())?;
    if !out.starts_with(input) {
        return Err(FAILED.into());
    }

    // Fill in the two placeholders, now that their positions are known.
    let zeros = [b"<".as_slice(), &vec![b'0'; room * 2], b">"].concat();
    let start = find(&out, &zeros, input.len()).ok_or(FAILED)?;
    let end = start + zeros.len();
    let marker = format!("{PLACEHOLDER} {PLACEHOLDER} {PLACEHOLDER}");
    let marker = find(&out, marker.as_bytes(), input.len()).ok_or(FAILED)?;
    let open = out[..marker]
        .iter()
        .rposition(|&b| b == b'[')
        .ok_or(FAILED)?;
    let close = find(&out, b"]", marker).ok_or(FAILED)?;
    let range = format!("0 {start} {end} {}", out.len() - end);
    let width = close - open - 1;
    if range.len() > width {
        return Err("This PDF is too large to sign".into());
    }
    out[open + 1..close].copy_from_slice(format!("{range:<width$}").as_bytes());
    let signed = [&out[..start], &out[end..]].concat();
    let cms = cms::sign(signer, &signed, options.time, tsa)?;
    if cms.len() > room {
        return Err("The signature is too large for the space reserved".into());
    }
    for (slot, byte) in out[start + 1..].chunks_exact_mut(2).zip(&cms) {
        slot.copy_from_slice(format!("{byte:02x}").as_bytes());
    }
    // Never hand back a signature that doesn't check out.
    match verify(&out, options.time).last() {
        Some(report) if report.integrity == Integrity::Intact => Ok(out),
        _ => Err("The new signature failed verification · nothing was written".into()),
    }
}

fn fail_der(_: der::Error) -> String {
    FAILED.to_owned()
}

/// A `/Sig` dictionary as found in the file.
struct Found {
    range: [usize; 4],
    contents: Vec<u8>,
    sub_filter: Vec<u8>,
    name: String,
    moment: String,
    reason: String,
    location: String,
}

fn decoded(object: Option<&Object>) -> String {
    let Some(Object::String(bytes, _)) = object else {
        return String::new();
    };
    match bytes.strip_prefix(&[0xfe, 0xff]) {
        Some(units) => String::from_utf16_lossy(
            &units
                .chunks_exact(2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        ),
        None => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

fn collect(object: &Object, depth: u8, out: &mut Vec<Found>) {
    if depth > 8 {
        return;
    }
    match object {
        Object::Array(items) => items.iter().for_each(|i| collect(i, depth + 1, out)),
        Object::Stream(stream) => collect(&Object::Dictionary(stream.dict.clone()), depth + 1, out),
        Object::Dictionary(dict) => {
            let range = dict.get(b"ByteRange").and_then(Object::as_array).ok();
            let contents = dict.get(b"Contents").and_then(Object::as_str).ok();
            if let (Some(range), Some(contents)) = (range, contents) {
                let numbers: Vec<usize> = range
                    .iter()
                    .filter_map(|n| n.as_i64().ok()?.try_into().ok())
                    .collect();
                out.push(Found {
                    range: numbers.try_into().unwrap_or([1, 0, 0, 0]),
                    contents: contents.to_vec(),
                    sub_filter: dict
                        .get(b"SubFilter")
                        .and_then(Object::as_name)
                        .unwrap_or_default()
                        .to_vec(),
                    name: decoded(dict.get(b"Name").ok()),
                    moment: decoded(dict.get(b"M").ok()),
                    reason: decoded(dict.get(b"Reason").ok()),
                    location: decoded(dict.get(b"Location").ok()),
                });
            } else {
                dict.iter().for_each(|(_, v)| collect(v, depth + 1, out));
            }
        }
        _ => {}
    }
}

/// The two signed pieces, if the range is well formed: it must start the
/// file and skip exactly this signature's own hex string.
fn covered(input: &[u8], found: &Found) -> Option<(Vec<u8>, usize)> {
    let [zero, first, second, rest] = found.range;
    let end = second.checked_add(rest)?;
    if zero != 0 || first >= second || end > input.len() {
        return None;
    }
    let gap = &input[first..second];
    let hex = gap.strip_prefix(b"<")?.strip_suffix(b">")?;
    let digits: Vec<u8> = hex
        .iter()
        .map(|&b| char::from(b).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    let bytes: Vec<u8> = digits
        .chunks(2)
        .map(|c| c[0] << 4 | c.get(1).unwrap_or(&0))
        .collect();
    (bytes == found.contents).then(|| ([&input[..first], &input[second..end]].concat(), end))
}

fn validity(certificate: &x509_cert::Certificate, now: SystemTime) -> String {
    let tbs = &certificate.tbs_certificate;
    let from = tbs.validity.not_before.to_system_time();
    let to = tbs.validity.not_after.to_system_time();
    let date = |time: SystemTime| {
        DateTime::from_system_time(time).map_or_else(
            |_| "an unknown date".into(),
            |d| format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day()),
        )
    };
    let status = if now < from {
        format!("Not valid until {}", date(from))
    } else if now > to {
        format!("Expired {}", date(to))
    } else {
        format!("In date until {}", date(to))
    };
    let issuer = if tbs.issuer == tbs.subject {
        "self-signed".to_owned()
    } else {
        format!("issued by {}", tbs.issuer)
    };
    format!("{status} · {issuer} · trust and revocation not checked (offline)")
}

fn unreadable(reason: &str) -> SignatureReport {
    SignatureReport {
        signer: "Unknown".into(),
        signed_at: "Unknown".into(),
        integrity: Integrity::Unreadable(reason.into()),
        certificate: "Unknown".into(),
        timestamp: None,
        reason: String::new(),
        location: String::new(),
    }
}

fn found_signatures(input: &[u8]) -> Vec<Found> {
    let mut found = Vec::new();
    if let Ok(doc) = Document::load_mem(input) {
        for object in doc.objects.values() {
            collect(object, 0, &mut found);
        }
    }
    found.sort_by_key(|f| f.range);
    found.dedup_by(|a, b| a.range == b.range && a.contents == b.contents);
    found
}

/// The first signature's DER and the bytes it signs, for outside checking.
#[doc(hidden)]
pub fn signed_parts(input: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    found_signatures(input)
        .iter()
        .filter_map(|f| {
            let (signed, _) = covered(input, f)?;
            Some((cms::first_value(&f.contents).ok()?.to_vec(), signed))
        })
        .collect()
}

/// Every signature in `input`, oldest first, checked without the network.
/// Empty only when the file carries none.
pub fn verify(input: &[u8], now: SystemTime) -> Vec<SignatureReport> {
    // Each signature names its range and its format; either one surviving
    // means a signature was there, even if the other was corrupted.
    let count = |needle: &[u8]| input.windows(needle.len()).filter(|w| *w == needle).count();
    let marks = count(b"/ByteRange").max(count(b"adbe.pkcs7.") + count(b"ETSI.CAdES."));
    if marks == 0 {
        return Vec::new();
    }
    let found = found_signatures(input);
    let mut reports = Vec::new();
    // Where each report's coverage ends, for the revision check below.
    let mut ends = Vec::new();
    for signature in &found {
        let mut report = unreadable("");
        report.reason.clone_from(&signature.reason);
        report.location.clone_from(&signature.location);
        if !signature.name.is_empty() {
            report.signer.clone_from(&signature.name);
        }
        if !signature.moment.is_empty() {
            report.signed_at.clone_from(&signature.moment);
        }
        let supported = [b"adbe.pkcs7.detached".as_slice(), b"ETSI.CAdES.detached"]
            .contains(&signature.sub_filter.as_slice());
        let mut end = None;
        match covered(input, signature) {
            _ if !supported => {
                report.integrity = Integrity::Unreadable("unsupported signature format".into());
            }
            None => report.integrity = Integrity::Tampered,
            Some((signed, covered_to)) => match cms::check(&signature.contents, &signed) {
                Ok(checked) => {
                    let subject = &checked.certificate.tbs_certificate.subject;
                    report.signer = super::common_name(
                        &der::Encode::to_der(&checked.certificate).unwrap_or_default(),
                    )
                    .unwrap_or_else(|| subject.to_string());
                    if let Some(time) = checked.signing_time {
                        report.signed_at = format!(
                            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC (signer's clock)",
                            time.year(),
                            time.month(),
                            time.day(),
                            time.hour(),
                            time.minutes(),
                            time.seconds()
                        );
                    }
                    report.certificate = validity(&checked.certificate, now);
                    report.timestamp = checked.timestamp;
                    report.integrity = if checked.holds {
                        end = Some(covered_to);
                        Integrity::Intact
                    } else {
                        Integrity::Tampered
                    };
                }
                Err(reason) => report.integrity = Integrity::Unreadable(reason),
            },
        }
        reports.push(report);
        ends.push(end);
    }
    let whole = |end: usize| input[end..].iter().all(u8::is_ascii_whitespace);
    let last_whole = ends.iter().flatten().any(|&end| whole(end));
    for (report, end) in reports.iter_mut().zip(&ends) {
        if let Some(end) = end
            && !whole(*end)
        {
            report.integrity = if !last_whole {
                Integrity::ChangedSince
            } else if super::revision::only_signing(&input[..*end], input) {
                Integrity::SignedAgainSince
            } else {
                Integrity::ChangedThenSigned
            };
        }
    }
    // A signature the reader can no longer parse must not just disappear.
    if marks > found.len() {
        reports.push(unreadable("a signature in this file can't be read"));
    }
    reports
}
