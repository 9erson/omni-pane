//! A small editable XML tree that serializes untouched nodes byte for byte.
//! Document writers patch the original part through it, so markup outside
//! the bounded document model survives a save exactly as authored.

use anyhow::{Result, ensure};

/// Index of a node inside one [`XmlTree`].
pub type NodeId = usize;

#[derive(Debug, Clone)]
struct Node {
    /// Namespace URI and local name; `None` for text, comments and
    /// processing instructions, whose source is all in `open`.
    name: Option<(String, String)>,
    /// The raw start tag (or whole empty element), or the raw non-element.
    open: String,
    /// The raw end tag; empty for a self-closed element.
    close: String,
    children: Vec<NodeId>,
    parent: Option<NodeId>,
}

/// One parsed part. Nodes are never freed, so ids stay valid after edits.
#[derive(Debug, Clone)]
pub struct XmlTree {
    nodes: Vec<Node>,
    prolog: String,
    epilog: String,
    root: NodeId,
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

/// Escapes text for element content and attribute values.
pub fn escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Byte ranges of one raw attribute: the whole ` name="value"` including
/// leading whitespace, and the value between its quotes.
fn attr_ranges(open: &str, name: &str) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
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
            return None;
        }
        let key = &open[key_start..at];
        while at < bytes.len() && !matches!(bytes[at], b'"' | b'\'') {
            at += 1;
        }
        let quote = *bytes.get(at)?;
        let value_start = at + 1;
        let value_end = value_start + open[value_start..].find(quote as char)?;
        at = value_end + 1;
        if key == name {
            return Some((start..at, value_start..value_end));
        }
    }
}

impl XmlTree {
    pub fn parse(source: &str) -> Result<Self> {
        let doc = roxmltree::Document::parse(source)?;
        let root = doc.root_element();
        let mut tree = Self {
            nodes: Vec::with_capacity((source.len() / 24).max(16)),
            prolog: source[..root.range().start].to_owned(),
            epilog: source[root.range().end..].to_owned(),
            root: 0,
        };
        tree.root = tree.import(root, source, None);
        ensure!(
            tree.matches_source(source),
            "This document's XML cannot be edited without rewriting it"
        );
        Ok(tree)
    }

    /// Streams the parsed slices against `source` in place to confirm a
    /// lossless round-trip without allocating a full serialized copy.
    fn matches_source(&self, source: &str) -> bool {
        let bytes = source.as_bytes();
        let mut at = 0usize;
        let mut check = |chunk: &str| {
            let chunk = chunk.as_bytes();
            if bytes[at..].starts_with(chunk) {
                at += chunk.len();
                true
            } else {
                false
            }
        };
        if !check(&self.prolog) {
            return false;
        }
        enum Step {
            Open(NodeId),
            Close(NodeId),
        }
        let mut steps = Vec::with_capacity(64);
        steps.push(Step::Open(self.root));
        while let Some(step) = steps.pop() {
            match step {
                Step::Open(id) => {
                    let node = &self.nodes[id];
                    if !check(&node.open) {
                        return false;
                    }
                    if !node.close.is_empty() {
                        steps.push(Step::Close(id));
                    }
                    steps.extend(node.children.iter().rev().map(|c| Step::Open(*c)));
                }
                Step::Close(id) => {
                    if !check(&self.nodes[id].close) {
                        return false;
                    }
                }
            }
        }
        check(&self.epilog) && at == bytes.len()
    }

