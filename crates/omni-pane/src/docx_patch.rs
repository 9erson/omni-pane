//! Writes an edited document back into its own Word markup. The original
//! `document.xml` is patched in place: untouched paragraphs, run properties
//! and section layout keep their exact bytes. Heading styles and list
//! definitions are added to their parts only when the document lacks them.

use anyhow::{Context, Result, ensure};
use omni_core::document_text::{
    Block, Cell, Document, ListKind, ListMark, Paragraph, Run, RunStyle, SaveVerdict, color_hex,
};
use omni_core::odt_patch::{Originals, primaries};
use omni_core::xml_tree::{NodeId, XmlTree, escape};
use std::collections::{BTreeMap, HashMap};

pub(crate) const NS_W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const NS_TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const REL_TYPE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const XML_DECL: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

pub(crate) const DOCUMENT: &str = "word/document.xml";
pub(crate) const STYLES: &str = "word/styles.xml";
pub(crate) const NUMBERING: &str = "word/numbering.xml";
pub(crate) const CONTENT_TYPES: &str = "[Content_Types].xml";
pub(crate) const DOCUMENT_RELS: &str = "word/_rels/document.xml.rels";
/// Parts beside the body a save may need to extend.
pub(crate) const COMPANIONS: [&str; 4] = [STYLES, NUMBERING, CONTENT_TYPES, DOCUMENT_RELS];

/// Schema order of `w:rPr` children this editor writes or keeps in place.
const RUN_ORDER: &[&str] = &[
    "rStyle",
    "rFonts",
    "b",
    "bCs",
    "i",
    "iCs",
    "caps",
    "smallCaps",
    "strike",
    "dstrike",
    "outline",
    "shadow",
    "emboss",
    "imprint",
    "noProof",
    "snapToGrid",
    "vanish",
    "webHidden",
    "color",
    "spacing",
    "w",
    "kern",
    "position",
    "sz",
    "szCs",
    "highlight",
    "u",
    "effect",
    "bdr",
    "shd",
    "fitText",
    "vertAlign",
    "rtl",
    "cs",
    "em",
    "lang",
    "eastAsianLayout",
    "specVanish",
];
/// Schema order of `w:pPr` children up to the ones this editor writes.
const PARAGRAPH_ORDER: &[&str] = &[
    "pStyle",
    "keepNext",
    "keepLines",
    "pageBreakBefore",
    "framePr",
    "widowControl",
    "numPr",
];

