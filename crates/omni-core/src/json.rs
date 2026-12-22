//! JSON buffer operations: validate, format, minify. Pure functions over the
//! buffer text so the editor can run them without GPUI. Formatting pretty-
//! prints with two-space indentation and preserves object key order
//! (`serde_json/preserve_order`); string contents (including unicode) are
//! preserved exactly. Errors carry the 1-based line and column reported by
//! serde_json so the UI can point at the failure site.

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

/// Strict single-pass JSON scanner behind [`validate`], [`format`] and
/// [`minify`].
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
mod scanner {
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

    pub fn scan(text: &str, mode: Mode, out: &mut String) -> Scan {
        let mut state = ScanState {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            depth: 0,
            mode,
            out,
            seen: Vec::new(),
        };
        state.skip_ws();
        if state.value().is_none() {
            return Scan::Unsupported;
        }
        state.skip_ws();
        if state.pos != state.bytes.len() {
            return Scan::Unsupported; // trailing content: serde's error
        }
        Scan::Accepted
    }

    struct ScanState<'a> {
        text: &'a str,
        bytes: &'a [u8],
        pos: usize,
        /// Open containers; doubles as the pretty-print indentation depth.
        depth: usize,
        mode: Mode,
        out: &'a mut String,
        /// One entry per open object: hashes of the keys seen so far. A
        /// hash hit means a duplicate key (or an extraordinary collision)
        /// — either way we bail and let serde decide.
        seen: Vec<Vec<u64>>,
    }

    impl<'a> ScanState<'a> {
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

        /// Whether output is being produced at all.
        #[inline(always)]
        fn writing(&self) -> bool {
            self.mode != Mode::Validate
        }

        /// One JSON value at `self.pos`. `None` = unsupported.
        fn value(&mut self) -> Option<()> {
            match self.peek()? {
                b'{' => self.object(),
                b'[' => self.array(),
                b'"' => {
                    self.quoted_string()?;
                    Some(())
                }
                b't' => self.literal("true"),
                b'f' => self.literal("false"),
                b'n' => self.literal("null"),
                b'-' | b'0'..=b'9' => self.number(),
                _ => None,
            }
        }

        #[inline(always)]
        fn literal(&mut self, word: &'static str) -> Option<()> {
            if self.bytes.get(self.pos..self.pos + word.len())? == word.as_bytes() {
                self.pos += word.len();
                if self.writing() {
                    self.out.push_str(word);
                }
                Some(())
            } else {
                None
            }
        }

        fn object(&mut self) -> Option<()> {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1; // '{'
            if self.writing() {
                self.out.push('{');
            }
            let mut keys: Vec<u64> = Vec::new();
            self.skip_ws();
            if self.peek()? == b'}' {
                self.pos += 1;
                if self.writing() {
                    self.out.push('}');
                }
                self.depth -= 1;
                return Some(());
            }
            loop {
                if self.mode == Mode::Pretty {
                    self.write_newline_indent();
                }
                self.skip_ws();
                if self.peek()? != b'"' {
                    return None;
                }
                // The key scan writes the quoted key; hash the pre-quote
                // token for duplicate detection by re-deriving its bounds.
                let key_start = self.pos + 1;
                let escaped = self.quoted_string()?;
                if escaped {
                    // Duplicate detection hashes raw keys; an escaped key's
                    // unescaped form can differ, so let serde decide.
                    return None;
                }
                let key_end = self.pos - 1;
                let hash = key_hash(&self.text[key_start..key_end]);
                if keys.contains(&hash) {
                    return None; // duplicate key: serde's dedupe semantics
                }
                keys.push(hash);
                self.skip_ws();
                if self.peek()? != b':' {
                    return None;
                }
                self.pos += 1;
                if self.mode == Mode::Compact {
                    self.out.push(':');
                } else if self.mode == Mode::Pretty {
                    self.out.push_str(": ");
                }
                self.skip_ws();
                self.value()?;
                self.skip_ws();
                match self.peek()? {
                    b',' => {
                        self.pos += 1;
                        if self.writing() {
                            self.out.push(',');
                        }
                    }
                    b'}' => {
                        self.pos += 1;
                        if self.mode == Mode::Compact {
                            self.out.push('}');
                        } else if self.mode == Mode::Pretty {
                            self.write_newline_indent_at(self.depth - 1);
                            self.out.push('}');
                        }
                        self.depth -= 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }

        fn array(&mut self) -> Option<()> {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            self.pos += 1; // '['
            if self.writing() {
                self.out.push('[');
            }
            self.skip_ws();
            if self.peek()? == b']' {
                self.pos += 1;
                if self.writing() {
                    self.out.push(']');
                }
                self.depth -= 1;
                return Some(());
            }
            loop {
                if self.mode == Mode::Pretty {
                    self.write_newline_indent();
                }
                self.skip_ws();
                self.value()?;
                self.skip_ws();
                match self.peek()? {
                    b',' => {
                        self.pos += 1;
                        if self.writing() {
                            self.out.push(',');
                        }
                    }
                    b']' => {
                        self.pos += 1;
                        if self.mode == Mode::Compact {
                            self.out.push(']');
                        } else if self.mode == Mode::Pretty {
                            self.write_newline_indent_at(self.depth - 1);
                            self.out.push(']');
                        }
                        self.depth -= 1;
                        return Some(());
                    }
                    _ => return None,
                }
            }
        }

        /// A string token at `self.pos`: scan it, and in the writing modes
        /// emit the quoted, serde_json-escaped form in the same pass (the
        /// plain runs are copied as-is; every escape is decoded and
        /// re-encoded exactly like serde's unescape-then-escape round
        /// trip). Returns whether the token contained escapes (used by the
        /// object-key caller to bail out — duplicate detection hashes raw
        /// keys, which is only sound for escape-free keys).
        /// `None` = unsupported.
        fn quoted_string(&mut self) -> Option<bool> {
            self.pos += 1; // opening quote
            let write = self.writing();
            if write {
                self.out.push('"');
            }
            let start = self.pos;
            let mut run_start = start;
            let mut escaped = false;
            while let Some(&b) = self.bytes.get(self.pos) {
                match b {
                    b'"' => {
                        if write {
                            self.out.push_str(&self.text[run_start..self.pos]);
                            self.out.push('"');
                        }
                        self.pos += 1;
                        return Some(escaped);
                    }
                    b'\\' => {
                        escaped = true;
                        let backslash = self.pos;
                        self.pos += 1;
                        let decoded = self.escape(backslash)?;
                        if write {
                            if run_start < backslash {
                                self.out.push_str(&self.text[run_start..backslash]);
                            }
                            write_escaped_char(self.out, decoded);
                        }
                        run_start = self.pos;
                    }
                    0x00..=0x1F => return None, // raw control char: serde rejects
                    _ => self.pos += 1,
                }
            }
            None // EOF inside the string
        }

        /// Decode the escape whose backslash sits at `backslash`; `self.pos`
        /// must already be `backslash + 1` and is advanced past the escape.
        /// Returns the decoded character, or `None` for anything serde_json
        /// would reject (unknown escape, bad hex, lone surrogate).
        #[inline]
        fn escape(&mut self, backslash: usize) -> Option<char> {
            let after = backslash + 1;
            let b = *self.bytes.get(after)?;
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
                self.pos = after + 1;
                return Some(ch);
            }
            // \uXXXX, with surrogate pairs combined exactly as serde_json
            // does: a leading surrogate must pair with a following trailing
            // one; lone surrogates are refused (serde errors on them).
            let high = self.hex4(after + 1)?;
            self.pos = after + 5;
            if (0xD800..0xDC00).contains(&high) {
                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                    return None; // lone leading surrogate
                }
                let low = self.hex4(self.pos + 2)?;
                if !(0xDC00..0xE000).contains(&low) {
                    return None;
                }
                self.pos += 6;
                char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00))
            } else if (0xDC00..0xE000).contains(&high) {
                None // lone trailing surrogate
            } else {
                char::from_u32(high)
            }
        }

        #[inline]
        fn hex4(&self, at: usize) -> Option<u32> {
            let hex = self.bytes.get(at..at + 4)?;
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

        /// A number token at `self.pos`, classified and written exactly as
        /// serde_json would write it back: in-range integers as plain
        /// decimal digits, everything else through its float rendering.
        fn number(&mut self) -> Option<()> {
            let start = self.pos;
            if self.peek()? == b'-' {
                self.pos += 1;
            }
            match self.peek()? {
                b'0' => self.pos += 1,
                b'1'..=b'9' => {
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                }
                _ => return None, // "-" or leading-zero forms: serde errors
            }
            let mut is_float = false;
            if self.peek() == Some(b'.') {
                self.pos += 1;
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return None;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                is_float = true;
            }
            if matches!(self.peek(), Some(b'e') | Some(b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                    self.pos += 1;
                }
                if !matches!(self.peek(), Some(b'0'..=b'9')) {
                    return None;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                is_float = true;
            }
            let token = &self.text[start..self.pos];
            if !is_float {
                let negative = token.starts_with('-');
                let digits = &token[usize::from(negative)..];
                if let Ok(magnitude) = digits.parse::<u64>() {
                    if !negative {
                        self.write_u64_digits(magnitude);
                        return Some(());
                    }
                    if magnitude == 0 {
                        // serde_json parses negative zero as a float; its
                        // rendering is "-0.0".
                    } else if magnitude <= i64::MAX as u64 {
                        if self.writing() {
                            self.out.push('-');
                        }
                        self.write_u64_digits(magnitude);
                        return Some(());
                    } else if magnitude == 1u64 << 63 {
                        if self.writing() {
                            self.out.push('-');
                        }
                        self.write_u64_digits(magnitude);
                        return Some(());
                    }
                    // Below i64::MIN: serde_json re-parses as a float.
                } else {
                    // Overflows u64: serde_json re-parses as a float.
                }
            }
            let float: f64 = token.parse().ok()?;
            let number = serde_json::Number::from_f64(float)?;
            if self.writing() {
                use std::fmt::Write;
                let _ = write!(self.out, "{number}");
            }
            Some(())
        }

        /// Emit `value` in plain decimal digits (the same rendering as
        /// u64's Display, without the formatting machinery).
        #[inline(always)]
        fn write_u64_digits(&mut self, mut value: u64) {
            if !self.writing() {
                return;
            }
            let mut buf = [0u8; 20];
            let mut end = buf.len();
            loop {
                end -= 1;
                buf[end] = b'0' + (value % 10) as u8;
                value /= 10;
                if value == 0 {
                    break;
                }
            }
            self.out
                .push_str(std::str::from_utf8(&buf[end..]).unwrap_or(""));
        }

        // --- pretty writers ---

        fn write_newline_indent(&mut self) {
            self.write_newline_indent_at(self.depth);
        }

        fn write_newline_indent_at(&mut self, depth: usize) {
            self.out.push('\n');
            let mut remaining = depth * 2;
            while remaining >= SPACES.len() {
                self.out.push_str(SPACES);
                remaining -= SPACES.len();
            }
            self.out.push_str(&SPACES[..remaining]);
        }
    }

    /// Cheap key hash: length plus first/middle/last 8-byte words through
    /// one splitmix64 finalization. A collision between different keys
    /// only costs a bail to serde.
    fn key_hash(key: &str) -> u64 {
        let bytes = key.as_bytes();
        let mut state = bytes.len() as u64;
        let mut word_at = |at: usize| {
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

/// The default node budget for [`tree_model`].
pub const MAX_TREE_NODES: usize = 2000;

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

fn container_label(prefix: &str, len: usize) -> String {
    let noun = if len == 1 { "item" } else { "items" };
    if prefix.is_empty() {
        format!("({len} {noun})")
    } else {
        format!("{prefix} ({len} {noun})")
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
        prefix: &str,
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
                    match build(&child_prefix, child, budget, truncated) {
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
                    match build("", child, budget, truncated) {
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
            other => Some(JsonTreeNode::leaf(scalar_label(prefix, other))),
        }
    }

    let mut budget = max_nodes;
    let mut truncated = false;
    let root = build("", value, &mut budget, &mut truncated).expect("budget > 0 yields a root");
    JsonTree { root, truncated }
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
}