    fn import(&mut self, node: roxmltree::Node, source: &str, parent: Option<NodeId>) -> NodeId {
        // Iterative, so hostile nesting cannot exhaust the stack.
        let first = self.nodes.len();
        let mut pending = Vec::with_capacity(64);
        pending.push((node, parent));
        let mut children = Vec::new();
        while let Some((node, parent)) = pending.pop() {
            let raw = &source[node.range()];
            let (name, open, close) = if node.is_element() {
                let open = tag_len(raw);
                let close = if raw[..open].ends_with("/>") {
                    raw.len()
                } else {
                    raw.rfind("</").unwrap_or(raw.len())
                };
                (
                    Some((
                        node.tag_name().namespace().unwrap_or_default().to_owned(),
                        node.tag_name().name().to_owned(),
                    )),
                    raw[..open].to_owned(),
                    raw[close..].to_owned(),
                )
            } else {
                (None, raw.to_owned(), String::new())
            };
            let id = self.nodes.len();
            self.nodes.push(Node {
                name,
                open,
                close,
                children: Vec::new(),
                parent,
            });
            if let Some(parent) = parent {
                self.nodes[parent].children.push(id);
            }
            children.clear();
            children.extend(node.children());
            pending.extend(children.drain(..).rev().map(|child| (child, Some(id))));
        }
        first
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn serialize(&self) -> String {
        format!("{}{}{}", self.prolog, self.outer(self.root), self.epilog)
    }

    /// The node's own markup, including its subtree.
    pub fn outer(&self, node: NodeId) -> String {
        enum Step {
            Open(NodeId),
            Close(NodeId),
        }
        let mut out = String::new();
        let mut steps = vec![Step::Open(node)];
        while let Some(step) = steps.pop() {
            match step {
                Step::Open(id) => {
                    out.push_str(&self.nodes[id].open);
                    steps.push(Step::Close(id));
                    steps.extend(self.nodes[id].children.iter().rev().map(|c| Step::Open(*c)));
                }
                Step::Close(id) => out.push_str(&self.nodes[id].close),
            }
        }
        out
    }

    pub fn is(&self, node: NodeId, namespace: &str, local: &str) -> bool {
        self.nodes[node]
            .name
            .as_ref()
            .is_some_and(|(ns, name)| ns == namespace && name == local)
    }

    /// Local element name, or `None` for a non-element node.
    pub fn local(&self, node: NodeId) -> Option<&str> {
        self.nodes[node]
            .name
            .as_ref()
            .map(|(_, name)| name.as_str())
    }

    pub fn namespace(&self, node: NodeId) -> Option<&str> {
        self.nodes[node].name.as_ref().map(|(ns, _)| ns.as_str())
    }

    /// Element name with its authored prefix.
    pub fn qualified(&self, node: NodeId) -> &str {
        self.nodes[node].open[1..]
            .split(|ch: char| ch.is_whitespace() || matches!(ch, '>' | '/'))
            .next()
            .unwrap_or_default()
    }

    pub fn is_blank(&self, node: NodeId) -> bool {
        self.nodes[node].name.is_none()
            && (self.nodes[node].open.trim().is_empty()
                || self.nodes[node].open.starts_with("<!--"))
    }

    pub fn children(&self, node: NodeId) -> &[NodeId] {
        &self.nodes[node].children
    }

    pub fn elements(&self, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[node]
            .children
            .iter()
            .copied()
            .filter(|child| self.nodes[*child].name.is_some())
    }

    pub fn child(&self, node: NodeId, namespace: &str, local: &str) -> Option<NodeId> {
        self.elements(node)
            .find(|child| self.is(*child, namespace, local))
    }

    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.nodes[node].parent
    }

    /// Every element of the subtree in document order, `node` first.
    pub fn descendants(&self, node: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut pending = vec![node];
        while let Some(id) = pending.pop() {
            if self.nodes[id].name.is_some() {
                out.push(id);
            }
            pending.extend(self.nodes[id].children.iter().rev());
        }
        out
    }

    pub fn index_in_parent(&self, node: NodeId) -> Option<usize> {
        self.nodes[self.nodes[node].parent?]
            .children
            .iter()
            .position(|child| *child == node)
    }

    /// The authored (prefixed) names of an element's attributes.
    pub fn attr_names(&self, node: NodeId) -> Vec<String> {
        if self.nodes[node].name.is_none() {
            return Vec::new();
        }
        let open = &self.nodes[node].open;
        let mut names = Vec::new();
        let mut rest = match open.find(|c: char| c.is_ascii_whitespace()) {
            Some(at) => &open[at..],
            None => return names,
        };
        while let Some(equals) = rest.find('=') {
            names.push(rest[..equals].trim().to_owned());
            let value = rest[equals + 1..].trim_start();
            let Some(quote) = value.chars().next() else {
                break;
            };
            let Some(end) = value[1..].find(quote) else {
                break;
            };
            rest = &value[end + 2..];
        }
        names
    }

    /// Unescaped value of an attribute by its authored (prefixed) name.
    pub fn attr(&self, node: NodeId, name: &str) -> Option<String> {
        let open = &self.nodes[node].open;
        let (_, value) = attr_ranges(open, name)?;
        Some(
            open[value]
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&"),
        )
    }

    pub fn set_attr(&mut self, node: NodeId, name: &str, value: &str) {
        let open = &mut self.nodes[node].open;
        if let Some((_, range)) = attr_ranges(open, name) {
            open.replace_range(range, &escape(value));
        } else {
            let end = open.len() - if open.ends_with("/>") { 2 } else { 1 };
            open.insert_str(end, &format!(" {name}=\"{}\"", escape(value)));
        }
    }

    pub fn remove_attr(&mut self, node: NodeId, name: &str) {
        let open = &mut self.nodes[node].open;
        if let Some((range, _)) = attr_ranges(open, name) {
            open.replace_range(range, "");
        }
    }

    /// Renames an element inside the same namespace, keeping its prefix.
    pub fn rename(&mut self, node: NodeId, local: &str) {
        let old = self.qualified(node).to_owned();
        let new = match old.split_once(':') {
            Some((prefix, _)) => format!("{prefix}:{local}"),
            None => local.to_owned(),
        };
        let node = &mut self.nodes[node];
        node.open.replace_range(1..1 + old.len(), &new);
        if !node.close.is_empty() {
            node.close = format!("</{new}>");
        }
        if let Some((_, name)) = &mut node.name {
            *name = local.to_owned();
        }
    }

