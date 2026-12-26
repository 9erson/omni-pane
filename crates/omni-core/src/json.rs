//! JSON buffer operations: validate, format, minify, and the bounded tree
//! model. Pure functions over the buffer text so the editor can run them
//! without GPUI. Formatting pretty-prints with two-space indentation and
//! preserves object key order (`serde_json/preserve_order`); string
//! contents (including unicode) are preserved exactly. Errors carry the
//! 1-based line and column reported by serde_json so the UI can point at
//! the failure site.

use serde_json::Value;

/// 1-based line and column of a JSON parse or serialization failure.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}, column {}", self.line, self.column)
    }
}

/// Validate without transforming: `Ok(())` for valid JSON, otherwise the
/// 1-based line and column of the first parse error.
pub fn validate(text: &str) -> Result<(), JsonError> {
    let mut sink = String::new();
    if scanner::scan(text, scanner::Mode::Validate, &mut sink).is_accepted() {
        return Ok(());
    }
    position(&serde_json::from_str::<Value>(text))
}

/// Pretty-print with two-space indentation. Invalid input yields the same
/// error position as [`validate`] and must leave the caller's buffer alone.
pub fn format(text: &str) -> Result<String, JsonError> {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    if scanner::scan(text, scanner::Mode::Pretty, &mut out).is_accepted() {
        return Ok(out);
    }
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    serde_json::to_string_pretty(&value).map_err(|_| JsonError { line: 1, column: 1 })
}

/// Strip insignificant whitespace, keeping the document on one line.
pub fn minify(text: &str) -> Result<String, JsonError> {
    let mut out = String::with_capacity(text.len());
    if scanner::scan(text, scanner::Mode::Compact, &mut out).is_accepted() {
        return Ok(out);
    }
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    serde_json::to_string(&value).map_err(|_| JsonError { line: 1, column: 1 })
}

fn position(result: &Result<Value, serde_json::Error>) -> Result<(), JsonError> {
    // serde_json already reports 1-based columns; EOF on empty input reports
    // column 0, which clamps to 1 so the message always points somewhere.
    result.as_ref().map(|_| ()).map_err(|e| JsonError {
        line: e.line().max(1),
        column: e.column().max(1),
    })
}

/// The default node budget for [`tree_model`].
pub const MAX_TREE_NODES: usize = 2000;

/// Build the bounded display tree straight from JSON `text` with the default
/// node budget — the same tree [`tree_model`] produces for the parsed
/// document, without ever constructing the intermediate serde `Value`.
/// Invalid input yields the same error position as [`validate`].
pub fn tree_from_str(text: &str) -> Result<JsonTree, JsonError> {
    tree_from_str_with_limit(text, MAX_TREE_NODES)
}

/// [`tree_from_str`] with an explicit node budget.
pub fn tree_from_str_with_limit(text: &str, max_nodes: usize) -> Result<JsonTree, JsonError> {
    if let Some(tree) = scanner::scan_tree(text, max_nodes) {
        return Ok(tree);
    }
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    Ok(tree_model_with_limit(&value, max_nodes))
}

/// One bounded display node of the JSON tree. `label` is the rendered line
/// (`"key": value` for scalars, `"key" (N items)` for containers); `children`
/// is empty for scalars and for containers cut off by the node budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonTreeNode {
    pub label: String,
    pub children: Vec<JsonTreeNode>,
}

impl JsonTreeNode {
    fn leaf(label: String) -> Self {
        Self {
            label,
            children: Vec::new(),
        }
    }
}

/// The bounded tree shape for a parsed document: the root node plus whether
/// any part of the document was left unrendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonTree {
    pub root: JsonTreeNode,
    pub truncated: bool,
}

fn scalar_label(prefix: &str, value: &Value) -> String {
    let rendered = match value {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    };
    if prefix.is_empty() {
        rendered
    } else {
        format!("{prefix}: {rendered}")
    }
}

fn container_label(prefix: Option<&str>, len: usize) -> String {
    let noun = if len == 1 { "item" } else { "items" };
    match prefix {
        None | Some("") => format!("({len} {noun})"),
        Some(prefix) => format!("{prefix} ({len} {noun})"),
    }
}

/// Build the bounded display tree for `value` with the default node budget
/// ([`MAX_TREE_NODES`]).
pub fn tree_model(value: &Value) -> JsonTree {
    tree_model_with_limit(value, MAX_TREE_NODES)
}

/// Build the bounded display tree with an explicit node budget.
///
/// The budget is a global count of every node (containers and scalars alike)
/// and is spent breadth-first: the document is walked in order, and once the
/// budget is exhausted no further nodes are produced and `truncated` is set.
/// A container that still has unrendered children gets a synthetic `"…"`
/// child so the cut is visible at the cut site; truncation at the top of a
/// document with an empty budget yields an empty root with the flag set.
pub fn tree_model_with_limit(value: &Value, max_nodes: usize) -> JsonTree {
    fn build(
        prefix: Option<&str>,
        value: &Value,
        budget: &mut usize,
        truncated: &mut bool,
    ) -> Option<JsonTreeNode> {
        if *budget == 0 {
            *truncated = true;
            return None;
        }
        *budget -= 1;
        match value {
            Value::Object(map) => {
                let mut node = JsonTreeNode::leaf(container_label(prefix, map.len()));
                for (key, child) in map {
                    let child_prefix = format!("{key:?}");
                    match build(Some(&child_prefix), child, budget, truncated) {
                        Some(child) => node.children.push(child),
                        None => {
                            // Budget exhausted mid-container: mark the cut
                            // visibly and stop.
                            node.children.push(JsonTreeNode::leaf("…".to_owned()));
                            break;
                        }
                    }
                }
                Some(node)
            }
            Value::Array(items) => {
                let mut node = JsonTreeNode::leaf(container_label(prefix, items.len()));
                for child in items {
                    match build(None, child, budget, truncated) {
                        Some(child) => node.children.push(child),
                        None => {
                            if *truncated {
                                node.children.push(JsonTreeNode::leaf("…".to_owned()));
                            }
                            break;
                        }
                    }
                }
                Some(node)
            }
            other => Some(JsonTreeNode::leaf(scalar_label(
                prefix.unwrap_or_default(),
                other,
            ))),
        }
    }

    let mut budget = max_nodes;
    let mut truncated = false;
    let root = build(None, value, &mut budget, &mut truncated).expect("budget > 0 yields a root");
    JsonTree { root, truncated }
}

