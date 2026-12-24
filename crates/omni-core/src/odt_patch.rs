//! Writes an edited document back into its own `content.xml`. The original
//! markup is patched in place: untouched paragraphs, tables, styles and
//! attributes keep their exact bytes, and only changed paragraphs get new
//! inline content, still wrapped in the spans and links they came from.

use crate::document_text::{Block, Cell, Document, ListKind, ListMark, Run, RunStyle, color_hex};
use crate::odt::{
    FrameOffsets, NS_DRAW, NS_FO, NS_OFFICE, NS_STYLE, NS_TABLE, NS_TEXT, NS_XLINK, Styles,
    parse_with_frames, styles_of,
};
use crate::xml_tree::{NodeId, XmlTree, escape};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{HashMap, HashSet};

const BULLET_STYLE: &str = "OmniBulletList";
const ORDERED_STYLE: &str = "OmniNumberedList";

/// The list this save is currently building, so consecutive paragraphs
/// share one list and its numbering.
struct OpenList {
    top: NodeId,
    innermost: NodeId,
    mark: ListMark,
}

struct Patch<'a> {
    tree: XmlTree,
    styles: Styles,
    frame_offsets: FrameOffsets,
    named: &'a HashSet<String>,
    body: NodeId,
    /// Attribute text of each new character style, by its new name.
    new_text_styles: Vec<(String, String)>,
    /// Markup of new paragraph and list styles.
    new_styles: Vec<String>,
    next_name: usize,
    open_list: Option<OpenList>,
}

/// The new `content.xml` for `draft`, given the `original` model parsed from
/// `xml`. Blocks and runs find their markup through their sources.
pub(crate) fn patch_content(
    xml: &str,
    named: &HashSet<String>,
    original: &Document,
    draft: &Document,
) -> Result<String> {
    let mut tree = XmlTree::parse(xml)?;
    let root = tree.root();
    for (prefix, namespace) in [
        ("office", NS_OFFICE),
        ("text", NS_TEXT),
        ("style", NS_STYLE),
        ("fo", NS_FO),
        ("xlink", NS_XLINK),
    ] {
        let name = format!("xmlns:{prefix}");
        match tree.attr(root, &name) {
            Some(bound) => ensure!(
                bound == namespace,
                "This document uses unusual XML prefixes"
            ),
            None => tree.set_attr(root, &name, namespace),
        }
    }
    let body = tree
        .child(root, NS_OFFICE, "body")
        .and_then(|body| tree.child(body, NS_OFFICE, "text"))
        .context("content.xml has no text body")?;
    let mut patch = Patch {
        styles: styles_of(xml)?,
        frame_offsets: parse_with_frames(xml)?.1,
        tree,
        named,
        body,
        new_text_styles: Vec::new(),
        new_styles: Vec::new(),
        next_name: 1,
        open_list: None,
    };
    patch.blocks(original, draft)?;
    patch.write_styles()?;
    let out = patch.tree.serialize();
    // Nothing but the added declarations changed: keep the exact bytes.
    Ok(if original == draft {
        xml.to_owned()
    } else {
        out
    })
}

fn text_of(block: &Block) -> String {
    let runs = block.runs().unwrap_or_default();
    runs.iter().map(Run::as_text).collect()
}

/// The original blocks by source, for finding what a draft block was.
pub struct Originals<'a> {
    by_source: HashMap<usize, &'a Block>,
}

impl<'a> Originals<'a> {
    pub fn new(original: &'a Document) -> Self {
        Self {
            by_source: original
                .blocks
                .iter()
                .filter_map(|block| Some((block.source().index()?, block)))
                .collect(),
        }
    }

    pub fn get(&self, source: usize) -> Option<&'a Block> {
        self.by_source.get(&source).copied()
    }

    /// Sources of every paragraph and table.
    pub fn leaves(&self) -> Vec<usize> {
        let mut out: Vec<_> = self
            .by_source
            .iter()
            .filter(|(_, block)| !matches!(block, Block::Frame { .. }))
            .map(|(source, _)| *source)
            .collect();
        out.sort_unstable();
        out
    }
}

