//! Pure in-buffer Python completion candidates for the shared text editor.
//!
//! Candidates come from two local sources only: identifiers already present
//! in the current document text and a small static vocabulary of common
//! Python keywords and built-ins. No language server, no network, no
//! external process. Matching is a case-sensitive prefix on the word under
//! the cursor; ranking prefers document frequency, then shorter candidates,
//! then alphabetical order.

/// Maximum number of candidates returned.
const MAX_CANDIDATES: usize = 50;

/// Minimum query length before completions are produced.
pub const MIN_QUERY_LEN: usize = 3;

/// The ≥3-character completion trigger's timing rules as a typed state
/// machine. The editor component calls the provider's hooks inside its own
/// update, so this tracker deliberately exposes no way to read a document
/// or an entity: its only inputs are scalar offsets and the inserted text.
/// Continuity across contiguous identifier keystrokes accumulates the word
/// length; any discontinuity (a cursor jump or an edit elsewhere) restarts
/// the count, so stale typing never pops the menu.
#[derive(Default)]
pub struct TriggerTracker {
    /// Cursor offset after the last identifier keystroke, if it continued
    /// the tracked word.
    last_end: Option<usize>,
    /// Length in bytes of the identifier typed so far.
    len: usize,
}

impl TriggerTracker {
    /// Record an identifier keystroke spanning `[start, end)` and answer
    /// whether the tracked word has reached [`MIN_QUERY_LEN`].
    pub fn record(&mut self, start: usize, inserted: &str, end: usize) -> bool {
        let continued = self.last_end.is_some_and(|prev| prev == start);
        self.len = if continued {
            self.len + inserted.len()
        } else {
            inserted.len()
        };
        self.last_end = Some(end);
        self.len >= MIN_QUERY_LEN
    }

    /// A non-identifier keystroke (or any dismissal) resets the count.
    pub fn reset(&mut self) {
        self.last_end = None;
        self.len = 0;
    }

    /// Length in bytes of the identifier typed so far.
    pub fn len(&self) -> usize {
        self.len
    }
}

/// A Python identifier character: ASCII letters, digits, underscore.
///
/// Non-ASCII identifiers are intentionally not matched; the feature stays a
/// conservative local helper.
pub fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The identifier word that ends exactly at byte `offset` in `text`.
///
/// Returns `None` when the character just before the offset is not an
/// identifier character (for example right after a space or opening paren).
pub fn word_before(text: &str, offset: usize) -> Option<&str> {
    let offset = offset.min(text.len());
    if !text.is_char_boundary(offset) {
        return None;
    }
    let prefix = &text[..offset];
    let start = prefix
        .char_indices()
        .rev()
        .find(|(_, c)| !is_word_char(*c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let word = &text[start..offset];
    if word.is_empty() { None } else { Some(word) }
}

/// Identifiers in the document that extend `word` (a strict-prefix match,
/// never the whole query, never a pure number), with how often each occurs.
///
/// Single byte scan: [`is_word_char`] is ASCII-only, so a multi-byte scalar's
/// bytes are all non-word bytes and byte boundaries coincide exactly with the
/// char boundaries a `char_indices` walk would find. Only prefix-matching
/// words enter the map, which keeps it small on real queries.
fn matching_identifier_frequencies<'a>(text: &'a str, word: &str) -> Vec<(&'a str, usize)> {
    let bytes = text.as_bytes();
    let mut frequencies = std::collections::HashMap::new();
    let mut start: Option<usize> = None;
    for (index, &b) in bytes.iter().enumerate() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(from) = start.take() {
            count_matching_word(&mut frequencies, &text[from..index], word);
        }
    }
    if let Some(from) = start {
        count_matching_word(&mut frequencies, &text[from..], word);
    }
    frequencies.into_iter().collect()
}

fn count_matching_word<'a>(
    frequencies: &mut std::collections::HashMap<&'a str, usize>,
    word: &'a str,
    query: &str,
) {
    // Skip pure numbers; they are not identifiers to complete. Candidates
    // must extend the query (strict prefix), so filtering here is exactly
    // the old collect-all-then-filter behavior for the candidate set and
    // their frequencies.
    if word.starts_with(query)
        && word != query
        && !word.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        *frequencies.entry(word).or_insert(0) += 1;
    }
}

/// Completion candidates for `word` under the cursor in document `text`.
///
/// Filter: case-sensitive prefix match, query at least [`MIN_QUERY_LEN`]
/// characters, candidates never equal to the whole query. Sources: document
/// identifiers first, then the static vocabulary. Ranking: document
/// frequency descending, then shorter first, then alphabetical.
pub fn completions(text: &str, word: &str) -> Vec<String> {
    if word.chars().count() < MIN_QUERY_LEN {
        return Vec::new();
    }
    let mut candidates: Vec<(&str, usize)> = matching_identifier_frequencies(text, word);
    for entry in VOCABULARY {
        if entry.starts_with(word) && *entry != word {
            let candidate = *entry;
            if !candidates
                .iter()
                .any(|(existing, _)| *existing == candidate)
            {
                candidates.push((candidate, 0));
            }
        }
    }
    candidates.sort_unstable_by(|a, b| {
        b.1.cmp(&a.1)
            .then(a.0.len().cmp(&b.0.len()))
            .then(a.0.cmp(&b.0))
    });
    candidates.truncate(MAX_CANDIDATES);
    candidates
        .into_iter()
        .map(|(candidate, _)| candidate.to_string())
        .collect()
}

