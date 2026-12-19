//! JSON buffer operations: validate, format, minify. Pure functions over the
//! buffer text so the editor can run them without GPUI. Formatting pretty-
//! prints with two-space indentation and preserves object key order
//! (`serde_json/preserve_order`); string contents (including unicode) are
//! preserved exactly. Errors carry the 1-based line and column reported by
//! serde_json so the UI can point at the failure site.

use serde_json::Value;

/// Validate without transforming: `Ok(())` for valid JSON, otherwise the
/// 1-based line and column of the first parse error.
pub fn validate(text: &str) -> Result<(), (usize, usize)> {
    position(&serde_json::from_str::<Value>(text))
}

/// Pretty-print with two-space indentation. Invalid input yields the same
/// error position as [`validate`] and must leave the caller's buffer alone.
pub fn format(text: &str) -> Result<String, (usize, usize)> {
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    serde_json::to_string_pretty(&value).map_err(|_| (1, 1))
}

/// Strip insignificant whitespace, keeping the document on one line.
pub fn minify(text: &str) -> Result<String, (usize, usize)> {
    let value = serde_json::from_str::<Value>(text).map_err(|e| position(&Err(e)).unwrap_err())?;
    serde_json::to_string(&value).map_err(|_| (1, 1))
}

fn position(result: &Result<Value, serde_json::Error>) -> Result<(), (usize, usize)> {
    // serde_json already reports 1-based columns; EOF on empty input reports
    // column 0, which clamps to 1 so the message always points somewhere.
    result
        .as_ref()
        .map(|_| ())
        .map_err(|e| (e.line().max(1), e.column().max(1)))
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
        assert_eq!(validate(broken), Err((3, 1)));
        let early = "[1,\n2]]";
        assert_eq!(validate(early), Err((2, 3)));
    }

    #[test]
    fn format_and_minify_report_the_same_error_position() {
        let broken = "{\n  \"a\": tru\n}";
        assert_eq!(format(broken), Err((3, 1)));
        assert_eq!(minify(broken), Err((3, 1)));
    }

    #[test]
    fn empty_buffer_is_invalid_and_never_reaches_a_rewrite() {
        assert_eq!(validate(""), Err((1, 1)));
        assert_eq!(format(""), Err((1, 1)));
        assert_eq!(minify(""), Err((1, 1)));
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
}