    /// Parses `markup` in the namespace scope of the root element and
    /// returns its detached top-level nodes.
    pub fn fragment(&mut self, markup: &str) -> Result<Vec<NodeId>> {
        let open = &self.nodes[self.root].open;
        let open = open
            .strip_suffix("/>")
            .map_or_else(|| open.clone(), |body| format!("{body}>"));
        let source = format!("{open}{markup}</{}>", self.qualified(self.root));
        let doc = roxmltree::Document::parse(&source)?;
        let mut ids = Vec::new();
        for child in doc.root_element().children() {
            ids.push(self.import(child, &source, None));
        }
        Ok(ids)
    }

    /// [`Self::fragment`] for markup holding exactly one node.
    pub fn fragment_one(&mut self, markup: &str) -> Result<NodeId> {
        let ids = self.fragment(markup)?;
        ensure!(ids.len() == 1, "Expected one XML node");
        Ok(ids[0])
    }

    /// A detached deep copy.
    pub fn copy(&mut self, node: NodeId) -> NodeId {
        let copy = self.copy_shallow(node);
        for child in self.nodes[node].children.clone() {
            let child = self.copy(child);
            self.insert(copy, usize::MAX, child);
        }
        copy
    }

    /// A detached copy of the element without its children.
    pub fn copy_shallow(&mut self, node: NodeId) -> NodeId {
        let mut copy = self.nodes[node].clone();
        copy.children.clear();
        copy.parent = None;
        self.nodes.push(copy);
        self.nodes.len() - 1
    }

    /// Unlinks a node from its parent.
    pub fn detach(&mut self, node: NodeId) {
        if let Some(parent) = self.nodes[node].parent.take() {
            self.nodes[parent].children.retain(|child| *child != node);
        }
    }

    /// Inserts a node at a child position (clamped), detaching it first.
    pub fn insert(&mut self, parent: NodeId, index: usize, node: NodeId) {
        self.detach(node);
        if let Some(open) = self.nodes[parent].open.strip_suffix("/>") {
            let open = format!("{}>", open.trim_end());
            self.nodes[parent].close = format!("</{}>", self.qualified(parent));
            self.nodes[parent].open = open;
        }
        let children = &mut self.nodes[parent].children;
        let index = index.min(children.len());
        children.insert(index, node);
        self.nodes[node].parent = Some(parent);
    }

    pub fn append(&mut self, parent: NodeId, node: NodeId) {
        self.insert(parent, usize::MAX, node);
    }

    pub fn insert_after(&mut self, sibling: NodeId, node: NodeId) {
        if let (Some(parent), Some(index)) = (self.parent(sibling), self.index_in_parent(sibling)) {
            self.insert(parent, index + 1, node);
        }
    }

    pub fn insert_before(&mut self, sibling: NodeId, node: NodeId) {
        if let (Some(parent), Some(index)) = (self.parent(sibling), self.index_in_parent(sibling)) {
            self.insert(parent, index, node);
        }
    }

    pub fn clear(&mut self, node: NodeId) {
        for child in std::mem::take(&mut self.nodes[node].children) {
            self.nodes[child].parent = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "<?xml version=\"1.0\"?>\n<!-- lead --><a:r xmlns:a='u'  a:k = \"x > y\" ><a:p a:id='1'>one &amp; <a:b/>two</a:p>\n\t<?pi data?><a:p ><![CDATA[raw]]></a:p ></a:r>\n";

    #[test]
    fn an_untouched_tree_serializes_byte_for_byte() {
        assert_eq!(XmlTree::parse(SOURCE).unwrap().serialize(), SOURCE);
    }

    #[test]
    fn edits_leave_every_other_byte_alone() {
        let mut tree = XmlTree::parse(SOURCE).unwrap();
        let paragraphs: Vec<_> = tree.elements(tree.root()).collect();
        let first = paragraphs[0];
        assert_eq!(tree.attr(tree.root(), "a:k").as_deref(), Some("x > y"));
        tree.set_attr(first, "a:id", "<2>");
        tree.set_attr(first, "a:new", "n");
        tree.rename(first, "h");
        let empty = tree.child(first, "u", "b").unwrap();
        let text = tree.fragment_one("<a:i>in</a:i>").unwrap();
        tree.append(empty, text);
        assert_eq!(
            tree.serialize(),
            SOURCE
                .replace("<a:p a:id='1'>", "<a:h a:id='&lt;2&gt;' a:new=\"n\">")
                .replace("<a:b/>two</a:p>", "<a:b><a:i>in</a:i></a:b>two</a:h>")
        );
        tree.remove_attr(first, "a:id");
        assert!(tree.attr(first, "a:id").is_none());
        let copy = tree.copy(first);
        tree.insert_after(first, copy);
        assert_eq!(tree.outer(copy), tree.outer(first));
        tree.detach(copy);
        assert_eq!(tree.elements(tree.root()).count(), 2);
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let source = format!("<a>{}{}</a>", "<b>".repeat(900), "</b>".repeat(900));
        assert_eq!(XmlTree::parse(&source).unwrap().serialize(), source);
    }
}
