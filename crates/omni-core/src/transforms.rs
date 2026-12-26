//! Pure palette text transforms: line operations (sort, deduplicate, trim
//! trailing whitespace), character operations (Base64 encode/decode, URL
//! encode/decode) and timestamp conversion. Every function maps buffer
//! text — plus an optional selection range where relevant — to either new
//! text or a typed error, owning no editor, document or UI state.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};

/// Why a transform refused its input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransformError {
    /// Base64 decode met an invalid character, embedded whitespace or
    /// broken padding.
    Base64Decode,
    /// URL decode met a bare `%` without two following hex digits, or the
    /// decoded bytes were not valid UTF-8.
    UrlDecode,
    /// The timestamp text was neither a digit run of the right length nor
    /// a parseable ISO-8601 date-time.
    Timestamp,
    /// HTML decode met a well-formed reference no character has.
    UnknownEntity(String),
    /// HTML decode met `&name` or `&#…` with no closing `;`.
    TruncatedEntity(String),
}

impl core::fmt::Display for TransformError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Base64Decode => write!(f, "not valid Base64"),
            Self::UrlDecode => write!(f, "not valid percent-encoding"),
            Self::Timestamp => write!(f, "not a recognizable timestamp"),
            Self::UnknownEntity(entity) => write!(f, "unknown entity {entity}"),
            Self::TruncatedEntity(entity) => write!(f, "truncated entity {entity}"),
        }
    }
}

/// Expand a character range to whole-line bounds: a partial-line
/// selection grows to cover every line it touches. `None` or an empty
/// range means the caller already wants the whole buffer.
fn line_span(text: &str, range: Option<(usize, usize)>) -> (usize, usize) {
    match range {
        None => (0, text.len()),
        Some((start, end)) if start >= end => (0, text.len()),
        Some((start, end)) => {
            let start = start.min(text.len()).min(end);
            let end = end.min(text.len()).max(start);
            let line_start = text[..start]
                .rfind('\n')
                .map(|newline| newline + 1)
                .unwrap_or(0);
            let line_end = match text[end..].find('\n') {
                Some(offset) => end + offset + 1,
                None => text.len(),
            };
            (line_start, line_end)
        }
    }
}