/// Static vocabulary: Python keywords and frequently used built-ins.
const VOCABULARY: &[&str] = &[
    // Keywords
    "False",
    "None",
    "True",
    "and",
    "as",
    "assert",
    "async",
    "await",
    "break",
    "class",
    "continue",
    "def",
    "del",
    "elif",
    "else",
    "except",
    "finally",
    "for",
    "from",
    "global",
    "if",
    "import",
    "in",
    "is",
    "lambda",
    "nonlocal",
    "not",
    "or",
    "pass",
    "raise",
    "return",
    "try",
    "while",
    "with",
    "yield",
    // Built-ins
    "abs",
    "all",
    "any",
    "bool",
    "bytes",
    "callable",
    "chr",
    "dict",
    "dir",
    "divmod",
    "enumerate",
    "eval",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "hasattr",
    "hash",
    "hex",
    "id",
    "input",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "list",
    "map",
    "max",
    "min",
    "next",
    "object",
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "slice",
    "sorted",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "zip",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_before_reads_the_identifier_under_the_cursor() {
        assert_eq!(word_before("def prune(items):", 9), Some("prune"));
        assert_eq!(word_before("def prune(items):", 11), Some("i"));
        assert_eq!(word_before("pri", 3), Some("pri"));
        assert_eq!(word_before("", 0), None);
        assert_eq!(word_before("_x1 ", 3), Some("_x1"));
    }

    #[test]
    fn word_before_stops_at_non_word_characters() {
        assert_eq!(word_before("a.b.c", 5), Some("c"));
        assert_eq!(word_before("call(", 5), None);
        assert_eq!(word_before("ab ", 3), None);
    }

    #[test]
    fn completions_need_three_characters() {
        let text = "printus printy";
        assert!(completions(text, "pr").is_empty());
        assert_eq!(completions(text, "pri"), vec!["printy", "printus", "print"]);
    }

    #[test]
    fn completions_are_case_sensitive_prefixes() {
        let text = "Value Values VALUE";
        assert_eq!(completions(text, "Val"), vec!["Value", "Values"]);
        assert!(completions(text, "val").is_empty());
    }

    #[test]
    fn completions_rank_by_frequency_then_length_then_alphabetical() {
        // "loop" appears three times, "loops" once, "looping" once and is longer.
        let text = "loop loop loop loops looping";
        assert_eq!(completions(text, "loo"), vec!["loop", "loops", "looping"]);
    }

    #[test]
    fn completions_include_static_vocabulary() {
        let text = "def alpha():\n    pass\n";
        let candidates = completions(text, "pri");
        assert_eq!(candidates.first().map(String::as_str), Some("print"));
        assert_eq!(completions(text, "dic"), vec!["dict"]);
        let keywords = completions(text, "form");
        assert_eq!(keywords, vec!["format"]);
        assert!(completions(text, "yie").contains(&"yield".to_string()));
    }

    #[test]
    fn completions_skip_the_full_query_and_pure_numbers() {
        let text = "123 12345 prism prism";
        assert_eq!(completions(text, "123"), Vec::<String>::new());
        assert_eq!(completions(text, "pris"), vec!["prism"]);
        assert_eq!(completions(text, "prism"), Vec::<String>::new());
        assert_eq!(completions(text, "pri"), vec!["prism", "print"]);
    }

    #[test]
    fn completions_cap_length() {
        let mut text = String::new();
        for index in 0..(MAX_CANDIDATES + 10) {
            text.push_str(&format!("var{index:04} "));
        }
        let candidates = completions(&text, "var");
        assert_eq!(candidates.len(), MAX_CANDIDATES);
    }

    #[test]
    fn vocabulary_does_not_duplicate_document_identifiers() {
        let text = "print print print";
        let candidates = completions(text, "pri");
        assert_eq!(candidates, vec!["print"]);
    }
}

#[cfg(test)]
mod trigger_tests {
    use super::TriggerTracker;

    #[test]
    fn threshold_boundary_below_three_never_and_at_three_fires() {
        let mut t = TriggerTracker::default();
        assert!(!t.record(0, "a", 1), "one character is below the trigger");
        assert!(!t.record(1, "b", 2), "two characters are below the trigger");
        assert!(t.record(2, "c", 3), "three contiguous characters fire");
    }

    #[test]
    fn discontinuity_restarts_the_count() {
        let mut t = TriggerTracker::default();
        assert!(t.record(0, "abc", 3));
        // A cursor jump: the offset no longer continues the tracked word.
        assert!(!t.record(40, "x", 41), "a discontinuity restarts the count");
        assert!(
            !t.record(41, "y", 42),
            "the restarted word recounts from one"
        );
        assert!(
            t.record(42, "z", 43),
            "the restarted word reaches the trigger"
        );
    }

    #[test]
    fn reset_clears_the_count() {
        let mut t = TriggerTracker::default();
        assert!(t.record(0, "abc", 3));
        t.reset();
        assert_eq!(t.len(), 0);
        assert!(
            !t.record(9, "d", 10),
            "after a reset one character cannot fire"
        );
    }

    #[test]
    fn multi_char_inserts_count_their_full_length() {
        let mut t = TriggerTracker::default();
        // A paste of two characters counts both toward the threshold.
        assert!(!t.record(0, "ab", 2));
        assert!(t.record(2, "cd", 4));
    }
}