/// Everything in the body a rewritten paragraph could not keep, named for
/// the refusal in first-seen order. Markup is admitted by name: anything
/// this editor does not know refuses the document.
pub(crate) fn body_omissions(tree: &XmlTree) -> Vec<String> {
    let root = tree.root();
    let body = tree.child(root, NS_W, "body");
    let Some(body) = body.filter(|_| {
        tree.qualified(root) == "w:document"
            && tree.is(root, NS_W, "document")
            && tree.elements(root).count() == 1
    }) else {
        return vec!["unusual document structure".into()];
    };
    let name = |node: NodeId| {
        (tree.namespace(node) == Some(NS_W) && tree.qualified(node).starts_with("w:"))
            .then(|| tree.local(node))
            .flatten()
            .unwrap_or_default()
    };
    let mut omissions: Vec<String> = Vec::new();
    let mut omit = |label: String| {
        if !omissions.contains(&label) {
            omissions.push(label);
        }
    };
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        let mut inside = Vec::new();
        for &child in tree.children(node) {
            if tree.local(child).is_none() {
                if !tree.is_blank(child) && name(node) != "t" {
                    omit("stray text".into());
                }
                continue;
            }
            match (name(node), name(child)) {
                // Copied along untouched, whatever it holds.
                ("body", "sectPr") | ("tbl", "tblGrid") => {}
                ("tbl", "tblPr") | ("tr", "trPr" | "tblPrEx") | ("tc", "tcPr") => {
                    for property in tree.descendants(child) {
                        match name(property) {
                            "gridSpan" | "vMerge" | "hMerge" => omit("merged table cells".into()),
                            "ins" | "del" | "cellIns" | "cellDel" | "cellMerge" | "tblPrChange"
                            | "trPrChange" | "tcPrChange" | "tblPrExChange" => {
                                omit("tracked changes".into());
                            }
                            _ => {}
                        }
                    }
                }
                ("tc", "tbl") => omit("nested tables".into()),
                ("body", "tbl") | ("tbl", "tr") | ("tr", "tc") | ("tc", "p") => {
                    inside.push(child);
                }
                ("body", "p")
                | ("p", "pPr" | "r" | "proofErr")
                | ("pPr", "numPr" | "rPr")
                | ("numPr", "ilvl" | "numId")
                | (
                    "pPr",
                    "pStyle" | "jc" | "spacing" | "ind" | "keepNext" | "keepLines" | "widowControl"
                    | "contextualSpacing",
                )
                | ("r", "rPr" | "t" | "tab" | "lastRenderedPageBreak")
                | (
                    "rPr",
                    "b" | "bCs" | "i" | "iCs" | "u" | "strike" | "sz" | "szCs" | "rFonts" | "color"
                    | "lang" | "rStyle" | "noProof",
                ) => inside.push(child),
                ("r", "br") => {
                    if tree
                        .attr(child, "w:type")
                        .is_some_and(|kind| kind != "textWrapping")
                    {
                        omit("page breaks".into());
                    }
                }
                (parent, local) => omit(omission_label(parent, local, tree.qualified(child))),
            }
        }
        pending.extend(inside.into_iter().rev());
    }
    omissions
}

fn omission_label(parent: &str, local: &str, qualified: &str) -> String {
    match local {
        "drawing" | "pict" => "images",
        "object" => "embedded objects",
        "hyperlink" => "links",
        "ins" | "del" | "moveFrom" | "moveTo" | "moveFromRangeStart" | "moveFromRangeEnd"
        | "moveToRangeStart" | "moveToRangeEnd" | "pPrChange" | "rPrChange" | "numberingChange" => {
            "tracked changes"
        }
        "commentRangeStart" | "commentRangeEnd" | "commentReference" => "comments",
        "bookmarkStart" | "bookmarkEnd" => "bookmarks",
        "fldChar" | "fldSimple" | "instrText" => "fields",
        "footnoteReference" | "footnoteRef" => "footnotes",
        "endnoteReference" | "endnoteRef" => "endnotes",
        "sdt" => "content controls",
        _ if matches!(parent, "pPr" | "rPr") => {
            return format!("styles this editor cannot keep (<{qualified}>)");
        }
        _ => return format!("unsupported markup (<{qualified}>)"),
    }
    .to_owned()
}

/// Table sources start here, apart from the paragraph ordinals they would
/// otherwise share numbers with.
pub(crate) const TABLES: usize = 1 << 30;

/// Which heading a paragraph style stands for: `0` title, `1..=6` levels.
pub(crate) type HeadingStyles = BTreeMap<u8, String>;

struct Patch<'a> {
    tree: XmlTree,
    paragraphs: Vec<NodeId>,
    tables: Vec<NodeId>,
    runs: Vec<NodeId>,
    /// Text and style each run was read with, to reuse unchanged runs.
    read: HashMap<usize, (String, RunStyle)>,
    headings: HeadingStyles,
    new_headings: Vec<u8>,
    parts: &'a mut BTreeMap<String, String>,
    /// List kind and `numId` of the paragraph before, for list joining.
    open_list: Option<(ListKind, String)>,
}