/// Strict single-pass JSON scanner behind [`validate`], [`format`],
/// [`minify`] and [`tree_from_str_with_limit`].
///
/// The scanner accepts only input it can prove valid and serialize
/// byte-identically to `serde_json`'s own parse-then-serialize round trip:
/// the same number grammar and integer/float classification (including
/// negative zero as a float and out-of-range integers as floats), the same
/// string unescape/re-escape rules applied in one pass, two-space pretty
/// indentation with compact `{}`/`[]`, and `preserve_order`'s
/// first-position/last-value duplicate-key behavior — which is enforced by
/// *refusing* documents with duplicate keys so the serde path produces the
/// deduplicated output. Anything outside the handled subset — malformed
/// syntax, deeper nesting than the guard allows, exotic escapes — is
/// reported as [`Scan::Unsupported`] and the caller falls back to
/// serde_json, which is authoritative for both errors and output.
/// Consequently the scanner can never change observable behavior; it can
/// only make valid documents faster.
///
/// The scan is generic over a [`scanner::Sink`]: [`scanner::TextSink`]
/// writes serde_json's serialization (or nothing, for validate),
/// [`scanner::TreeSink`] builds the bounded display tree directly from the
/// text, spending its node budget in the same document order the serde
/// backend does. Plain string runs are located with SIMD `memchr` searches
/// and validated in 8-byte words, so the scan touches each byte with a
/// handful of word operations instead of a per-byte decode loop.
mod scanner {
    use super::{JsonTree, JsonTreeNode, container_label};

