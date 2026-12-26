//! Lossless-looking SVG cleanup directly over `roxmltree`: comments, editor
//! data, metadata, empty groups, layout whitespace and, on request, excess
//! coordinate precision.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::ops::Range;

pub const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;
const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// Namespaces only drawing programs read.
const EDITOR_NAMESPACES: &[&str] = &[
    "inkscape.org/namespaces",
    "sodipodi.sourceforge.net",
    "ns.adobe.com",
    "bohemiancoding.com/sketch",
    "figma.com",
    "vectornator.io",
    "corel.com",
    "serif.com",
    "schemas.microsoft.com/visio",
];
/// Prefixes that exist to describe `<metadata>`.
const METADATA_PREFIXES: &[&str] = &["rdf", "cc", "dc"];
/// Elements whose whitespace is content.
const KEEPS_SPACE: &[&str] = &["text", "style", "script", "foreignObject"];
const GEOMETRY: &[&str] = &[
    "d", "points", "x", "y", "width", "height", "cx", "cy", "r", "rx", "ry", "x1", "y1", "x2", "y2",
];

fn is_editor(namespace: &str) -> bool {
    EDITOR_NAMESPACES
        .iter()
        .any(|known| namespace.contains(known))
}

#[derive(Clone)]
struct RawAttr {
    /// Whole ` name="value"` span including leading whitespace.
    full: Range<usize>,
    /// Attribute name span within the start tag.
    key: Range<usize>,
    /// Attribute value span between its quotes.
    value: Range<usize>,
    quote: u8,
}

/// Byte length of the tag starting at the beginning of `source`; `>` inside
/// a quoted attribute value does not end it.
fn tag_len(source: &str) -> usize {
    let mut quote = None;
    for (index, byte) in source.bytes().enumerate() {
        match (quote, byte) {
            (None, b'>') => return index + 1,
            (None, b'"' | b'\'') => quote = Some(byte),
            (Some(open), _) if open == byte => quote = None,
            _ => {}
        }
    }
    source.len()
}

/// Qualified element name slice from a raw start tag.
fn qualified_name(open: &str) -> &str {
    open[1..]
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '>' | '/'))
        .next()
        .unwrap_or_default()
}

/// Collects all raw attributes of a start tag into `out` without allocating
/// per-attribute strings.
fn parse_raw_attrs(open: &str, out: &mut Vec<RawAttr>) {
    out.clear();
    let bytes = open.as_bytes();
    let mut at = 1;
    while at < bytes.len() && !bytes[at].is_ascii_whitespace() && !matches!(bytes[at], b'>' | b'/')
    {
        at += 1;
    }
    loop {
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let key_start = at;
        while at < bytes.len()
            && !bytes[at].is_ascii_whitespace()
            && !matches!(bytes[at], b'=' | b'>' | b'/')
        {
            at += 1;
        }
        if key_start == at {
            break;
        }
        let key_end = at;
        while at < bytes.len() && !matches!(bytes[at], b'"' | b'\'') {
            at += 1;
        }
        let Some(&quote) = bytes.get(at) else {
            break;
        };
        let value_start = at + 1;
        let Some(rel_end) = open[value_start..].find(quote as char) else {
            break;
        };
        let value_end = value_start + rel_end;
        at = value_end + 1;
        out.push(RawAttr {
            full: start..at,
            key: key_start..key_end,
            value: value_start..value_end,
            quote,
        });
    }
}