/// Map the region's lines to borrowed lines and join them without
/// intermediate owned copies. The mapped lines never exceed the region's
/// own length, so one reservation with slack covers the output.
fn map_lines<'a>(region: &'a str, transform: impl FnOnce(&[&'a str]) -> Vec<&'a str>) -> String {
    let has_final_newline = region.ends_with('\n');
    let trimmed = region.strip_suffix('\n').unwrap_or(region);
    let lines: Vec<&str> = trimmed.split('\n').collect();
    let mapped = transform(&lines);
    let mut out = String::with_capacity(region.len() + 1);
    let mut first = true;
    for line in mapped {
        if first {
            first = false;
        } else {
            out.push('\n');
        }
        out.push_str(line);
    }
    if has_final_newline {
        out.push('\n');
    }
    out
}

/// Sort Lines: ascending lexicographic. The sort's tie order among equal
/// lines is unobservable: equal lines are byte-identical, so any
/// permutation of them joins to the same output.
pub fn sort_lines(text: &str, range: Option<(usize, usize)>) -> String {
    let (start, end) = line_span(text, range);
    let (head, region, tail) = (&text[..start], &text[start..end], &text[end..]);
    let sorted = map_lines(region, |lines| {
        // Ascending lexicographic. Unstable is observably identical here:
        // only byte-equal lines can compare equal, and any permutation of
        // byte-identical lines joins to the same output, so the stable
        // sort's tie order was never observable.
        let mut sorted: Vec<&str> = lines.to_vec();
        sorted.sort_unstable();
        sorted
    });
    format!("{head}{sorted}{tail}")
}

/// Deduplicate Lines: exact match after line-ending normalization, first
/// occurrence kept, later duplicates removed — within the transformed
/// region.
pub fn deduplicate_lines(text: &str, range: Option<(usize, usize)>) -> String {
    let (start, end) = line_span(text, range);
    let (head, region, tail) = (&text[..start], &text[start..end], &text[end..]);
    let deduplicated = map_lines(region, |lines| {
        // Borrowed keys: no per-line owned copy. The hash samples a few
        // bytes instead of hashing the whole line; equal keys still compare
        // byte-exact, and a sampled collision between different lines costs
        // one rejected comparison, so the result is hash-independent.
        let mut seen = std::collections::HashSet::with_hasher(std::hash::BuildHasherDefault::<
            line_key::Sampled,
        >::default());
        let mut kept = Vec::new();
        for line in lines {
            let normalized = line.strip_suffix('\r').unwrap_or(*line);
            if seen.insert(normalized) {
                kept.push(*line);
            }
        }
        kept
    });
    format!("{head}{deduplicated}{tail}")
}

/// A cheap sampled hash for line keys: length plus first, middle and last
/// 8-byte words through one splitmix64 finalization. Collision behavior is
/// irrelevant to correctness (keys compare byte-exact inside the set);
/// this only keeps the common distinct-line insert on its fast path.
mod line_key {
    use std::hash::Hasher;

    /// Accumulates sampled words; the default `write_str` implementation
    /// feeds `write(line bytes)` and then `write_u8(0xff)`, so both fold
    /// into the running state — no input is ever dropped or overwritten.
    #[derive(Default)]
    pub struct Sampled(u64);

    impl Hasher for Sampled {
        fn write(&mut self, bytes: &[u8]) {
            self.0 = self.0.rotate_left(17) ^ mix(bytes);
        }

        fn write_u8(&mut self, byte: u8) {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
        }

        fn finish(&self) -> u64 {
            let mut state = self.0;
            state = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            state = (state ^ (state >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            state ^ (state >> 31)
        }
    }

    fn mix(bytes: &[u8]) -> u64 {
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
        state
    }
}

/// Trim Trailing Whitespace: spaces and tabs stripped from the end of
/// every line in the region; line endings preserved.
pub fn trim_trailing_whitespace(text: &str, range: Option<(usize, usize)>) -> String {
    let (start, end) = line_span(text, range);
    let (head, region, tail) = (&text[..start], &text[start..end], &text[end..]);
    let trimmed = map_lines(region, |lines| {
        lines
            .iter()
            .map(|line| line.trim_end_matches([' ', '\t']))
            .collect()
    });
    format!("{head}{trimmed}{tail}")
}

fn span_bounds(text: &str, range: Option<(usize, usize)>) -> (usize, usize) {
    match range {
        Some((start, end)) if start < end => {
            let start = start.min(text.len()).min(end);
            let end = end.min(text.len());
            (start, end)
        }
        _ => (0, text.len()),
    }
}

/// Apply an infallible character transform to exactly the selected span.
fn map_span(
    text: &str,
    range: Option<(usize, usize)>,
    transform: impl Fn(&str) -> String,
) -> String {
    let (start, end) = span_bounds(text, range);
    let transformed = transform(&text[start..end]);
    format!("{}{transformed}{}", &text[..start], &text[end..])
}

/// Apply a character transform to exactly the selected span; an empty or
/// omitted range means the whole buffer.
fn apply_to_span(
    text: &str,
    range: Option<(usize, usize)>,
    transform: impl Fn(&str) -> Result<String, TransformError>,
) -> Result<String, TransformError> {
    let (start, end) = span_bounds(text, range);
    let transformed = transform(&text[start..end])?;
    Ok(format!("{}{transformed}{}", &text[..start], &text[end..]))
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Reverse table for [`base64_decode`]: alphabet value, or the sentinel
/// 0xFF for padding (`=`) and invalid bytes. Built at compile time.
const BASE64_DECODE: [u8; 256] = {
    let mut table = [0xFFu8; 256];
    let mut value = 0usize;
    while value < 64 {
        table[BASE64_ALPHABET[value] as usize] = value as u8;
        value += 1;
    }
    table
};

/// Base64 Encode: RFC 4648 standard alphabet with padding.
pub fn base64_encode(text: &str, range: Option<(usize, usize)>) -> String {
    map_span(text, range, |input| {
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
        let mut chunks = bytes.chunks_exact(3);
        for chunk in &mut chunks {
            let triple = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | chunk[2] as u32;
            out.push(BASE64_ALPHABET[(triple >> 18) as usize & 0x3f]);
            out.push(BASE64_ALPHABET[(triple >> 12) as usize & 0x3f]);
            out.push(BASE64_ALPHABET[(triple >> 6) as usize & 0x3f]);
            out.push(BASE64_ALPHABET[triple as usize & 0x3f]);
        }
        match chunks.remainder() {
            [b0] => {
                let triple = (*b0 as u32) << 16;
                out.push(BASE64_ALPHABET[(triple >> 18) as usize & 0x3f]);
                out.push(BASE64_ALPHABET[(triple >> 12) as usize & 0x3f]);
                out.push(b'=');
                out.push(b'=');
            }
            [b0, b1] => {
                let triple = ((*b0 as u32) << 16) | ((*b1 as u32) << 8);
                out.push(BASE64_ALPHABET[(triple >> 18) as usize & 0x3f]);
                out.push(BASE64_ALPHABET[(triple >> 12) as usize & 0x3f]);
                out.push(BASE64_ALPHABET[(triple >> 6) as usize & 0x3f]);
                out.push(b'=');
            }
            _ => {}
        }
        // The output is pure ASCII by construction; the conversion only
        // validates, and validated-UTF-8 conversion is a cheap scan.
        String::from_utf8(out).expect("base64 output is ASCII")
    })
}

/// The strict scalar decode: the exact original single-character walk,
/// including padding position, leftover-bit and length checks. It runs
/// from the first quad the fast path could not handle (or from the short
/// tail after it), so its error and acceptance behavior is unchanged.
fn base64_decode_scalar(
    input: &str,
    buffer: &mut Vec<u8>,
    from: usize,
) -> Result<(), TransformError> {
    let bytes = input.as_bytes();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut padding = 0usize;
    for &b in &bytes[from..] {
        let value = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                // Padding only at the end, completing a 4-group.
                padding += 1;
                continue;
            }
            _ => return Err(TransformError::Base64Decode),
        };
        if padding > 0 {
            return Err(TransformError::Base64Decode);
        }
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buffer.push((acc >> bits) as u8);
        }
    }
    // Length must be a multiple of four with at most two padding
    // characters, and a trailing group of leftover bits must be
    // zeroed padding.
    if padding > 2 || input.len() % 4 != 0 || bits >= 6 {
        return Err(TransformError::Base64Decode);
    }
    if (acc & ((1 << bits) - 1)) != 0 {
        return Err(TransformError::Base64Decode);
    }
    Ok(())
}

/// Base64 Decode: strict RFC 4648 — rejects embedded whitespace, any
/// character outside the alphabet and broken padding; the decoded bytes
/// must be valid UTF-8.
pub fn base64_decode(text: &str, range: Option<(usize, usize)>) -> Result<String, TransformError> {
    apply_to_span(text, range, |input| {
        let bytes = input.as_bytes();
        let mut buffer = Vec::with_capacity(bytes.len().div_ceil(4) * 3);
        // Fast path: whole 4-character groups of alphabet symbols. Each
        // group yields exactly three bytes and leaves the bit accumulator
        // empty, so handing a later failure (padding or an invalid byte)
        // to the scalar walk from that quad's start reproduces the original
        // semantics exactly. Groups go out two at a time as one six-byte
        // write: two triples packed into a `u64`.
        let mut from = bytes.len() - bytes.len() % 4;
        let full_quads = bytes.len() / 4;
        let decode_triple = |quad: &[u8]| -> Option<u32> {
            let v0 = BASE64_DECODE[quad[0] as usize];
            let v1 = BASE64_DECODE[quad[1] as usize];
            let v2 = BASE64_DECODE[quad[2] as usize];
            let v3 = BASE64_DECODE[quad[3] as usize];
            // Valid values are 0..=63, so the OR dips below 64 only when
            // all four decoded cleanly.
            ((v0 | v1 | v2 | v3) < 64).then(|| {
                (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6) | u32::from(v3)
            })
        };
        let mut quad_index = 0usize;
        while quad_index + 2 <= full_quads {
            let pair = &bytes[quad_index * 4..quad_index * 4 + 8];
            match (decode_triple(&pair[..4]), decode_triple(&pair[4..])) {
                (Some(a), Some(b)) => {
                    // In big-endian form the packed value's middle six
                    // bytes are a's three output bytes followed by b's.
                    let packed = (u64::from(a) << 24) | u64::from(b);
                    buffer.extend_from_slice(&packed.to_be_bytes()[2..]);
                    quad_index += 2;
                }
                (None, _) => {
                    from = quad_index * 4;
                    quad_index = full_quads; // hand the rest to the scalar walk
                }
                (first, None) => {
                    // The first quad was valid and stays emitted; the
                    // scalar walk re-decodes from the bad quad onward.
                    buffer.extend_from_slice(&first.unwrap().to_be_bytes()[1..]);
                    from = (quad_index + 1) * 4;
                    quad_index = full_quads;
                }
            }
        }
        if quad_index < full_quads {
            let quad = &bytes[quad_index * 4..quad_index * 4 + 4];
            if let Some(triple) = decode_triple(quad) {
                buffer.extend_from_slice(&triple.to_be_bytes()[1..]);
            } else {
                from = quad_index * 4;
            }
        }
        base64_decode_scalar(input, &mut buffer, from)?;
        String::from_utf8(buffer).map_err(|_| TransformError::Base64Decode)
    })
}

/// URL Encode: RFC 3986 — unreserved characters stay intact, every other
/// byte percent-encoded as UTF-8, space becomes `%20` (never `+`).
pub fn url_encode(text: &str, range: Option<(usize, usize)>) -> String {
    map_span(text, range, |input| {
        let mut out = String::with_capacity(input.len());
        for c in input.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                out.push(c);
            } else {
                for byte in c.to_string().bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
        out
    })
}

/// URL Decode: every `%` must be followed by two hex digits; the decoded
/// bytes must be valid UTF-8.
pub fn url_decode(text: &str, range: Option<(usize, usize)>) -> Result<String, TransformError> {
    apply_to_span(text, range, |input| {
        let bytes = input.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'%' => {
                    let hex = bytes
                        .get(index + 1..index + 3)
                        .and_then(|pair| {
                            std::str::from_utf8(pair)
                                .ok()
                                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                        })
                        .ok_or(TransformError::UrlDecode)?;
                    decoded.push(hex);
                    index += 3;
                }
                byte => {
                    decoded.push(byte);
                    index += 1;
                }
            }
        }
        String::from_utf8(decoded).map_err(|_| TransformError::UrlDecode)
    })
}