    /// What the caller asked the scan for.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Mode {
        /// Check syntax only; never write.
        Validate,
        /// `serde_json::to_string` formatting.
        Compact,
        /// `serde_json::to_string_pretty` formatting.
        Pretty,
    }

    /// Scan outcome: `Accepted` means `text` is valid JSON and, for the
    /// writing modes, `out` now holds byte-identical output to serde_json;
    /// `Unsupported` means the caller must run the serde path.
    pub enum Scan {
        Accepted,
        Unsupported,
    }

    impl Scan {
        pub(crate) fn is_accepted(&self) -> bool {
            matches!(self, Scan::Accepted)
        }
    }

    /// Bail depth: serde_json's own recursion limit is 128; staying well
    /// under it means any document we refuse gets serde's exact error.
    const MAX_DEPTH: usize = 120;

    /// Indentation units for [`Mode::Pretty`], two spaces per nesting
    /// level, matching `serde_json::to_string_pretty`.
    const SPACES: &str = "                                                                ";

    /// Where a scan emits its result. Every method is best-effort output:
    /// validation is the scanner's job, so a sink may ignore anything (the
    /// validate mode ignores everything).
    trait Sink {
        /// One of the two string quotes (text emission only).
        fn quote(&mut self) {}
        /// A run of plain string bytes in a value string.
        fn string_run(&mut self, _run: &str) {}
        /// One decoded escape character in a value string.
        fn string_char(&mut self, _c: char) {}
        /// The same, for object keys — which tree building tracks
        /// separately from the value being scanned.
        fn key_run(&mut self, _run: &str) {}
        fn key_char(&mut self, _c: char) {}
        /// An object key finished; the sink holds its decoded form.
        fn key_done(&mut self) {}
        /// A literal word (`true`, `false`, `null`).
        fn literal(&mut self, _word: &str) {}
        /// A number's serde_json rendering.
        fn number_text(&mut self, _rendered: &str) {}
        /// A scalar value finished; `string` says whether its content was
        /// scanned as a string (tree building labels it here).
        fn scalar_done(&mut self, _string: bool) {}
        fn container_open(&mut self, _object: bool) {}
        fn container_close(&mut self, _object: bool) {}
        fn key_sep(&mut self) {}
        fn item_sep(&mut self) {}
        /// A child (or root) value is about to be scanned. Tree building
        /// spends its node budget here.
        fn enter_value(&mut self) {}
        /// Pretty-printing indent at `depth` (two spaces per level).
        fn newline_indent(&mut self, _depth: usize) {}
    }

    /// Text emission: serde_json's compact or pretty serialization. With
    /// `enabled` cleared (`Mode::Validate`) nothing is written.
    struct TextSink<'a> {
        pretty: bool,
        enabled: bool,
        out: &'a mut String,
    }

    impl Sink for TextSink<'_> {
        fn quote(&mut self) {
            if self.enabled {
                self.out.push('"');
            }
        }
        fn string_run(&mut self, run: &str) {
            if self.enabled {
                self.out.push_str(run);
            }
        }
        fn string_char(&mut self, c: char) {
            if self.enabled {
                write_escaped_char(self.out, c);
            }
        }
        fn key_run(&mut self, run: &str) {
            self.string_run(run);
        }
        fn key_char(&mut self, c: char) {
            self.string_char(c);
        }
        fn literal(&mut self, word: &str) {
            if self.enabled {
                self.out.push_str(word);
            }
        }
        fn number_text(&mut self, rendered: &str) {
            if self.enabled {
                self.out.push_str(rendered);
            }
        }
        fn container_open(&mut self, object: bool) {
            if self.enabled {
                self.out.push(if object { '{' } else { '[' });
            }
        }
        fn container_close(&mut self, object: bool) {
            if self.enabled {
                self.out.push(if object { '}' } else { ']' });
            }
        }
        fn key_sep(&mut self) {
            if self.enabled {
                self.out.push_str(if self.pretty { ": " } else { ":" });
            }
        }
        fn item_sep(&mut self) {
            if self.enabled {
                self.out.push(',');
            }
        }
        fn newline_indent(&mut self, depth: usize) {
            if !self.enabled || !self.pretty {
                return;
            }
            self.out.push('\n');
            let mut remaining = depth * 2;
            while remaining >= SPACES.len() {
                self.out.push_str(SPACES);
                remaining -= SPACES.len();
            }
            self.out.push_str(&SPACES[..remaining]);
        }
    }

    /// One open container while tree building.
    struct TreeFrame {
        object: bool,
        /// Every child scanned under this container — the label count,
        /// which must be the document's true count even past the cut.
        count: usize,
        /// The key prefix this container sits under (Debug-formatted);
        /// `None` for array items and the root.
        prefix: Option<String>,
        /// The node under construction; `None` once the budget is spent
        /// (counting continues without building).
        node: Option<JsonTreeNode>,
        /// The next child's key prefix, set by [`Sink::key_done`].
        pending: Option<String>,
        /// Whether this container has already carried its `"…"` cut child:
        /// the container cut mid-children gets one immediately, and every
        /// ancestor gets one at its first child attempt after exhaustion.
        cut: bool,
    }

    /// Bounded display-tree building straight from the text. Nodes are
    /// created in document order — exactly the order in which the serde
    /// backend's depth-first walk spends its budget — and once the budget
    /// is spent the walk keeps counting children for container labels but
    /// builds nothing further, marking the cut with a `"…"` child on the
    /// container that was mid-children. The resulting [`JsonTree`] is the
    /// same [`super::tree_model_with_limit`] produces for the parsed
    /// document.
    struct TreeSink {
        budget: usize,
        truncated: bool,
        building: bool,
        frames: Vec<TreeFrame>,
        /// Decoded text of the scalar value being scanned.
        value_scratch: String,
        /// Decoded text of the object key being scanned.
        key_scratch: String,
        root: Option<JsonTreeNode>,
    }

    impl TreeSink {
        fn finish(self) -> JsonTree {
            JsonTree {
                root: self.root.expect("budget > 0 yields a root"),
                truncated: self.truncated,
            }
        }

        /// The next child's key prefix, if the container under construction
        /// has a key waiting.
        fn take_pending(&mut self) -> Option<String> {
            self.frames.last_mut().and_then(|f| f.pending.take())
        }

        /// The leaf node for the scalar just scanned.
        fn leaf(&mut self, string: bool) -> JsonTreeNode {
            let prefix = self.take_pending().unwrap_or_default();
            let text = std::mem::take(&mut self.value_scratch);
            let label = if string { format!("{text:?}") } else { text };
            JsonTreeNode::leaf(if prefix.is_empty() {
                label
            } else {
                format!("{prefix}: {label}")
            })
        }
    }

    impl Sink for TreeSink {
        fn string_run(&mut self, run: &str) {
            if self.building {
                self.value_scratch.push_str(run);
            }
        }
        fn string_char(&mut self, c: char) {
            if self.building {
                self.value_scratch.push(c);
            }
        }
        fn key_run(&mut self, run: &str) {
            self.key_scratch.push_str(run);
        }
        fn key_char(&mut self, c: char) {
            self.key_scratch.push(c);
        }
        fn key_done(&mut self) {
            let key = std::mem::take(&mut self.key_scratch);
            if self.building
                && let Some(frame) = self.frames.last_mut()
                && frame.node.is_some()
            {
                frame.pending = Some(format!("{key:?}"));
            }
        }
        fn literal(&mut self, word: &str) {
            if self.building {
                self.value_scratch.clear();
                self.value_scratch.push_str(word);
            }
        }
        fn number_text(&mut self, rendered: &str) {
            if self.building {
                self.value_scratch.clear();
                self.value_scratch.push_str(rendered);
            }
        }
        fn scalar_done(&mut self, string: bool) {
            if !self.building {
                self.value_scratch.clear();
                return;
            }
            // Build into the innermost open container — or into the root
            // when no container is open. A dummy frame (opened after the
            // budget ran out) drops the scalar, keeping only its scratch
            // cleanup.
            let target = self.frames.last().map(|f| f.node.is_some()).unwrap_or(true);
            if !target {
                self.value_scratch.clear();
                self.take_pending();
                return;
            }
            let node = self.leaf(string);
            match self.frames.last_mut() {
                Some(frame) => frame
                    .node
                    .as_mut()
                    .expect("built frames carry a node")
                    .children
                    .push(node),
                None => self.root = Some(node),
            }
        }
        fn container_open(&mut self, object: bool) {
            let prefix = self.take_pending();
            let node = self.building.then(|| JsonTreeNode::leaf(String::new()));
            self.frames.push(TreeFrame {
                object,
                count: 0,
                prefix,
                node,
                pending: None,
                cut: false,
            });
        }
        fn container_close(&mut self, object: bool) {
            let frame = self.frames.pop().expect("close matches open");
            debug_assert_eq!(frame.object, object);
            let Some(mut node) = frame.node else {
                return;
            };
            node.label = container_label(frame.prefix.as_deref(), frame.count);
            if let Some(parent) = self.frames.last_mut() {
                if let Some(parent_node) = &mut parent.node {
                    parent_node.children.push(node);
                }
            } else {
                self.root = Some(node);
            }
        }
        fn enter_value(&mut self) {
            let Some(frame) = self.frames.last_mut() else {
                // The root value.
                if self.budget == 0 {
                    self.truncated = true;
                    self.building = false;
                } else {
                    self.budget -= 1;
                }
                return;
            };
            // The label count is the document's true count, cut or not.
            frame.count += 1;
            if !self.building {
                // Past exhaustion the serde backend breaks each ancestor's
                // child loop at its first post-cut child, marking the cut
                // with one `"…"` per ancestor that still had children
                // coming; reproduce that exactly-once mark here.
                if !frame.cut {
                    frame.cut = true;
                    if let Some(node) = &mut frame.node {
                        node.children.push(JsonTreeNode::leaf("…".to_owned()));
                    }
                }
                return;
            }
            if self.budget == 0 {
                // Budget exhausted: mark the cut on this container and
                // stop building; deeper values keep being counted.
                self.truncated = true;
                self.building = false;
                frame.cut = true;
                if let Some(node) = &mut frame.node {
                    node.children.push(JsonTreeNode::leaf("…".to_owned()));
                }
                return;
            }
            self.budget -= 1;
        }
    }

    pub fn scan(text: &str, mode: Mode, out: &mut String) -> Scan {
        let mut sink = TextSink {
            pretty: mode == Mode::Pretty,
            enabled: mode != Mode::Validate,
            out,
        };
        scan_with(text, &mut sink)
    }

    /// Tree building straight from the text; `None` = the serde path must
    /// decide.
    pub fn scan_tree(text: &str, max_nodes: usize) -> Option<JsonTree> {
        let mut sink = TreeSink {
            budget: max_nodes,
            truncated: false,
            building: true,
            frames: Vec::new(),
            value_scratch: String::new(),
            key_scratch: String::new(),
            root: None,
        };
        match scan_with(text, &mut sink) {
            Scan::Accepted => Some(sink.finish()),
            Scan::Unsupported => None,
        }
    }

    fn scan_with<S: Sink>(text: &str, sink: &mut S) -> Scan {
        let mut state = Parser {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
        };
        sink.enter_value();
        state.skip_ws();
        if state.value(sink).is_none() {
            return Scan::Unsupported;
        }
        state.skip_ws();
        if state.pos != state.bytes.len() {
            return Scan::Unsupported; // trailing content: serde's error
        }
        Scan::Accepted
    }

    struct Parser<'a> {
        text: &'a str,
        bytes: &'a [u8],
        pos: usize,
        /// Open containers; doubles as the pretty-print indentation depth.
        depth: usize,
    }

    impl Parser<'_> {
        #[inline(always)]
        fn skip_ws(&mut self) {
            while let Some(&b) = self.bytes.get(self.pos) {
                match b {
                    b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                    _ => break,
                }
            }
        }

        #[inline(always)]
        fn peek(&self) -> Option<u8> {
            self.bytes.get(self.pos).copied()
        }

        /// One JSON value at `self.pos`. `None` = unsupported.
        fn value<S: Sink>(&mut self, sink: &mut S) -> Option<()> {
            match self.peek()? {
                b'{' => self.object(sink),
                b'[' => self.array(sink),
                b'"' => {
                    let (next, _) = walk_string(self.text, self.bytes, self.pos, sink, false)?;
                    self.pos = next;
                    sink.scalar_done(true);
                    Some(())
                }
                b't' => self.literal(sink, "true"),
                b'f' => self.literal(sink, "false"),
                b'n' => self.literal(sink, "null"),
                b'-' | b'0'..=b'9' => self.number(sink),
                _ => None,
            }
        }

        #[inline(always)]
        fn literal<S: Sink>(&mut self, sink: &mut S, word: &'static str) -> Option<()> {
            if self.bytes.get(self.pos..self.pos + word.len())? != word.as_bytes() {
                return None;
            }
            self.pos += word.len();
            sink.literal(word);
            sink.scalar_done(false);
            Some(())
        }

        fn object<S: Sink>(&mut self, sink: &mut S) -> Option<()> {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1; // '{'
            sink.container_open(true);
            self.skip_ws();
            if self.peek()? == b'}' {
                self.pos += 1;
                sink.container_close(true);
                self.depth -= 1;
                return Some(());
            }
            let mut keys: Vec<u64> = Vec::new();
            loop {
                sink.newline_indent(self.depth);
                self.skip_ws();
                if self.peek()? != b'"' {
                    return None;
                }
                // The key walk emits through `key_run`/`key_char`. An
                // escaped key's unescaped form can differ from its raw
                // form, and duplicate detection hashes raw keys — bail to
                // serde for those.
                let key_start = self.pos + 1;
                let (next, escaped) = walk_string(self.text, self.bytes, self.pos, sink, true)?;
                self.pos = next;
                if escaped {
                    return None;
                }
                let key_end = self.pos - 1;
                let hash = key_hash(&self.text[key_start..key_end]);
                if keys.contains(&hash) {
                    return None; // duplicate key: serde's dedupe semantics
                }
                keys.push(hash);
                sink.key_done();
                self.skip_ws();
                if self.peek()? != b':' {
                    return None;
                }
                self.pos += 1;
                sink.key_sep();
                self.skip_ws();
                sink.enter_value();
                self.value(sink)?;
                self.skip_ws();
                match self.peek()? {
                    b',' => {
                        self.pos += 1;
                        sink.item_sep();
                    }
                    b'}' => {
                        self.pos += 1;
                        self.close_container(sink, true);
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }

        fn array<S: Sink>(&mut self, sink: &mut S) -> Option<()> {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1; // '['
            sink.container_open(false);
            self.skip_ws();
            if self.peek()? == b']' {
                self.pos += 1;
                sink.container_close(false);
                self.depth -= 1;
                return Some(());
            }
            loop {
                sink.newline_indent(self.depth);
                self.skip_ws();
                sink.enter_value();
                self.value(sink)?;
                self.skip_ws();
                match self.peek()? {
                    b',' => {
                        self.pos += 1;
                        sink.item_sep();
                    }
                    b']' => {
                        self.pos += 1;
                        self.close_container(sink, false);
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }

        /// Close a non-empty container: pretty mode indents the closing
        /// bracket at the container's own depth minus one.
        fn close_container<S: Sink>(&mut self, sink: &mut S, object: bool) {
            sink.newline_indent(self.depth - 1);
            sink.container_close(object);
            self.depth -= 1;
        }

        /// A number token at `self.pos`, validated and rendered exactly as
        /// serde_json would write it back: in-range integers as their plain
        /// decimal digits (the token itself), everything else through its
        /// float rendering.
        fn number<S: Sink>(&mut self, sink: &mut S) -> Option<()> {
            let start = self.pos;
            let (end, is_float) = number_span(self.bytes, start)?;
            self.pos = end;
            let rendered = rendered_number(&self.text[start..end], is_float)?;
            sink.number_text(&rendered);
            sink.scalar_done(false);
            Some(())
        }
    }

    /// The string token at `pos` (which sits on the opening quote): scan it
    /// and emit its content — plain runs raw, escapes decoded — through the
    /// sink's key or value hooks. Plain runs are located with a SIMD
    /// two-needle search for the closing quote and the escape byte, and
    /// validated with word-at-a-time control-byte checks; only hits are
    /// handled byte by byte. Returns the position after the closing quote
    /// and whether the token contained escapes (used by the object-key
    /// caller to bail out — duplicate detection hashes raw keys, which is
    /// only sound for escape-free keys). `None` = unsupported: a raw
    /// control byte, an escape serde_json would reject, or end of input
    /// inside the token.
    fn walk_string<S: Sink>(
        text: &str,
        bytes: &[u8],
        pos: usize,
        sink: &mut S,
        key: bool,
    ) -> Option<(usize, bool)> {
        let mut pos = pos + 1; // opening quote
        sink.quote();
        let mut run_start = pos;
        let mut escaped = false;
        loop {
            let hit = pos + memchr::memchr2(b'"', b'\\', &bytes[pos..])?;
            if has_control(&bytes[run_start..hit]) {
                return None; // raw control char: serde rejects
            }
            if bytes[hit] == b'"' {
                if key {
                    sink.key_run(&text[run_start..hit]);
                } else {
                    sink.string_run(&text[run_start..hit]);
                }
                sink.quote();
                return Some((hit + 1, escaped));
            }
            // Backslash: decode the escape and keep scanning after it.
            escaped = true;
            if key {
                sink.key_run(&text[run_start..hit]);
            } else {
                sink.string_run(&text[run_start..hit]);
            }
            let (decoded, next) = decode_escape(bytes, hit + 1)?;
            if key {
                sink.key_char(decoded);
            } else {
                sink.string_char(decoded);
            }
            pos = next;
            run_start = next;
        }
    }

    /// Decode the escape whose backslash sits at `backslash`; `after` is
    /// `backslash + 1`. Returns the decoded character and the position past
    /// the escape, or `None` for anything serde_json would reject (unknown
    /// escape, bad hex, lone surrogate).
    #[inline]
    fn decode_escape(bytes: &[u8], after: usize) -> Option<(char, usize)> {
        let b = *bytes.get(after)?;
        let decoded = match b {
            b'"' => Some('"'),
            b'\\' => Some('\\'),
            b'/' => Some('/'),
            b'b' => Some('\u{0008}'),
            b'f' => Some('\u{000C}'),
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b't' => Some('\t'),
            b'u' => None,
            _ => return None, // invalid escape: serde errors
        };
        if let Some(ch) = decoded {
            return Some((ch, after + 1));
        }
        // \uXXXX, with surrogate pairs combined exactly as serde_json
        // does: a leading surrogate must pair with a following trailing
        // one; lone surrogates are refused (serde errors on them).
        let high = hex4(bytes, after + 1)?;
        let mut next = after + 5;
        let ch = if (0xD800..0xDC00).contains(&high) {
            if bytes.get(next..next + 2) != Some(b"\\u") {
                return None; // lone leading surrogate
            }
            let low = hex4(bytes, next + 2)?;
            if !(0xDC00..0xE000).contains(&low) {
                return None;
            }
            next += 6;
            char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))?
        } else if (0xDC00..0xE000).contains(&high) {
            return None; // lone trailing surrogate
        } else {
            char::from_u32(high)?
        };
        Some((ch, next))
    }

    #[inline]
    fn hex4(bytes: &[u8], at: usize) -> Option<u32> {
        let hex = bytes.get(at..at + 4)?;
        let mut value = 0u32;
        for &h in hex {
            let digit = match h {
                b'0'..=b'9' => u32::from(h - b'0'),
                b'a'..=b'f' => u32::from(h - b'a' + 10),
                b'A'..=b'F' => u32::from(h - b'A' + 10),
                _ => return None,
            };
            value = (value << 4) | digit;
        }
        Some(value)
    }

    /// Whether `run` contains a raw control byte (< 0x20), word at a time:
    /// each 8-byte word is subtracted 0x20 per lane, and a byte below 0x20
    /// borrows into a value whose high bit survives the `!word` mask.
    /// Borrow chains can only add flags, never remove one, so a false
    /// positive costs a bail to serde while a control byte can never slip
    /// through.
    fn has_control(run: &[u8]) -> bool {
        const ONES: u64 = 0x0101_0101_0101_0101;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let mut chunks = run.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().expect("8-byte chunk"));
            if word.wrapping_sub(0x20 * ONES) & !word & HIGH != 0 {
                return true;
            }
        }
        chunks.remainder().iter().any(|&b| b < 0x20)
    }

    /// The number token at `pos`: its extent and whether it is float-shaped
    /// (contains `.` or an exponent). `None` = a form serde errors on
    /// (`-` alone, leading zeros, bare `.`, missing exponent digits).
    fn number_span(bytes: &[u8], mut pos: usize) -> Option<(usize, bool)> {
        if bytes.get(pos) == Some(&b'-') {
            pos += 1;
        }
        match bytes.get(pos)? {
            b'0' => pos += 1,
            b'1'..=b'9' => {
                while matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                    pos += 1;
                }
            }
            _ => return None, // "-" or leading-zero forms: serde errors
        }
        let mut is_float = false;
        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                pos += 1;
            }
            is_float = true;
        }
        if matches!(bytes.get(pos), Some(b'e') | Some(b'E')) {
            pos += 1;
            if matches!(bytes.get(pos), Some(b'+') | Some(b'-')) {
                pos += 1;
            }
            if !matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(bytes.get(pos), Some(b'0'..=b'9')) {
                pos += 1;
            }
            is_float = true;
        }
        Some((pos, is_float))
    }

    /// How serde_json writes a number token back: in-range integers (and
    /// their negatives, down to `i64::MIN`) as the token itself, `-0` and
    /// floats through the f64 rendering. `None` = serde would reject or
    /// bail (`1e400` overflows to infinity).
    fn rendered_number(token: &str, is_float: bool) -> Option<std::borrow::Cow<'_, str>> {
        if !is_float {
            let negative = token.starts_with('-');
            let digits = &token[usize::from(negative)..];
            if let Ok(magnitude) = digits.parse::<u64>() {
                if !negative {
                    // Any in-range unsigned integer renders as its own
                    // digits.
                    return Some(std::borrow::Cow::Borrowed(token));
                }
                // Negative magnitudes render as the token itself down to
                // `i64::MIN` (magnitude `1 << 63`); `-0` re-parses as a
                // float (rendered "-0.0"), as does anything beyond.
                if magnitude != 0 && magnitude <= 1u64 << 63 {
                    return Some(std::borrow::Cow::Borrowed(token));
                }
            }
            // Overflowing u64: serde_json re-parses as a float.
        }
        let float: f64 = token.parse().ok()?;
        let number = serde_json::Number::from_f64(float)?;
        Some(std::borrow::Cow::Owned(number.to_string()))
    }

    /// Cheap key hash: length plus first/middle/last 8-byte words through
    /// one splitmix64 finalization. A collision between different keys
    /// only costs a bail to serde.
    fn key_hash(key: &str) -> u64 {
        let bytes = key.as_bytes();
        let mut state = bytes.len() as u64;
        let word_at = |at: usize| {
            let end = (at + 8).min(bytes.len());
            let mut word = [0u8; 8];
            word[..end - at].copy_from_slice(&bytes[at..end]);
            u64::from_le_bytes(word)
        };
        if !bytes.is_empty() {
            state ^= word_at(0);
            if bytes.len() > 8 {
                state ^= word_at(bytes.len() / 2);
                state ^= word_at(bytes.len() - 8);
            }
        }
        state = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        state = (state ^ (state >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        state ^ (state >> 31)
    }

    /// Write one decoded character with serde_json's escape table: `"` and
    /// `\` backslashed, the five named controls abbreviated, other controls
    /// as lowercase `\u00xx`, everything else raw.
    #[inline(always)]
    fn write_escaped_char(out: &mut String, c: char) {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let v = c as u32;
                out.push_str("\\u00");
                out.push(HEX[(v >> 4) as usize] as char);
                out.push(HEX[(v & 0xF) as usize] as char);
            }
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pretty_prints_messy_documents() {
        let messy = r#"{"a":1,"b":[1,2,{"c":true}]}"#;
        let pretty = format(messy).unwrap();
        assert_eq!(
            pretty,
            "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": true\n    }\n  ]\n}"
        );
    }

    #[test]
    fn format_preserves_key_order() {
        let messy = r#"{"zebra":1,"apple":2}"#;
        let pretty = format(messy).unwrap();
        assert!(pretty.find("\"zebra\"").unwrap() < pretty.find("\"apple\"").unwrap());
    }

    #[test]
    fn minify_strips_insignificant_whitespace() {
        let min = minify("{\n  \"a\": [1, 2],\n  \"b\": \"x y\"\n}").unwrap();
        assert_eq!(min, r#"{"a":[1,2],"b":"x y"}"#);
    }

    #[test]
    fn minify_keeps_strings_intact() {
        let min = minify(r#"{"a": " spaced  text "}"#).unwrap();
        assert_eq!(min, r#"{"a":" spaced  text "}"#);
    }

    #[test]
    fn validate_accepts_valid_documents() {
        assert_eq!(validate(r#"{"a":1}"#), Ok(()));
        assert_eq!(validate("[]"), Ok(()));
        assert_eq!(validate("null"), Ok(()));
    }

    #[test]
    fn validate_reports_line_and_column_from_serde() {
        // serde_json's position is where the parser stopped; columns are
        // 1-based with 0 (line start / EOF) clamped to 1 for display.
        let broken = "{\n  \"a\": tru\n}";
        assert_eq!(validate(broken), Err(JsonError { line: 3, column: 1 }));
        let early = "[1,\n2]]";
        assert_eq!(validate(early), Err(JsonError { line: 2, column: 3 }));
    }

    #[test]
    fn format_and_minify_report_the_same_error_position() {
        let broken = "{\n  \"a\": tru\n}";
        assert_eq!(format(broken), Err(JsonError { line: 3, column: 1 }));
        assert_eq!(minify(broken), Err(JsonError { line: 3, column: 1 }));
    }

    #[test]
    fn empty_buffer_is_invalid_and_never_reaches_a_rewrite() {
        assert_eq!(validate(""), Err(JsonError { line: 1, column: 1 }));
        assert_eq!(format(""), Err(JsonError { line: 1, column: 1 }));
        assert_eq!(minify(""), Err(JsonError { line: 1, column: 1 }));
    }

    #[test]
    fn nested_structures_survive_round_trip() {
        let doc = r#"{"outer":{"inner":{"deep":[[[{"leaf":42}]]]}}}"#;
        let pretty = format(doc).unwrap();
        assert_eq!(minify(&pretty).unwrap(), minify(doc).unwrap());
        assert_eq!(validate(&pretty), Ok(()));
    }

    #[test]
    fn unicode_strings_are_preserved() {
        let doc = r#"{"emoji":"🦀 café","key":"日本語"}"#;
        assert!(format(doc).unwrap().contains("🦀 café"));
        assert!(minify(doc).unwrap().contains("日本語"));
    }

    #[test]
    fn formatting_is_stable() {
        let doc = r#"{"a":1,"b":{"c":[1,2]}}"#;
        let once = format(doc).unwrap();
        assert_eq!(format(&once).unwrap(), once);
    }

    // --- differential tests: the fast scanner must agree with serde_json
    // byte-for-byte on everything it accepts, and bail (falling back to
    // serde) on everything else. The legacy helpers replicate the original
    // implementation exactly.

    fn legacy_format(text: &str) -> Result<String, JsonError> {
        let value =
            serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
        serde_json::to_string_pretty(&value).map_err(|_| JsonError { line: 1, column: 1 })
    }

    fn legacy_minify(text: &str) -> Result<String, JsonError> {
        let value =
            serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
        serde_json::to_string(&value).map_err(|_| JsonError { line: 1, column: 1 })
    }

    fn scanned(text: &str, mode: scanner::Mode) -> bool {
        let mut sink = String::new();
        scanner::scan(text, mode, &mut sink).is_accepted()
    }

    #[test]
    fn scanner_accepts_and_matches_serde_on_valid_corpus() {
        let valid = [
            // scalars and number classification edges
            "42",
            "-7",
            "-0",
            "0",
            "3.07",
            "1.50",
            "1e2",
            "1E+2",
            "-1.5e-3",
            "1e-6",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "-9223372036854775809",
            "0.1",
            "2.5E3",
            // strings: escapes, surrogate pairs, unicode, DEL, empty
            r#""hello""#,
            r#""\u0041bc""#,
            r#""line\nbreak""#,
            r#""quote\"inside""#,
            r#""back\\slash""#,
            r#""solidus/ok""#,
            r#""emoji 🦀""#,
            r#""""#,
            r#""tab\there""#,
            r#""😀""#,
            "\"\u{7F}\"",
            r#""café""#,
            r#""\u007F""#,
            r#""/\\\"\b\f\n\r\t""#,
            // containers, empties, whitespace shapes
            "true",
            "false",
            "null",
            "{}",
            "[]",
            r#"{"a":1,"b":[1,2,{"c":true}]}"#,
            "[[[]],{},1]",
            "  [ 1 , 2 ]  ",
            "{\n\t\"a\"\t:\r\n1\n}",
            r#"{"a":{"b":{"c":[null,false,"x"]}}}"#,
            r#"[{"k":"v"},{"k2":" " }]"#,
        ];
        for doc in valid {
            assert!(
                scanned(doc, scanner::Mode::Validate),
                "validate bailed: {doc}"
            );
            assert!(
                scanned(doc, scanner::Mode::Compact),
                "compact bailed: {doc}"
            );
            assert!(scanned(doc, scanner::Mode::Pretty), "pretty bailed: {doc}");
            assert_eq!(format(doc), legacy_format(doc), "pretty mismatch: {doc}");
            assert_eq!(minify(doc), legacy_minify(doc), "compact mismatch: {doc}");
            assert_eq!(validate(doc), Ok(()), "validate mismatch: {doc}");
        }
    }

    #[test]
    fn scanner_bails_and_serde_output_is_unchanged() {
        // Every entry must be refused by the scanner (its serde fallback is
        // authoritative); the public functions still return exactly the
        // legacy results.
        let bail = [
            r#"{"a\nb":1}"#,    // escaped key: dedupe hashes raw keys only
            r#"{"a":1,"a":2}"#, // duplicate key: serde dedupes
            "[1,2,]",           // trailing comma
            r#"{"a" 1}"#,       // missing colon
            "[1 2]",            // missing comma
            "tru",
            "nul",
            "",
            " ",
            r#"{"a":"\ud800"}"#, // lone leading surrogate
            r#"{"a":"\udc00"}"#, // lone trailing surrogate
            r#"{"a":"\q"}"#,     // invalid escape
            "[1e400]",           // overflow: serde decides
            r#"{"a":01}"#,       // leading zero
            r#"{"a":+1}"#,
            r#"{"a":.5}"#,
            r#"{"a":1.}"#,
            r#"{"a":1e}"#,
            r#"{"a":"unterminated}"#,
            "[1,2] x",           // trailing content
            "{\"a\":\"\u{1}\"}", // raw control char in string
            "{\"a\":\"\u{0}\"}",
        ];
        for doc in bail {
            assert!(
                !scanned(doc, scanner::Mode::Validate),
                "validate accepted: {doc}"
            );
            assert!(
                !scanned(doc, scanner::Mode::Compact),
                "compact accepted: {doc}"
            );
            assert!(
                !scanned(doc, scanner::Mode::Pretty),
                "pretty accepted: {doc}"
            );
            assert_eq!(format(doc), legacy_format(doc), "pretty mismatch: {doc}");
            assert_eq!(minify(doc), legacy_minify(doc), "compact mismatch: {doc}");
            assert_eq!(validate(doc), validate_legacy_position(doc));
        }
    }

    /// Original validate implementation, kept for the differential check.
    fn validate_legacy_position(text: &str) -> Result<(), JsonError> {
        position(&serde_json::from_str::<Value>(text))
    }

    #[test]
    fn deep_nesting_bails_past_the_scanner_guard_and_serde_still_decides() {
        let shallow = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        assert!(scanned(&shallow, scanner::Mode::Pretty));
        assert_eq!(format(&shallow), legacy_format(&shallow));
        let deep = format!("{}1{}", "[".repeat(130), "]".repeat(130));
        assert!(!scanned(&deep, scanner::Mode::Pretty));
        assert_eq!(format(&deep), legacy_format(&deep));
    }

    #[test]
    fn very_deep_pretty_indent_is_not_truncated() {
        // 60 levels deep needs 120 spaces of indent — more than the static
        // SPACES buffer, exercising the repeated-indent writer.
        let doc = format!("{}1{}", "[".repeat(60), "]".repeat(60));
        assert!(scanned(&doc, scanner::Mode::Pretty));
        assert_eq!(format(&doc), legacy_format(&doc));
    }

    #[test]
    fn randomized_documents_always_match_serde() {
        // Deterministic generator: nested docs over an escape-heavy token
        // pool, including non-normalized numbers so the fast path must
        // normalize exactly like serde.
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                self.0 = x;
                x.wrapping_mul(0x2545_F491_4F6C_DD1D)
            }
        }
        const STRINGS: &[&str] = &[
            "\"plain\"",
            "\"with space \"",
            "\"quote\\\"q\"",
            "\"back\\\\slash\"",
            "\"\\u0041\\u0042\"",
            "\"\\n\\t\\r\\b\\f\"",
            "\"\\u0001\\u001f\\u007f\"",
            "\"uni é🦀\"",
            "\"/slash/\"",
            "\"\\ud83d\\ude00\"",
            "\"\"",
        ];
        const NUMBERS: &[&str] = &[
            "0",
            "-1",
            "42",
            "1.50",
            "3.07",
            "1e2",
            "-1.5e-3",
            "1E+2",
            "18446744073709551615",
            "-9223372036854775808",
            "1e-6",
            "0.0",
            "-0",
        ];
        let mut rng = Rng(0x5EED_1A2B_3C4D_5E6F);
        fn build(rng: &mut Rng, depth: usize) -> String {
            let pick = rng.next() % 10;
            match pick {
                0..=2 => STRINGS[(rng.next() % STRINGS.len() as u64) as usize].to_string(),
                3..=4 => NUMBERS[(rng.next() % NUMBERS.len() as u64) as usize].to_string(),
                5 => rng.next().to_string(),
                6 => "true".into(),
                7 => "null".into(),
                8..=9 if depth == 0 => {
                    NUMBERS[(rng.next() % NUMBERS.len() as u64) as usize].to_string()
                }
                _ => {
                    if depth > 4 || rng.next() % 2 == 0 {
                        let count = 1 + (rng.next() % 5) as usize;
                        let items: Vec<String> =
                            (0..count).map(|_| build(rng, depth + 1)).collect();
                        format!("[{}]", items.join(","))
                    } else {
                        let count = 1 + (rng.next() % 4) as usize;
                        let entries: Vec<String> = (0..count)
                            .map(|_| {
                                let key = format!("\"k{}{}\"", rng.next() % 5, rng.next() % 3);
                                format!("{key}:{}", build(rng, depth + 1))
                            })
                            .collect();
                        format!("{{{}}}", entries.join(","))
                    }
                }
            }
        }
        let mut fast_compact = 0;
        let mut fast_pretty = 0;
        for _ in 0..300 {
            let doc = build(&mut rng, 0);
            assert_eq!(minify(&doc), legacy_minify(&doc), "compact mismatch: {doc}");
            assert_eq!(format(&doc), legacy_format(&doc), "pretty mismatch: {doc}");
            if scanned(&doc, scanner::Mode::Compact) {
                fast_compact += 1;
            }
            if scanned(&doc, scanner::Mode::Pretty) {
                fast_pretty += 1;
            }
        }
        // The corpus must actually exercise the fast path, not just the
        // fallback.
        assert!(
            fast_compact > 250,
            "compact fast path barely used: {fast_compact}"
        );
        assert!(
            fast_pretty > 250,
            "pretty fast path barely used: {fast_pretty}"
        );
    }

    fn labels(node: &JsonTreeNode) -> Vec<&str> {
        node.children.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn tree_model_shapes_nested_containers_and_scalars() {
        let doc: Value =
            serde_json::from_str(r#"{"obj":{"deep":false},"arr":[1,"two",null],"n":-1.5}"#)
                .unwrap();
        let tree = tree_model(&doc);
        assert!(!tree.truncated);
        assert_eq!(tree.root.label, "(3 items)");
        assert_eq!(
            labels(&tree.root),
            [r#""obj" (1 item)"#, r#""arr" (3 items)"#, r#""n": -1.5"#]
        );
        assert_eq!(labels(&tree.root.children[0]), [r#""deep": false"#]);
        assert_eq!(labels(&tree.root.children[1]), ["1", "\"two\"", "null"]);
        // Scalars have no children.
        assert!(tree.root.children[2].children.is_empty());
    }

    #[test]
    fn tree_model_labels_empty_containers_and_top_level_scalars() {
        let empty: Value = serde_json::from_str(r#"{"a":{},"b":[]}"#).unwrap();
        let tree = tree_model(&empty);
        assert_eq!(labels(&tree.root), [r#""a" (0 items)"#, r#""b" (0 items)"#]);
        assert!(tree.root.children[0].children.is_empty());

        let scalar: Value = serde_json::from_str("42").unwrap();
        let tree = tree_model(&scalar);
        assert_eq!(tree.root.label, "42");
        assert!(tree.root.children.is_empty());
        assert!(!tree.truncated);
    }

    #[test]
    fn tree_model_truncates_breadth_first_with_visible_cut() {
        // Budget 3: root (1) + two children (2, 3); the third key is cut.
        let doc: Value = serde_json::from_str(r#"{"a":1,"b":2,"c":3}"#).unwrap();
        let tree = tree_model_with_limit(&doc, 3);
        assert!(tree.truncated);
        assert_eq!(labels(&tree.root), [r#""a": 1"#, r#""b": 2"#, "…"]);

        // Budget 1: only the root survives, still marked with the cut.
        let tree = tree_model_with_limit(&doc, 1);
        assert!(tree.truncated);
        assert_eq!(labels(&tree.root), ["…"]);

        // Depth is bounded too: budget 3 on nested containers yields
        // root + child + "…" inside the child.
        let nested: Value = serde_json::from_str(r#"{"outer":{"inner":[1]}}"#).unwrap();
        let tree = tree_model_with_limit(&nested, 3);
        assert!(tree.truncated);
        assert_eq!(labels(&tree.root), [r#""outer" (1 item)"#]);
        assert_eq!(labels(&tree.root.children[0]), [r#""inner" (1 item)"#]);
        assert_eq!(labels(&tree.root.children[0].children[0]), ["…"]);
    }

    #[test]
    fn tree_model_default_budget_is_generous_and_flag_accurate() {
        // Well under the default budget: no truncation regardless of shape.
        let doc: Value = serde_json::from_str(r#"[{"x":[1,2,3]},{"y":{"z":null}}]"#).unwrap();
        assert!(!tree_model(&doc).truncated);
        assert_eq!(MAX_TREE_NODES, 2000);
        // Exactly the document's node count fits with no truncation: 1 root +
        // 2 items + 2 containers + 4 scalars = 9.
        let tree = tree_model_with_limit(&doc, 9);
        assert!(!tree.truncated);
        assert_eq!(tree.root.label, "(2 items)");
        // One short truncates.
        assert!(tree_model_with_limit(&doc, 8).truncated);
    }

    #[test]
    fn tree_model_string_values_are_quoted_and_keys_keep_order() {
        let doc: Value = serde_json::from_str(r#"{"zebra":"x","apple":"y"}"#).unwrap();
        let tree = tree_model(&doc);
        assert_eq!(labels(&tree.root), [r#""zebra": "x""#, r#""apple": "y""#]);
    }

    // --- tree-from-text differential tests: the streaming tree builder
    // must produce the same bounded tree as parse-then-build, on both the
    // fast path and the serde fallback.

    fn serde_tree(doc: &str, max_nodes: usize) -> JsonTree {
        let value: Value = serde_json::from_str(doc).expect("differential corpus is valid JSON");
        tree_model_with_limit(&value, max_nodes)
    }

    fn tree_fast(doc: &str) -> bool {
        let mut scratch = String::new();
        // A document the text scan accepts is exactly one the tree scan
        // builds (same validity rules); rebuild via the sink-level entry so
        // the check stays white-box.
        scanner::scan(doc, scanner::Mode::Validate, &mut scratch).is_accepted()
    }

    #[test]
    fn tree_from_text_matches_parse_then_build() {
        let docs = [
            "42",
            "true",
            r#""leaf""#,
            "{}",
            "[]",
            r#"{"a":1,"b":[1,2,{"c":true}]}"#,
            r#"{"obj":{"deep":false},"arr":[1,"two",null],"n":-1.5}"#,
            r#"{"a":{},"b":[]}"#,
            r#"{"zebra":"x","apple":"y"}"#,
            r#"{"users":[{"id":1,"name":"u","score":3.07,"tags":["a"],"address":{"city":"c"}}]}"#,
            r#"{"esc":"tab\there quote\" back\\ emoji 😀 uni é"}"#,
            r#"[{"x":[1,2,3]},{"y":{"z":null}}]"#,
            "[[[]],{},1]",
            "  [ 1 , 2 ]  ",
            &format!("{}1{}", "[".repeat(100), "]".repeat(100)),
        ];
        for doc in docs {
            assert!(tree_fast(doc), "corpus entry must take the fast path");
            for budget in [1usize, 2, 3, 5, 9, 2000] {
                assert_eq!(
                    tree_from_str_with_limit(doc, budget),
                    Ok(serde_tree(doc, budget)),
                    "tree mismatch: doc={doc} budget={budget}"
                );
            }
        }
    }

    #[test]
    fn tree_from_text_falls_back_and_matches_on_bail_corpus() {
        // The scanner refuses these; the serde fallback must produce
        // exactly the parse-then-build tree (or error).
        let bails = [
            r#"{"a\nb":1}"#,
            r#"{"a":1,"a":2}"#,
            r#"{"a":"\ud800"}"#,
            "[1e400]",
            "",
            "tru",
        ];
        for doc in bails {
            assert!(!tree_fast(doc), "bail corpus accepted: {doc}");
            let fast = tree_from_str_with_limit(doc, 50);
            let value: Result<Value, _> = serde_json::from_str(doc);
            match value {
                Ok(value) => assert_eq!(fast, Ok(tree_model_with_limit(&value, 50))),
                Err(_) => assert!(fast.is_err(), "fast tree accepted invalid: {doc}"),
            }
        }
    }

    #[test]
    fn randomized_tree_from_text_matches_parse_then_build() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                self.0 = x;
                x.wrapping_mul(0x2545_F491_4F6C_DD1D)
            }
        }
        const STRINGS: &[&str] = &[
            "\"plain\"",
            "\"with space \"",
            "\"quote\\\"q\"",
            "\"\\n\\t\\r\\b\\f\"",
            "\"uni é🦀\"",
            "\"\"",
        ];
        const NUMBERS: &[&str] = &["0", "-1", "42", "1.50", "1e2", "-0"];
        let mut rng = Rng(0x0DD_51C_A1_5EED_u64);
        fn build(rng: &mut Rng, depth: usize) -> String {
            match rng.next() % 10 {
                0..=3 => STRINGS[(rng.next() % STRINGS.len() as u64) as usize].to_string(),
                4..=5 => NUMBERS[(rng.next() % NUMBERS.len() as u64) as usize].to_string(),
                6 => "true".into(),
                7 => "null".into(),
                _ => {
                    if depth > 3 || rng.next() % 2 == 0 {
                        let count = 1 + (rng.next() % 4) as usize;
                        let items: Vec<String> =
                            (0..count).map(|_| build(rng, depth + 1)).collect();
                        format!("[{}]", items.join(","))
                    } else {
                        let count = 1 + (rng.next() % 3) as usize;
                        let entries: Vec<String> = (0..count)
                            .map(|_| {
                                let key = format!("\"k{}{}\"", rng.next() % 4, rng.next() % 2);
                                format!("{key}:{}", build(rng, depth + 1))
                            })
                            .collect();
                        format!("{{{}}}", entries.join(","))
                    }
                }
            }
        }
        let mut built = 0;
        for _ in 0..200 {
            let doc = build(&mut rng, 0);
            for budget in [1usize, 4, 30, 2000] {
                assert_eq!(
                    tree_from_str_with_limit(&doc, budget),
                    Ok(serde_tree(&doc, budget)),
                    "tree mismatch: doc={doc} budget={budget}"
                );
            }
            if tree_fast(&doc) {
                built += 1;
            }
        }
        // The generator must mostly produce documents the scanner handles;
        // duplicate keys (`k00` twice) are the intended minority that falls
        // back.
        assert!(built > 100, "fast tree path barely used: {built}");
    }
}