/// The body and companion parts of a saved `draft`, by name. `raw` holds the
/// same parts as loaded, `original` the model read from them.
pub(crate) fn patch_document(
    raw: &BTreeMap<String, String>,
    headings: HeadingStyles,
    original: &Document,
    draft: &Document,
) -> Result<BTreeMap<String, String>> {
    let mut parts = raw.clone();
    let tree = XmlTree::parse(parts.get(DOCUMENT).context("Cannot read Word body")?)?;
    if let SaveVerdict::CopyOnly { reason } = SaveVerdict::from_omissions(&body_omissions(&tree)) {
        anyhow::bail!("{reason}");
    }
    let all = tree.descendants(tree.root());
    let named = |local: &str| {
        all.iter()
            .copied()
            .filter(|node| tree.local(*node) == Some(local))
            .collect::<Vec<_>>()
    };
    let (paragraphs, tables, runs) = (named("p"), named("tbl"), named("r"));
    let read = original
        .blocks
        .iter()
        .flat_map(|block| -> Vec<&Run> {
            match block {
                Block::Table { rows, .. } => rows
                    .iter()
                    .flatten()
                    .flat_map(|cell| &cell.paragraphs)
                    .flat_map(|paragraph| &paragraph.runs)
                    .collect(),
                block => block.runs().unwrap_or_default().iter().collect(),
            }
        })
        .filter_map(|run| {
            Some((
                run.style().source.index()?,
                (run.as_text().to_owned(), run.style().clone()),
            ))
        })
        .collect();
    let mut patch = Patch {
        tree,
        paragraphs,
        tables,
        runs,
        read,
        headings,
        new_headings: Vec::new(),
        parts: &mut parts,
        open_list: None,
    };
    patch.blocks(original, draft)?;
    patch.add_heading_styles()?;
    let document = patch.tree.serialize();
    parts.insert(DOCUMENT.into(), document);
    Ok(parts)
}

fn list_of(block: &Block) -> Option<ListMark> {
    match block {
        Block::Paragraph(paragraph) => paragraph.list,
        _ => None,
    }
}

fn level_of(block: &Block) -> Option<u8> {
    match block {
        Block::Heading { level, .. } => Some(*level),
        _ => None,
    }
}