/// Encode HTML Entities: exactly `&`, `<`, `>`, `"` and `'`.
pub fn html_entity_encode(text: &str, range: Option<(usize, usize)>) -> String {
    map_span(text, range, |input| {
        let mut out = String::with_capacity(input.len());
        for c in input.chars() {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&#39;"),
                c => out.push(c),
            }
        }
        out
    })
}

/// Decode HTML Entities: named and numeric references. A `&` not followed by
/// a letter, digit or `#` is ordinary text; anything else must be a complete,
/// known reference.
pub fn html_entity_decode(
    text: &str,
    range: Option<(usize, usize)>,
) -> Result<String, TransformError> {
    apply_to_span(text, range, |input| {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            if !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '#') {
                out.push('&');
                continue;
            }
            match crate::html::decode_reference(rest) {
                Some((value, used)) => {
                    out.push_str(&value);
                    rest = &rest[used..];
                }
                None => {
                    let body: String = rest
                        .chars()
                        .take(32)
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '#')
                        .collect();
                    return Err(if rest[body.len()..].starts_with(';') {
                        TransformError::UnknownEntity(format!("&{body};"))
                    } else {
                        TransformError::TruncatedEntity(format!("&{body}"))
                    });
                }
            }
        }
        out.push_str(rest);
        Ok(out)
    })
}