/// Which draft block keeps each original element when a split left several
/// with the same source: the unchanged one, else the first with text.
pub fn primaries(originals: &Originals, draft: &Document) -> HashMap<usize, usize> {
    let mut out: HashMap<usize, (u8, usize)> = HashMap::new();
    for (index, block) in draft.blocks.iter().enumerate() {
        let Some(source) = block.source().index() else {
            continue;
        };
        let rank = if originals.get(source) == Some(block) {
            2
        } else {
            u8::from(!text_of(block).is_empty())
        };
        let best = out.entry(source).or_insert((rank, index));
        if rank > best.0 {
            *best = (rank, index);
        }
    }
    out.into_iter()
        .map(|(source, (_, index))| (source, index))
        .collect()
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
        // Where each image belongs now: the next paragraph of the draft.
        let mut waiting = Vec::new();
        let mut frames: HashMap<usize, Vec<NodeId>> = HashMap::new();
        for (index, block) in draft.blocks.iter().enumerate() {
            match block {
                Block::Frame { source, .. } => {
                    let frame = source.index().context("Unknown image")?;
                    if self.anchor(frame).is_some() {
                        waiting.push(frame);
                    }
                }
                Block::Table { .. } => ensure!(waiting.is_empty(), "An image lost its paragraph"),
                _ => {
                    frames.insert(index, std::mem::take(&mut waiting));
                }
            }
        }
        ensure!(waiting.is_empty(), "An image lost its paragraph");
        let count = |doc: &Document| {
            let is_frame = |block: &&Block| matches!(block, Block::Frame { .. });
            doc.blocks.iter().filter(is_frame).count()
        };
        ensure!(count(original) == count(draft), "An image would be dropped");
        let markup: HashMap<NodeId, String> = frames
            .values()
            .flatten()
            .map(|frame| (*frame, self.tree.outer(*frame)))
            .collect();

        let mut kept = HashSet::new();
        let mut previous: Option<(NodeId, Option<ListMark>)> = None;
        for (index, block) in draft.blocks.iter().enumerate() {
            if matches!(block, Block::Frame { .. }) {
                continue;
            }
            let source = block.source().index();
            let before = source.and_then(|source| originals.get(source));
            if source.is_some() && primary.get(&source.unwrap_or_default()) == Some(&index) {
                let node = source.context("Unknown paragraph")?;
                let before = before.context("Unknown paragraph")?;
                kept.insert(node);
                match block {
                    Block::Table { .. } if before == block => {}
                    Block::Table { rows, .. } => self.table(node, before, rows)?,
                    _ => {
                        let wanted = frames.remove(&index).unwrap_or_default();
                        self.paragraph(node, before, block, &wanted, &markup)?;
                    }
                }
                previous = Some((node, list_of(block)));
                continue;
            }
            ensure!(block.runs().is_some(), "Tables cannot be added");
            let node = self.new_paragraph(source.zip(before), block)?;
            let wanted = frames.remove(&index).unwrap_or_default();
            let end = text_of(block).len();
            let images = wanted.iter().map(|frame| (end, markup[frame].clone()));
            self.write_runs(node, block.runs().unwrap_or_default(), images.collect())?;
            self.place(node, previous, list_of(block))?;
            previous = Some((node, list_of(block)));
        }
        for source in originals.leaves() {
            if !kept.contains(&source) {
                self.remove(source);
            }
        }
        Ok(())
    }

    /// Rewrites the changed cell paragraphs of a table in place.
    fn table(&mut self, node: NodeId, before: &Block, rows: &[Vec<Cell>]) -> Result<()> {
        let Block::Table { rows: old, .. } = before else {
            bail!("Tables cannot be added");
        };
        let row_nodes: Vec<NodeId> = self
            .tree
            .descendants(node)
            .into_iter()
            .filter(|id| self.tree.is(*id, NS_TABLE, "table-row"))
            .collect();
        ensure!(
            rows.len() == old.len() && rows.len() == row_nodes.len(),
            "Table rows cannot change"
        );
        for ((row, old), row_node) in rows.iter().zip(old).zip(row_nodes) {
            let cells: Vec<NodeId> = self
                .tree
                .elements(row_node)
                .filter(|id| self.tree.is(*id, NS_TABLE, "table-cell"))
                .collect();
            ensure!(
                row.len() == old.len() && row.len() == cells.len(),
                "Table columns cannot change"
            );
            for ((cell, old), cell_node) in row.iter().zip(old).zip(cells) {
                if old.paragraphs.is_empty() {
                    // An empty cell gets the paragraph its new text needs.
                    for paragraph in &cell.paragraphs {
                        let node = self.add_child(cell_node, "<text:p></text:p>")?;
                        self.write_runs(node, &paragraph.runs, Vec::new())?;
                    }
                    continue;
                }
                ensure!(
                    cell.paragraphs.len() == old.paragraphs.len(),
                    "Table cells cannot change their paragraphs"
                );
                for (paragraph, old) in cell.paragraphs.iter().zip(&old.paragraphs) {
                    if paragraph != old {
                        let node = old.source.index().context("Unknown table cell")?;
                        self.write_runs(node, &paragraph.runs, Vec::new())?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The paragraph an image is anchored in; `None` directly in the body.
    fn anchor(&self, frame: NodeId) -> Option<NodeId> {
        let mut at = self.tree.parent(frame);
        while let Some(node) = at {
            if self.tree.is(node, NS_TEXT, "p") || self.tree.is(node, NS_TEXT, "h") {
                return Some(node);
            }
            at = self.tree.parent(node);
        }
        None
    }

    /// A new element for a paragraph split off or added beside `origin`,
    /// carrying its attributes over.
    fn new_paragraph(&mut self, origin: Option<(NodeId, &Block)>, block: &Block) -> Result<NodeId> {
        let origin = origin.filter(|(_, before)| before.runs().is_some());
        let (node, level) = match origin {
            Some((node, _)) => {
                let copy = self.tree.copy_shallow(node);
                for name in ["xml:id", "text:id", "text:start-value"] {
                    self.tree.remove_attr(copy, name);
                }
                let current = self.tree.is(copy, NS_TEXT, "h").then(|| {
                    self.tree
                        .attr(copy, "text:outline-level")
                        .and_then(|level| level.parse::<u8>().ok())
                        .unwrap_or(1)
                });
                (copy, current)
            }
            None => (self.tree.fragment_one("<text:p></text:p>")?, None),
        };
        if level != level_of(block) {
            self.set_level(node, level_of(block))?;
        }
        Ok(node)
    }

    /// Puts a new paragraph after the previous one, inside its list when it
    /// continues that list.
    fn place(
        &mut self,
        node: NodeId,
        previous: Option<(NodeId, Option<ListMark>)>,
        mark: Option<ListMark>,
    ) -> Result<()> {
        let Some((previous, previous_mark)) = previous else {
            // Before all content, but after leading declarations.
            let content = |id: &NodeId| {
                ["p", "h", "list"]
                    .iter()
                    .any(|local| self.tree.is(*id, NS_TEXT, local))
                    || self.tree.is(*id, NS_TABLE, "table")
                    || self.tree.is(*id, NS_DRAW, "frame")
            };
            let first = self.tree.elements(self.body).find(content);
            match first {
                Some(first) => self.tree.insert_before(first, node),
                None => self.tree.append(self.body, node),
            }
            return match mark {
                Some(mark) => self.wrap_in_list(node, mark),
                None => Ok(()),
            };
        };
        self.tree.insert_after(previous, node);
        let parent = self.tree.parent(node).context("Lost a paragraph")?;
        if parent != self.body && mark == previous_mark {
            // The next item: anything after the previous paragraph in its
            // item, such as a nested list, follows the new one.
            let index = self.tree.index_in_parent(node).unwrap_or_default();
            let moved = self.tree.children(parent)[index..].to_vec();
            let item = self.split_copy(parent);
            self.tree.insert_after(parent, item);
            for child in moved {
                self.tree.append(item, child);
            }
            return Ok(());
        }
        self.lift_out_of_lists(node);
        match mark {
            Some(mark) => self.wrap_in_list(node, mark),
            None => Ok(()),
        }
    }

    /// Removes a paragraph with any list item or list it leaves empty.
    fn remove(&mut self, node: NodeId) {
        let mut at = Some(node);
        while let Some(node) = at.filter(|node| *node != self.body) {
            let parent = self.tree.parent(node);
            self.tree.detach(node);
            at = parent.filter(|parent| self.tree.elements(*parent).next().is_none());
        }
    }

    /// Brings one paragraph or heading element up to date with the draft.
    /// `wanted` are the images it anchors now.
    fn paragraph(
        &mut self,
        node: NodeId,
        before: &Block,
        block: &Block,
        wanted: &[NodeId],
        markup: &HashMap<NodeId, String>,
    ) -> Result<()> {
        let own: Vec<NodeId> = self
            .tree
            .descendants(node)
            .into_iter()
            .filter(|id| self.tree.is(*id, NS_DRAW, "frame"))
            .collect();
        if before == block && own == wanted {
            return Ok(());
        }
        if level_of(before) != level_of(block) {
            self.set_level(node, level_of(block))?;
        }
        let (old, new) = (text_of(before), text_of(block));
        let moved = OffsetMap::new(&old, &new);
        let mut frames = Vec::new();
        for (index, frame) in wanted.iter().enumerate() {
            let at = if own.contains(frame) {
                moved.map(self.frame_offsets.get(frame).copied().unwrap_or(old.len()))
            } else if wanted[index..].iter().any(|later| own.contains(later)) {
                0
            } else {
                new.len()
            };
            frames.push((at, markup[frame].clone()));
        }
        frames.sort_by_key(|(at, _)| *at);
        self.write_runs(node, block.runs().unwrap_or_default(), frames)?;
        if list_of(before) != list_of(block) {
            self.lift_out_of_lists(node);
            if let Some(mark) = list_of(block) {
                self.wrap_in_list(node, mark)?;
            }
        }
        Ok(())
    }

    // -- Headings ----------------------------------------------------------

    fn set_level(&mut self, node: NodeId, level: Option<u8>) -> Result<()> {
        let named = level
            .map(|level| format!("Heading_20_{level}"))
            .filter(|name| self.named.contains(name));
        match level {
            Some(level) => {
                self.tree.rename(node, "h");
                self.tree
                    .set_attr(node, "text:outline-level", &level.to_string());
            }
            None => {
                self.tree.rename(node, "p");
                for name in [
                    "text:outline-level",
                    "text:is-list-header",
                    "text:restart-numbering",
                    "text:start-value",
                ] {
                    self.tree.remove_attr(node, name);
                }
            }
        }
        let current = self.tree.attr(node, "text:style-name");
        let automatic = current
            .as_deref()
            .and_then(|name| self.automatic_style(name, "paragraph"));
        // Direct formatting lives in an automatic style: keep it and only
        // change the named style it builds on.
        if let (Some(style), Some(current)) = (automatic, current) {
            let copy = self.tree.copy(style);
            let name = self.fresh_name("OmniP");
            self.tree.set_attr(copy, "style:name", &name);
            match &named {
                Some(parent) => self.tree.set_attr(copy, "style:parent-style-name", parent),
                None => self.tree.remove_attr(copy, "style:parent-style-name"),
            }
            self.new_styles.push(self.tree.outer(copy));
            self.tree.set_attr(node, "text:style-name", &name);
            if let Some(auto) = self.styles.paragraph.get(&current).cloned() {
                self.styles.paragraph.insert(name, auto);
            }
        } else if let Some(name) = named {
            self.tree.set_attr(node, "text:style-name", &name);
        } else {
            self.tree.remove_attr(node, "text:style-name");
        }
        Ok(())
    }

    fn automatic_style(&self, name: &str, family: &str) -> Option<NodeId> {
        let styles = self
            .tree
            .child(self.tree.root(), NS_OFFICE, "automatic-styles")?;
        self.tree.elements(styles).find(|style| {
            self.tree.attr(*style, "style:name").as_deref() == Some(name)
                && self.tree.attr(*style, "style:family").as_deref() == Some(family)
        })
    }

    // -- Lists -------------------------------------------------------------

    /// Copies an ancestor for the second half of a split.
    fn split_copy(&mut self, node: NodeId) -> NodeId {
        let copy = self.tree.copy_shallow(node);
        for name in ["xml:id", "text:id", "text:start-value"] {
            self.tree.remove_attr(copy, name);
        }
        if self.tree.is(copy, NS_TEXT, "list") {
            self.tree.set_attr(copy, "text:continue-numbering", "true");
        }
        copy
    }

    /// Moves a paragraph out of every enclosing list, splitting each list
    /// around it so its neighbours keep their items and numbering.
    fn lift_out_of_lists(&mut self, node: NodeId) {
        while let Some(parent) = self.tree.parent(node).filter(|parent| *parent != self.body) {
            let index = self.tree.index_in_parent(node).unwrap_or_default();
            let following = self.tree.children(parent)[index + 1..].to_vec();
            let has_content = following.iter().any(|id| self.tree.local(*id).is_some());
            self.tree.insert_after(parent, node);
            if has_content {
                let rest = self.split_copy(parent);
                self.tree.insert_after(node, rest);
                for child in following {
                    self.tree.append(rest, child);
                }
            }
            if self.tree.elements(parent).next().is_none() {
                self.tree.detach(parent);
            }
        }
    }

    fn list_style(&mut self, kind: ListKind) -> &'static str {
        let (name, level) = match kind {
            ListKind::Bullet => (
                BULLET_STYLE,
                r#"<text:list-level-style-bullet text:level="{n}" text:bullet-char="•">{p}</text:list-level-style-bullet>"#,
            ),
            ListKind::Ordered => (
                ORDERED_STYLE,
                r#"<text:list-level-style-number text:level="{n}" style:num-format="1" style:num-suffix=".">{p}</text:list-level-style-number>"#,
            ),
        };
        let markup = format!(r#"<text:list-style style:name="{name}">"#);
        let defined = self
            .new_styles
            .iter()
            .any(|style| style.starts_with(&markup))
            || self
                .tree
                .child(self.tree.root(), NS_OFFICE, "automatic-styles")
                .is_some_and(|styles| {
                    self.tree
                        .elements(styles)
                        .any(|style| self.tree.attr(style, "style:name").as_deref() == Some(name))
                });
        if !defined {
            let levels: String = (1..=10)
                .map(|n| {
                    let indent = f64::from(n) * 0.25;
                    let properties = format!(
                        r#"<style:list-level-properties text:space-before="{indent}in" text:min-label-width="0.25in"/>"#
                    );
                    level
                        .replace("{n}", &n.to_string())
                        .replace("{p}", &properties)
                })
                .collect();
            self.new_styles
                .push(format!("{markup}{levels}</text:list-style>"));
        }
        name
    }

    /// Puts a top-level paragraph into a list, continuing the list built for
    /// the paragraph right before it.
    fn wrap_in_list(&mut self, node: NodeId, mark: ListMark) -> Result<()> {
        let style = self.list_style(mark.kind);
        let adjacent = self.open_list.take().filter(|open| {
            let siblings = self.tree.children(self.body);
            let index = self.tree.index_in_parent(node).unwrap_or_default();
            open.mark.kind == mark.kind
                && siblings[..index]
                    .iter()
                    .rev()
                    .find(|id| !self.tree.is_blank(**id))
                    == Some(&open.top)
        });
        let (top, mut list, mut depth) = match adjacent {
            Some(open) => (open.top, open.innermost, open.mark.depth),
            None => {
                let top = self
                    .tree
                    .fragment_one(&format!(r#"<text:list text:style-name="{style}"/>"#))?;
                self.tree.insert_before(node, top);
                (top, top, 0)
            }
        };
        while depth > mark.depth {
            // list > list-item > list
            list = self
                .tree
                .parent(list)
                .and_then(|item| self.tree.parent(item))
                .context("Unexpected list structure")?;
            depth -= 1;
        }
        while depth < mark.depth {
            let item = match self.tree.elements(list).last() {
                Some(item) => item,
                None => self.add_child(list, "<text:list-item/>")?,
            };
            list = self.add_child(item, "<text:list/>")?;
            depth += 1;
        }
        let item = self.add_child(list, "<text:list-item/>")?;
        self.tree.append(item, node);
        self.open_list = Some(OpenList {
            top,
            innermost: list,
            mark,
        });
        Ok(())
    }

    fn add_child(&mut self, parent: NodeId, markup: &str) -> Result<NodeId> {
        let child = self.tree.fragment_one(markup)?;
        self.tree.append(parent, child);
        Ok(child)
    }

    // -- Inline content ----------------------------------------------------

    /// The spans and links between a run's source and its paragraph,
    /// outermost first.
    fn wrappers(&self, style: &RunStyle) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut at = style.source.index();
        while let Some(node) = at {
            if !self.tree.is(node, NS_TEXT, "span") && !self.tree.is(node, NS_TEXT, "a") {
                break;
            }
            out.push(node);
            at = self.tree.parent(node);
        }
        out.reverse();
        out
    }

    fn span_style(&self, node: NodeId) -> Option<&crate::odt::AutoStyle> {
        let name = self.tree.attr(node, "text:style-name")?;
        self.styles.text.get(&name)
    }

    /// Formatting a run gets from its paragraph and the given wrappers.
    fn effective(&self, paragraph: NodeId, wrappers: &[NodeId]) -> RunStyle {
        let mut style = RunStyle::default();
        if let Some(auto) = self
            .tree
            .attr(paragraph, "text:style-name")
            .and_then(|name| self.styles.paragraph.get(&name))
        {
            auto.text.apply(&mut style);
        }
        for node in wrappers {
            if let Some(auto) = self.span_style(*node) {
                auto.text.apply(&mut style);
            }
        }
        style
    }

    /// The new character style holding what `wanted` changes over `have`.
    fn override_style(&mut self, have: &RunStyle, wanted: &RunStyle) -> Option<String> {
        let mut attrs = String::new();
        let mut flag = |have: bool, wanted: bool, on: &str, off: &str| {
            if have != wanted {
                attrs.push_str(if wanted { on } else { off });
            }
        };
        flag(
            have.bold,
            wanted.bold,
            r#" fo:font-weight="bold" style:font-weight-asian="bold" style:font-weight-complex="bold""#,
            r#" fo:font-weight="normal" style:font-weight-asian="normal" style:font-weight-complex="normal""#,
        );
        flag(
            have.italic,
            wanted.italic,
            r#" fo:font-style="italic" style:font-style-asian="italic" style:font-style-complex="italic""#,
            r#" fo:font-style="normal" style:font-style-asian="normal" style:font-style-complex="normal""#,
        );
        flag(
            have.underline,
            wanted.underline,
            r#" style:text-underline-style="solid" style:text-underline-width="auto" style:text-underline-color="font-color""#,
            r#" style:text-underline-style="none""#,
        );
        flag(
            have.strikethrough,
            wanted.strikethrough,
            r#" style:text-line-through-style="solid" style:text-line-through-type="single""#,
            r#" style:text-line-through-style="none""#,
        );
        if let Some(size) = wanted.size.filter(|_| wanted.size != have.size) {
            let points = f64::from(size) / 100.0;
            attrs.push_str(&format!(
                r#" fo:font-size="{points}pt" style:font-size-asian="{points}pt" style:font-size-complex="{points}pt""#
            ));
        }
        if let Some(color) = wanted.color.filter(|_| wanted.color != have.color) {
            attrs.push_str(&format!(r##" fo:color="#{}""##, color_hex(color)));
        }
        if attrs.is_empty() {
            return None;
        }
        if let Some((_, name)) = self
            .new_text_styles
            .iter()
            .find(|(known, _)| *known == attrs)
        {
            return Some(name.clone());
        }
        let name = self.fresh_name("OmniT");
        self.new_text_styles.push((attrs, name.clone()));
        Some(name)
    }

    fn fresh_name(&mut self, prefix: &str) -> String {
        loop {
            let name = format!("{prefix}{}", self.next_name);
            self.next_name += 1;
            if !self.styles.text.contains_key(&name)
                && !self.styles.paragraph.contains_key(&name)
                && !self.named.contains(&name)
            {
                return name;
            }
        }
    }

    /// Replaces a paragraph's inline content. Runs reopen the wrappers they
    /// were read from, plus one new span for formatting changed since, and
    /// `frames` go back in at their offsets.
    fn write_runs(
        &mut self,
        paragraph: NodeId,
        runs: &[Run],
        frames: Vec<(usize, String)>,
    ) -> Result<()> {
        let mut markup = String::new();
        // Raw end tags of the open wrappers, keyed by their open tags.
        let mut open: Vec<(String, String)> = Vec::new();
        let mut text = TextWriter::default();
        let mut frames = frames.into_iter().peekable();
        let mut offset = 0;
        for run in runs {
            let wanted = run.style();
            let mut wrappers = self.wrappers(wanted);
            if wanted.link.is_none() {
                wrappers.retain(|node| !self.tree.is(*node, NS_TEXT, "a"));
            }
            let mut have = self.effective(paragraph, &wrappers);
            if self.override_needed(&have, wanted) {
                // Spans that only carry modeled formatting are replaced
                // instead of piling a correction on top.
                wrappers.retain(|node| {
                    !self.tree.is(*node, NS_TEXT, "span")
                        || !self.span_style(*node).is_some_and(|style| style.modeled)
                });
                have = self.effective(paragraph, &wrappers);
            }
            let mut tags: Vec<(String, String)> = Vec::new();
            let linked = wrappers
                .iter()
                .any(|node| self.tree.is(*node, NS_TEXT, "a"));
            if let Some(href) = wanted.link.as_ref().filter(|_| !linked) {
                tags.push((
                    format!(
                        r#"<text:a xlink:type="simple" xlink:href="{}">"#,
                        escape(href)
                    ),
                    "</text:a>".into(),
                ));
            }
            for node in wrappers {
                let shell = self.tree.copy_shallow(node);
                self.tree.remove_attr(shell, "xml:id");
                let name = self.tree.qualified(shell).to_owned();
                let raw = self.tree.outer(shell);
                let start = raw
                    .strip_suffix(&format!("</{name}>"))
                    .unwrap_or(&raw)
                    .to_owned();
                tags.push((start, format!("</{name}>")));
            }
            if let Some(name) = self.override_style(&have, wanted) {
                tags.push((
                    format!(r#"<text:span text:style-name="{name}">"#),
                    "</text:span>".into(),
                ));
            }
            let shared = open.iter().zip(&tags).take_while(|(a, b)| a == b).count();
            for (_, end) in open.drain(shared..).rev() {
                markup.push_str(&end);
            }
            for tag in tags.drain(shared..) {
                markup.push_str(&tag.0);
                open.push(tag);
            }
            let content = run.as_text();
            let mut written = 0;
            while let Some((at, frame)) = frames.next_if(|(at, _)| *at < offset + content.len()) {
                let at = content
                    .floor_char_boundary(at.saturating_sub(offset))
                    .max(written);
                text.write(&mut markup, &content[written..at]);
                markup.push_str(&frame);
                written = at;
            }
            text.write(&mut markup, &content[written..]);
            offset += content.len();
        }
        for (_, end) in open.iter().rev() {
            markup.push_str(end);
        }
        for (_, frame) in frames {
            markup.push_str(&frame);
        }
        let nodes = self.tree.fragment(&markup)?;
        self.tree.clear(paragraph);
        for node in nodes {
            self.tree.append(paragraph, node);
        }
        Ok(())
    }

    fn override_needed(&self, have: &RunStyle, wanted: &RunStyle) -> bool {
        (have.bold, have.italic, have.underline, have.strikethrough)
            != (
                wanted.bold,
                wanted.italic,
                wanted.underline,
                wanted.strikethrough,
            )
            || wanted.size.is_some_and(|size| have.size != Some(size))
            || wanted.color.is_some_and(|color| have.color != Some(color))
    }

    /// Adds the new styles to `office:automatic-styles`, creating it in its
    /// schema position before the body.
    fn write_styles(&mut self) -> Result<()> {
        let mut markup = String::new();
        for (attrs, name) in &self.new_text_styles {
            markup.push_str(&format!(
                r#"<style:style style:name="{name}" style:family="text"><style:text-properties{attrs}/></style:style>"#
            ));
        }
        markup.push_str(&self.new_styles.concat());
        if markup.is_empty() {
            return Ok(());
        }
        let root = self.tree.root();
        let styles = match self.tree.child(root, NS_OFFICE, "automatic-styles") {
            Some(styles) => styles,
            None => {
                let styles = self.tree.fragment_one("<office:automatic-styles/>")?;
                let body = self
                    .tree
                    .child(root, NS_OFFICE, "body")
                    .context("content.xml has no body")?;
                self.tree.insert_before(body, styles);
                styles
            }
        };
        for node in self.tree.fragment(&markup)? {
            self.tree.append(styles, node);
        }
        Ok(())
    }
}

/// Follows positions through a paragraph's edits, however many there were.
struct OffsetMap {
    /// Byte ranges of unchanged text: old start, new start, length.
    kept: Vec<(usize, usize, usize)>,
    /// Old start of each changed stretch and where its replacement starts.
    changed: Vec<(usize, usize)>,
}

impl OffsetMap {
    fn new(old: &str, new: &str) -> Self {
        let chars = |text: &str| -> (Vec<char>, Vec<usize>) {
            let mut starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            starts.push(text.len());
            (text.chars().collect(), starts)
        };
        let ((old, old_at), (new, new_at)) = (chars(old), chars(new));
        // Past the deadline the diff stays valid, only coarser.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        let ops = similar::capture_diff_slices_deadline(
            similar::Algorithm::Myers,
            &old,
            &new,
            Some(deadline),
        );
        let mut out = Self {
            kept: Vec::new(),
            changed: Vec::new(),
        };
        for op in ops {
            let (from, to) = (op.old_range(), op.new_range());
            let (start, new_start) = (old_at[from.start], new_at[to.start]);
            if op.tag() == similar::DiffTag::Equal {
                out.kept.push((start, new_start, old_at[from.end] - start));
            } else {
                out.changed.push((start, new_start));
            }
        }
        out
    }

    fn map(&self, at: usize) -> usize {
        self.kept
            .iter()
            .find(|(start, _, len)| (*start..=start + len).contains(&at))
            .map(|(start, new_start, _)| new_start + at - start)
            .or_else(|| {
                let before = self.changed.iter().rev().find(|(start, _)| *start <= at);
                before.map(|(_, new_start)| *new_start)
            })
            .unwrap_or(0)
    }
}

/// Writes run text: tabs and line breaks become elements, and any space a
/// consumer would collapse becomes `text:s`.
struct TextWriter {
    collapses: bool,
}

impl Default for TextWriter {
    fn default() -> Self {
        Self { collapses: true }
    }
}

impl TextWriter {
    fn write(&mut self, out: &mut String, text: &str) {
        for ch in text.chars() {
            match ch {
                ' ' if self.collapses => out.push_str("<text:s/>"),
                ' ' => {
                    out.push(' ');
                    self.collapses = true;
                    continue;
                }
                '\t' => out.push_str("<text:tab/>"),
                '\n' => out.push_str("<text:line-break/>"),
                other => {
                    out.push_str(&escape(other.encode_utf8(&mut [0; 4])));
                    self.collapses = false;
                    continue;
                }
            }
            self.collapses = true;
        }
    }
}
