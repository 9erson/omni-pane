//! Logical page labels (#589): the catalog's `/PageLabels` number tree.

use lopdf::{Dictionary, Document, Object, decode_text_string, dictionary, text_string};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LabelStyle {
    #[default]
    Decimal,
    RomanUpper,
    RomanLower,
    LettersUpper,
    LettersLower,
    /// The prefix alone.
    PrefixOnly,
}

impl LabelStyle {
    pub const ALL: [Self; 6] = [
        Self::Decimal,
        Self::RomanLower,
        Self::RomanUpper,
        Self::LettersLower,
        Self::LettersUpper,
        Self::PrefixOnly,
    ];

    fn name(self) -> Option<&'static str> {
        match self {
            Self::Decimal => Some("D"),
            Self::RomanUpper => Some("R"),
            Self::RomanLower => Some("r"),
            Self::LettersUpper => Some("A"),
            Self::LettersLower => Some("a"),
            Self::PrefixOnly => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLabelRange {
    /// Zero-based first page of the range.
    pub start: usize,
    pub style: LabelStyle,
    pub prefix: String,
    /// Number of the range's first page.
    pub value: u32,
}

impl Default for PageLabelRange {
    fn default() -> Self {
        Self {
            start: 0,
            style: LabelStyle::Decimal,
            prefix: String::new(),
            value: 1,
        }
    }
}

/// Every start on its own page within the document, numbering from 1 up.
pub fn validate(ranges: &[PageLabelRange], page_count: usize) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for range in ranges {
        let page = range.start + 1;
        if range.start >= page_count {
            return Err(format!(
                "A range starts on page {page}; the document has {page_count}"
            ));
        }
        if !seen.insert(range.start) {
            return Err(format!("Two ranges start on page {page}"));
        }
        if range.value == 0 || range.value > 1_000_000 {
            return Err("Numbering starts at 1 to 1000000".into());
        }
    }
    Ok(())
}

/// Replace the tree with `ranges`; none removes the labels. The format needs
/// a range at page 1, so plain numbers fill in when none starts there.
pub(super) fn write(
    doc: &mut Document,
    page_count: usize,
    ranges: &[PageLabelRange],
) -> Result<(), String> {
    validate(ranges, page_count)?;
    let mut ranges = ranges.to_vec();
    ranges.sort_by_key(|r| r.start);
    if ranges.first().is_some_and(|r| r.start != 0) {
        ranges.insert(0, PageLabelRange::default());
    }
    let nums: Vec<Object> = ranges
        .iter()
        .flat_map(|range| {
            let mut label = Dictionary::new();
            if let Some(style) = range.style.name() {
                label.set("S", style);
            }
            if !range.prefix.is_empty() {
                label.set("P", text_string(&range.prefix));
            }
            if range.value != 1 {
                label.set("St", i64::from(range.value));
            }
            [
                Object::Integer(range.start as i64),
                Object::Dictionary(label),
            ]
        })
        .collect();
    let tree = (!nums.is_empty()).then(|| doc.add_object(dictionary! { "Nums" => nums }));
    let catalog = doc
        .catalog_mut()
        .map_err(|_| "Cannot edit the document catalog")?;
    match tree {
        Some(tree) => catalog.set("PageLabels", tree),
        None => {
            catalog.remove(b"PageLabels");
        }
    }
    Ok(())
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, o)| o)
}

fn collect(doc: &Document, node: &Dictionary, depth: u8, out: &mut Vec<PageLabelRange>) {
    let array = |key: &[u8]| resolve(doc, node.get(key).ok()?)?.as_array().ok();
    if let Some(nums) = array(b"Nums") {
        for pair in nums.chunks_exact(2) {
            let Some(start) = resolve(doc, &pair[0]).and_then(|o| o.as_i64().ok()) else {
                continue;
            };
            let Some(label) = resolve(doc, &pair[1]).and_then(|o| o.as_dict().ok()) else {
                continue;
            };
            let entry = |key: &[u8]| resolve(doc, label.get(key).ok()?);
            let style = entry(b"S").and_then(|s| s.as_name().ok());
            out.push(PageLabelRange {
                start: usize::try_from(start).unwrap_or(0),
                style: LabelStyle::ALL
                    .into_iter()
                    .find(|s| s.name().map(str::as_bytes) == style)
                    .unwrap_or(LabelStyle::PrefixOnly),
                prefix: entry(b"P")
                    .and_then(|p| decode_text_string(p).ok())
                    .unwrap_or_default(),
                value: entry(b"St")
                    .and_then(|v| v.as_i64().ok())
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(1),
            });
        }
    }
    if depth < 16 {
        for kid in array(b"Kids").into_iter().flatten() {
            if let Some(kid) = resolve(doc, kid).and_then(|k| k.as_dict().ok()) {
                collect(doc, kid, depth + 1, out);
            }
        }
    }
}

/// The ranges `bytes` carries, in page order.
pub fn read(bytes: &[u8]) -> Result<Vec<PageLabelRange>, String> {
    let doc = super::load(bytes)?;
    let mut out = Vec::new();
    if let Some(tree) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"PageLabels").ok())
        .and_then(|t| resolve(&doc, t))
        .and_then(|t| t.as_dict().ok())
    {
        collect(&doc, tree, 0, &mut out);
    }
    out.sort_by_key(|r| r.start);
    Ok(out)
}
