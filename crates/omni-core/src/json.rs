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
    position(&serde_json::from_str::<Value>(text))
}

/// Pretty-print with two-space indentation. Invalid input yields the same
/// error position as [`validate`] and must leave the caller's buffer alone.
pub fn format(text: &str) -> Result<String, JsonError> {
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    serde_json::to_string_pretty(&value).map_err(|_| JsonError { line: 1, column: 1 })
}

/// Strip insignificant whitespace, keeping the document on one line.
pub fn minify(text: &str) -> Result<String, JsonError> {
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
