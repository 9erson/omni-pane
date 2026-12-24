//! Lossless-looking SVG cleanup on [`XmlTree`]: comments, editor data,
//! metadata, empty groups, layout whitespace and, on request, excess
//! coordinate precision.

use crate::xml_tree::XmlTree;
use std::collections::BTreeSet;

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

/// Returns a smaller equivalent of `source`. `precision` rounds coordinates
/// to that many decimals.
pub fn optimize_svg(source: &str, precision: Option<usize>) -> Result<String, String> {
    if source.len() > MAX_SVG_BYTES {
        return Err("SVG file is too large to optimize".into());
    }
    let source = strip_doctype(source.trim_start_matches('\u{feff}'));
    let mut tree = XmlTree::parse(&source).map_err(|e| format!("Unable to parse SVG: {e:#}"))?;
    let root = tree.root();
    if tree.local(root) != Some("svg") {
        return Err("Not an SVG document".into());
    }

    let mut editor_prefixes = BTreeSet::new();
    for node in tree.descendants(root) {
        for name in tree.attr_names(node) {
            if let Some(prefix) = name.strip_prefix("xmlns:")
                && tree.attr(node, &name).is_some_and(|ns| is_editor(&ns))
            {
                editor_prefixes.insert(prefix.to_owned());
            }
        }
    }

    // Drop subtrees, comments and layout whitespace.
    let mut pending = vec![(root, false)];
    while let Some((node, keep_space)) = pending.pop() {
        let keep_space = keep_space
            || tree
                .local(node)
                .is_some_and(|name| KEEPS_SPACE.contains(&name))
            || tree.attr(node, "xml:space").as_deref() == Some("preserve");
        for child in tree.children(node).to_vec() {
            let drop = match tree.local(child) {
                Some(name) => {
                    tree.namespace(child).is_some_and(is_editor)
                        || (name == "metadata" && tree.is(child, SVG_NS, "metadata"))
                }
                None => {
                    let raw = tree.outer(child);
                    raw.starts_with("<!--")
                        || raw.starts_with("<?")
                        || (!keep_space && raw.trim().is_empty())
                }
            };
            if drop {
                tree.detach(child);
            } else if tree.local(child).is_some() {
                pending.push((child, keep_space));
            }
        }
    }

    // Deepest first, so a group holding only empty groups goes too.
    for node in tree.descendants(root).into_iter().rev() {
        let empty_group = tree.is(node, SVG_NS, "g")
            && tree.elements(node).next().is_none()
            && tree
                .children(node)
                .iter()
                .all(|child| tree.outer(*child).trim().is_empty())
            // A referenced or filtered group can still draw something.
            && tree.attr(node, "id").is_none()
            && tree.attr(node, "filter").is_none()
            && !tree.attr(node, "style").is_some_and(|s| s.contains("filter"))
            && tree
                .parent(node)
                .is_none_or(|parent| tree.local(parent) != Some("switch"));
        if empty_group {
            tree.detach(node);
        }
    }

    let mut used = BTreeSet::new();
    for node in tree.descendants(root) {
        for name in tree.attr_names(node) {
            if let Some((prefix, _)) = name.split_once(':') {
                if editor_prefixes.contains(prefix) {
                    tree.remove_attr(node, &name);
                } else if prefix != "xmlns" {
                    used.insert(prefix.to_owned());
                }
            }
        }
        if let Some((prefix, _)) = tree.qualified(node).split_once(':') {
            used.insert(prefix.to_owned());
        }
        if let Some(digits) = precision {
            for name in GEOMETRY {
                if let Some(value) = tree.attr(node, name)
                    && let Some(rounded) = round_attr(name, &value, digits)
                    && rounded.len() < value.len()
                {
                    tree.set_attr(node, name, &rounded);
                }
            }
        }
    }
    for node in tree.descendants(root) {
        for name in tree.attr_names(node) {
            let Some(prefix) = name.strip_prefix("xmlns:") else {
                continue;
            };
            let unused_metadata = METADATA_PREFIXES.contains(&prefix) && !used.contains(prefix);
            if editor_prefixes.contains(prefix) || unused_metadata {
                tree.remove_attr(node, &name);
            }
        }
    }

    let optimized = tree.outer(root);
    roxmltree::Document::parse(&optimized)
        .map_err(|e| format!("Optimizing would produce invalid XML: {e}"))?;
    Ok(optimized)
}

/// Removes a `<!DOCTYPE …>` without an internal subset, which the parser
/// refuses and SVG viewers ignore.
fn strip_doctype(source: &str) -> String {
    if let Some(start) = source.find("<!DOCTYPE")
        && let Some(length) = source[start..].find('>')
        && !source[start..start + length].contains('[')
    {
        return format!("{}{}", &source[..start], &source[start + length + 1..]);
    }
    source.to_owned()
}

/// `None` when the value is anything but plain numbers (units, percentages).
fn round_attr(name: &str, value: &str, digits: usize) -> Option<String> {
    let mut out = String::new();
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
            let token = if flag {
                if !matches!(byte, b'0' | b'1') {
                    return None;
                }
                at += 1;
                (byte as char).to_string()
            } else {
                let length = number_length(&bytes[at..])?;
                let number: f64 = value[at..at + length].parse().ok()?;
                at += length;
                format_number(number, digits)
            };
            let after_command = out.ends_with(|c: char| c.is_ascii_alphabetic());
            if !(out.is_empty() || after_command || token.starts_with('-')) {
                out.push(' ');
            }
            out.push_str(&token);
            argument += 1;
        }
    }
    Some(out)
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

fn format_number(number: f64, digits: usize) -> String {
    let mut text = format!("{number:.digits$}");
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if text == "-0" {
        return "0".into();
    }
    text
}
