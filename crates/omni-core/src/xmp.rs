//! XMP packet edits for the two things the Inspector changes: location
//! properties and `dc:subject` keywords. Ranges come from a namespace-aware
//! parse; every other byte of the packet is left as it was.

use roxmltree::{Document, Node};
use std::ops::Range;

const DC: &str = "http://purl.org/dc/elements/1.1/";
const PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const UNREADABLE: &str = "Cannot safely rewrite this file's XMP packet";

pub(crate) const EMPTY_PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n</rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>";

/// The XML text of a packet, without the NUL padding some containers add.
fn text(packet: &[u8]) -> Option<&str> {
    let end = packet.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let text = std::str::from_utf8(&packet[..end]).ok()?;
    Some(text)
}

fn parse(text: &str) -> Option<Document<'_>> {
    Document::parse(text.trim_start_matches('\u{feff}')).ok()
}

fn is_location(namespace: &str, name: &str) -> bool {
    if name.starts_with("GPS") || name.starts_with("Gps") {
        return true;
    }
    if ["Latitude", "Longitude", "Altitude"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
        || matches!(name, "LocationCreated" | "LocationShown" | "shotLocation")
    {
        return true;
    }
    let descriptive = namespace.contains("photoshop") || namespace.contains("Iptc4xmp");
    (descriptive
        && matches!(
            name,
            "City" | "State" | "Country" | "CountryCode" | "CountryName" | "Location"
        ))
        || (namespace.contains("dji") && matches!(name, "AbsoluteAltitude" | "RelativeAltitude"))
        || (namespace.contains("wgs84") && matches!(name, "lat" | "long" | "alt"))
}

fn location_ranges(document: &Document<'_>) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    for node in document.descendants().filter(Node::is_element) {
        let tag = node.tag_name();
        if is_location(tag.namespace().unwrap_or(""), tag.name()) {
            ranges.push(node.range());
            continue;
        }
        ranges.extend(
            node.attributes()
                .filter(|a| is_location(a.namespace().unwrap_or(""), a.name()))
                .map(|a| a.range()),
        );
    }
    ranges
}

/// Overwrite every location property with spaces, so the packet keeps its
/// length and every offset around it stays valid.
pub(crate) fn blank_location(packet: &mut [u8]) -> Result<(), String> {
    let Some((source, document)) = text(packet).and_then(|t| Some((t, parse(t)?))) else {
        let suspicious = [&b"GPS"[..], b"Gps", b"Location", b"City"]
            .iter()
            .any(|needle| memchr::memmem::find(packet, needle).is_some())
            || packet.iter().take(64).filter(|&&b| b == 0).count() > 8;
        return if suspicious {
            Err(UNREADABLE.into())
        } else {
            Ok(())
        };
    };
    // Parser offsets are relative to the text after the byte-order mark.
    let skipped = source.len() - source.trim_start_matches('\u{feff}').len();
    for range in location_ranges(&document) {
        packet[range.start + skipped..range.end + skipped].fill(b' ');
    }
    Ok(())
}