fn unescape_attr(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    Cow::Owned(
        raw.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// Returns a smaller equivalent of `source`. `precision` rounds coordinates
/// to that many decimals.
pub fn optimize_svg(source: &str, precision: Option<usize>) -> Result<String, String> {
    if source.len() > MAX_SVG_BYTES {
        return Err("SVG file is too large to optimize".into());
    }
    let source = strip_doctype(source.trim_start_matches('\u{feff}'));
    let source = source.as_ref();
    let doc =
        roxmltree::Document::parse(source).map_err(|e| format!("Unable to parse SVG: {e}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err("Not an SVG document".into());
    }

    let nodes: Vec<roxmltree::Node<'_, '_>> = doc.descendants().collect();
    let max_id = nodes.iter().map(|n| n.id().get_usize()).max().unwrap_or(0);
    let mut dropped = vec![false; max_id + 1];
    let mut attrs = Vec::with_capacity(16);

    // Collect editor namespace prefixes from all elements in the document.
    let mut editor_prefixes: HashSet<&str> = HashSet::new();
    for node in &nodes {
        if !node.is_element() {
            continue;
        }
        let start = node.range().start;
        let open = &source[start..start + tag_len(&source[start..])];
        parse_raw_attrs(open, &mut attrs);
        for attr in &attrs {
            let key = &open[attr.key.clone()];
            if let Some(prefix) = key.strip_prefix("xmlns:") {
                let ns = unescape_attr(&open[attr.value.clone()]);
                if is_editor(&ns) {
                    editor_prefixes.insert(prefix);
                }
            }
        }
    }

    // Drop subtrees, comments and layout whitespace top-down.
    let mut pending = Vec::with_capacity(64);
    pending.push((root, false));
    while let Some((node, parent_keep_space)) = pending.pop() {
        let start = node.range().start;
        let open = &source[start..start + tag_len(&source[start..])];
        let mut keep_space = parent_keep_space || KEEPS_SPACE.contains(&node.tag_name().name());
        if !keep_space && open.contains("xml:space") {
            parse_raw_attrs(open, &mut attrs);
            keep_space = attrs.iter().any(|attr| {
                &open[attr.key.clone()] == "xml:space"
                    && unescape_attr(&open[attr.value.clone()]).as_ref() == "preserve"
            });
        }
        for child in node.children() {
            let cid = child.id().get_usize();
            if child.is_element() {
                let drop = child.tag_name().namespace().is_some_and(is_editor)
                    || child.has_tag_name((SVG_NS, "metadata"));
                if drop {
                    for descendant in child.descendants() {
                        dropped[descendant.id().get_usize()] = true;
                    }
                } else {
                    pending.push((child, keep_space));
                }
            } else {
                let raw = &source[child.range()];
                let drop =
                    child.is_comment() || child.is_pi() || (!keep_space && raw.trim().is_empty());
                if drop {
                    dropped[cid] = true;
                }
            }
        }
    }

    // Drop empty groups deepest first (reverse document order), so a group
    // holding only empty groups goes too.
    for node in nodes.iter().rev() {
        if !node.is_element() {
            continue;
        }
        let nid = node.id().get_usize();
        if dropped[nid] || !node.has_tag_name((SVG_NS, "g")) {
            continue;
        }
        if node
            .parent_element()
            .is_some_and(|parent| parent.tag_name().name() == "switch")
        {
            continue;
        }
        let has_content = node.children().any(|child| {
            let cid = child.id().get_usize();
            if dropped[cid] {
                return false;
            }
            if child.is_element() {
                true
            } else {
                !source[child.range()].trim().is_empty()
            }
        });
        if has_content {
            continue;
        }
        let start = node.range().start;
        let open = &source[start..start + tag_len(&source[start..])];
        parse_raw_attrs(open, &mut attrs);
        let kept_group = attrs.iter().any(|attr| {
            let key = &open[attr.key.clone()];
            matches!(key, "id" | "filter")
                || (key == "style" && unescape_attr(&open[attr.value.clone()]).contains("filter"))
        });
        if !kept_group {
            dropped[nid] = true;
        }
    }

    // Collect prefixes still used by surviving elements and non-editor attributes.
    let mut used: HashSet<&str> = HashSet::new();
    for node in &nodes {
        if !node.is_element() || dropped[node.id().get_usize()] {
            continue;
        }
        let start = node.range().start;
        let open = &source[start..start + tag_len(&source[start..])];
        if let Some((prefix, _)) = qualified_name(open).split_once(':') {
            used.insert(prefix);
        }
        parse_raw_attrs(open, &mut attrs);
        for attr in &attrs {
            let key = &open[attr.key.clone()];
            if let Some((prefix, _)) = key.split_once(':')
                && !editor_prefixes.contains(prefix)
                && prefix != "xmlns"
            {
                used.insert(prefix);
            }
        }
    }

    // Single-pass emit into a pre-sized buffer.
    enum Step<'a, 'i> {
        Open(roxmltree::Node<'a, 'i>),
        Close(Range<usize>),
    }

    let mut out = String::with_capacity(source.len());
    let mut rounded_buf = String::with_capacity(128);
    let mut num_scratch = String::with_capacity(32);
    let mut steps = Vec::with_capacity(64);
    steps.push(Step::Open(root));
    while let Some(step) = steps.pop() {
        match step {
            Step::Close(range) => out.push_str(&source[range]),
            Step::Open(node) => {
                let range = node.range();
                if !node.is_element() {
                    out.push_str(&source[range]);
                    continue;
                }
                let start = range.start;
                let end = range.end;
                let open_end = start + tag_len(&source[start..end]);
                let open = &source[start..open_end];
                let self_closing = open.ends_with("/>");

                parse_raw_attrs(open, &mut attrs);
                let mut modified = false;
                for attr in &attrs {
                    let key = &open[attr.key.clone()];
                    if let Some((prefix, _)) = key.split_once(':')
                        && (editor_prefixes.contains(prefix)
                            || (prefix == "xmlns"
                                && key.strip_prefix("xmlns:").is_some_and(|decl| {
                                    editor_prefixes.contains(decl)
                                        || (METADATA_PREFIXES.contains(&decl)
                                            && !used.contains(decl))
                                })))
                    {
                        modified = true;
                        break;
                    }
                    if precision.is_some() && GEOMETRY.contains(&key) {
                        modified = true;
                        break;
                    }
                }

                if !modified {
                    out.push_str(open);
                } else {
                    let qname = qualified_name(open);
                    out.push('<');
                    out.push_str(qname);
                    let mut last_end = 1 + qname.len();
                    for attr in &attrs {
                        let key = &open[attr.key.clone()];
                        if let Some(decl) = key.strip_prefix("xmlns:") {
                            let unused_metadata =
                                METADATA_PREFIXES.contains(&decl) && !used.contains(decl);
                            if editor_prefixes.contains(decl) || unused_metadata {
                                last_end = attr.full.end;
                                continue;
                            }
                        } else if let Some((prefix, _)) = key.split_once(':')
                            && editor_prefixes.contains(prefix)
                        {
                            last_end = attr.full.end;
                            continue;
                        }
                        if let Some(digits) = precision
                            && GEOMETRY.contains(&key)
                        {
                            let raw_val = &open[attr.value.clone()];
                            let val = unescape_attr(raw_val);
                            rounded_buf.clear();
                            if round_attr_into(
                                key,
                                val.as_ref(),
                                digits,
                                &mut rounded_buf,
                                &mut num_scratch,
                            ) && rounded_buf.len() < val.len()
                            {
                                out.push_str(&open[attr.full.start..attr.value.start]);
                                out.push_str(&rounded_buf);
                                out.push(attr.quote as char);
                                last_end = attr.full.end;
                                continue;
                            }
                        }
                        out.push_str(&open[attr.full.clone()]);
                        last_end = attr.full.end;
                    }
                    out.push_str(&open[last_end..]);
                }

                if !self_closing {
                    let close_start = source[start..end]
                        .rfind("</")
                        .map_or(end, |offset| start + offset);
                    steps.push(Step::Close(close_start..end));
                    let mark = steps.len();
                    for child in node.children() {
                        if !dropped[child.id().get_usize()] {
                            steps.push(Step::Open(child));
                        }
                    }
                    steps[mark..].reverse();
                }
            }
        }
    }

    roxmltree::Document::parse(&out)
        .map_err(|e| format!("Optimizing would produce invalid XML: {e}"))?;
    Ok(out)
}

/// Removes a `<!DOCTYPE …>` without an internal subset, which the parser
/// refuses and SVG viewers ignore.
fn strip_doctype(source: &str) -> Cow<'_, str> {
    if let Some(start) = source.find("<!DOCTYPE")
        && let Some(length) = source[start..].find('>')
        && !source[start..start + length].contains('[')
    {
        let mut out = String::with_capacity(source.len().saturating_sub(length + 1));
        out.push_str(&source[..start]);
        out.push_str(&source[start + length + 1..]);
        return Cow::Owned(out);
    }
    Cow::Borrowed(source)
}

/// Returns `false` when the value is anything but plain numbers (units, percentages).
fn round_attr_into(
    name: &str,
    value: &str,
    digits: usize,
    out: &mut String,
    scratch: &mut String,
) -> bool {
    let mut command = None;
    let mut argument = 0usize;
    let bytes = value.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte.is_ascii_whitespace() || byte == b',' {
            at += 1;
        } else if name == "d" && b"MmZzLlHhVvCcSsQqTtAa".contains(&byte) {
            command = Some(byte);
            argument = 0;
            out.push(byte as char);
            at += 1;
        } else {
            // Arc flags are single digits that may touch the next number.
            let flag = matches!(command, Some(b'A' | b'a')) && matches!(argument % 7, 3 | 4);
            scratch.clear();
            if flag {
                if !matches!(byte, b'0' | b'1') {
                    return false;
                }
                at += 1;
                scratch.push(byte as char);
            } else {
                let Some(length) = number_length(&bytes[at..]) else {
                    return false;
                };
                let Ok(number) = fast_float2::parse::<f64, _>(&value[at..at + length]) else {
                    return false;
                };
                at += length;
                format_number_into(number, digits, scratch);
            };
            let after_command = out.as_bytes().last().is_some_and(u8::is_ascii_alphabetic);
            if !(out.is_empty() || after_command || scratch.starts_with('-')) {
                out.push(' ');
            }
            out.push_str(scratch);
            argument += 1;
        }
    }
    true
}

fn number_length(bytes: &[u8]) -> Option<usize> {
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    };
    let mut at = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits(at);
    at += whole;
    let mut fraction = 0;
    if bytes.get(at) == Some(&b'.') {
        fraction = digits(at + 1);
        at += 1 + fraction;
    }
    if whole + fraction == 0 {
        return None;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(at + 1), Some(b'+' | b'-')));
        let exponent = digits((at + 1 + sign).min(bytes.len()));
        if exponent > 0 {
            at += 1 + sign + exponent;
        }
    }
    Some(at)
}

fn format_number_into(number: f64, digits: usize, out: &mut String) {
    let _ = write!(out, "{number:.digits$}");
    if out.contains('.') {
        let trimmed = out.trim_end_matches('0').trim_end_matches('.').len();
        out.truncate(trimmed);
    }
    if out == "-0" {
        out.clear();
        out.push('0');
    }
}