impl Patch<'_> {
    fn blocks(&mut self, original: &Document, draft: &Document) -> Result<()> {
        let originals = Originals::new(original);
        let primary = primaries(&originals, draft);
        let mut previous: Option<NodeId> = None;
        for (index, block) in draft.blocks.iter().enumerate() {
            let source = block.source().index();
            let origin = match source {
                Some(source) => Some((
                    self.node_of(source)?,
                    originals.get(source).context("Unknown paragraph")?,
                )),
                None => None,
            };
            let node = match origin {
                Some((node, before))
                    if source.and_then(|source| primary.get(&source)) == Some(&index) =>
                {
                    match block {
                        _ if before == block => {}
                        Block::Table { rows, .. } => self.table(before, rows)?,
                        _ => self.paragraph(node, before, block)?,
                    }
                    node
                }
                origin => {
                    // If the primary block for `source` already patched `node`,
                    // `node`'s properties reflect that block rather than `before`.
                    let current = origin.map(|(node, before)| {
                        let live = source
                            .and_then(|s| primary.get(&s).copied())
                            .filter(|p| *p < index)
                            .map(|p| &draft.blocks[p])
                            .unwrap_or(before);
                        (node, live)
                    });
                    self.add_paragraph(current, block, previous)?
                }
            };
            self.open_list = list_of(block).and_then(|mark| Some((mark.kind, self.num_id(node)?)));
            previous = Some(node);
        }
        for source in originals.leaves() {
            if !primary.contains_key(&source) {
                let node = self.node_of(source)?;
                self.tree.detach(node);
            }
        }
        Ok(())
    }

    fn node_of(&self, source: usize) -> Result<NodeId> {
        match source.checked_sub(TABLES) {
            Some(table) => self.tables.get(table),
            None => self.paragraphs.get(source),
        }
        .copied()
        .context("Unknown paragraph")
    }

    /// Rewrites the changed cell paragraphs of a table in place.
    fn table(&mut self, before: &Block, rows: &[Vec<Cell>]) -> Result<()> {
        let Block::Table { rows: old, .. } = before else {
            anyhow::bail!("Tables cannot be added");
        };
        let shape = |rows: &[Vec<Cell>]| -> Vec<Vec<usize>> {
            rows.iter()
                .map(|row| row.iter().map(|cell| cell.paragraphs.len()).collect())
                .collect()
        };
        ensure!(shape(rows) == shape(old), "Table structure cannot change");
        let paragraphs = |rows: &[Vec<Cell>]| -> Vec<Paragraph> {
            let cells = rows.iter().flatten();
            cells.flat_map(|cell| cell.paragraphs.clone()).collect()
        };
        for (paragraph, old) in paragraphs(rows).iter().zip(paragraphs(old)) {
            if *paragraph != old {
                let node = self.node_of(old.source.index().context("Unknown table cell")?)?;
                self.write_runs(node, &paragraph.runs)?;
            }
        }
        Ok(())
    }

    /// Writes a paragraph split off or added beside `origin`, with the same
    /// paragraph properties, after the previous one.
    fn add_paragraph(
        &mut self,
        origin: Option<(NodeId, &Block)>,
        block: &Block,
        previous: Option<NodeId>,
    ) -> Result<NodeId> {
        ensure!(block.runs().is_some(), "Tables cannot be added");
        let node = self.tree.fragment_one("<w:p></w:p>")?;
        let blank = Block::Paragraph(Default::default());
        let before = match origin {
            Some((origin, before)) => {
                if let Some(properties) = self.tree.child(origin, NS_W, "pPr") {
                    let properties = self.tree.copy(properties);
                    self.tree.append(node, properties);
                }
                before
            }
            None => &blank,
        };
        match previous {
            Some(previous) => self.tree.insert_after(previous, node),
            None => {
                let body = self
                    .tree
                    .child(self.tree.root(), NS_W, "body")
                    .context("Missing document body")?;
                self.tree.insert(body, 0, node);
            }
        }
        self.paragraph(node, before, block)?;
        Ok(node)
    }

    fn paragraph(&mut self, node: NodeId, before: &Block, block: &Block) -> Result<()> {
        if level_of(before) != level_of(block) {
            self.set_level(node, level_of(block))?;
        }
        if list_of(before) != list_of(block) {
            self.set_list(node, list_of(before), list_of(block))?;
        }
        self.write_runs(node, block.runs().unwrap_or_default())
    }

    // -- Paragraph properties ------------------------------------------------

    fn paragraph_properties(&mut self, node: NodeId) -> Result<NodeId> {
        match self.tree.child(node, NS_W, "pPr") {
            Some(properties) => Ok(properties),
            None => {
                let properties = self.tree.fragment_one("<w:pPr/>")?;
                self.tree.insert(node, 0, properties);
                Ok(properties)
            }
        }
    }

    /// Sets, replaces or (with `None`) removes one property element, keeping
    /// the schema's child order.
    fn set_property(
        &mut self,
        properties: NodeId,
        order: &[&str],
        local: &str,
        markup: Option<&str>,
    ) -> Result<()> {
        if let Some(old) = self.tree.child(properties, NS_W, local) {
            self.tree.detach(old);
        }
        let Some(markup) = markup else {
            return Ok(());
        };
        let new = self.tree.fragment_one(markup)?;
        let rank = |name: &str| order.iter().position(|known| *known == name);
        let own = rank(local);
        let next = self.tree.elements(properties).find(|child| {
            rank(self.tree.local(*child).unwrap_or_default()).is_none_or(|rank| Some(rank) > own)
        });
        match next {
            Some(next) => self.tree.insert_before(next, new),
            None => self.tree.append(properties, new),
        }
        Ok(())
    }

    fn set_level(&mut self, node: NodeId, level: Option<u8>) -> Result<()> {
        let markup = level.map(|level| {
            let id = self.headings.get(&level).cloned().unwrap_or_else(|| {
                let id = default_heading_id(level);
                self.headings.insert(level, id.clone());
                self.new_headings.push(level);
                id
            });
            format!(r#"<w:pStyle w:val="{}"/>"#, escape(&id))
        });
        let properties = self.paragraph_properties(node)?;
        self.set_property(properties, PARAGRAPH_ORDER, "pStyle", markup.as_deref())
    }

    fn num_id(&self, node: NodeId) -> Option<String> {
        let properties = self.tree.child(node, NS_W, "pPr")?;
        let numbering = self.tree.child(properties, NS_W, "numPr")?;
        let id = self.tree.child(numbering, NS_W, "numId")?;
        self.tree.attr(id, "w:val")
    }

    fn set_list(
        &mut self,
        node: NodeId,
        before: Option<ListMark>,
        mark: Option<ListMark>,
    ) -> Result<()> {
        let markup = match mark {
            None => None,
            Some(mark) => {
                let own = before
                    .filter(|before| before.kind == mark.kind)
                    .and_then(|_| self.num_id(node));
                let joined = self
                    .open_list
                    .as_ref()
                    .filter(|(kind, _)| *kind == mark.kind)
                    .map(|(_, id)| id.clone());
                let id = match own.or(joined) {
                    Some(id) => id,
                    None => self.add_numbering(mark.kind)?,
                };
                Some(format!(
                    r#"<w:numPr><w:ilvl w:val="{}"/><w:numId w:val="{}"/></w:numPr>"#,
                    mark.depth,
                    escape(&id)
                ))
            }
        };
        let properties = self.paragraph_properties(node)?;
        self.set_property(properties, PARAGRAPH_ORDER, "numPr", markup.as_deref())
    }

    // -- Runs ----------------------------------------------------------------

    /// Replaces a paragraph's runs. A run keeps its original element when
    /// nothing in it changed, and its original properties otherwise.
    fn write_runs(&mut self, paragraph: NodeId, runs: &[Run]) -> Result<()> {
        for child in self.tree.elements(paragraph).collect::<Vec<_>>() {
            if !self.tree.is(child, NS_W, "pPr") {
                self.tree.detach(child);
            }
        }
        for run in runs.iter().filter(|run| !run.as_text().is_empty()) {
            let style = run.style();
            let source = style
                .source
                .index()
                .and_then(|index| Some((index, *self.runs.get(index)?)));
            let node = match source {
                Some((index, node))
                    if self.tree.parent(node).is_none()
                        && self
                            .read
                            .get(&index)
                            .is_some_and(|(text, read)| text == run.as_text() && read == style) =>
                {
                    node
                }
                source => self.new_run(source, run)?,
            };
            self.tree.append(paragraph, node);
        }
        Ok(())
    }

    fn new_run(&mut self, source: Option<(usize, NodeId)>, run: &Run) -> Result<NodeId> {
        let node = self.tree.fragment_one("<w:r/>")?;
        let wanted = run.style();
        ensure!(
            wanted.link.is_none(),
            "Links cannot be written in this version"
        );
        let have = source
            .and_then(|(index, _)| self.read.get(&index))
            .map(|(_, style)| style.clone())
            .unwrap_or_default();
        let properties = match source.and_then(|(_, node)| self.tree.child(node, NS_W, "rPr")) {
            Some(properties) => self.tree.copy(properties),
            None => self.tree.fragment_one("<w:rPr/>")?,
        };
        for (have, wanted, local, on, off) in [
            (have.bold, wanted.bold, "b", "<w:b/>", r#"<w:b w:val="0"/>"#),
            (
                have.italic,
                wanted.italic,
                "i",
                "<w:i/>",
                r#"<w:i w:val="0"/>"#,
            ),
            (
                have.strikethrough,
                wanted.strikethrough,
                "strike",
                "<w:strike/>",
                r#"<w:strike w:val="0"/>"#,
            ),
            (
                have.underline,
                wanted.underline,
                "u",
                r#"<w:u w:val="single"/>"#,
                r#"<w:u w:val="none"/>"#,
            ),
        ] {
            if have != wanted {
                let markup = if wanted { on } else { off };
                self.set_property(properties, RUN_ORDER, local, Some(markup))?;
            }
        }
        if let Some(size) = wanted.size.filter(|_| wanted.size != have.size) {
            // Word stores half points.
            let markup = format!(r#"<w:sz w:val="{}"/>"#, (size + 25) / 50);
            self.set_property(properties, RUN_ORDER, "sz", Some(&markup))?;
        }
        if let Some(color) = wanted.color.filter(|_| wanted.color != have.color) {
            let markup = format!(r#"<w:color w:val="{}"/>"#, color_hex(color));
            self.set_property(properties, RUN_ORDER, "color", Some(&markup))?;
        }
        if self.tree.elements(properties).next().is_some() {
            self.tree.append(node, properties);
        }
        let mut markup = String::new();
        for (index, line) in run.as_text().split('\n').enumerate() {
            if index > 0 {
                markup.push_str("<w:br/>");
            }
            for (index, piece) in line.split('\t').enumerate() {
                if index > 0 {
                    markup.push_str("<w:tab/>");
                }
                if !piece.is_empty() {
                    markup.push_str(&format!(
                        r#"<w:t xml:space="preserve">{}</w:t>"#,
                        escape(piece)
                    ));
                }
            }
        }
        for child in self.tree.fragment(&markup)? {
            self.tree.append(node, child);
        }
        Ok(node)
    }

    // -- Companion parts -----------------------------------------------------

    fn add_heading_styles(&mut self) -> Result<()> {
        if self.new_headings.is_empty() {
            return Ok(());
        }
        let mut tree = self.companion(
            STYLES,
            "styles",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml",
        )?;
        for level in &self.new_headings {
            let id = default_heading_id(*level);
            let (name, outline, size) = match level {
                0 => ("Title".to_owned(), String::new(), 56),
                level => (
                    format!("heading {level}"),
                    format!(r#"<w:outlineLvl w:val="{}"/>"#, level - 1),
                    [32, 28, 26, 24, 22, 22][usize::from(*level) - 1],
                ),
            };
            let style = tree.fragment_one(&format!(
                r#"<w:style w:type="paragraph" w:styleId="{id}"><w:name w:val="{name}"/><w:qFormat/><w:pPr><w:keepNext/><w:spacing w:before="240" w:after="80"/>{outline}</w:pPr><w:rPr><w:b/><w:sz w:val="{size}"/></w:rPr></w:style>"#
            ))?;
            tree.append(tree.root(), style);
        }
        self.parts.insert(STYLES.into(), tree.serialize());
        Ok(())
    }

    /// Defines a fresh nine-level list and returns its `numId`.
    fn add_numbering(&mut self, kind: ListKind) -> Result<String> {
        let mut tree = self.companion(
            NUMBERING,
            "numbering",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml",
        )?;
        let root = tree.root();
        let next = |local: &str, attr: &str| {
            tree.elements(root)
                .filter(|node| tree.is(*node, NS_W, local))
                .filter_map(|node| tree.attr(node, attr)?.trim().parse::<u32>().ok())
                .max()
                .map_or(1, |id| id + 1)
        };
        let abstract_id = next("abstractNum", "w:abstractNumId");
        let id = next("num", "w:numId");
        let levels: String = (0..9)
            .map(|level| {
                let (format, text) = match kind {
                    ListKind::Bullet => ("bullet", "•".to_owned()),
                    ListKind::Ordered => ("decimal", format!("%{}.", level + 1)),
                };
                format!(
                    r#"<w:lvl w:ilvl="{level}"><w:start w:val="1"/><w:numFmt w:val="{format}"/><w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="{}" w:hanging="360"/></w:pPr></w:lvl>"#,
                    (level + 1) * 720
                )
            })
            .collect();
        let definition = tree.fragment_one(&format!(
            r#"<w:abstractNum w:abstractNumId="{abstract_id}"><w:multiLevelType w:val="hybridMultilevel"/>{levels}</w:abstractNum>"#
        ))?;
        let instance = tree.fragment_one(&format!(
            r#"<w:num w:numId="{id}"><w:abstractNumId w:val="{abstract_id}"/></w:num>"#
        ))?;
        // Every definition precedes every instance.
        let elements: Vec<_> = tree.elements(root).collect();
        match elements
            .iter()
            .find(|node| tree.is(**node, NS_W, "num") || tree.is(**node, NS_W, "numIdMacAtCleanup"))
        {
            Some(first) => tree.insert_before(*first, definition),
            None => tree.append(root, definition),
        }
        match tree.child(root, NS_W, "numIdMacAtCleanup") {
            Some(last) => tree.insert_before(last, instance),
            None => tree.append(root, instance),
        }
        self.parts.insert(NUMBERING.into(), tree.serialize());
        Ok(id.to_string())
    }

    /// Parses a companion part, registering a new empty one when missing.
    fn companion(&mut self, name: &str, root: &str, content_type: &str) -> Result<XmlTree> {
        if let Some(part) = self.parts.get(name) {
            let tree = XmlTree::parse(part)?;
            ensure!(
                tree.qualified(tree.root()) == format!("w:{root}"),
                "Unusual {name} markup"
            );
            return Ok(tree);
        }
        let types = self
            .parts
            .get(CONTENT_TYPES)
            .context("Missing [Content_Types].xml")?;
        let mut types = XmlTree::parse(types)?;
        ensure!(
            types.is(types.root(), NS_TYPES, "Types"),
            "Unusual content types"
        );
        let prefix = prefix_of(&types);
        let entry = types.fragment_one(&format!(
            r#"<{prefix}Override PartName="/{name}" ContentType="{content_type}"/>"#
        ))?;
        types.append(types.root(), entry);
        let mut rels = match self.parts.get(DOCUMENT_RELS) {
            Some(rels) => XmlTree::parse(rels)?,
            None => XmlTree::parse(&format!(r#"{XML_DECL}<Relationships xmlns="{NS_RELS}"/>"#))?,
        };
        ensure!(
            rels.is(rels.root(), NS_RELS, "Relationships"),
            "Unusual relationships"
        );
        let ids: Vec<_> = rels
            .elements(rels.root())
            .filter_map(|node| rels.attr(node, "Id"))
            .collect();
        let id = (1..)
            .map(|n| format!("rIdOmni{n}"))
            .find(|id| !ids.contains(id))
            .unwrap_or_default();
        let prefix = prefix_of(&rels);
        let entry = rels.fragment_one(&format!(
            r#"<{prefix}Relationship Id="{id}" Type="{REL_TYPE}/{root}" Target="{root}.xml"/>"#
        ))?;
        rels.append(rels.root(), entry);
        self.parts.insert(CONTENT_TYPES.into(), types.serialize());
        self.parts.insert(DOCUMENT_RELS.into(), rels.serialize());
        XmlTree::parse(&format!(
            r#"{XML_DECL}<w:{root} xmlns:w="{NS_W}"></w:{root}>"#
        ))
    }
}

fn default_heading_id(level: u8) -> String {
    match level {
        0 => "Title".to_owned(),
        level => format!("Heading{level}"),
    }
}

/// The root's prefix with its colon, or nothing.
fn prefix_of(tree: &XmlTree) -> String {
    tree.qualified(tree.root())
        .split_once(':')
        .map(|(prefix, _)| format!("{prefix}:"))
        .unwrap_or_default()
}