/// The `dc:subject` entries of a packet.
pub(crate) fn keywords(packet: &[u8]) -> Vec<String> {
    let Some(document) = text(packet).and_then(parse) else {
        return Vec::new();
    };
    document
        .descendants()
        .filter(|n| n.has_tag_name((DC, "subject")))
        .flat_map(|n| n.descendants())
        .filter(|n| n.has_tag_name((RDF, "li")))
        .filter_map(|n| n.text())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The descriptive properties of a packet, labelled for display.
pub(crate) fn fields(packet: &[u8]) -> Vec<(&'static str, String)> {
    let Some(document) = text(packet).and_then(parse) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (label, namespace, name) in [
        ("Title", DC, "title"),
        ("Description", DC, "description"),
        ("Copyright", DC, "rights"),
        ("Creator", DC, "creator"),
        ("Keywords", DC, "subject"),
        ("Creator tool", XMP, "CreatorTool"),
        ("Created", XMP, "CreateDate"),
    ] {
        let Some(value) = document.descendants().find_map(|node| {
            if node.has_tag_name((namespace, name)) {
                let mut items: Vec<&str> = node
                    .descendants()
                    .filter(|n| n.has_tag_name((RDF, "li")))
                    .filter_map(|n| n.text())
                    .collect();
                if items.is_empty() {
                    items.extend(node.text());
                }
                // Language alternatives repeat one value; lists do not.
                if matches!(name, "title" | "description" | "rights") {
                    items.truncate(1);
                }
                let value = items
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                return (!value.is_empty()).then_some(value);
            }
            node.attribute((namespace, name)).map(str::to_owned)
        }) else {
            continue;
        };
        rows.push((label, value));
    }
    rows
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

const XMP: &str = "http://ns.adobe.com/xap/1.0/";

/// The first value of a simple, `rdf:Alt` or list property.
fn property(packet: &[u8], namespace: &str, name: &str) -> Option<String> {
    let document = text(packet).and_then(parse)?;
    document.descendants().find_map(|node| {
        let value = if node.has_tag_name((namespace, name)) {
            node.descendants()
                .filter(|n| n.has_tag_name((RDF, "li")))
                .find_map(|n| n.text())
                .or_else(|| node.text())
        } else {
            node.attribute((namespace, name))
        };
        value
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}

/// A PDF's document properties as XMP spells them (#585).
#[derive(Default)]
pub(crate) struct DocumentProperties {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: Vec<String>,
    pub creator: String,
    pub producer: String,
}

pub(crate) fn document_properties(packet: &[u8]) -> DocumentProperties {
    let get = |namespace, name| property(packet, namespace, name).unwrap_or_default();
    DocumentProperties {
        title: get(DC, "title"),
        author: get(DC, "creator"),
        subject: get(DC, "description"),
        keywords: keywords(packet),
        creator: get(XMP, "CreatorTool"),
        producer: get(PDF, "Producer"),
    }
}

/// The packet carrying exactly `values`; empty ones are removed.
pub(crate) fn set_document_properties(
    packet: &[u8],
    values: &DocumentProperties,
) -> Result<Vec<u8>, String> {
    let mut body = String::new();
    let mut put = |name: &str, open: &str, close: &str, value: &str| {
        if !value.is_empty() {
            body.push_str(&format!("<{name}>{open}{}{close}</{name}>", escape(value)));
        }
    };
    const ALT: (&str, &str) = (
        "<rdf:Alt><rdf:li xml:lang=\"x-default\">",
        "</rdf:li></rdf:Alt>",
    );
    put("dc:title", ALT.0, ALT.1, &values.title);
    put(
        "dc:creator",
        "<rdf:Seq><rdf:li>",
        "</rdf:li></rdf:Seq>",
        &values.author,
    );
    put("dc:description", ALT.0, ALT.1, &values.subject);
    put("pdf:Keywords", "", "", &values.keywords.join(", "));
    put("pdf:Producer", "", "", &values.producer);
    put("xmp:CreatorTool", "", "", &values.creator);
    body.push_str(&keyword_bag(&values.keywords));
    rewrite(
        packet,
        &[
            (DC, "title"),
            (DC, "creator"),
            (DC, "description"),
            (DC, "subject"),
            (PDF, "Keywords"),
            (PDF, "Producer"),
            (XMP, "CreatorTool"),
        ],
        &body,
    )
}

fn keyword_bag(keywords: &[String]) -> String {
    if keywords.is_empty() {
        return String::new();
    }
    let items: String = keywords
        .iter()
        .map(|keyword| format!("<rdf:li>{}</rdf:li>", escape(keyword)))
        .collect();
    format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>")
}

/// The packet with `dc:subject` replaced by `keywords`. An existing
/// `pdf:Keywords` mirror is dropped so it cannot disagree.
pub(crate) fn set_keywords(packet: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    rewrite(
        packet,
        &[(DC, "subject"), (PDF, "Keywords")],
        &keyword_bag(keywords),
    )
}

/// Drop every `stale` property and add `body` in one new description.
fn rewrite(packet: &[u8], stale: &[(&str, &str)], body: &str) -> Result<Vec<u8>, String> {
    let source = text(packet)
        .ok_or(UNREADABLE)?
        .trim_start_matches('\u{feff}');
    let document = Document::parse(source).map_err(|_| UNREADABLE)?;
    let is_stale = |n: &Node<'_, '_>| stale.iter().any(|&name| n.has_tag_name(name));
    let mut remove: Vec<Range<usize>> = Vec::new();
    for node in document.descendants() {
        if is_stale(&node) {
            // A description left with nothing but stale rows goes with them.
            let parent = node.parent_element().filter(|p| {
                p.has_tag_name((RDF, "Description"))
                    && p.children().filter(Node::is_element).all(|c| is_stale(&c))
                    && p.attributes().all(|a| a.name() == "about")
            });
            remove.push(parent.map_or_else(|| node.range(), |p| p.range()));
        }
        remove.extend(
            node.attributes()
                .filter(|a| {
                    stale
                        .iter()
                        .any(|&(ns, name)| a.namespace() == Some(ns) && a.name() == name)
                })
                .map(|a| a.range()),
        );
    }
    let rdf = document
        .descendants()
        .find(|n| n.has_tag_name((RDF, "RDF")))
        .ok_or(UNREADABLE)?;
    let close = source[rdf.range()]
        .rfind("</")
        .map(|at| rdf.range().start + at)
        .ok_or(UNREADABLE)?;
    let mut out = String::with_capacity(source.len() + 256);
    let mut at = 0;
    remove.sort_by_key(|r| (r.start, usize::MAX - r.end));
    for range in remove {
        if range.start >= at {
            out.push_str(&source[at..range.start]);
            at = range.end;
        }
    }
    out.push_str(&source[at..close]);
    if !body.is_empty() {
        out.push_str(&format!(
            "<rdf:Description xmlns:rdf=\"{RDF}\" rdf:about=\"\" xmlns:dc=\"{DC}\" \
             xmlns:pdf=\"{PDF}\" xmlns:xmp=\"{XMP}\">{body}</rdf:Description>"
        ));
    }
    out.push_str(&source[close..]);
    Ok(out.into_bytes())
}