/// Convert Timestamp: a 10-digit input is epoch seconds and a 13-digit
/// input is epoch milliseconds (nonzero sub-second digits kept), both
/// rendering as ISO-8601 UTC with a `Z` suffix; otherwise ISO-8601
/// parsing — offsets and `Z` honored, naive inputs treated as UTC —
/// converts to epoch seconds. Everything else is an error.
pub fn convert_timestamp(
    text: &str,
    range: Option<(usize, usize)>,
) -> Result<String, TransformError> {
    apply_to_span(text, range, |input| {
        let trimmed = input.trim();
        let digits = trimmed.chars().all(|c| c.is_ascii_digit());
        if digits {
            let as_iso = |time: DateTime<Utc>, fraction: bool| {
                if fraction {
                    time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
                } else {
                    time.format("%Y-%m-%dT%H:%M:%SZ").to_string()
                }
            };
            return match trimmed.len() {
                10 => trimmed
                    .parse::<i64>()
                    .ok()
                    .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single())
                    .map(|time| as_iso(time, false))
                    .ok_or(TransformError::Timestamp),
                13 => {
                    let millis = trimmed
                        .parse::<i64>()
                        .map_err(|_| TransformError::Timestamp)?;
                    let time = Utc
                        .timestamp_opt(millis / 1000, (millis % 1000) as u32 * 1_000_000)
                        .single()
                        .ok_or(TransformError::Timestamp)?;
                    Ok(as_iso(time, millis % 1000 != 0))
                }
                _ => Err(TransformError::Timestamp),
            };
        }
        // ISO-8601 date-time: offsets and `Z` honored, converting to
        // epoch seconds.
        if let Ok(time) = DateTime::parse_from_rfc3339(trimmed) {
            return Ok(time.timestamp().to_string());
        }
        // Naive date-time (space or `T` separator, optional fraction)
        // treated as UTC, converting to epoch seconds.
        for format in [
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M",
            "%Y-%m-%d",
        ] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
                return Ok(Utc.from_utc_datetime(&naive).timestamp().to_string());
            }
        }
        Err(TransformError::Timestamp)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_lines_sorts_ascending_and_expands_partial_line_selections() {
        let text = "pear\nApple\npear\nbanana\n";
        // Ascending lexicographic (byte order: uppercase before
        // lowercase); the two byte-equal "pear" lines are
        // indistinguishable, so the unstable sort's tie order is not
        // observable.
        let sorted = sort_lines(text, None);
        assert_eq!(sorted, "Apple\nbanana\npear\npear\n");
        let discriminating = "b\na\nab\nB\n";
        assert_eq!(sort_lines(discriminating, None), "B\na\nab\nb\n");
        // A partial-line selection expands to whole lines.
        let start = text.find("Apple").unwrap() + 2; // mid-"Apple"
        let end = text.find("banana").unwrap() + 3; // mid-"banana"
        let sorted = sort_lines(text, Some((start, end)));
        // The selection covers "Apple\npear\nbanana": sorted; head and
        // tail lines stay put.
        assert_eq!(sorted, "pear\nApple\nbanana\npear\n");
    }

    #[test]
    fn deduplicate_keeps_first_occurrence_after_normalization() {
        let text = "go\nGo\ngo\ngo\nstop\n";
        // Exact match, case-sensitive; the duplicate second "go" goes.
        assert_eq!(deduplicate_lines(text, None), "go\nGo\nstop\n");
    }

    #[test]
    fn trim_strips_spaces_and_tabs_preserving_line_endings() {
        let text = "one  \n\ttwo\t\nthree \t \n";
        assert_eq!(trim_trailing_whitespace(text, None), "one\n\ttwo\nthree\n");
        // The final newline survives.
        assert!(trim_trailing_whitespace(text, None).ends_with('\n'));
    }

    #[test]
    fn base64_known_answers_round_trip_and_strict_decode_fails() {
        assert_eq!(base64_encode("", None), "");
        assert_eq!(base64_encode("f", None), "Zg==");
        assert_eq!(base64_encode("fo", None), "Zm8=");
        assert_eq!(base64_encode("foo", None), "Zm9v");
        assert_eq!(base64_encode("foob", None), "Zm9vYg==");
        assert_eq!(base64_encode("fooba", None), "Zm9vYmE=");
        assert_eq!(base64_encode("foobar", None), "Zm9vYmFy");
        assert_eq!(base64_decode("Zm9vYmFy", None).unwrap(), "foobar");
        // UTF-8 multi-byte round trip.
        let unicode = "héllo → 世界";
        assert_eq!(
            base64_decode(&base64_encode(unicode, None), None).unwrap(),
            unicode
        );
        // Strict decode: whitespace and invalid characters are errors.
        assert_eq!(
            base64_decode("Zm9v YmFy", None),
            Err(TransformError::Base64Decode)
        );
        assert_eq!(
            base64_decode("Zm9v!\n", None),
            Err(TransformError::Base64Decode)
        );
        assert_eq!(
            base64_decode("Zg=", None),
            Err(TransformError::Base64Decode)
        );
    }

    #[test]
    fn base64_paired_quad_path_matches_the_scalar_walk() {
        // Every length crosses the pair/tail boundary differently: an even
        // quad count takes the packed path, an odd one the single-quad
        // tail.
        for n in 0..64usize {
            let plain: String = "abcdefgh123".repeat(n / 11 + 1)[..n].to_string();
            let encoded = base64_encode(&plain, None);
            assert_eq!(
                base64_decode(&encoded, None).unwrap(),
                plain,
                "round trip failed at length {n}"
            );
        }
        // An invalid quad mid-way hands the rest to the scalar walk: same
        // error either way, and a leading-valid pair decodes identically
        // before the scalar walk re-decodes it.
        assert_eq!(
            base64_decode("Zm9vYmFy!unk", None),
            Err(TransformError::Base64Decode)
        );
        assert_eq!(base64_decode("Zm9vYmFy", None).unwrap(), "foobar");
        assert_eq!(base64_decode("Zm9vYg==", None).unwrap(), "foob");
    }

    #[test]
    fn url_encode_decode_vectors_round_trip_and_reject_malformed() {
        // Unreserved stay intact; space is %20, never +.
        assert_eq!(url_encode("a-b_c.d~e f", None), "a-b_c.d~e%20f");
        // Non-ASCII encodes as UTF-8 bytes.
        assert_eq!(url_encode("é", None), "%C3%A9");
        assert_eq!(url_encode("世", None), "%E4%B8%96");
        assert_eq!(url_decode("a-b_c.d~e%20f", None).unwrap(), "a-b_c.d~e f");
        assert_eq!(url_decode("%C3%A9", None).unwrap(), "é");
        // Round trips.
        let messy = "path?q=世界&x=1/2";
        assert_eq!(url_decode(&url_encode(messy, None), None).unwrap(), messy);
        // Malformed: bare %, one hex digit, invalid hex.
        assert_eq!(url_decode("100%", None), Err(TransformError::UrlDecode));
        assert_eq!(url_decode("%2", None), Err(TransformError::UrlDecode));
        assert_eq!(url_decode("%G1", None), Err(TransformError::UrlDecode));
    }

    #[test]
    fn timestamps_convert_both_directions_and_reject_invalid() {
        // 10-digit seconds.
        assert_eq!(
            convert_timestamp("1700000000", None).unwrap(),
            "2023-11-14T22:13:20Z"
        );
        // 13-digit millis with nonzero sub-second digits kept.
        assert_eq!(
            convert_timestamp("1700000000123", None).unwrap(),
            "2023-11-14T22:13:20.123Z"
        );
        // Whole seconds in millis render without a fraction.
        assert_eq!(
            convert_timestamp("1700000000000", None).unwrap(),
            "2023-11-14T22:13:20Z"
        );
        // ISO with offset converts to epoch seconds.
        assert_eq!(
            convert_timestamp("2023-11-14T22:13:20Z", None).unwrap(),
            "1700000000"
        );
        assert_eq!(
            convert_timestamp("2023-11-15T00:13:20+02:00", None).unwrap(),
            "1700000000"
        );
        // Naive treated as UTC.
        assert_eq!(
            convert_timestamp("2023-11-14 22:13:20", None).unwrap(),
            "1700000000"
        );
        // Round trips back-to-back.
        assert_eq!(
            convert_timestamp(&convert_timestamp("1700000000", None).unwrap(), None).unwrap(),
            "1700000000"
        );
        // Invalid: mixed characters, wrong-length digit runs, non-date.
        assert_eq!(
            convert_timestamp("123456789", None),
            Err(TransformError::Timestamp)
        );
        assert_eq!(
            convert_timestamp("12345678901234", None),
            Err(TransformError::Timestamp)
        );
        assert_eq!(
            convert_timestamp("17a0000000", None),
            Err(TransformError::Timestamp)
        );
        assert_eq!(
            convert_timestamp("not a date", None),
            Err(TransformError::Timestamp)
        );
    }

    #[test]
    fn character_transforms_apply_to_exactly_the_selected_span() {
        let text = "keep me b64: Zm9v bar";
        let start = text.find("Zm9v").unwrap();
        let end = start + 4;
        let decoded = base64_decode(text, Some((start, end))).unwrap();
        assert_eq!(decoded, "keep me b64: foo bar");
        // Encoding a span too — the span moves with the decoded text.
        let new_start = decoded.find("foo").unwrap();
        let encoded = base64_encode(decoded.as_str(), Some((new_start, new_start + 3)));
        assert_eq!(encoded, text);
    }

    #[test]
    fn line_operations_on_an_empty_range_cover_the_whole_buffer() {
        let text = "b\na\n";
        assert_eq!(sort_lines(text, Some((0, 0))), "a\nb\n");
        assert_eq!(deduplicate_lines(text, None), "b\na\n");
    }

    #[test]
    fn html_entities_encode_the_five_reserved_characters() {
        assert_eq!(
            html_entity_encode("a<b>&\"'é", None),
            "a&lt;b&gt;&amp;&quot;&#39;é"
        );
        assert_eq!(html_entity_encode("<<", Some((1, 2))), "<&lt;");
    }

    #[test]
    fn html_entity_decode_is_strict_and_selection_exact() {
        assert_eq!(
            html_entity_decode("&lt;a&gt; &amp;amp; &#65;&#x1F600; &nbsp;& &; x&", None),
            Ok("<a> &amp; A😀 \u{a0}& &; x&".to_owned())
        );
        assert_eq!(
            html_entity_decode("&lt;&lt;", Some((4, 8))),
            Ok("&lt;<".to_owned())
        );
        for (input, error) in [
            ("ok &nope;", TransformError::UnknownEntity("&nope;".into())),
            ("&#0;", TransformError::UnknownEntity("&#0;".into())),
            ("&#xD800;", TransformError::UnknownEntity("&#xD800;".into())),
            ("&#x;", TransformError::UnknownEntity("&#x;".into())),
            ("&amp", TransformError::TruncatedEntity("&amp".into())),
            ("a?x=1&y=2", TransformError::TruncatedEntity("&y".into())),
            ("&#12", TransformError::TruncatedEntity("&#12".into())),
        ] {
            assert_eq!(html_entity_decode(input, None), Err(error), "{input}");
        }
    }
}
